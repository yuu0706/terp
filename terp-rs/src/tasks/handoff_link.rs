// タスクと引き継ぎ資料（crate::handoff）を結ぶ。資料の状態から完了の候補を出す。資料は読むだけで書き換えない。
//
// 資料は、タスクの番号（資料の tasks）か、課題キー（Backlog の課題のタスクの鍵 backlog:<キー>）でつなぐ。
// 資料が完了でも、タスクは完了の候補にするだけで、完了にはしない。資料の更新は作業の節目だけで、遅れることがあるため。
use super::engine::{ACTIVE, DONE_SUGGESTED};
use super::store::{State, Task};
use crate::handoff::Found;

pub const HANDOFF_DONE_REASON: &str = "引き継ぎ資料が完了した";
const HANDOFF_REOPEN_REASON: &str = "引き継ぎ資料が再び動いた";

/// タスクの番号（t42 なら 42）。
pub fn number(task: &Task) -> Option<u64> {
    task.id.strip_prefix('t')?.parse().ok()
}

/// タスクにつながる資料。タスクの番号で指した資料を先に、次に課題キーの合う資料を、保管済みでないものから返す。
pub fn doc_for<'a>(task: &Task, docs: &'a [Found]) -> Option<&'a Found> {
    let no = number(task);
    let key = task.key.strip_prefix("backlog:");
    let by_no = |f: &&Found| no.is_some_and(|n| f.doc.as_ref().is_some_and(|d| d.tasks.contains(&n)));
    let by_key = |f: &&Found| key.is_some_and(|k| f.doc.as_ref().is_some_and(|d| d.keys.iter().any(|x| x.eq_ignore_ascii_case(k))));
    let pick = |hit: &dyn Fn(&&Found) -> bool| docs.iter().filter(|f| hit(f)).min_by_key(|f| f.archived);
    pick(&by_no).or_else(|| pick(&by_key))
}

/// 資料が終わったか（保管した・状態を完了にした）。
pub fn finished(f: &Found) -> bool {
    f.archived || f.doc.as_ref().is_some_and(|d| d.status == "完了")
}

/// 稼働中のタスクのうち、つながる資料が終わったものを完了の候補にする。この規則で候補にしたタスクは、資料が再び動けば稼働中へ戻す。
/// 利用者が決定したタスクには触れない。変えたタスクの数を返す。
pub fn follow(state: &mut State, docs: &[Found], now: &str) -> usize {
    let mut changed = 0;
    for task in state.tasks.iter_mut() {
        if task.decided_at.is_some() {
            continue;
        }
        let mine = task.state == DONE_SUGGESTED && task.reason == HANDOFF_DONE_REASON;
        if task.state != ACTIVE && !mine {
            continue;
        }
        let Some(doc) = doc_for(task, docs) else { continue };
        let target = if finished(doc) { DONE_SUGGESTED } else { ACTIVE };
        if target == task.state {
            continue;
        }
        task.state = target.into();
        task.reason = if target == ACTIVE { HANDOFF_REOPEN_REASON } else { HANDOFF_DONE_REASON }.into();
        task.decided_by = "rule".into();
        task.updated_at = now.into();
        changed += 1;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::Doc;
    use std::path::PathBuf;

    const NOW: &str = "2026-12-07T18:00:00+09:00";

    fn task(id: &str, key: &str, state: &str) -> Task {
        serde_json::from_value(serde_json::json!({"id": id, "key": key, "state": state, "title": "作業", "reason": "担当の課題"})).unwrap()
    }

    fn doc(name: &str, keys: &[&str], tasks: &[u64], status: &str, archived: bool) -> Found {
        Found {
            name: name.into(),
            path: PathBuf::new(),
            doc: Some(Doc { keys: keys.iter().map(|s| s.to_string()).collect(), tasks: tasks.to_vec(), status: status.into(), ..Doc::default() }),
            mtime: 0,
            archived,
        }
    }

    #[test]
    fn documents_are_found_by_number_then_by_key() {
        let docs = vec![doc("a/by-key", &["PROJ-12"], &[], "作業中", false), doc("a/by-no", &[], &[42], "作業中", false)];
        assert_eq!(doc_for(&task("t42", "backlog:PROJ-12", ACTIVE), &docs).unwrap().name, "a/by-no");
        assert_eq!(doc_for(&task("t7", "backlog:proj-12", ACTIVE), &docs).unwrap().name, "a/by-key");
        assert!(doc_for(&task("t7", "inbox:slack:x", ACTIVE), &docs).is_none());
        assert_eq!(number(&task("t42", "k", ACTIVE)), Some(42));
    }

    #[test]
    fn live_documents_win_over_archived_ones() {
        let docs = vec![doc("a/old", &["PROJ-12"], &[], "作業中", true), doc("a/new", &["PROJ-12"], &[], "作業中", false)];
        assert_eq!(doc_for(&task("t1", "backlog:PROJ-12", ACTIVE), &docs).unwrap().name, "a/new");
    }

    #[test]
    fn finished_documents_only_suggest_completion_and_reopen_follows() {
        let mut state = State { tasks: vec![task("t1", "backlog:PROJ-12", ACTIVE), task("t2", "backlog:PROJ-13", ACTIVE)], ..State::default() };
        let docs = vec![doc("a/one", &["PROJ-12"], &[], "作業中", true), doc("a/two", &["PROJ-13"], &[], "作業中", false)];
        assert_eq!(follow(&mut state, &docs, NOW), 1);
        assert_eq!((state.tasks[0].state.as_str(), state.tasks[0].reason.as_str()), (DONE_SUGGESTED, HANDOFF_DONE_REASON));
        assert_eq!(state.tasks[1].state, ACTIVE);
        let reopened = vec![doc("a/one", &["PROJ-12"], &[], "作業中", false)];
        assert_eq!(follow(&mut state, &reopened, NOW), 1);
        assert_eq!(state.tasks[0].state, ACTIVE);
        let completed = vec![doc("a/one", &["PROJ-12"], &[], "完了", false)];
        assert_eq!(follow(&mut state, &completed, NOW), 1);
        assert_eq!(state.tasks[0].state, DONE_SUGGESTED);
    }

    #[test]
    fn decided_tasks_and_other_suggestions_are_left_alone() {
        let mut decided = task("t1", "backlog:PROJ-12", ACTIVE);
        decided.decided_at = Some(NOW.into());
        let mut other = task("t2", "backlog:PROJ-13", DONE_SUGGESTED);
        other.reason = "work-inboxでfixされた".into();
        let mut state = State { tasks: vec![decided, other], ..State::default() };
        let docs = vec![doc("a/one", &["PROJ-12"], &[], "完了", false), doc("a/two", &["PROJ-13"], &[], "作業中", false)];
        assert_eq!(follow(&mut state, &docs, NOW), 0);
    }
}
