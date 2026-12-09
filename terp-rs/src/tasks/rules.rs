// work-inbox の項目と手動のタスクから、候補にするかを規則で決める。
use super::{Date, Item, take_chars, text, text_of, truthy};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Candidate,
    Judge,
    Skip,
}

pub const CHAT_SOURCES: [&str; 2] = ["slack", "chatwork"];
const CHAT_KINDS: [&str; 2] = ["mention", "dm"];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("規則の正規表現")
}

// 依頼であることが文面だけで決まる言い回し。これに当たらない会話は AI に判定させる。
static REQUEST_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"お願いします|お願いいたします|ください|頂けますか|いただけますか|までに|期限|締め?切|〆切"));
// 文末の挨拶の決まり文句。これだけでは依頼と決められないため、規則の判定の前に除く。
static CLOSING_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:何卒|なにとぞ|どうぞ)?(?:よろしく|宜しく)(?:お願い(?:いた|致)?します|お願い申し上げます)"));
// Slack の記法。<@U…|名前> はメンション、<#C…|名前> はチャンネル、<URL|表示> はリンク。
static SLACK_MENTION_RE: LazyLock<Regex> = LazyLock::new(|| re(r"<@([A-Z0-9]+)(?:\|([^>]*))?>"));
static SLACK_CHANNEL_RE: LazyLock<Regex> = LazyLock::new(|| re(r"<#[A-Z0-9]+(?:\|([^>]*))?>"));
static SLACK_SPECIAL_RE: LazyLock<Regex> = LazyLock::new(|| re(r"<!(here|channel|everyone)(?:\|[^>]*)?>"));
static SLACK_LINK_RE: LazyLock<Regex> = LazyLock::new(|| re(r"<((?:https?|mailto):[^|>]+)(?:\|([^>]*))?>"));
static SPACES_RE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
static ISO_DATE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(20[0-9]{2})-([0-9]{1,2})-([0-9]{1,2})"));
static MD_DATE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"([0-9]+)/([0-9]+)"));
static MANUAL_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*-\s\[( |x|X)\]\s+(.+?)\s*$"));
static MANUAL_DUE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"（期限\s*(20[0-9]{2}-[0-9]{2}-[0-9]{2})）"));
static MANUAL_NOTE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"（(?:期限|完了)\s*20[0-9]{2}-[0-9]{2}-[0-9]{2}）"));

pub fn is_chat(item: &Item) -> bool {
    CHAT_SOURCES.contains(&text(item, "source"))
}

/// 同じ件を1つのタスクに束ねるための鍵。
pub fn task_key(item: &Item) -> String {
    let source = text(item, "source");
    if source == "backlog" && truthy(item, "issue_key") {
        return format!("backlog:{}", text(item, "issue_key"));
    }
    if source == "github" && truthy(item, "repo") && !matches!(item.get("number"), None | Some(Value::Null)) {
        return format!("github:{}#{}", text(item, "repo"), text_of(item, "number"));
    }
    format!("inbox:{}", text_of(item, "id"))
}

pub fn item_text(item: &Item) -> &str {
    let latest = text(item, "latest_text");
    if latest.is_empty() { text(item, "text") } else { latest }
}

/// (判定, 理由) を返す。
pub fn classify(item: &Item) -> (Verdict, String) {
    let (source, kind) = (text(item, "source"), text(item, "kind"));
    let latest_is_bot = !item.contains_key("latest_is_bot") || truthy(item, "latest_is_bot");
    if truthy(item, "is_bot") && latest_is_bot {
        return (Verdict::Skip, "ボットの投稿".into());
    }
    if source == "github" {
        let reason = match kind {
            "review_requested" => "レビューを頼まれている",
            "assigned" => "担当になっている",
            "own" => "自分が出したプルリクエスト",
            _ => return (Verdict::Skip, format!("GitHub の {kind} は対象外")),
        };
        return (Verdict::Candidate, reason.into());
    }
    if source == "backlog" {
        if kind == "assigned" {
            return (Verdict::Candidate, "担当の課題".into());
        }
        return (Verdict::Skip, format!("Backlog の {kind} は対象外"));
    }
    if CHAT_SOURCES.contains(&source) {
        // work-inbox はスレッドの中のメンションをスレッドの項目にまとめるため、メンションを含むスレッドも対象にする。
        if !CHAT_KINDS.contains(&kind) && !(kind == "thread" && truthy(item, "has_mention")) {
            return (Verdict::Skip, "自分宛てでない会話".into());
        }
        if REQUEST_RE.is_match(&CLOSING_RE.replace_all(item_text(item), "")) {
            return (Verdict::Candidate, "依頼の言い回しを含む".into());
        }
        return (Verdict::Judge, "依頼かどうかを文面から決められない".into());
    }
    (Verdict::Skip, "対象外の情報源".into())
}

/// 本文の日付を期限として読む。月日だけなら、前後の年のうち今日に最も近い日とみなす。
pub fn extract_due(body: &str, today: Date) -> Option<String> {
    if let Some(m) = ISO_DATE_RE.captures(body) {
        return Date::new(m[1].parse().ok()?, m[2].parse().ok()?, m[3].parse().ok()?).map(|d| d.iso());
    }
    let (month, day) = month_day(body)?;
    Date::new(2000, month, day)?; // 閏年で試し、月日として成り立たなければ期限にしない
    (today.year - 1..=today.year + 1)
        .filter_map(|y| Date::new(y, month, day)) // 閏年でない年の 2/29 は除く
        .min_by_key(|d| (d.days() - today.days()).abs())
        .map(|d| d.iso())
}

/// 本文の最初の「月/日」。前後が数字か `/` のもの（2026/12/3 や 1/2/3）は日付の一部なので読まない。
fn month_day(body: &str) -> Option<(u32, u32)> {
    let edge = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_digit() || c == '/');
    MD_DATE_RE.captures_iter(body).find_map(|m| {
        let whole = m.get(0)?;
        let (before, after) = (body[..whole.start()].chars().next_back(), body[whole.end()..].chars().next());
        if m[1].len() > 2 || m[2].len() > 2 || !edge(before) || !edge(after) {
            return None;
        }
        Some((m[1].parse().ok()?, m[2].parse().ok()?))
    })
}

fn unescape_html(s: &str) -> String {
    // Slack が本文に入れる文字参照。&amp; を最後に戻し、&amp;lt; を < にしない。
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", "\u{a0}").replace("&amp;", "&")
}

/// Slack の記法と HTML の文字参照を、人が読む形に直す。
pub fn clean_chat_text(body: &str) -> String {
    let s = SLACK_MENTION_RE.replace_all(body, |m: &regex::Captures| {
        let name = m.get(2).map(|g| g.as_str()).filter(|n| !n.is_empty()).unwrap_or(&m[1]);
        format!("@{name}")
    });
    let s = SLACK_CHANNEL_RE.replace_all(&s, |m: &regex::Captures| {
        format!("#{}", m.get(1).map(|g| g.as_str()).filter(|n| !n.is_empty()).unwrap_or("チャンネル"))
    });
    let s = SLACK_SPECIAL_RE.replace_all(&s, |m: &regex::Captures| format!("@{}", &m[1]));
    let s = SLACK_LINK_RE.replace_all(&s, |m: &regex::Captures| {
        m.get(2).map(|g| g.as_str()).filter(|n| !n.is_empty()).unwrap_or(&m[1]).to_string()
    });
    SPACES_RE.replace_all(&unescape_html(&s), " ").trim().to_string()
}

pub fn title_of(item: &Item) -> String {
    let mut title = text(item, "title").trim().to_string();
    let issue_key = text(item, "issue_key");
    if text(item, "source") == "backlog" && !issue_key.is_empty() && !title.contains(issue_key) {
        title = format!("{issue_key} {title}");
    }
    if is_chat(item) {
        // 送り手は「出どころ」の列の情報と重なり、件名を読みにくくするため、件名には本文のみを使う。
        title = clean_chat_text(item_text(item));
    }
    let title = take_chars(&title, 120);
    if title.is_empty() { text_of(item, "id") } else { title }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ManualEntry {
    pub key: String,
    pub title: String,
    pub done: bool,
    pub due: Option<String>,
}

/// 手動のタスクの鍵。以前の常駐と同じ値にし、同じ行を2件にしない。
pub fn manual_key(title: &str) -> String {
    let hex: String = Sha256::digest(title.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("manual:{}", &hex[..16])
}

/// manual.md の末尾に `- [ ] <件名>` の1行を足す。ファイルが改行で終わっていなければ改行を補う。
/// 同じ件名の行がすでにあれば足さない（鍵が同じになり、同じタスクを指すため）。
pub fn append_manual(path: &std::path::Path, title: &str) -> Result<(), String> {
    use std::io::Write;
    let body = match std::fs::read_to_string(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("手動のタスクを読めません: {}", e.kind())),
    };
    if parse_manual(&body).iter().any(|e| e.title == title) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("手動のタスクの置き場所を作れません: {}", e.kind()))?;
    }
    let lead = if body.is_empty() || body.ends_with('\n') { "" } else { "\n" };
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path).map_err(|e| format!("手動のタスクを書けません: {}", e.kind()))?;
    f.write_all(format!("{lead}- [ ] {title}\n").as_bytes()).map_err(|e| format!("手動のタスクを書けません: {}", e.kind()))
}

/// manual.md の `- [ ]`・`- [x]` の行を読む。それ以外の行は読み飛ばす。
pub fn parse_manual(body: &str) -> Vec<ManualEntry> {
    body.lines()
        .filter_map(|line| {
            let m = MANUAL_RE.captures(line)?;
            let rest = &m[2];
            let title = MANUAL_NOTE_RE.replace_all(rest, "").trim().to_string();
            if title.is_empty() {
                return None;
            }
            Some(ManualEntry {
                key: manual_key(&title),
                done: &m[1] != " ",
                due: MANUAL_DUE_RE.captures(rest).map(|d| d[1].to_string()),
                title,
            })
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    pub const NOW: &str = "2026-12-03T10:00:00+09:00";

    #[test]
    fn 手動のタスクは既存の行を変えずに末尾へ1行のみ足す() {
        let dir = crate::tasks::inbox::tests::temp_dir("append-manual");
        let path = dir.join("manual.md");
        std::fs::write(&path, "# 手動\n- [ ] 見積もりの返事を送る（期限 2026-12-25）\n- [x] 終わったこと").unwrap();
        append_manual(&path, "資料を直す").unwrap();
        append_manual(&path, "資料を直す").unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, "# 手動\n- [ ] 見積もりの返事を送る（期限 2026-12-25）\n- [x] 終わったこと\n- [ ] 資料を直す\n");
        append_manual(&dir.join("new/manual.md"), "新しいファイル").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("new/manual.md")).unwrap(), "- [ ] 新しいファイル\n");
    }

    pub fn item(v: Value) -> Item {
        v.as_object().expect("項目は object").clone()
    }

    pub fn gh(kind: &str, number: u32, fixed: bool, ts: &str) -> Item {
        item(json!({
            "id": format!("github:work:owner/repo#{number}:{kind}"), "source": "github", "kind": kind,
            "repo": "owner/repo", "number": number, "title": "検索の速度を直す", "latest_ts": ts,
            "permalink": format!("https://github.com/owner/repo/pull/{number}"),
            "fixed_at": if fixed { json!(NOW) } else { Value::Null },
        }))
    }

    pub fn slack_id(kind: &str, body: &str, id: &str) -> Item {
        item(json!({
            "id": id, "source": "slack", "kind": kind, "text": body, "latest_text": body,
            "latest_user_display": "test_user_01", "latest_ts": "1764720000.000100", "fixed_at": Value::Null,
        }))
    }

    pub fn slack(kind: &str, body: &str) -> Item {
        slack_id(kind, body, "slack:example:C0123456789:1764720000.000100")
    }

    pub fn with(mut it: Item, key: &str, value: Value) -> Item {
        it.insert(key.into(), value);
        it
    }

    fn verdict(it: &Item) -> Verdict {
        classify(it).0
    }

    #[test]
    fn github_task_kinds_are_candidates() {
        for kind in ["review_requested", "assigned", "own"] {
            assert_eq!(verdict(&gh(kind, 12, false, "1764720000.000000")), Verdict::Candidate, "{kind}");
        }
        assert_eq!(verdict(&gh("mention", 12, false, "1764720000.000000")), Verdict::Skip);
    }

    #[test]
    fn backlog_only_assigned_is_candidate() {
        let base = item(json!({"id": "backlog:x:PROJ-1", "source": "backlog", "issue_key": "PROJ-1"}));
        assert_eq!(verdict(&with(base.clone(), "kind", json!("assigned"))), Verdict::Candidate);
        for kind in ["mentioned", "watched"] {
            assert_eq!(verdict(&with(base.clone(), "kind", json!(kind))), Verdict::Skip, "{kind}");
        }
    }

    #[test]
    fn chat_request_phrase_is_candidate_and_others_go_to_ai() {
        assert_eq!(verdict(&slack("mention", "資料の確認をお願いします")), Verdict::Candidate);
        assert_eq!(verdict(&slack("dm", "明日の件どうなりました")), Verdict::Judge);
        assert_eq!(verdict(&slack("thread", "お願いします")), Verdict::Skip);
        assert_eq!(verdict(&with(slack("thread", "お願いします"), "has_mention", json!(true))), Verdict::Candidate);
    }

    #[test]
    fn closing_phrase_alone_is_not_a_request() {
        assert_eq!(verdict(&slack("mention", "担当します。よろしくお願いいたします。")), Verdict::Judge);
        assert_eq!(verdict(&slack("mention", "何卒よろしくお願い申し上げます")), Verdict::Judge);
        assert_eq!(verdict(&slack("mention", "確認をお願いします。よろしくお願いします")), Verdict::Candidate);
    }

    #[test]
    fn chat_title_is_readable_text() {
        let body = "<@U0123ABCD|test_user_02> 資料 &gt; 第2版 &amp; 表を<https://example.com/doc|共有の資料>で確認 <!here> <#C0123|general>";
        assert_eq!(title_of(&slack("mention", body)), "@test_user_02 資料 > 第2版 & 表を共有の資料で確認 @here #general");
        assert_eq!(clean_chat_text("<@U0123ABCD> と <https://example.com>"), "@U0123ABCD と https://example.com");
        assert_eq!(clean_chat_text("&amp;lt; は記号"), "&lt; は記号");
    }

    #[test]
    fn bot_posts_are_skipped() {
        let bot = with(slack("mention", "確認をお願いします"), "is_bot", json!(true));
        assert_eq!(verdict(&bot), Verdict::Skip);
        assert_eq!(verdict(&with(bot, "latest_is_bot", json!(false))), Verdict::Candidate);
    }

    #[test]
    fn same_pull_request_shares_one_key() {
        assert_eq!(task_key(&gh("review_requested", 12, false, "1")), task_key(&gh("assigned", 12, false, "1")));
        assert_eq!(task_key(&gh("own", 12, false, "1")), "github:owner/repo#12");
        assert_eq!(task_key(&slack("dm", "例の件")), "inbox:slack:example:C0123456789:1764720000.000100");
    }

    #[test]
    fn due_is_read_from_text() {
        let today = Date::new(2026, 12, 3).unwrap();
        assert_eq!(extract_due("2026-12-10 までに", today).as_deref(), Some("2026-12-10"));
        assert_eq!(extract_due("12/10までにお願いします", today).as_deref(), Some("2026-12-10"));
        assert_eq!(extract_due("1/15 までに", today).as_deref(), Some("2027-01-15"));
        assert_eq!(extract_due("11/28 の件", today).as_deref(), Some("2026-11-28"));
        assert_eq!(extract_due("2026/12/3 の資料", today), None);
        assert_eq!(extract_due("13/40 の割合", today), None);
        assert_eq!(extract_due("2/29 に実施", Date::new(2027, 12, 3).unwrap()).as_deref(), Some("2028-02-29"));
        assert_eq!(extract_due("期限は未定", today), None);
    }

    #[test]
    fn manual_lines_are_parsed() {
        let entries = parse_manual("# 見出し\n- [ ] 見積もりの返事を送る（期限 2026-12-10）\n- [x] 契約書の確認（完了 2026-12-01）\n- 箇条書き\n");
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[0].title.as_str(), entries[0].done, entries[0].due.as_deref()), ("見積もりの返事を送る", false, Some("2026-12-10")));
        assert_eq!((entries[1].title.as_str(), entries[1].done, entries[1].due.as_deref()), ("契約書の確認", true, None));
        assert_eq!(entries[0].key, "manual:89875e456caa74f8"); // 以前の常駐が作った鍵と同じ値
    }
}
