// 受け口の項目と手動のタスクをタスクの状態へ反映し、画面からの決定を受ける。
use super::judge::Judgement;
use super::rules::{self, ManualEntry, Verdict};
use super::store::{QueueEntry, STATE_VERSION, Source, State, Task, TermEntry, TermExample};
use super::{Date, Item, iso_to_ts, text, text_of, truthy};
use super::{glossary, links};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub const PROPOSED: &str = "proposed";
pub const ACTIVE: &str = "active";
pub const WAITING: &str = "waiting";
pub const DONE_SUGGESTED: &str = "done_suggested";
pub const DONE: &str = "done";
pub const DISMISSED: &str = "dismissed";

pub const FIXED_REASON: &str = "work-inboxでfixされた";
pub const DONE_INFERRED_REASON: &str = "文脈から完了と推した";
const UNFIXED_REASON: &str = "work-inboxでfixが戻された";
const MANUAL_REASON: &str = "手動のタスク";
const JUDGE_FAILED_REASON: &str = "AIの判定に失敗したため候補にした";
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
        ("dismiss", DONE_SUGGESTED) => Some(ACTIVE),
        ("wait", ACTIVE) => Some(WAITING),
        ("resume", WAITING) => Some(ACTIVE),
        ("done", ACTIVE | WAITING) => Some(DONE),
        _ => None,
    }
}

const ACTIONS: [&str; 5] = ["approve", "dismiss", "wait", "resume", "done"];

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
/// 会話（Slack・Chatwork）は、最新の動きが oldest_chat_ts より古ければ新しい候補にしない。
/// check_done が真なら、会話が既に片付いていないかを AI に判定させる。依頼の言い回しで決まる会話も
/// 候補にする前に判定に回し、候補の会話に新しい動きがあれば判定し直す。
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
        let open_items: Vec<&Item> = its.iter().copied().filter(|it| !truthy(it, "fixed_at")).collect();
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

fn propose_new(state: &mut State, key: &str, open_items: &[&Item], newest: &str, queued: &mut HashSet<String>, now: &str, check_done: bool) -> usize {
    if open_items.is_empty() {
        return 0;
    }
    let decided: Vec<(&Item, Verdict, String)> = open_items.iter().map(|it| { let (v, r) = rules::classify(it); (*it, v, r) }).collect();
    if let Some((first, _, reason)) = decided.iter().find(|(_, v, _)| *v == Verdict::Candidate) {
        if check_done && rules::is_chat(first) {
            // 依頼の言い回しがあっても、後の返信で片付いていることがあるため、候補にする前に AI に見せる。
            if queued.insert(text_of(first, "id")) {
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
            initial: if matches!(text(first, "source"), "backlog" | "github") { ACTIVE } else { PROPOSED },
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

/// 候補の会話のタスクが、後の動きで片付いていないかを判定し直す。承認した後のタスクは利用者に任せる。
fn enqueue_recheck(state: &mut State, index: usize, key: &str, open_items: &[&Item], queued: &mut HashSet<String>, now: &str) {
    if state.tasks[index].state != PROPOSED {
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
            ACTIVE | WAITING => { set_state(task, DONE_SUGGESTED, FIXED_REASON, now); 1 }
            PROPOSED => { set_state(task, DISMISSED, FIXED_REASON, now); 1 }
            _ => 0,
        };
    }
    if task.state == DONE_SUGGESTED && task.reason == FIXED_REASON {
        set_state(task, ACTIVE, UNFIXED_REASON, now);
        return 1;
    }
    if matches!(task.state.as_str(), DONE | DISMISSED) && fresh && open_items.iter().any(|it| rules::classify(it).0 != Verdict::Skip) {
        set_state(task, PROPOSED, "新しい動きがあった", now);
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
        if e.done && matches!(task.state.as_str(), ACTIVE | WAITING) {
            set_state(task, DONE_SUGGESTED, "manual.mdで完了にされた", now);
            changed += 1;
        }
    }
    changed
}

/// AI の判定を反映する。判定の返らなかった項目は試行の回数を数え、上限で規則の候補にする。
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
        let (mut r, mut decided_by) = match judged {
            Some(r) => (r, "ai"),
            None => {
                q.attempts += 1;
                if q.attempts < max_attempts {
                    remaining.push(q);
                    continue;
                }
                if q.task_id.is_some() {
                    continue; // 判定し直せなかった候補は、そのまま残す
                }
                let reason = q.rule_reason.clone().unwrap_or_else(|| JUDGE_FAILED_REASON.into());
                (Judgement { is_task: true, reason, ..Default::default() }, "rule")
            }
        };
        if let Some(task_id) = &q.task_id {
            if let Some(task) = state.tasks.iter_mut().find(|t| &t.id == task_id) {
                if task.state == PROPOSED && r.done {
                    set_state(task, DISMISSED, DONE_INFERRED_REASON, now);
                    task.decided_by = "ai".into();
                }
            }
            continue;
        }
        if let Some(rule_reason) = q.rule_reason.as_ref().filter(|_| !r.done) {
            // 依頼の言い回しで決まった会話は、片付いていなければ AI の is_task によらず候補にする
            r.is_task = true;
            r.reason = rule_reason.clone();
            decided_by = "rule";
        }
        if (r.is_task || q.rule_reason.is_some()) && find(state, &q.key).is_none() {
            let it = &q.item;
            let new = NewTask {
                key: &q.key,
                title: if r.title.is_empty() { rules::title_of(it) } else { r.title.clone() },
                sources: vec![item_source(it)],
                reason: if r.done { DONE_INFERRED_REASON } else { &r.reason },
                decided_by,
                due: r.due.clone().or_else(|| rules::extract_due(rules::item_text(it), today_of(now))),
                initial: if r.done { DISMISSED } else { PROPOSED },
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

/// AI が意味を推した業務用語を、出てきた文の抜き書きと一緒に記録する。用語集にある用語は記録しない。
fn record_terms(state: &mut State, item: &Item, terms: &[(String, String)], known: &HashSet<String>, now: &str) {
    for (term, guess) in terms {
        let key = glossary::normalize(term);
        if key.is_empty() || known.contains(&key) {
            continue;
        }
        let entry = state.terms.entry(key).or_insert_with(|| TermEntry {
            term: term.clone(), guess: guess.clone(), count: 0, examples: Vec::new(), first_seen: now.into(), last_seen: None,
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

/// 確かめたい用語を、出てきた回数の多い順に返す。
pub fn pending_terms(state: &State) -> Vec<&TermEntry> {
    let mut rows: Vec<&TermEntry> = state.terms.values().collect();
    rows.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.last_seen.cmp(&b.last_seen)));
    rows
}

fn is_chat_task(task: &Task) -> bool {
    rules::CHAT_SOURCES.iter().any(|s| task.key.starts_with(&format!("inbox:{s}:")))
}

/// 以前の版で作ったタスクを今の規則の形に直す。版ごとに1回のみ行い、直した数を返す。
///
/// - version 2: 会話のタスクの件名の Slack の記法と、規則で作った件名の「送り手: 」を直す。
///   月日だけの期限を翌年と読んだもの（今日より半年以上先）を、今日に近い年に戻す。
/// - version 3: 候補の会話のタスクに、片付いていないかの判定し直しの印を付ける。
/// - version 4: 課題とプルリクエストの候補は承認を経ずに動かす。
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
        decide(&mut state, "t1", "wait", None, NOW).unwrap();
        decide(&mut state, "t1", "resume", None, NOW).unwrap();
        decide(&mut state, "t1", "done", None, NOW).unwrap();
        assert_eq!((only(&state).state.as_str(), only(&state).reason.as_str()), (DONE, "担当になっている"));
    }

    #[test]
    fn decide_rejects_stale_and_invalid() {
        let mut state = State::default();
        apply(&mut state, &[gh("assigned", 12, false, TS)]);
        assert_eq!(decide(&mut state, "t1", "approve", Some(PROPOSED), NOW), Err(DecideError::Stale));
        assert!(matches!(decide(&mut state, "t1", "resume", None, NOW), Err(DecideError::NotAllowed(_))));
        assert_eq!(decide(&mut state, "t1", "消す", None, NOW), Err(DecideError::BadAction));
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
    fn fixed_item_dismisses_proposed_and_new_activity_reproposes() {
        let mut state = State::default();
        let it = slack("mention", "資料の確認をお願いします");
        apply(&mut state, &[it.clone()]);
        apply(&mut state, &[with(it.clone(), "fixed_at", json!(NOW))]);
        assert_eq!(only(&state).state, DISMISSED);
        apply(&mut state, &[it.clone()]);
        assert_eq!(only(&state).state, DISMISSED);
        apply(&mut state, &[with(it, "latest_ts", json!("1764800000.000000"))]);
        assert_eq!(only(&state).state, PROPOSED);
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
        assert_eq!((t.title.as_str(), t.due.as_deref(), t.decided_by.as_str()), ("例の件に返答する", Some("2026-12-05"), "ai"));
        assert_eq!(state.judge_queue.iter().map(|q| q.item_id.clone()).collect::<Vec<_>>(), vec![text_of(&c, "id")]);
        judge(&mut state, &[], 2);
        assert_eq!(state.tasks.len(), 2);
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
        ja.terms = vec![("ZX-01".into(), "社内の案件名".into())];
        let mut jb = judged(true, "日程を返す", "質問", false);
        jb.terms = vec![("zx-01".into(), "全体の会議".into()), ("HK".into(), "略語".into())];
        let results: HashMap<String, Judgement> = [(text_of(&a, "id"), ja), (text_of(&b, "id"), jb)].into();
        apply_judgements(&mut state, &results, NOW, 3, &[glossary::normalize("HK")].into());
        let rows = pending_terms(&state);
        assert_eq!(rows.iter().map(|r| (r.term.as_str(), r.count, r.guess.as_str())).collect::<Vec<_>>(), vec![("ZX-01", 2, "全体の会議")]);
        assert!(rows[0].examples[0].excerpt.contains("ZX-01の件"));
        assert_eq!(rows[0].examples.len(), 2);
        assert_eq!(prune_terms(&mut state, &["zx-01".to_string()].into()), 1);
        assert!(pending_terms(&state).is_empty());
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
        assert_eq!(migrate(&mut state, today), 4);
        let (chat, backlog) = (&state.tasks[0], &state.tasks[1]);
        assert_eq!((chat.title.as_str(), chat.due.as_deref(), chat.needs_check), ("資料 > 確認 @test_user_02", Some("2026-11-28"), true));
        assert_eq!((backlog.title.as_str(), backlog.due.as_deref(), backlog.needs_check), ("PROJ-1: 設定", Some("2027-11-28"), false));
        assert_eq!(migrate(&mut state, today), 0);
    }

    #[test]
    fn request_phrase_chat_is_checked_by_ai_before_proposing() {
        let mut state = State::default();
        let done = with(mention("資料の確認をお願いします", 1), "latest_text", json!("確認しました。次の版もお願いします"));
        let (open, failed) = (mention("見積もりの確認をお願いします", 2), mention("契約書の確認をお願いします", 3));
        apply_checked(&mut state, &[done.clone(), open.clone(), failed.clone()]);
        assert!(state.tasks.is_empty());
        assert!(state.judge_queue.iter().all(|q| q.rule_reason.as_deref() == Some("依頼の言い回しを含む")) && state.judge_queue.len() == 3);
        judge(&mut state, &[(&done, judged(true, "資料を確認する", "依頼", true)), (&open, judged(false, "", "雑談", false))], 1);
        let by = |it: &Item| state.tasks.iter().find(|t| t.key == format!("inbox:{}", text_of(it, "id"))).unwrap();
        assert_eq!((by(&done).state.as_str(), by(&done).reason.as_str(), by(&done).decided_by.as_str()), (DISMISSED, DONE_INFERRED_REASON, "ai"));
        assert_eq!((by(&open).state.as_str(), by(&open).reason.as_str(), by(&open).decided_by.as_str()), (PROPOSED, "依頼の言い回しを含む", "rule"));
        assert_eq!((by(&failed).state.as_str(), by(&failed).reason.as_str()), (PROPOSED, "依頼の言い回しを含む"));
        assert!(state.judge_queue.is_empty());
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
    fn proposed_chat_is_rechecked_on_new_activity_only() {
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
    fn recheck_leaves_approved_and_unjudged_tasks() {
        let mut state = State::default();
        let (a, b) = (mention("資料の確認をお願いします", 1), mention("見積もりの確認をお願いします", 2));
        apply(&mut state, &[a.clone(), b.clone()]);
        decide(&mut state, "t1", "approve", None, NOW).unwrap();
        apply_checked(&mut state, &[moved(&a), moved(&b)]);
        assert_eq!(state.judge_queue.iter().map(|q| q.task_id.as_deref()).collect::<Vec<_>>(), vec![Some("t2")]);
        judge(&mut state, &[], 1);
        assert_eq!((state.tasks[0].state.as_str(), state.tasks[1].state.as_str()), (ACTIVE, PROPOSED));
        assert!(state.judge_queue.is_empty());
    }

    #[test]
    fn migrated_proposed_chat_is_rechecked_once() {
        let mut state = State::default();
        let a = slack("mention", "資料の確認をお願いします");
        apply(&mut state, &[a.clone()]);
        state.version = 2;
        assert_eq!(migrate(&mut state, Date::new(2026, 12, 3).unwrap()), 1);
        apply_checked(&mut state, &[a.clone()]);
        assert_eq!(state.judge_queue.len(), 1);
        judge(&mut state, &[(&a, judged(true, "", "", false))], 3);
        apply_checked(&mut state, &[a]);
        assert!(state.judge_queue.is_empty());
        assert_eq!(only(&state).state, PROPOSED);
    }

    #[test]
    fn migrate_v4_activates_only_issue_and_pr_proposals_once() {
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
        assert_eq!(migrate(&mut state, today), 2);
        assert_eq!(state.version, 4);
        assert_eq!(state.tasks.iter().map(|t| t.state.as_str()).collect::<Vec<_>>(), vec![ACTIVE, ACTIVE, PROPOSED, PROPOSED, DONE, DISMISSED, WAITING]);
        assert!(state.tasks.iter().all(|t| t.reason == "元の理由" && t.updated_at == NOW));
        // 移行後に新しい動きで候補へ戻っても、次の読み込みでは承認待ちのままにする。
        state.tasks[0].state = PROPOSED.into();
        let after = state.clone();
        assert_eq!(migrate(&mut state, today), 0);
        assert_eq!(state, after);
    }

    #[test]
    fn assignments_start_active_and_chats_stay_proposed() {
        use crate::tasks::rules::tests::item;
        let mut state = State::default();
        let backlog = item(json!({"id": "backlog:x:PROJ-1", "source": "backlog", "kind": "assigned", "issue_key": "PROJ-1", "title": "設定", "latest_ts": TS}));
        let chatwork = with(with(slack("mention", "確認をお願いします"), "source", json!("chatwork")), "id", json!("chatwork:1:2"));
        apply(&mut state, &[backlog, gh("own", 12, false, TS), slack("mention", "確認をお願いします"), chatwork]);
        assert_eq!(state.tasks.iter().map(|t| t.state.as_str()).collect::<Vec<_>>(), vec![ACTIVE, ACTIVE, PROPOSED, PROPOSED]);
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
        assert_eq!((&*state.tasks[0].state, &*state.tasks[1].state), (PROPOSED, PROPOSED));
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
        assert_eq!(task.state, PROPOSED);
        assert!(task.links.iter().any(|l| l.url == "https://example.com/doc" && l.label == "資料"));
        assert!(task.links.iter().any(|l| l.url == "https://example.com/view/PROJ-2" && l.kind == "issue"));
        let before = task.links.clone();
        apply(&mut state, &[]);
        assert_eq!(only(&state).links, before);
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
}
