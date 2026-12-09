// 受け口の項目と手動のタスクをタスクの状態へ反映し、画面からの決定を受ける。
use super::judge::{Guess, Judgement};
use super::rules::{self, ManualEntry, Verdict};
use super::store::{QueueEntry, STATE_VERSION, Source, State, Task, TermEntry, TermExample};
use super::{Date, Item, iso_to_ts, text, text_of, truthy};
use super::{glossary, links};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub const PROPOSED: &str = "proposed";
pub const ACTIVE: &str = "active";
// 以前の版にあった「待ち」。読み込むときに ACTIVE へ直す。
const WAITING: &str = "waiting";
pub const DONE_SUGGESTED: &str = "done_suggested";
pub const DONE: &str = "done";
pub const DISMISSED: &str = "dismissed";

pub const FIXED_REASON: &str = "work-inboxでfixされた";
pub const DONE_INFERRED_REASON: &str = "文脈から完了と推した";
pub const NOT_TASK_REASON: &str = "依頼ではないと判定した";
const UNFIXED_REASON: &str = "work-inboxでfixが戻された";
pub const MERGED_REASON: &str = "プルリクエストがマージされた";
pub const CLOSED_REASON: &str = "プルリクエストが閉じられた";
const PR_REOPENED_REASON: &str = "プルリクエストが開き直された";
const REOPENED_REASON: &str = "自動の完了を戻した";
/// 自動で完了にした時刻。画面の「自動で完了にしたもの」に出し、戻せるようにする。
pub const AUTO_DONE: &str = "auto_done";
/// 自動の完了を利用者が戻した印。同じ PR では、開き直されるまで自動で完了にしない。
const KEEP_OPEN: &str = "keep_open";
const MANUAL_REASON: &str = "手動のタスク";
const JUDGE_FAILED_REASON: &str = "AIの判定に失敗したため一覧に入れた";
const EXCERPT_RADIUS: usize = 30;
const MAX_EXAMPLES: usize = 3;
// 以前の版の件名は「送り手: 本文」の形だった。規則で作った会話のタスクに限り、送り手を外す。
static OLD_CHAT_TITLE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^:\n]{1,40}: ").expect("件名の正規表現"));

/// 決定（承認・却下など）で移れる先。移れなければ None。
pub fn transition(action: &str, state: &str) -> Option<&'static str> {
    match (action, state) {
        ("approve", PROPOSED) => Some(ACTIVE),
        ("approve", DONE_SUGGESTED) => Some(DONE),
        ("dismiss", PROPOSED) => Some(DISMISSED),
        ("dismiss", ACTIVE) => Some(DISMISSED),
        ("dismiss", DONE_SUGGESTED) => Some(ACTIVE),
        ("done", ACTIVE) => Some(DONE),
        ("reopen", DONE) => Some(ACTIVE),
        _ => None,
    }
}

const ACTIONS: [&str; 4] = ["approve", "dismiss", "done", "reopen"];

#[derive(Debug, PartialEq)]
pub enum DecideError {
    NotFound,
    BadAction,
    /// ほかの窓口が先に状態を変えていた
    Stale,
    NotAllowed(String),
}

/// work-inbox の ts（`秒.小数` の文字列）を比べられる形にする。
pub fn ts_key(ts: &str) -> (i64, i64) {
    let (sec, frac) = ts.split_once('.').unwrap_or((ts, ""));
    let frac: String = format!("{frac}000000").chars().take(6).collect();
    match (sec.parse(), frac.parse()) {
        (Ok(s), Ok(f)) => (s, f),
        _ => (0, 0),
    }
}

fn item_ts(it: &Item) -> String {
    let latest = text_of(it, "latest_ts");
    if latest.is_empty() { text_of(it, "ts") } else { latest }
}

fn latest_ts(items: &[&Item]) -> String {
    let mut best = String::new();
    for it in items {
        let ts = item_ts(it);
        if best.is_empty() || ts_key(&ts) > ts_key(&best) {
            best = ts;
        }
    }
    best
}

pub fn find(state: &State, key: &str) -> Option<usize> {
    state.tasks.iter().position(|t| t.key == key)
}

fn set_state(task: &mut Task, new_state: &str, reason: &str, now: &str) {
    task.state = new_state.into();
    task.reason = reason.into();
    task.updated_at = now.into();
}

struct NewTask<'a> {
    key: &'a str,
    title: String,
    sources: Vec<Source>,
    reason: &'a str,
    decided_by: &'a str,
    due: Option<String>,
    initial: &'a str,
    seen_ts: Option<String>,
}

/// 会話の画面から始めた依頼のタスク。件名を後から AI が付け直すため、件名から作らない鍵（session:番号）にする。
/// 手動のタスク（manual.md）は件名が鍵で、件名を変えると別のタスクになるため使わない
pub const SESSION_REASON: &str = "会話の画面から始めた依頼";

pub fn add_session(state: &mut State, title: &str, place: &str, now: &str) -> String {
    let key = format!("session:{}", state.next_id);
    let source = Source { kind: "session".into(), reference: Some(place.to_string()), url: None, app_url: None };
    let new = NewTask { key: &key, title: title.to_string(), sources: vec![source], reason: SESSION_REASON, decided_by: "rule", due: None, initial: ACTIVE, seen_ts: None };
    add_task(state, new, now);
    state.tasks.last().map(|t| t.id.clone()).unwrap_or_default()
}

/// AI からの頼みを当てる。件名は会話から作ったタスクだけ変える。完了の候補は進めているタスクだけ。
pub fn apply_request(state: &mut State, task_id: &str, title: Option<&str>, done: bool, now: &str) -> bool {
    let Some(task) = state.tasks.iter_mut().find(|t| t.id == task_id) else { return false };
    let mut changed = false;
    if let Some(title) = title.filter(|_| task.key.starts_with("session:"))
        && task.title != title
    {
        task.title = title.to_string();
        task.updated_at = now.into();
        changed = true;
    }
    if done && task.state == ACTIVE {
        set_state(task, DONE_SUGGESTED, "AI が答え終えた", now);
        changed = true;
    }
    changed
}

fn add_task(state: &mut State, new: NewTask, now: &str) {
    state.tasks.push(Task {
        id: format!("t{}", state.next_id),
        key: new.key.into(),
        state: new.initial.into(),
        title: new.title,
        sources: new.sources,
        links: Vec::new(),
        due: new.due,
        reason: new.reason.into(),
        decided_by: new.decided_by.into(),
        created_at: now.into(),
        updated_at: now.into(),
        seen_ts: new.seen_ts,
        decided_at: None,
        needs_check: false,
        extra: Default::default(),
    });
    state.next_id += 1;
}

/// Slack のアプリで直接開くリンク。work-inbox が team_id を添えていなければ作らない。
/// message・thread_ts は公式の資料に無い指定で、効かなければチャンネルが開く。
pub fn slack_app_url(item: &Item) -> Option<String> {
    if text(item, "source") != "slack" || !truthy(item, "team_id") || !truthy(item, "channel_id") {
        return None;
    }
    let ts = item_ts(item);
    let mut url = format!("slack://channel?team={}&id={}", encode(text(item, "team_id")), encode(text(item, "channel_id")));
    if !ts.is_empty() {
        url.push_str(&format!("&message={}", encode(&ts)));
    }
    let thread = text_of(item, "thread_ts");
    if !thread.is_empty() && thread != ts {
        url.push_str(&format!("&thread_ts={}", encode(&thread)));
    }
    Some(url)
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn item_source(item: &Item) -> Source {
    let opt = |k: &str| Some(text_of(item, k)).filter(|s| !s.is_empty());
    Source { kind: "work-inbox".into(), reference: opt("id"), url: opt("permalink"), app_url: slack_app_url(item) }
}

/// 受け口の項目の一覧（fix 済みを含む）を反映する。変えたタスクの数を返す。
///
/// 会話（Slack・Chatwork）は、最新の動きが oldest_chat_ts より古ければ新しいタスクにしない。
/// check_done が真なら、会話が既に片付いていないかを AI に判定させる。依頼の言い回しで決まる会話も
/// 一覧に入れる前に判定に回し、未決定の会話に新しい動きがあれば判定し直す。
pub fn apply_items(state: &mut State, items: &[Item], now: &str, oldest_chat_ts: Option<f64>, check_done: bool) -> usize {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<&Item>> = HashMap::new();
    for it in items {
        let key = rules::task_key(it);
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(it);
    }
    let mut changed = 0;
    let mut queued: HashSet<String> = state.judge_queue.iter().map(|q| q.item_id.clone()).collect();
    for key in &order {
        let its = &groups[key];
        let open_items: Vec<&Item> = its.iter().copied().filter(|it| !truthy(it, "fixed_at") && !closed_pr(it)).collect();
        let newest = latest_ts(its);
        let Some(index) = find(state, key) else {
            let fresh: Vec<&Item> = open_items
                .iter()
                .copied()
                .filter(|it| oldest_chat_ts.is_none_or(|oldest| !rules::is_chat(it) || ts_key(&item_ts(it)).0 as f64 >= oldest))
                .collect();
            changed += propose_new(state, key, &fresh, &newest, &mut queued, now, check_done);
            continue;
        };
        let task = &mut state.tasks[index];
        for it in its {
            // リンクは最新の動きを指すように、取得のたびに作り直す
            let source = item_source(it);
            match task.sources.iter_mut().find(|s| s.reference == source.reference) {
                Some(existing) => *existing = source,
                None => task.sources.push(source),
            }
        }
        if its.iter().all(|it| closed_pr(it)) {
            changed += close_pr(task, its, now);
            continue;
        }
        changed += reopen_pr(task, now);
        let moved = !open_items.is_empty() && ts_key(&newest) > ts_key(task.seen_ts.as_deref().unwrap_or(""));
        changed += follow(task, &open_items, &newest, now);
        let flagged = check_done && std::mem::take(&mut task.needs_check);
        // リアクションは投稿の時刻を動かさないため、自分の付け外しを別に見る
        let mine = my_reactions(&open_items);
        let reacted = check_done && task.extra.get(SEEN_REACTIONS).and_then(|v| v.as_str()).unwrap_or("") != mine;
        if reacted {
            if mine.is_empty() {
                task.extra.remove(SEEN_REACTIONS);
            } else {
                task.extra.insert(SEEN_REACTIONS.into(), mine.into());
            }
        }
        if check_done && (moved || flagged || reacted) {
            enqueue_recheck(state, index, key, &open_items, &mut queued, now);
        }
    }
    for task in &mut state.tasks {
        let grouped = groups.get(&task.key).map(Vec::as_slice).unwrap_or_default();
        links::refresh(&task.key, &mut task.links, grouped, items);
    }
    for q in &mut state.judge_queue {
        let grouped = groups.get(&q.key).map(Vec::as_slice).unwrap_or_default();
        links::refresh(&q.key, &mut q.links, grouped, items);
    }
    // 受け口の一覧から外れた会話の判定の記録は、もう使わないので捨てる
    let present: HashSet<String> = items.iter().map(|it| text_of(it, "id")).collect();
    state.judged.retain(|id, _| present.contains(id));
    // 判定を待つ間に fix された項目は、もう利用者が片付けたので判定しない。
    let fixed: HashSet<String> = items.iter().filter(|it| truthy(it, "fixed_at")).map(|it| text_of(it, "id")).collect();
    state.judge_queue.retain(|q| !fixed.contains(&q.item_id));
    changed
}

/// work-inbox が閉じた PR に付ける pr_state（merged か closed）。
fn closed_pr(it: &Item) -> bool {
    truthy(it, "pr_state")
}

/// PR が閉じたタスクを、承認を待たずに完了にする。利用者が戻したタスクは閉じない。
fn close_pr(task: &mut Task, items: &[&Item], now: &str) -> usize {
    if task.extra.contains_key(KEEP_OPEN) || !matches!(task.state.as_str(), ACTIVE | DONE_SUGGESTED | PROPOSED) {
        return 0;
    }
    let merged = items.iter().any(|it| text(it, "pr_state") == "merged");
    set_state(task, DONE, if merged { MERGED_REASON } else { CLOSED_REASON }, now);
    task.decided_at = None;
    task.extra.insert(AUTO_DONE.into(), now.into());
    1
}

/// 閉じた PR が開き直されたら、自動の完了を取り消し、戻した印も外す。
fn reopen_pr(task: &mut Task, now: &str) -> usize {
    task.extra.remove(KEEP_OPEN);
    if task.extra.remove(AUTO_DONE).is_none() || task.state != DONE {
        return 0;
    }
    set_state(task, ACTIVE, PR_REOPENED_REASON, now);
    1
}

/// 自動で完了にしたものの一覧に出すか。since より後に自動で完了にしたものに限る。
pub fn auto_done_since(task: &Task, since: f64) -> bool {
    task.state == DONE && task.extra.get(AUTO_DONE).and_then(|v| v.as_str()).and_then(iso_to_ts).is_some_and(|t| t >= since)
}

fn propose_new(state: &mut State, key: &str, open_items: &[&Item], newest: &str, queued: &mut HashSet<String>, now: &str, check_done: bool) -> usize {
    if open_items.is_empty() {
        return 0;
    }
    let decided: Vec<(&Item, Verdict, String)> = open_items.iter().map(|it| { let (v, r) = rules::classify(it); (*it, v, r) }).collect();
    if let Some((first, _, reason)) = decided.iter().find(|(_, v, _)| *v == Verdict::Candidate) {
        if check_done && rules::is_chat(first) {
            // 依頼の言い回しがあっても、後の返信で片付いていることがあるため、一覧に入れる前に AI に見せる。
            let id = text_of(first, "id");
            if state.judged.get(&id) != Some(&item_ts(first)) && queued.insert(id) {
                enqueue(state, first, key, now, Some(reason.clone()), None);
            }
            return 0;
        }
        let due = if rules::is_chat(first) { rules::extract_due(rules::item_text(first), today_of(now)) } else { None };
        let new = NewTask {
            key,
            title: rules::title_of(first),
            sources: open_items.iter().map(|it| item_source(it)).collect(),
            reason,
            decided_by: "rule",
            due,
            initial: ACTIVE,
            seen_ts: Some(newest.to_string()),
        };
        add_task(state, new, now);
        return 1;
    }
    for (it, verdict, _) in &decided {
        let id = text_of(it, "id");
        // 依頼でないと判定した会話は、新しい動きがあるまで判定し直さない
        if *verdict == Verdict::Judge && state.judged.get(&id) != Some(&item_ts(it)) && queued.insert(id) {
            enqueue(state, it, key, now, None, None);
        }
    }
    0
}

/// 「今日」は now の日付から取る。試験で今の時刻に左右されないようにするため。
fn today_of(now: &str) -> Date {
    now.get(..10).and_then(Date::parse_iso).unwrap_or_else(Date::today)
}

const JUDGE_KEEP: [&str; 17] = [
    "id", "source", "kind", "title", "text", "latest_text", "latest_ts", "ts", "permalink", "user_display",
    "latest_user_display", "group_name", "channel_name", "team_id", "channel_id", "thread_ts", "reactions",
];

const SEEN_REACTIONS: &str = "seen_reactions";

/// 利用者が自分で付けたリアクションの名前（並べ替えて「,」でつなぐ）。付け外しを判定のやり直しのきっかけにする。
fn my_reactions(items: &[&Item]) -> String {
    let mut names: Vec<String> = items.iter().flat_map(|it| super::judge::my_reactions(it)).collect();
    names.sort();
    names.dedup();
    names.join(",")
}

fn enqueue(state: &mut State, it: &Item, key: &str, now: &str, rule_reason: Option<String>, task_id: Option<String>) {
    let item: Item = JUDGE_KEEP.iter().filter_map(|k| it.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
    state.judge_queue.push(QueueEntry { item_id: text_of(it, "id"), key: key.into(), enqueued_at: now.into(), attempts: 0, item, rule_reason, task_id, links: Vec::new() });
}

/// 未決定の会話のタスクを判定し直す。利用者が決定した後のタスクは利用者に任せる。
fn enqueue_recheck(state: &mut State, index: usize, key: &str, open_items: &[&Item], queued: &mut HashSet<String>, now: &str) {
    if !can_recheck(&state.tasks[index]) {
        return;
    }
    let mut newest: Option<&Item> = None;
    for it in open_items.iter().copied().filter(|it| rules::is_chat(it) && !queued.contains(&text_of(it, "id"))) {
        if newest.is_none_or(|n| ts_key(&item_ts(it)) > ts_key(&item_ts(n))) {
            newest = Some(it);
        }
    }
    if let Some(it) = newest {
        let task_id = state.tasks[index].id.clone();
        enqueue(state, it, key, now, None, Some(task_id));
        queued.insert(text_of(it, "id"));
    }
}

fn follow(task: &mut Task, open_items: &[&Item], newest: &str, now: &str) -> usize {
    let seen = task.seen_ts.clone().unwrap_or_default();
    let newer = ts_key(newest) > ts_key(&seen);
    let fresh = !open_items.is_empty() && newer;
    task.seen_ts = Some(if newer { newest.to_string() } else { seen });
    if open_items.is_empty() {
        return match task.state.as_str() {
            ACTIVE => { set_state(task, DONE_SUGGESTED, FIXED_REASON, now); 1 }
            PROPOSED => { set_state(task, DISMISSED, FIXED_REASON, now); 1 }
            _ => 0,
        };
    }
    if task.state == DONE_SUGGESTED && task.reason == FIXED_REASON {
        set_state(task, ACTIVE, UNFIXED_REASON, now);
        return 1;
    }
    if matches!(task.state.as_str(), DONE | DISMISSED) && fresh && open_items.iter().any(|it| rules::classify(it).0 != Verdict::Skip) {
        set_state(task, ACTIVE, "新しい動きがあった", now);
        task.decided_at = None;
        return 1;
    }
    0
}

/// manual.md の行を反映する。未完了の行は承認を経ずに active にする。
pub fn apply_manual(state: &mut State, entries: &[ManualEntry], now: &str) -> usize {
    let mut changed = 0;
    for e in entries {
        let Some(index) = find(state, &e.key) else {
            if !e.done {
                let source = Source { kind: "manual".into(), reference: Some(e.title.clone()), url: None, app_url: None };
                let new = NewTask { key: &e.key, title: e.title.clone(), sources: vec![source], reason: MANUAL_REASON, decided_by: "rule", due: e.due.clone(), initial: ACTIVE, seen_ts: None };
                add_task(state, new, now);
                changed += 1;
            }
            continue;
        };
        let task = &mut state.tasks[index];
        if task.due != e.due && !e.done {
            task.due = e.due.clone();
            changed += 1;
        }
        if e.done && task.state == ACTIVE {
            set_state(task, DONE_SUGGESTED, "manual.mdで完了にされた", now);
            changed += 1;
        }
    }
    changed
}

/// AI の判定を反映する。判定の返らなかった項目は試行の回数を数え、上限で規則により一覧に入れる。
/// known は用語集にある用語（正規化済み）。AI が意味を推した用語のうち、用語集に無いものを記録する。
pub fn apply_judgements(state: &mut State, results: &HashMap<String, Judgement>, now: &str, max_attempts: u32, known: &HashSet<String>) {
    let queued_items: Vec<Item> = state.judge_queue.iter().map(|q| q.item.clone()).collect();
    let mut remaining = Vec::new();
    for mut q in std::mem::take(&mut state.judge_queue) {
        let grouped: Vec<&Item> = queued_items.iter().filter(|it| rules::task_key(it) == q.key).collect();
        if q.links.is_empty() {
            // リンクを控えていない以前の判定待ちの項目も、同じ抽出を通す。
            links::merge(&mut q.links, links::extract(&q.key, &grouped, &queued_items), links::MAX_LINKS);
        }
        let judged = results.get(&q.item_id).cloned();
        if let Some(r) = &judged {
            record_terms(state, &q.item, &r.terms, known, now);
        }
        let (r, decided_by) = match judged {
            Some(r) => (r, "ai"),
            None => {
                q.attempts += 1;
                if q.attempts < max_attempts {
                    remaining.push(q);
                    continue;
                }
                if q.task_id.is_some() {
                    continue; // 判定し直せなかったタスクは、そのまま残す
                }
                let reason = q.rule_reason.clone().unwrap_or_else(|| JUDGE_FAILED_REASON.into());
                (Judgement { is_task: true, reason, ..Default::default() }, "rule")
            }
        };
        if let Some(task_id) = &q.task_id {
            if let Some(task) = state.tasks.iter_mut().find(|t| &t.id == task_id) {
                if can_recheck(task) && (r.done || !r.is_task) {
                    let reason = if r.done { DONE_INFERRED_REASON } else { NOT_TASK_REASON };
                    set_state(task, DISMISSED, reason, now);
                    task.decided_by = "ai".into();
                }
            }
            continue;
        }
        if (r.is_task || (r.done && q.rule_reason.is_some())) && find(state, &q.key).is_none() {
            let it = &q.item;
            let new = NewTask {
                key: &q.key,
                title: if r.title.is_empty() { rules::title_of(it) } else { r.title.clone() },
                sources: vec![item_source(it)],
                reason: if r.done { DONE_INFERRED_REASON } else { &r.reason },
                decided_by,
                due: r.due.clone().or_else(|| rules::extract_due(rules::item_text(it), today_of(now))),
                initial: if r.done { DISMISSED } else { ACTIVE },
                seen_ts: Some(item_ts(it)),
            };
            add_task(state, new, now);
        } else if decided_by == "ai" && !r.is_task {
            state.judged.insert(q.item_id.clone(), item_ts(&q.item));
        }
        if let Some(index) = find(state, &q.key) {
            links::merge(&mut state.tasks[index].links, q.links, links::MAX_LINKS);
        }
    }
    state.judge_queue = remaining;
}

fn excerpt(body: &str, term: &str) -> String {
    let chars: Vec<char> = rules::clean_chat_text(body).chars().collect();
    let lower = |c: &char| c.to_lowercase().next().unwrap_or(*c);
    let hay: Vec<char> = chars.iter().map(lower).collect();
    let needle: Vec<char> = term.chars().map(|c| lower(&c)).collect();
    let found = (!needle.is_empty()).then(|| hay.windows(needle.len()).position(|w| w == needle.as_slice())).flatten();
    let Some(i) = found else {
        return chars.iter().take(EXCERPT_RADIUS * 2).collect();
    };
    let (start, end) = (i.saturating_sub(EXCERPT_RADIUS), (i + needle.len() + EXCERPT_RADIUS).min(chars.len()));
    format!("{}{}{}", if start > 0 { "…" } else { "" }, chars[start..end].iter().collect::<String>(), if end < chars.len() { "…" } else { "" })
}

/// AI が意味を推した業務用語を、出てきた文の抜き書きと一緒に記録する。用語集にある用語と場面の組は記録しない。
/// 同じ用語でも場面が違えば、別の行として記録する。
fn record_terms(state: &mut State, item: &Item, terms: &[Guess], known: &HashSet<String>, now: &str) {
    for Guess { term, guess, scene } in terms {
        let norm = glossary::normalize(term);
        // 場面は、既にある意味と見分けるためのもの。その用語が初めてなら、場面を付けずに記録する
        let seen = known.iter().chain(state.terms.keys()).any(|k| glossary::is_term(k, &norm));
        let scene = if seen { scene.as_str() } else { "" };
        let key = glossary::key(term, scene);
        if norm.is_empty() || known.contains(&key) {
            continue;
        }
        let entry = state.terms.entry(key).or_insert_with(|| TermEntry {
            term: term.clone(), scene: scene.into(), guess: guess.clone(), count: 0, examples: Vec::new(), first_seen: now.into(), last_seen: None,
        });
        entry.count += 1;
        entry.last_seen = Some(now.into());
        if !guess.is_empty() {
            entry.guess = guess.clone();
        }
        let opt = |k: &str| Some(text_of(item, k)).filter(|s| !s.is_empty());
        let example = TermExample { item_id: opt("id"), excerpt: excerpt(rules::item_text(item), term), url: opt("permalink") };
        if entry.examples.iter().all(|e| e.item_id != example.item_id) {
            entry.examples.push(example);
            let extra = entry.examples.len().saturating_sub(MAX_EXAMPLES);
            entry.examples.drain(..extra);
        }
    }
}

/// 利用者が用語集で答えた用語を、確かめたい用語から外す。外した数を返す。
pub fn prune_terms(state: &mut State, known: &HashSet<String>) -> usize {
    let before = state.terms.len();
    state.terms.retain(|k, _| !known.contains(k));
    before - state.terms.len()
}

/// 確かめる前の用語のうち、入力の文に出てくる分。AI が、推した意味と同じか別かを見分けるために渡す。
pub fn pending_relevant(state: &State, texts: &[&str]) -> Vec<Guess> {
    let joined = glossary::normalize(&texts.join(" "));
    state.terms.values().filter(|t| joined.contains(&glossary::normalize(&t.term))).map(|t| Guess { term: t.term.clone(), guess: t.guess.clone(), scene: t.scene.clone() }).collect()
}

/// 確かめたい用語を、出てきた回数の多い順に返す。
pub fn pending_terms(state: &State) -> Vec<&TermEntry> {
    let mut rows: Vec<&TermEntry> = state.terms.values().collect();
    rows.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.last_seen.cmp(&b.last_seen)));
    rows
}

pub(crate) fn is_chat_task(task: &Task) -> bool {
    rules::CHAT_SOURCES.iter().any(|s| task.key.starts_with(&format!("inbox:{s}:")))
}

fn can_recheck(task: &Task) -> bool {
    task.state == PROPOSED || (task.state == ACTIVE && is_chat_task(task) && task.decided_at.is_none())
}

/// 以前の版で作ったタスクを今の規則の形に直す。版ごとに1回のみ行い、直した数を返す。
///
/// - version 2: 会話のタスクの件名の Slack の記法と、規則で作った件名の「送り手: 」を直す。
///   月日だけの期限を翌年と読んだもの（今日より半年以上先）を、今日に近い年に戻す。
/// - version 3: 候補の会話のタスクに、片付いていないかの判定し直しの印を付ける。
/// - version 4: 課題とプルリクエストの候補は承認を経ずに動かす。
/// - version 5: 全候補を動かす一覧へ移し、会話を未決定として判定し直す。
/// - version 6: 待ちを無くし、待ちのタスクを動かす一覧へ戻す。
pub fn migrate(state: &mut State, today: Date) -> usize {
    let version = state.version;
    if version >= STATE_VERSION {
        return 0;
    }
    state.version = STATE_VERSION;
    let mut changed = 0;
    if version < 2 {
        changed += migrate_v2(state, today);
    }
    if version < 3 {
        for t in state.tasks.iter_mut().filter(|t| t.state == PROPOSED && is_chat_task(t)) {
            t.needs_check = true;
            changed += 1;
        }
    }
    if version < 4 {
        for t in state.tasks.iter_mut().filter(|t| t.state == PROPOSED && (t.key.starts_with("backlog:") || t.key.starts_with("github:"))) {
            t.state = ACTIVE.into();
            changed += 1;
        }
    }
    if version < 5 {
        for t in state.tasks.iter_mut().filter(|t| t.state == PROPOSED) {
            t.state = ACTIVE.into();
            if is_chat_task(t) {
                t.needs_check = true;
                t.decided_at = None;
            }
            changed += 1;
        }
    }
    if version < 6 {
        for t in state.tasks.iter_mut().filter(|t| t.state == WAITING) {
            t.state = ACTIVE.into();
            changed += 1;
        }
    }
    changed
}

fn migrate_v2(state: &mut State, today: Date) -> usize {
    let mut changed = 0;
    for t in state.tasks.iter_mut().filter(|t| is_chat_task(t)) {
        let mut title = t.title.clone();
        if t.decided_by == "rule" && t.reason != MANUAL_REASON {
            title = OLD_CHAT_TITLE_RE.replace(&title, "").into_owned();
        }
        let title = rules::clean_chat_text(&title);
        if !title.is_empty() && title != t.title {
            t.title = title;
            changed += 1;
        }
        if let Some(d) = t.due.as_deref().and_then(Date::parse_iso) {
            if d.days() - today.days() > 183 {
                if let Some(earlier) = Date::new(d.year - 1, d.month, d.day) {
                    t.due = Some(earlier.iso());
                    changed += 1;
                }
            }
        }
    }
    changed
}

/// まとめて判定する時機か。件数が揃うか、最も古いものが待ち時間を超えたら真。
pub fn judge_due(state: &State, enabled: bool, batch_size: usize, max_wait_sec: f64, now_ts: f64) -> bool {
    let q = &state.judge_queue;
    if q.is_empty() || !enabled {
        return false;
    }
    if q.len() >= batch_size {
        return true;
    }
    let oldest = q.iter().map(|x| iso_to_ts(&x.enqueued_at).unwrap_or(0.0)).fold(f64::INFINITY, f64::min);
    now_ts - oldest >= max_wait_sec
}

pub fn decide(state: &mut State, task_id: &str, action: &str, expected_state: Option<&str>, now: &str) -> Result<Task, DecideError> {
    let task = state.tasks.iter_mut().find(|t| t.id == task_id).ok_or(DecideError::NotFound)?;
    if !ACTIONS.contains(&action) {
        return Err(DecideError::BadAction);
    }
    if expected_state.is_some_and(|s| s != task.state) {
        return Err(DecideError::Stale);
    }
    let target = transition(action, &task.state).ok_or_else(|| DecideError::NotAllowed(format!("今の状態（{}）からは {action} できません", task.state)))?;
    task.state = target.into();
    task.updated_at = now.into();
    task.decided_at = Some(now.into());
    if action == "reopen" && task.extra.remove(AUTO_DONE).is_some() {
        task.reason = REOPENED_REASON.into();
        task.extra.insert(KEEP_OPEN.into(), true.into());
    }
    Ok(task.clone())
}

/// 画面に出す順（期限の近い順、期限が無いものは作った順で後ろ）。
pub fn sorted<'a>(state: &'a State, states: &[&str]) -> Vec<&'a Task> {
    let mut rows: Vec<&Task> = state.tasks.iter().filter(|t| states.contains(&t.state.as_str())).collect();
    rows.sort_by(|a, b| (a.due.as_deref().unwrap_or("9999"), &a.created_at).cmp(&(b.due.as_deref().unwrap_or("9999"), &b.created_at)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::rules::tests::{NOW, gh, slack, slack_id, with};
    use serde_json::json;

    const TS: &str = "1764720000.000000";
    const NOW_TS: f64 = 1796259600.0;

    fn apply(state: &mut State, items: &[Item]) {
        apply_items(state, items, NOW, None, false);
    }

    fn apply_checked(state: &mut State, items: &[Item]) {
        apply_items(state, items, NOW, None, true);
    }

    fn only(state: &State) -> &Task {
        assert_eq!(state.tasks.len(), 1);
        &state.tasks[0]
    }

    fn judged(is_task: bool, title: &str, reason: &str, done: bool) -> Judgement {
        Judgement { is_task, title: title.into(), reason: reason.into(), done, ..Default::default() }
    }

    fn judge(state: &mut State, results: &[(&Item, Judgement)], max_attempts: u32) {
        let results: HashMap<String, Judgement> = results.iter().map(|(it, j)| (text_of(it, "id"), j.clone())).collect();
        apply_judgements(state, &results, NOW, max_attempts, &HashSet::new());
    }

    fn dm(body: &str, n: u32) -> Item {
        slack_id("dm", body, &format!("slack:example:D0123456789:1764720000.00010{n}"))
    }

    fn mention(body: &str, n: u32) -> Item {
        slack_id("mention", body, &format!("slack:example:C0123456789:1764720000.00010{n}"))
    }

    fn moved(it: &Item) -> Item {
        with(with(it.clone(), "latest_text", json!("対応しました")), "latest_ts", json!("1764720100.000100"))
    }

    #[test]
    fn candidate_is_active_once_and_bundles_items() {
        let mut state = State::default();
        let items = [gh("own", 12, false, TS), gh("review_requested", 12, false, TS)];
        apply(&mut state, &items);
        apply(&mut state, &items);
        let t = only(&state);
        assert_eq!((t.state.as_str(), t.sources.len(), t.id.as_str()), (ACTIVE, 2, "t1"));
    }

    #[test]
    fn decide_transitions() {
        let mut state = State::default();
        apply(&mut state, &[gh("assigned", 12, false, TS)]);
        assert_eq!(only(&state).state, ACTIVE);
        decide(&mut state, "t1", "done", None, NOW).unwrap();
        assert_eq!((only(&state).state.as_str(), only(&state).reason.as_str()), (DONE, "担当になっている"));
    }

    #[test]
    fn decide_rejects_stale_and_invalid() {
        let mut state = State::default();
        apply(&mut state, &[gh("assigned", 12, false, TS)]);
        assert_eq!(decide(&mut state, "t1", "approve", Some(PROPOSED), NOW), Err(DecideError::Stale));
        assert!(matches!(decide(&mut state, "t1", "approve", None, NOW), Err(DecideError::NotAllowed(_))));
        assert_eq!(decide(&mut state, "t1", "消す", None, NOW), Err(DecideError::BadAction));
        assert_eq!(decide(&mut state, "t1", "wait", None, NOW), Err(DecideError::BadAction));
        assert_eq!(decide(&mut state, "t999", "approve", None, NOW), Err(DecideError::NotFound));
        assert_eq!(only(&state).state, ACTIVE);
    }

    #[test]
    fn fixed_item_suggests_done_for_active_task() {
        let mut state = State::default();
        apply(&mut state, &[gh("assigned", 12, false, TS)]);
        apply(&mut state, &[gh("assigned", 12, true, TS)]);
        assert_eq!(only(&state).state, DONE_SUGGESTED);
        apply(&mut state, &[gh("assigned", 12, false, TS)]);
        assert_eq!(only(&state).state, ACTIVE);
    }

    #[test]
    fn 候補を外した後の新しい動きで未決定の稼働中に戻す() {
        let mut state = State::default();
        let it = slack("mention", "資料の確認をお願いします");
        apply(&mut state, &[it.clone()]);
        state.tasks[0].state = PROPOSED.into();
        state.tasks[0].decided_at = Some(NOW.into());
        apply(&mut state, &[with(it.clone(), "fixed_at", json!(NOW))]);
        assert_eq!(only(&state).state, DISMISSED);
        apply(&mut state, &[it.clone()]);
        assert_eq!(only(&state).state, DISMISSED);
        apply(&mut state, &[with(it, "latest_ts", json!("1764800000.000000"))]);
        assert_eq!(only(&state).state, ACTIVE);
        assert!(only(&state).decided_at.is_none());
    }

    #[test]
    fn slack_items_get_app_link_when_team_id_is_given() {
        let mut state = State::default();
        let mut it = slack("mention", "資料の確認をお願いします");
        for (k, v) in [("team_id", "T0123ABCD"), ("channel_id", "C0123456789"), ("thread_ts", "1764720000.000050")] {
            it = with(it, k, json!(v));
        }
        apply(&mut state, &[it.clone()]);
        assert_eq!(
            only(&state).sources[0].app_url.as_deref(),
            Some("slack://channel?team=T0123ABCD&id=C0123456789&message=1764720000.000100&thread_ts=1764720000.000050")
        );
        apply(&mut state, &[with(it, "latest_ts", json!("1764720000.000200"))]);
        assert!(only(&state).sources[0].app_url.as_deref().unwrap().contains("message=1764720000.000200"));
        assert_eq!(slack_app_url(&slack("dm", "x")), None);
        assert_eq!(slack_app_url(&with(with(gh("own", 12, false, TS), "team_id", json!("T0123ABCD")), "channel_id", json!("C1"))), None);
    }

    fn closed(it: Item, state: &str) -> Item {
        with(it, "pr_state", json!(state))
    }

    #[test]
    fn 閉じたプルリクエストは承認なしで完了にし理由を分ける() {
        let mut state = State::default();
        apply(&mut state, &[gh("own", 12, false, TS), gh("review_requested", 13, false, TS)]);
        apply(&mut state, &[closed(gh("own", 12, false, TS), "merged"), closed(gh("review_requested", 13, false, TS), "closed")]);
        let reasons: Vec<(&str, &str)> = state.tasks.iter().map(|t| (t.state.as_str(), t.reason.as_str())).collect();
        assert_eq!(reasons, [(DONE, MERGED_REASON), (DONE, CLOSED_REASON)]);
        assert!(state.tasks.iter().all(|t| t.extra.contains_key(AUTO_DONE) && t.decided_at.is_none()));
        assert!(auto_done_since(&state.tasks[0], iso_to_ts(NOW).unwrap()));
        assert!(!auto_done_since(&state.tasks[0], iso_to_ts(NOW).unwrap() + 1.0));
    }

    #[test]
    fn 閉じたプルリクエストからは新しいタスクを作らない() {
        let mut state = State::default();
        apply(&mut state, &[closed(gh("own", 14, false, TS), "merged")]);
        assert!(state.tasks.is_empty());
    }

    #[test]
    fn 自動の完了を戻すと開き直されるまで閉じない() {
        let mut state = State::default();
        apply(&mut state, &[gh("own", 15, false, TS)]);
        apply(&mut state, &[closed(gh("own", 15, false, TS), "closed")]);
        let task = decide(&mut state, "t1", "reopen", Some(DONE), NOW).unwrap();
        assert_eq!((task.state.as_str(), task.reason.as_str()), (ACTIVE, REOPENED_REASON));
        assert!(!task.extra.contains_key(AUTO_DONE));
        apply(&mut state, &[closed(gh("own", 15, false, TS), "closed")]);
        assert_eq!(only(&state).state, ACTIVE);
        apply(&mut state, &[gh("own", 15, false, TS)]);
        apply(&mut state, &[closed(gh("own", 15, false, TS), "merged")]);
        assert_eq!((only(&state).state.as_str(), only(&state).reason.as_str()), (DONE, MERGED_REASON));
    }

    #[test]
    fn 開き直されたプルリクエストは今動かすものに戻す() {
        let mut state = State::default();
        apply(&mut state, &[gh("own", 16, false, TS)]);
        apply(&mut state, &[closed(gh("own", 16, false, TS), "closed")]);
        apply(&mut state, &[gh("own", 16, false, TS)]);
        assert_eq!((only(&state).state.as_str(), only(&state).reason.as_str()), (ACTIVE, PR_REOPENED_REASON));
        assert!(!only(&state).extra.contains_key(AUTO_DONE));
    }

    #[test]
    fn 手で完了にしたタスクは自動の完了の一覧に出さず戻せない() {
        let mut state = State::default();
        apply(&mut state, &[gh("own", 17, false, TS)]);
        decide(&mut state, "t1", "done", None, NOW).unwrap();
        apply(&mut state, &[closed(gh("own", 17, false, TS), "merged")]);
        assert_eq!(only(&state).state, DONE);
        assert!(!auto_done_since(only(&state), 0.0));
    }

    #[test]
    fn vanished_item_is_not_done() {
        let mut state = State::default();
        apply(&mut state, &[gh("assigned", 12, false, TS)]);
        apply(&mut state, &[]);
        assert_eq!(only(&state).state, ACTIVE);
    }

    #[test]
    fn ambiguous_chat_waits_for_ai_and_batches() {
        let mut state = State::default();
        let items: Vec<Item> = (0..5).map(|i| dm(&format!("例の件 {i}"), i)).collect();
        apply(&mut state, &items[..4]);
        assert!(state.tasks.is_empty());
        assert_eq!(state.judge_queue.len(), 4);
        assert!(!judge_due(&state, true, 5, 600.0, NOW_TS + 10.0));
        assert!(judge_due(&state, true, 5, 600.0, NOW_TS + 600.0));
        assert!(!judge_due(&state, false, 5, 600.0, NOW_TS + 600.0));
        apply(&mut state, &items);
        assert_eq!(state.judge_queue.len(), 5);
        assert!(judge_due(&state, true, 5, 600.0, NOW_TS + 10.0));
    }

    #[test]
    fn judgements_create_tasks_and_retry_then_fall_back() {
        let mut state = State::default();
        let (a, b, c) = (dm("例の件", 1), dm("雑談です", 2), dm("どう？", 3));
        apply(&mut state, &[a.clone(), b.clone(), c.clone()]);
        let mut first = judged(true, "例の件に返答する", "質問", false);
        first.due = Some("2026-12-05".into());
        judge(&mut state, &[(&a, first), (&b, judged(false, "", "雑談", false))], 2);
        let t = only(&state);
        assert_eq!(t.state, ACTIVE);
        assert_eq!((t.title.as_str(), t.due.as_deref(), t.decided_by.as_str()), ("例の件に返答する", Some("2026-12-05"), "ai"));
        assert_eq!(state.judge_queue.iter().map(|q| q.item_id.clone()).collect::<Vec<_>>(), vec![text_of(&c, "id")]);
        judge(&mut state, &[], 2);
        assert_eq!(state.tasks.len(), 2);
        assert_eq!(state.tasks[1].state, ACTIVE);
        assert_eq!((state.tasks[1].decided_by.as_str(), state.tasks[1].title.as_str()), ("rule", "どう？"));
        assert!(state.judge_queue.is_empty());
    }

    #[test]
    fn chat_judged_as_not_a_task_is_not_judged_again_until_it_moves() {
        let mut state = State::default();
        let a = dm("雑談です", 1);
        apply_checked(&mut state, &[a.clone()]);
        judge(&mut state, &[(&a, judged(false, "", "雑談", false))], 3);
        assert!(state.tasks.is_empty());
        apply_checked(&mut state, &[a.clone()]);
        assert!(state.judge_queue.is_empty());
        apply_checked(&mut state, &[moved(&a)]);
        assert_eq!(state.judge_queue.len(), 1);
        judge(&mut state, &[(&a, judged(false, "", "雑談", false))], 3);
        apply_checked(&mut state, &[]);
        assert!(state.judged.is_empty());
    }

    #[test]
    fn fixed_item_leaves_judge_queue() {
        let mut state = State::default();
        let a = slack("dm", "例の件");
        apply(&mut state, &[a.clone()]);
        apply(&mut state, &[with(a, "fixed_at", json!(NOW))]);
        assert!(state.judge_queue.is_empty());
    }

    #[test]
    fn old_chat_is_not_proposed_but_old_assignment_is() {
        let mut state = State::default();
        let old = with(slack("mention", "資料の確認をお願いします"), "latest_ts", json!("1700000000.000100"));
        apply_items(&mut state, &[old, gh("assigned", 12, false, "1700000000.000000")], NOW, Some(1764720000.0 - 14.0 * 86400.0), false);
        assert_eq!(state.tasks.iter().map(|t| t.key.split(':').next().unwrap()).collect::<Vec<_>>(), vec!["github"]);
    }

    #[test]
    fn guessed_terms_are_recorded_unless_answered() {
        let mut state = State::default();
        let (a, b) = (dm("例のZX-01の件どうなりました", 1), dm("ZX-01とHKの日程は？", 2));
        apply(&mut state, &[a.clone(), b.clone()]);
        let mut ja = judged(true, "状況を返す", "質問", false);
        ja.terms = vec![Guess::new("ZX-01", "社内の案件名", "初めての場面")];
        let mut jb = judged(true, "日程を返す", "質問", false);
        jb.terms = vec![Guess::new("zx-01", "全体の会議", ""), Guess::new("HK", "略語", "")];
        let results: HashMap<String, Judgement> = [(text_of(&a, "id"), ja), (text_of(&b, "id"), jb)].into();
        apply_judgements(&mut state, &results, NOW, 3, &[glossary::normalize("HK")].into());
        let rows = pending_terms(&state);
        // 初めて出た用語に付いた場面は捨てる
        assert_eq!(rows.iter().map(|r| (r.term.as_str(), r.scene.as_str(), r.count, r.guess.as_str())).collect::<Vec<_>>(), vec![("ZX-01", "", 2, "全体の会議")]);
        assert!(rows[0].examples[0].excerpt.contains("ZX-01の件"));
        assert_eq!(rows[0].examples.len(), 2);
        assert_eq!(prune_terms(&mut state, &["zx-01".to_string()].into()), 1);
        assert!(pending_terms(&state).is_empty());
    }

    #[test]
    fn same_term_in_another_scene_is_recorded_as_a_separate_row() {
        let mut state = State::default();
        // 会話ごとに1件ずつ判定されるよう、別々の DM にする
        let other = |body: &str, n: u32| slack_id("dm", body, &format!("slack:example:D000000000{n}:1764720000.000100"));
        let (a, b, c) = (other("例のZX-01の件どうなりました", 1), other("A社のZX-01はいつですか", 2), other("HKのZX-01は延期です", 3));
        apply(&mut state, &[a.clone(), b.clone(), c.clone()]);
        let with = |terms: Vec<Guess>| {
            let mut j = judged(true, "返す", "質問", false);
            j.terms = terms;
            j
        };
        let results: HashMap<String, Judgement> = [
            (text_of(&a, "id"), with(vec![Guess::new("ZX-01", "社内の案件名", "")])),
            (text_of(&b, "id"), with(vec![Guess::new("ZX-01", "A社との会議", "A社の案件")])),
            // 用語集にある用語と場面の組は記録せず、同じ用語の別の場面は記録する
            (text_of(&c, "id"), with(vec![Guess::new("HK", "検証環境", ""), Guess::new("HK", "経費の区分", "経理の話")])),
        ]
        .into();
        apply_judgements(&mut state, &results, NOW, 3, &[glossary::key("HK", "")].into());
        let mut rows: Vec<(String, u32, &str)> = state.terms.values().map(|r| (glossary::display(&r.term, &r.scene), r.count, r.guess.as_str())).collect();
        rows.sort();
        assert_eq!(rows, vec![("HK〔経理の話〕".to_string(), 1, "経費の区分"), ("ZX-01".to_string(), 1, "社内の案件名"), ("ZX-01〔A社の案件〕".to_string(), 1, "A社との会議")]);
        let pending = pending_relevant(&state, &["zx-01 の件"]);
        assert_eq!(pending.len(), 2);
        assert!(pending.contains(&Guess::new("ZX-01", "A社との会議", "A社の案件")));
        // 場面付きの行に答えても、同じ用語の場面なしの行は残る
        assert_eq!(prune_terms(&mut state, &[glossary::key("ZX-01", "A社の案件")].into()), 1);
        assert!(state.terms.contains_key("zx-01") && state.terms.len() == 2);
    }

    #[test]
    fn migrate_fixes_old_titles_and_next_year_dues_once() {
        let mut state = State { version: 1, ..Default::default() };
        let task = |key: &str, title: &str, reason: &'static str| NewTask {
            key: Box::leak(key.to_string().into_boxed_str()), title: title.into(), sources: vec![], reason, decided_by: "rule",
            due: Some("2027-11-28".into()), initial: PROPOSED, seen_ts: None,
        };
        add_task(&mut state, task("inbox:slack:example:C1:1", "test_user_01: 資料 &gt; 確認 <@U01|test_user_02>", "依頼の言い回しを含む"), NOW);
        add_task(&mut state, task("backlog:PROJ-1", "PROJ-1: 設定", "担当の課題"), NOW);
        let today = Date::new(2026, 12, 3).unwrap();
        assert_eq!(migrate(&mut state, today), 5);
        let (chat, backlog) = (&state.tasks[0], &state.tasks[1]);
        assert_eq!((chat.title.as_str(), chat.due.as_deref(), chat.needs_check), ("資料 > 確認 @test_user_02", Some("2026-11-28"), true));
        assert_eq!((backlog.title.as_str(), backlog.due.as_deref(), backlog.needs_check), ("PROJ-1: 設定", Some("2027-11-28"), false));
        assert_eq!(migrate(&mut state, today), 0);
    }

    #[test]
    fn 依頼の言い回しよりaiの判定を優先し失敗時のみ規則を使用する() {
        let mut state = State::default();
        let done = with(mention("資料の確認をお願いします", 1), "latest_text", json!("確認しました。次の版もお願いします"));
        let (open, failed) = (mention("見積もりの確認をお願いします", 2), mention("契約書の確認をお願いします", 3));
        let accepted = mention("報告書の確認をお願いします", 4);
        apply_checked(&mut state, &[done.clone(), open.clone(), failed.clone(), accepted.clone()]);
        assert!(state.tasks.is_empty());
        assert!(state.judge_queue.iter().all(|q| q.rule_reason.as_deref() == Some("依頼の言い回しを含む")) && state.judge_queue.len() == 4);
        judge(&mut state, &[(&done, judged(true, "資料を確認する", "依頼", true)), (&open, judged(false, "", "雑談", false)),
            (&accepted, judged(true, "報告書を確認する", "本人宛ての依頼", false))], 1);
        let by = |it: &Item| state.tasks.iter().find(|t| t.key == format!("inbox:{}", text_of(it, "id"))).unwrap();
        assert_eq!((by(&done).state.as_str(), by(&done).reason.as_str(), by(&done).decided_by.as_str()), (DISMISSED, DONE_INFERRED_REASON, "ai"));
        assert!(find(&state, &format!("inbox:{}", text_of(&open, "id"))).is_none());
        assert_eq!(state.judged.get(&text_of(&open, "id")), Some(&item_ts(&open)));
        assert_eq!((by(&failed).state.as_str(), by(&failed).reason.as_str()), (ACTIVE, "依頼の言い回しを含む"));
        assert_eq!((by(&accepted).state.as_str(), by(&accepted).reason.as_str(), by(&accepted).decided_by.as_str()), (ACTIVE, "本人宛ての依頼", "ai"));
        assert!(state.judge_queue.is_empty());
        apply_checked(&mut state, &[open.clone()]);
        assert!(state.judge_queue.is_empty());
        apply_checked(&mut state, &[moved(&open)]);
        assert_eq!(state.judge_queue.len(), 1);
    }

    #[test]
    fn ambiguous_chat_judged_done_is_dismissed() {
        let mut state = State::default();
        let a = slack("dm", "例の件どうなりました");
        apply_checked(&mut state, &[a.clone()]);
        judge(&mut state, &[(&a, judged(true, "状況を返す", "質問", true))], 3);
        assert_eq!((only(&state).state.as_str(), only(&state).reason.as_str()), (DISMISSED, DONE_INFERRED_REASON));
    }

    #[test]
    fn 未決定の稼働中の会話は新しい動きで一度だけ再判定する() {
        let mut state = State::default();
        let a = slack("mention", "資料の確認をお願いします");
        apply(&mut state, &[a.clone()]);
        apply_checked(&mut state, &[a.clone()]);
        assert!(state.judge_queue.is_empty());
        let later = moved(&a);
        apply_checked(&mut state, &[later.clone()]);
        apply_checked(&mut state, &[later]);
        assert_eq!(state.judge_queue.iter().map(|q| q.task_id.as_deref()).collect::<Vec<_>>(), vec![Some("t1")]);
        judge(&mut state, &[(&a, judged(true, "", "", true))], 3);
        let t = only(&state);
        assert_eq!((t.state.as_str(), t.reason.as_str(), t.decided_by.as_str()), (DISMISSED, DONE_INFERRED_REASON, "ai"));
    }

    #[test]
    fn 利用者が決定した会話と再判定に失敗した会話を維持する() {
        let mut state = State::default();
        let (a, b) = (mention("資料の確認をお願いします", 1), mention("見積もりの確認をお願いします", 2));
        apply(&mut state, &[a.clone(), b.clone()]);
        state.tasks[0].decided_at = Some(NOW.into());
        apply_checked(&mut state, &[moved(&a), moved(&b)]);
        assert_eq!(state.judge_queue.iter().map(|q| q.task_id.as_deref()).collect::<Vec<_>>(), vec![Some("t2")]);
        judge(&mut state, &[], 1);
        assert_eq!((state.tasks[0].state.as_str(), state.tasks[1].state.as_str()), (ACTIVE, ACTIVE));
        assert!(state.judge_queue.is_empty());
    }

    #[test]
    fn 旧候補の会話は移行後に一度だけ再判定する() {
        let mut state = State::default();
        let a = slack("mention", "資料の確認をお願いします");
        apply(&mut state, &[a.clone()]);
        state.version = 2;
        state.tasks[0].state = PROPOSED.into();
        assert_eq!(migrate(&mut state, Date::new(2026, 12, 3).unwrap()), 2);
        apply_checked(&mut state, &[a.clone()]);
        assert_eq!(state.judge_queue.len(), 1);
        judge(&mut state, &[(&a, judged(true, "", "", false))], 3);
        apply_checked(&mut state, &[a]);
        assert!(state.judge_queue.is_empty());
        assert_eq!(only(&state).state, ACTIVE);
        assert!(only(&state).decided_at.is_none());
    }

    #[test]
    fn 旧版の全候補を一度だけ稼働中へ移行する() {
        let mut state = State { version: 3, ..Default::default() };
        for (key, initial) in [
            ("backlog:PROJ-1", PROPOSED),
            ("github:owner/repo#12", PROPOSED),
            ("inbox:slack:example:C1:1", PROPOSED),
            ("inbox:chatwork:1:2", PROPOSED),
            ("backlog:PROJ-2", DONE),
            ("github:owner/repo#13", DISMISSED),
            ("backlog:PROJ-3", WAITING),
        ] {
            add_task(&mut state, NewTask { key, title: "設定".into(), sources: vec![], reason: "元の理由", decided_by: "rule", due: None, initial, seen_ts: None }, NOW);
        }
        let today = Date::new(2026, 12, 3).unwrap();
        assert_eq!(migrate(&mut state, today), 5);
        assert_eq!(state.version, STATE_VERSION);
        assert_eq!(state.tasks.iter().map(|t| t.state.as_str()).collect::<Vec<_>>(), vec![ACTIVE, ACTIVE, ACTIVE, ACTIVE, DONE, DISMISSED, ACTIVE]);
        assert!(state.tasks.iter().all(|t| t.reason == "元の理由" && t.updated_at == NOW));
        // 現行版の状態は、再度の移行で変更しない。
        state.tasks[0].state = PROPOSED.into();
        let after = state.clone();
        assert_eq!(migrate(&mut state, today), 0);
        assert_eq!(state, after);
    }

    #[test]
    fn 課題とprと会話は稼働中で作成し新しい動きでも稼働中へ戻す() {
        use crate::tasks::rules::tests::item;
        let mut state = State::default();
        let backlog = item(json!({"id": "backlog:x:PROJ-1", "source": "backlog", "kind": "assigned", "issue_key": "PROJ-1", "title": "設定", "latest_ts": TS}));
        let chatwork = with(with(slack("mention", "確認をお願いします"), "source", json!("chatwork")), "id", json!("chatwork:1:2"));
        apply(&mut state, &[backlog, gh("own", 12, false, TS), slack("mention", "確認をお願いします"), chatwork]);
        assert_eq!(state.tasks.iter().map(|t| t.state.as_str()).collect::<Vec<_>>(), vec![ACTIVE, ACTIVE, ACTIVE, ACTIVE]);
        for index in [0, 1] {
            state.tasks[index].state = if index == 0 { DONE } else { DISMISSED }.into();
        }
        apply(
            &mut state,
            &[
                with(item(json!({"id": "backlog:x:PROJ-1", "source": "backlog", "kind": "assigned", "issue_key": "PROJ-1"})), "latest_ts", json!("1764800000")),
                gh("own", 12, false, "1764800000"),
            ],
        );
        assert_eq!((&*state.tasks[0].state, &*state.tasks[1].state), (ACTIVE, ACTIVE));
    }

    #[test]
    fn judgements_keep_links_from_all_bundled_items_and_issue_context() {
        use crate::tasks::rules::tests::item;
        let mut state = State::default();
        let a = with(with(dm("PROJ-2 <https://example.com/doc|資料>", 1), "permalink", json!("https://example.com/post/1")), "channel_name", json!("general"));
        let issue =
            item(json!({"id": "backlog:x:PROJ-1", "source": "backlog", "issue_key": "PROJ-1", "kind": "watched", "permalink": "https://example.com/view/PROJ-1#comment-1"}));
        apply(&mut state, &[a.clone(), issue]);
        judge(&mut state, &[(&a, judged(true, "資料を読む", "質問", false))], 3);
        let task = only(&state);
        assert_eq!(task.state, ACTIVE);
        assert!(task.links.iter().any(|l| l.url == "https://example.com/doc" && l.label == "資料"));
        assert!(task.links.iter().any(|l| l.url == "https://example.com/view/PROJ-2" && l.kind == "issue"));
        let before = task.links.clone();
        apply(&mut state, &[]);
        assert_eq!(only(&state).links, before);
    }

    #[test]
    fn 未決定の会話と旧候補のみ再判定し完了または依頼でなければ外す() {
        for (key, initial, decided, eligible) in [
            ("inbox:slack:test_account_01:C1:1", PROPOSED, true, true),
            ("manual:1", PROPOSED, false, true),
            ("inbox:slack:test_account_01:C1:1", ACTIVE, false, true),
            ("inbox:chatwork:1:2", ACTIVE, false, true),
            ("inbox:slack:test_account_01:C1:1", ACTIVE, true, false),
            ("backlog:PROJ-1", ACTIVE, false, false),
            ("github:owner/repo#1", ACTIVE, false, false),
            ("manual:1", ACTIVE, false, false),
            ("inbox:slack:test_account_01:C1:1", DONE_SUGGESTED, false, false),
            ("inbox:slack:test_account_01:C1:1", DONE, false, false),
            ("inbox:slack:test_account_01:C1:1", DISMISSED, false, false),
        ] {
            for (is_task, done) in [(true, true), (false, true), (false, false), (true, false)] {
                let mut state = State::default();
                let it = mention("確認をお願いします", 1);
                apply(&mut state, &[it.clone()]);
                let task = &mut state.tasks[0];
                task.key = key.into();
                task.state = initial.into();
                task.decided_at = decided.then(|| NOW.into());
                let before = task.clone();
                enqueue_recheck(&mut state, 0, key, &[&it], &mut HashSet::new(), NOW);
                assert_eq!(state.judge_queue.len(), usize::from(eligible), "{key} {initial} {decided}");
                if !eligible {
                    // 判定中に利用者が決定した場合も、返った結果で上書きしない。
                    enqueue(&mut state, &it, key, NOW, None, Some("t1".into()));
                }
                judge(&mut state, &[(&it, judged(is_task, "", "", done))], 1);
                if eligible && (done || !is_task) {
                    let t = only(&state);
                    assert_eq!((t.state.as_str(), t.reason.as_str(), t.decided_by.as_str()),
                        (DISMISSED, if done { DONE_INFERRED_REASON } else { NOT_TASK_REASON }, "ai"));
                } else {
                    assert_eq!(only(&state), &before);
                }
            }
        }
    }

    #[test]
    fn 再判定の応答が無い場合は再試行の上限後も状態を維持する() {
        for initial in [PROPOSED, ACTIVE] {
            let mut state = State::default();
            let it = mention("確認をお願いします", 1);
            apply(&mut state, &[it.clone()]);
            state.tasks[0].state = initial.into();
            let before = only(&state).clone();
            enqueue_recheck(&mut state, 0, &before.key, &[&it], &mut HashSet::new(), NOW);
            judge(&mut state, &[], 2);
            assert_eq!(only(&state), &before);
            assert_eq!(state.judge_queue[0].attempts, 1);
            judge(&mut state, &[], 2);
            assert_eq!(only(&state), &before);
            assert!(state.judge_queue.is_empty());
        }
    }

    #[test]
    fn 依頼でない完了判定は依頼の言い回しがある場合のみ除外状態で保持する() {
        for (body, retained) in [("確認をお願いします", true), ("例の件", false)] {
            let mut state = State::default();
            let it = dm(body, 1);
            apply_checked(&mut state, &[it.clone()]);
            judge(&mut state, &[(&it, judged(false, "", "", true))], 1);
            assert_eq!(state.tasks.len(), usize::from(retained));
            if retained {
                assert_eq!((only(&state).state.as_str(), only(&state).reason.as_str()), (DISMISSED, DONE_INFERRED_REASON));
            } else {
                assert_eq!(state.judged.get(&text_of(&it, "id")), Some(&item_ts(&it)));
            }
        }
    }

    #[test]
    fn 完了または除外後の会話は新しい動きで未決定に戻り再判定する() {
        for action in ["done", "dismiss"] {
            let mut state = State::default();
            let it = mention("確認をお願いします", 1);
            apply(&mut state, &[it.clone()]);
            decide(&mut state, "t1", action, Some(ACTIVE), NOW).unwrap();
            let closed = only(&state).clone();
            assert!(closed.decided_at.is_some());
            apply_checked(&mut state, &[it.clone()]);
            assert_eq!(only(&state).state, closed.state);
            assert!(state.judge_queue.is_empty());
            apply_checked(&mut state, &[moved(&it)]);
            assert_eq!(only(&state).state, ACTIVE);
            assert!(only(&state).decided_at.is_none());
            assert_eq!(state.judge_queue[0].task_id.as_deref(), Some("t1"));
            judge(&mut state, &[(&it, judged(false, "", "", false))], 1);
            assert_eq!(only(&state).reason, NOT_TASK_REASON);
        }
        assert_eq!(transition("approve", PROPOSED), Some(ACTIVE));
        assert_eq!(transition("dismiss", PROPOSED), Some(DISMISSED));
    }

    #[test]
    fn 第五版は全候補を移行し会話のみ決定日時を消して再判定する() {
        let mut state = State { version: 4, ..Default::default() };
        let it = mention("確認をお願いします", 1);
        apply(&mut state, &[it]);
        let template = only(&state).clone();
        for (n, key) in ["inbox:chatwork:1:2", "backlog:PROJ-1", "github:owner/repo#1", "manual:1"].iter().enumerate() {
            state.tasks.push(Task { id: format!("t{}", n + 2), key: key.to_string(), ..template.clone() });
        }
        for task in &mut state.tasks {
            task.state = PROPOSED.into();
            task.decided_at = Some(NOW.into());
        }
        for initial in [ACTIVE, DONE_SUGGESTED, DONE, DISMISSED] {
            state.tasks.push(Task { state: initial.into(), decided_at: Some(NOW.into()), ..template.clone() });
        }
        let unchanged = state.tasks[5..].to_vec();
        let today = Date::new(2026, 12, 3).unwrap();
        assert_eq!(migrate(&mut state, today), 5);
        assert_eq!(state.version, STATE_VERSION);
        for task in &state.tasks[..5] {
            assert_eq!(task.state, ACTIVE);
            assert_eq!(task.needs_check, is_chat_task(task));
            assert_eq!(task.decided_at.is_none(), is_chat_task(task));
        }
        assert_eq!(state.tasks[5..], unchanged);
        let after = state.clone();
        assert_eq!(migrate(&mut state, today), 0);
        assert_eq!(state, after);
    }

    #[test]
    fn manual_tasks() {
        let mut state = State::default();
        apply_manual(&mut state, &rules::parse_manual("- [ ] 見積もりの返事を送る\n"), NOW);
        assert_eq!(only(&state).state, ACTIVE);
        apply_manual(&mut state, &rules::parse_manual("- [x] 見積もりの返事を送る\n"), NOW);
        assert_eq!(only(&state).state, DONE_SUGGESTED);
        apply_manual(&mut state, &rules::parse_manual("- [x] 契約書の確認\n"), NOW);
        assert_eq!(state.tasks.len(), 1);
    }

    #[test]
    fn 会話から作ったタスクだけ件名を変え_進めているタスクを完了の候補にする() {
        let mut state = State::default();
        let id = add_session(&mut state, "これ直して", "/w/app", NOW);
        assert_eq!((state.tasks[0].state.as_str(), state.tasks[0].key.starts_with("session:")), (ACTIVE, true));
        assert!(apply_request(&mut state, &id, Some("画面の色を直す"), false, NOW));
        assert_eq!(state.tasks[0].title, "画面の色を直す");
        assert!(apply_request(&mut state, &id, None, true, NOW));
        assert_eq!(state.tasks[0].state, DONE_SUGGESTED);
        // 手動のタスクは件名が鍵のため、件名を変えない
        apply_manual(&mut state, &rules::parse_manual("- [ ] 契約書の確認\n"), NOW);
        let manual = state.tasks[1].id.clone();
        assert!(!apply_request(&mut state, &manual, Some("別の件名"), false, NOW));
        assert_eq!(state.tasks[1].title, "契約書の確認");
    }
}
