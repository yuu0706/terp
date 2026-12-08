// 会話のタスクを、関連リンクにある課題・プルリクエストのタスクの完了に合わせて閉じる。
//
// 課題の状態は Backlog の API を呼ばずに、同じ一覧にある課題のタスクの状態から読む。
// アプリから Backlog の API を呼ぶ案は、鍵の扱いと取得の回数が増えるため採らなかった。
use super::engine::{self, ACTIVE, DISMISSED, DONE, DONE_SUGGESTED};
use super::iso_to_ts;
use super::store::{State, Task};
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

pub const LINKED_DONE_REASON: &str = "関連の課題が完了した";
const LINKED_REOPEN_REASON: &str = "関連の課題が再び動いた";

static BACKLOG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://[^/?#]+/view/([A-Z][A-Z0-9_]*-[0-9]+)(?:[?#].*)?$").expect("課題の URL の正規表現"));
static GITHUB_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https://github\.com/([^/?#]+/[^/?#]+)/(?:pull|issues)/([0-9]+)(?:[/?#].*)?$").expect("GitHub の URL の正規表現"));

/// リンクの URL から、同じ一覧にあるタスクの鍵を作る。課題・プルリクエストでなければ None。
pub fn task_key(url: &str) -> Option<String> {
    if let Some(m) = BACKLOG_RE.captures(url) {
        return Some(format!("backlog:{}", &m[1]));
    }
    GITHUB_RE.captures(url).map(|m| format!("github:{}#{}", &m[1], &m[2]))
}

/// 関連の課題から決まる会話のタスクの状態。根拠が無ければ None。
///
/// 会話の最後の動きより前に閉じた課題は根拠にしない。閉じた後の会話は、別の用件のことがあるため。
/// 利用者が外した課題は、完了とも未完了とも数えない。
fn verdict(state: &State, task: &Task) -> Option<&'static str> {
    let since = task.seen_ts.as_deref().map(|ts| engine::ts_key(ts).0 as f64).unwrap_or(0.0);
    let keys: HashSet<String> = task.links.iter().filter_map(|l| task_key(&l.url)).filter(|k| *k != task.key).collect();
    let mut any = false;
    let mut all_done = true;
    for other in state.tasks.iter().filter(|t| keys.contains(&t.key)) {
        match other.state.as_str() {
            DISMISSED => continue,
            DONE | DONE_SUGGESTED if iso_to_ts(&other.updated_at).is_some_and(|t| t >= since) => {
                any = true;
                all_done &= other.state == DONE;
            }
            _ => return None,
        }
    }
    any.then_some(if all_done { DONE } else { DONE_SUGGESTED })
}

/// 未決定の会話のタスクを、関連の課題に合わせて動かす。変えたタスクの数を返す。
///
/// 課題が完了なら会話も完了にし、完了の候補なら会話も候補にする。課題を承認すれば会話も続けて閉じる。
/// この規則で閉じた会話は、課題が再び動けば稼働中へ戻す。利用者が決定した会話には触れない。
pub fn follow(state: &mut State, now: &str) -> usize {
    let mut changed = 0;
    for i in 0..state.tasks.len() {
        let task = &state.tasks[i];
        if !engine::is_chat_task(task) || task.decided_at.is_some() {
            continue;
        }
        let auto = task.reason == LINKED_DONE_REASON;
        if !(task.state == ACTIVE || (auto && matches!(task.state.as_str(), DONE | DONE_SUGGESTED))) {
            continue;
        }
        let target = verdict(state, task).unwrap_or(ACTIVE);
        if target == task.state {
            continue;
        }
        let task = &mut state.tasks[i];
        task.state = target.into();
        task.reason = if target == ACTIVE { LINKED_REOPEN_REASON } else { LINKED_DONE_REASON }.into();
        task.decided_by = "rule".into();
        task.updated_at = now.into();
        changed += 1;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::store::Link;

    const CHAT: &str = "inbox:slack:test_account_01:C1:1764720000.000100";
    const ISSUE: &str = "backlog:PROJ-1";
    const PR: &str = "github:owner/repo#12";
    // 会話の最後の動き（2025-12-03T00:00:00Z）と、その前後の時刻
    const CHAT_TS: &str = "1764720000.000100";
    const BEFORE: &str = "2025-12-02T09:00:00+09:00";
    const AFTER: &str = "2025-12-04T09:00:00+09:00";
    const NOW: &str = "2025-12-05T09:00:00+09:00";

    fn task(id: &str, key: &str, state: &str, updated_at: &str) -> Task {
        Task {
            id: id.into(),
            key: key.into(),
            state: state.into(),
            title: "設定".into(),
            sources: vec![],
            links: vec![],
            due: None,
            reason: "元の理由".into(),
            decided_by: "ai".into(),
            created_at: BEFORE.into(),
            updated_at: updated_at.into(),
            seen_ts: None,
            decided_at: None,
            needs_check: false,
            extra: Default::default(),
        }
    }

    fn link(url: &str) -> Link {
        Link { url: url.into(), label: "PROJ-1".into(), kind: "issue".into() }
    }

    fn chat(urls: &[&str]) -> Task {
        Task { links: urls.iter().map(|u| link(u)).collect(), seen_ts: Some(CHAT_TS.into()), ..task("t1", CHAT, ACTIVE, BEFORE) }
    }

    fn state_of(tasks: Vec<Task>) -> State {
        State { tasks, ..Default::default() }
    }

    #[test]
    fn 課題とプルリクエストのurlからタスクの鍵を作る() {
        assert_eq!(task_key("https://example.com/view/PROJ-1").as_deref(), Some(ISSUE));
        assert_eq!(task_key("https://example.com/view/PROJ_INNER-23#comment-1").as_deref(), Some("backlog:PROJ_INNER-23"));
        assert_eq!(task_key("https://github.com/owner/repo/pull/12#pullrequestreview-1").as_deref(), Some(PR));
        assert_eq!(task_key("https://github.com/owner/repo/issues/3").as_deref(), Some("github:owner/repo#3"));
        assert_eq!(task_key("https://example.com/doc/12"), None);
        assert_eq!(task_key("https://example.com/view/PROJ-1/extra"), None);
    }

    #[test]
    fn 関連の課題の状態に合わせて会話を閉じる() {
        for (issue_state, expected) in [(DONE, DONE), (DONE_SUGGESTED, DONE_SUGGESTED), (ACTIVE, ACTIVE), (engine::PROPOSED, ACTIVE)] {
            let mut state = state_of(vec![chat(&["https://example.com/view/PROJ-1"]), task("t2", ISSUE, issue_state, AFTER)]);
            let changed = follow(&mut state, NOW);
            let t = &state.tasks[0];
            assert_eq!(t.state, expected, "{issue_state}");
            assert_eq!(changed, usize::from(expected != ACTIVE));
            if expected != ACTIVE {
                assert_eq!((t.reason.as_str(), t.decided_by.as_str(), t.updated_at.as_str()), (LINKED_DONE_REASON, "rule", NOW));
                assert!(t.decided_at.is_none());
            }
        }
    }

    #[test]
    fn 関連の課題とプルリクエストがすべて閉じたときのみ閉じる() {
        let links = ["https://example.com/view/PROJ-1", "https://github.com/owner/repo/pull/12", "https://example.com/view/PROJ-9"];
        for (pr_state, expected) in [(DONE, DONE), (DONE_SUGGESTED, DONE_SUGGESTED), (ACTIVE, ACTIVE), (DISMISSED, DONE)] {
            // 一覧に無い課題（PROJ-9）は数えない
            let mut state = state_of(vec![chat(&links), task("t2", ISSUE, DONE, AFTER), task("t3", PR, pr_state, AFTER)]);
            follow(&mut state, NOW);
            assert_eq!(state.tasks[0].state, expected, "{pr_state}");
        }
        let mut state = state_of(vec![chat(&links), task("t2", ISSUE, DISMISSED, AFTER)]);
        assert_eq!(follow(&mut state, NOW), 0);
        let mut state = state_of(vec![chat(&["https://example.com/doc/12"])]);
        assert_eq!(follow(&mut state, NOW), 0);
    }

    #[test]
    fn 会話の最後の動きより前に閉じた課題は根拠にしない() {
        let mut state = state_of(vec![chat(&["https://example.com/view/PROJ-1"]), task("t2", ISSUE, DONE, BEFORE)]);
        assert_eq!(follow(&mut state, NOW), 0);
        assert_eq!(state.tasks[0].state, ACTIVE);
    }

    #[test]
    fn 利用者が決定した会話と会話以外のタスクには触れない() {
        let mut decided = chat(&["https://example.com/view/PROJ-1"]);
        decided.decided_at = Some(BEFORE.into());
        let manual = Task { key: "manual:1".into(), ..chat(&["https://example.com/view/PROJ-1"]) };
        for first in [decided, manual] {
            let mut state = state_of(vec![first.clone(), task("t2", ISSUE, DONE, AFTER)]);
            assert_eq!(follow(&mut state, NOW), 0);
            assert_eq!(state.tasks[0], first);
        }
        for closed in [DONE, DISMISSED, DONE_SUGGESTED] {
            let first = Task { state: closed.into(), ..chat(&["https://example.com/view/PROJ-1"]) };
            let mut state = state_of(vec![first.clone(), task("t2", ISSUE, ACTIVE, AFTER)]);
            assert_eq!(follow(&mut state, NOW), 0);
            assert_eq!(state.tasks[0], first);
        }
    }

    #[test]
    fn 課題の承認で会話も閉じ課題が再び動けば稼働中へ戻す() {
        let mut state = state_of(vec![chat(&["https://example.com/view/PROJ-1"]), task("t2", ISSUE, DONE_SUGGESTED, AFTER)]);
        follow(&mut state, NOW);
        assert_eq!(state.tasks[0].state, DONE_SUGGESTED);
        engine::decide(&mut state, "t2", "approve", None, NOW).unwrap();
        assert_eq!(follow(&mut state, NOW), 1);
        assert_eq!((state.tasks[0].state.as_str(), state.tasks[0].reason.as_str()), (DONE, LINKED_DONE_REASON));
        state.tasks[1].state = ACTIVE.into();
        assert_eq!(follow(&mut state, NOW), 1);
        assert_eq!((state.tasks[0].state.as_str(), state.tasks[0].reason.as_str()), (ACTIVE, LINKED_REOPEN_REASON));
        assert_eq!(follow(&mut state, NOW), 0);
    }
}
