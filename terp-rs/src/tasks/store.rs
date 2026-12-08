// タスクの状態の保存。書き手はこのアプリのみで、一時ファイルに書いてから置き換える。
// ファイルの形は以前の常駐（Python の Jarvis）と同じにし、知らない欄は消さずに書き戻す。
use super::Item;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const STATE_FILE: &str = "tasks.json";
pub const STATE_VERSION: u32 = 6;

fn current_version() -> u32 {
    STATE_VERSION
}

fn one() -> u64 {
    1
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Source {
    pub kind: String,
    #[serde(rename = "ref", default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Link {
    pub url: String,
    pub label: String,
    /// source・text・issue・pr・parent・child・sibling（画面への追加時は manual）
    pub kind: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub key: String,
    pub state: String,
    pub title: String,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    #[serde(default)]
    pub due: Option<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub decided_by: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    /// 未決定の会話を、次の取得で判定し直す印
    #[serde(default, skip_serializing_if = "is_false")]
    pub needs_check: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct QueueEntry {
    pub item_id: String,
    pub key: String,
    pub enqueued_at: String,
    #[serde(default)]
    pub attempts: u32,
    pub item: Item,
    /// 依頼の言い回しで決まった会話。AI の判定に失敗した場合に使用する理由
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_reason: Option<String>,
    /// 判定し直すタスク
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// 判定を待つ間も、一覧の課題との関連を控えておく。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TermExample {
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub url: Option<String>,
}

/// AI が意味を推した業務用語
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TermEntry {
    pub term: String,
    /// 同じ用語を別の意味で読んだときの、見分けるための場面。空なら場面を問わない
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scene: String,
    #[serde(default)]
    pub guess: String,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub examples: Vec<TermExample>,
    #[serde(default)]
    pub first_seen: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct State {
    #[serde(default = "current_version")]
    pub version: u32,
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub judge_queue: Vec<QueueEntry>,
    #[serde(default = "one")]
    pub next_id: u64,
    #[serde(default)]
    pub terms: BTreeMap<String, TermEntry>,
    /// AI が依頼でないと判定した会話（項目の id → 判定したときの最新の ts）。新しい動きがあるまで判定し直さない
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub judged: BTreeMap<String, String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for State {
    fn default() -> Self {
        State { version: STATE_VERSION, tasks: Vec::new(), judge_queue: Vec::new(), next_id: 1, terms: BTreeMap::new(), judged: BTreeMap::new(), extra: Map::new() }
    }
}

pub struct Store {
    pub directory: PathBuf,
}

impl Store {
    pub fn new(directory: impl Into<PathBuf>) -> Store {
        Store { directory: directory.into() }
    }

    pub fn path(&self) -> PathBuf {
        self.directory.join(STATE_FILE)
    }

    /// 読めないファイルは上書きせずに誤りを返す（壊れた状態を空で塗りつぶさない）。
    pub fn load(&self) -> Result<State, String> {
        load_file(&self.path())
    }

    pub fn save(&self, state: &State) -> Result<(), String> {
        let fail = |e: std::io::Error| format!("タスクの状態を書けません: {} ({e})", self.path().display());
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.directory).map_err(fail)?;
        let body = serde_json::to_vec_pretty(state).map_err(|e| format!("タスクの状態を JSON にできません: {e}"))?;
        let tmp = self.directory.join(format!(".tasks-{}.tmp", std::process::id()));
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(&body).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::rename(&tmp, self.path()));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written.map_err(fail)
    }
}

fn load_file(path: &Path) -> Result<State, String> {
    let body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
        Err(e) => {
            return Err(format!("タスクの状態を読めません: {} ({e})", path.display()));
        }
    };
    serde_json::from_str(&body).map_err(|e| format!("タスクの状態の形が違います: {} ({e})", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_file_is_empty_and_saved_file_is_private() {
        let store = Store::new(temp_dir("save"));
        let mut state = store.load().unwrap();
        assert_eq!((state.version, state.next_id, state.tasks.len()), (STATE_VERSION, 1, 0));
        state.next_id = 5;
        store.save(&state).unwrap();
        assert_eq!(store.load().unwrap().next_id, 5);
        assert_eq!(std::fs::metadata(store.path()).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&store.directory).unwrap().permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&store.directory);
    }

    #[test]
    fn broken_file_is_not_overwritten_and_unknown_fields_survive() {
        let store = Store::new(temp_dir("broken"));
        std::fs::create_dir_all(&store.directory).unwrap();
        std::fs::write(store.path(), "{ 壊れた").unwrap();
        assert!(store.load().is_err());
        std::fs::write(store.path(), r#"{"tasks": "一覧でない"}"#).unwrap();
        assert!(store.load().is_err());
        let old = r#"{"version": 1, "tasks": [{"id": "t1", "key": "backlog:PROJ-1", "state": "active", "title": "設定",
            "sources": [{"kind": "work-inbox", "ref": "backlog:x:PROJ-1", "url": null}], "due": null, "reason": "担当の課題",
            "decided_by": "rule", "created_at": "a", "updated_at": "b", "memo": "残す欄"}], "judge_queue": [], "next_id": 2, "later": true}"#;
        std::fs::write(store.path(), old).unwrap();
        let state = store.load().unwrap();
        assert_eq!((state.version, state.tasks[0].extra["memo"].as_str()), (1, Some("残す欄")));
        assert!(state.tasks[0].links.is_empty());
        store.save(&state).unwrap();
        let again: Value = serde_json::from_str(&std::fs::read_to_string(store.path()).unwrap()).unwrap();
        assert!(again["tasks"][0].get("links").is_none());
        assert_eq!((again["later"].as_bool(), again["tasks"][0]["memo"].as_str()), (Some(true), Some("残す欄")));
        let _ = std::fs::remove_dir_all(&store.directory);
    }
}

#[cfg(test)]
mod parity {
    use super::*;

    /// 手元の状態ファイルの写しを読み、書き戻しても中身が変わらないことを確かめる。
    /// `JARVIS_PARITY_DIR=<tasks.json のあるフォルダー> cargo test parity -- --ignored` で回す。
    #[test]
    #[ignore]
    fn real_state_file_round_trips() {
        let dir = std::env::var("JARVIS_PARITY_DIR").expect("JARVIS_PARITY_DIR");
        let store = Store::new(&dir);
        let mut before: Value = serde_json::from_str(&std::fs::read_to_string(store.path()).unwrap()).unwrap();
        // 用語の記録が無い以前の版のファイルには、空の記録が足される
        before.as_object_mut().unwrap().entry("terms").or_insert_with(|| Value::Object(Map::new()));
        let state = store.load().unwrap();
        let after = serde_json::to_value(&state).unwrap();
        std::fs::write(std::path::Path::new(&dir).join("after.json"), after.to_string()).unwrap();
        assert!(before == after, "書き戻すと中身が変わります。after.json と比べてください");
        println!("tasks={} queue={} terms={}", state.tasks.len(), state.judge_queue.len(), state.terms.len());
    }
}
