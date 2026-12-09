// 残タスクの定期の取得と、画面からの決定の窓口。
// 状態ファイルの書き手は1つに保つ。以前の常駐（Python の Jarvis）が動いている間は、
// このアプリは状態ファイルを読むのみにし、止まってから書き手を引き継ぐ。
use super::engine::{self, DecideError};
use super::glossary::{self, Glossary};
use super::store::{State, Store, Task, TermEntry};
use super::{Date, Item, handoff_link, inbox, judge, linked, links, now_iso, now_ts, rules};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct TasksConfig {
    pub poll_interval_sec: u64,
    /// 最新の動きがこの日数より古い会話は、新しいタスクにしない
    pub chat_max_age_days: u64,
    pub state_dir: PathBuf,
    pub inbox_state_dir: PathBuf,
    pub manual_file: PathBuf,
    pub glossary_file: PathBuf,
    // AI への指示文の差し替えを置く場所（crate::prompts）
    pub prompts_dir: PathBuf,
    pub links_file: PathBuf,
    /// 引き継ぎ資料の置き場所（crate::handoff）。読むだけで書き換えない
    pub handoff_dir: PathBuf,
    pub judge_enabled: bool,
    pub judge_batch_size: usize,
    pub judge_max_wait_sec: f64,
    pub judge_max_attempts: u32,
    pub judge_model: String,
    pub judge_timeout_sec: u64,
}

impl Default for TasksConfig {
    fn default() -> Self {
        // JARVIS_STATE_HOME は、試しに動かすときに手元の本物の状態と切り離すための置き場所
        let state = std::env::var_os("JARVIS_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local/state"));
        TasksConfig {
            poll_interval_sec: 60,
            chat_max_age_days: 14,
            state_dir: state.join("jarvis"),
            inbox_state_dir: state.join("work-inbox"),
            manual_file: state.join("tasks/manual.md"),
            glossary_file: state.join("jarvis/glossary.md"),
            prompts_dir: crate::prompts::dir(),
            links_file: state.join("jarvis/links.md"),
            handoff_dir: crate::handoff::root(),
            judge_enabled: true,
            judge_batch_size: 5,
            judge_max_wait_sec: 600.0,
            judge_max_attempts: 3,
            judge_model: "haiku".into(),
            judge_timeout_sec: 120,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub last_poll_at: Option<String>,
    pub inbox_error: Option<String>,
    /// 受け口の常駐を起動できなかった理由
    pub host_error: Option<String>,
    pub judge_error: Option<String>,
    pub store_error: Option<String>,
    pub manual_error: Option<String>,
    pub glossary_error: Option<String>,
    pub links_error: Option<String>,
    /// 読むのみにしている理由。書き手であれば None
    pub read_only: Option<ReadOnly>,
    pub judge_queue: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReadOnly {
    /// 以前の常駐（Python の Jarvis）が動いている
    Legacy,
    /// 先に起動した別のこのアプリが書き手になっている
    OtherInstance,
}

/// 画面に出す一式
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// 今動かすものと完了の候補
    pub active: Vec<Task>,
    /// 直近に自動で完了にしたもの（新しい順）。誤りを1操作で戻せるように出す。
    pub auto_done: Vec<Task>,
    pub terms: Vec<TermEntry>,
    pub status: Status,
    /// 引き継ぎ資料（保管済みを含む）。行ごとに、つながる資料を出すのに使う
    pub handoffs: Vec<crate::handoff::Found>,
}

#[derive(Debug, PartialEq)]
pub enum ServiceError {
    Decide(DecideError),
    ReadOnly,
    Store(String),
}

const WRITER_FILE: &str = "writer.pid";
/// 自動で完了にしたものを画面に残す日数
const AUTO_DONE_DAYS: f64 = 7.0;

struct Inner {
    state: Option<State>,
    status: Status,
    glossary: Glossary,
}

pub struct Service {
    cfg: TasksConfig,
    store: Store,
    inner: Mutex<Inner>,
}

/// claude を呼ぶ関数。(system, prompt) を受けて返答の本文を返す。試験で差し替える。
pub type Ask<'a> = &'a dyn Fn(&str, &str) -> Result<String, String>;

impl Service {
    pub fn new(cfg: TasksConfig) -> Service {
        let store = Store::new(cfg.state_dir.clone());
        let service = Service { cfg, store, inner: Mutex::new(Inner { state: None, status: Status::default(), glossary: Glossary::new() }) };
        let read_only = service.writer();
        service.reload(&mut service.inner.lock().unwrap(), read_only);
        service
    }

    pub fn config(&self) -> &TasksConfig {
        &self.cfg
    }

    /// 書き手になれるかを確かめる。なれなければ理由を返す。
    /// 以前の常駐は起動ごとに server.json へ自分の pid を書く。このアプリは writer.pid に自分の pid を書き、
    /// 先に書いた生きているプロセスを書き手とする。
    fn writer(&self) -> Option<ReadOnly> {
        if inbox::read_server(&self.cfg.state_dir).is_some() {
            return Some(ReadOnly::Legacy);
        }
        let path = self.cfg.state_dir.join(WRITER_FILE);
        let me = std::process::id() as i32;
        let holder = std::fs::read_to_string(&path).ok().and_then(|t| t.trim().parse::<i32>().ok());
        match holder {
            Some(pid) if pid == me => None,
            Some(pid) if pid > 0 && unsafe { libc::kill(pid, 0) } == 0 => Some(ReadOnly::OtherInstance),
            _ => {
                let _ = std::fs::create_dir_all(&self.cfg.state_dir);
                let _ = std::fs::write(&path, me.to_string());
                None
            }
        }
    }

    /// 状態ファイルを読み直す。読めないときは、壊れた状態を空で上書きしないよう、読めるまで書き込みを止める。
    fn reload(&self, inner: &mut Inner, read_only: Option<ReadOnly>) {
        inner.status.read_only = read_only;
        match self.store.load() {
            Ok(mut state) => {
                inner.status.store_error = None;
                if read_only.is_none() {
                    let previous_version = state.version;
                    engine::migrate(&mut state, Date::today());
                    if previous_version != state.version {
                        inner.status.store_error = self.store.save(&state).err();
                    }
                }
                inner.state = Some(state);
            }
            Err(e) => {
                inner.state = None;
                inner.status.store_error = Some(e);
            }
        }
    }

    fn save(&self, inner: &mut Inner) {
        if let Some(state) = &inner.state {
            inner.status.store_error = self.store.save(state).err();
        }
    }

    /// 1回分の取得。受け口の項目・手動のタスク・用語集を読んで状態へ反映し、時機なら AI に判定させる。
    pub fn poll_once(&self, ask: Ask) {
        let read_only = self.writer();
        {
            let mut inner = self.inner.lock().unwrap();
            // 読むのみの間は、書き手が書いた最新を映す。書き手を引き継ぐ回と、読めなかった後も読み直す。
            if read_only.is_some() || inner.status.read_only.is_some() || inner.state.is_none() {
                self.reload(&mut inner, read_only);
            }
            if read_only.is_some() || inner.state.is_none() {
                inner.status.last_poll_at = Some(now_iso());
                return;
            }
        }
        let now = now_iso();
        let items = inbox::fetch_items(&self.cfg.inbox_state_dir, Duration::from_secs(20));
        let manual = match std::fs::read_to_string(&self.cfg.manual_file) {
            Ok(body) => Ok(rules::parse_manual(&body)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(format!("手動のタスクを読めません: {}", e.kind())),
        };
        // 用語集が無ければ、書き方の見本だけを置く。以降の書き手は利用者のみで、このアプリは書き換えない
        if !self.cfg.glossary_file.exists() {
            let _ = std::fs::write(&self.cfg.glossary_file, glossary::TEMPLATE);
        }
        let book = glossary::load(&self.cfg.glossary_file);
        let batch: Vec<Item> = {
            let mut guard = self.inner.lock().unwrap();
            let inner = &mut *guard;
            let Some(state) = inner.state.as_mut() else {
                return;
            };
            match book {
                Ok(book) => {
                    engine::prune_terms(state, &book.keys().cloned().collect());
                    inner.glossary = book;
                    inner.status.glossary_error = None;
                }
                Err(e) => inner.status.glossary_error = Some(e),
            }
            match &items {
                Ok(items) => {
                    let oldest = now_ts() - (self.cfg.chat_max_age_days * 86400) as f64;
                    engine::apply_items(state, items, &now, Some(oldest), self.cfg.judge_enabled);
                    inner.status.inbox_error = None;
                }
                Err(e) => inner.status.inbox_error = Some(e.clone()),
            }
            match &manual {
                Ok(entries) => {
                    engine::apply_manual(state, entries, &now);
                    inner.status.manual_error = None;
                }
                Err(e) => inner.status.manual_error = Some(e.clone()),
            }
            linked::follow(state, &now);
            handoff_link::follow(state, &self.handoffs(), &now);
            inner.status.last_poll_at = Some(now.clone());
            let due = engine::judge_due(state, self.cfg.judge_enabled, self.cfg.judge_batch_size, self.cfg.judge_max_wait_sec, now_ts());
            let batch = if due { state.judge_queue.iter().take(self.cfg.judge_batch_size).map(|q| q.item.clone()).collect() } else { Vec::new() };
            self.save(inner);
            batch
        };
        if !batch.is_empty() {
            self.judge(&batch, ask);
        }
    }

    fn judge(&self, batch: &[Item], ask: Ask) {
        let refs: Vec<&Item> = batch.iter().collect();
        let ids: HashSet<String> = batch.iter().map(|it| super::text_of(it, "id")).collect();
        let texts: Vec<&str> = batch.iter().map(|it| rules::item_text(it)).collect();
        let (relevant, pending) = {
            let inner = self.inner.lock().unwrap();
            (glossary::relevant(&inner.glossary, &texts), inner.state.as_ref().map(|s| engine::pending_relevant(s, &texts)).unwrap_or_default())
        };
        // claude の応答は数十秒かかるため、状態の鍵を持たずに呼ぶ
        let me = load_self_names(&self.cfg.inbox_state_dir.join("self_names.json"));
        let system = crate::prompts::system_in(&self.cfg.prompts_dir, "task-judge", judge::SYSTEM_PROMPT);
        let answered = ask(&system, &judge::build_input(&refs, Date::today(), &relevant, &pending, &me)).and_then(|body| judge::parse_result(&body, &ids));
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        let Some(state) = inner.state.as_mut() else {
            return;
        };
        let (results, error) = match answered {
            Ok(results) => (results, None),
            Err(e) => (Default::default(), Some(e)),
        };
        // 今回の分だけに結果を当てる。当てていない残りは、試行の回数を増やさずに列へ戻す
        let (head, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut state.judge_queue).into_iter().partition(|q| ids.contains(&q.item_id));
        state.judge_queue = head;
        let now = now_iso();
        engine::apply_judgements(state, &results, &now, self.cfg.judge_max_attempts, &inner.glossary.keys().cloned().collect());
        linked::follow(state, &now);
        state.judge_queue.extend(rest);
        inner.status.judge_error = error;
        self.save(inner);
    }

    /// 画面からの決定。expected は押した時点で画面に出ていた状態で、違っていれば反映しない。
    pub fn decide(&self, task_id: &str, action: &str, expected: Option<&str>) -> Result<Task, ServiceError> {
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        if inner.status.read_only.is_some() {
            return Err(ServiceError::ReadOnly);
        }
        let Some(state) = inner.state.as_mut() else {
            return Err(ServiceError::Store(inner.status.store_error.clone().unwrap_or_default()));
        };
        let now = now_iso();
        let task = engine::decide(state, task_id, action, expected, &now).map_err(ServiceError::Decide)?;
        // 課題の承認に合わせて、その課題を指す会話もすぐに閉じる
        linked::follow(state, &now);
        self.save(inner);
        match &inner.status.store_error {
            Some(e) => Err(ServiceError::Store(e.clone())),
            None => Ok(task),
        }
    }

    /// 画面で入力された用語の意味を用語集に足し、確かめたい用語の一覧から外す。
    pub fn answer_term(&self, term: &str, scene: &str, meaning: &str) -> Result<(), ServiceError> {
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        if inner.status.read_only.is_some() {
            return Err(ServiceError::ReadOnly);
        }
        let Some(state) = inner.state.as_mut() else {
            return Err(ServiceError::Store(inner.status.store_error.clone().unwrap_or_default()));
        };
        glossary::append(&self.cfg.glossary_file, term, meaning, scene).map_err(ServiceError::Store)?;
        let key = glossary::key(term, scene);
        inner.glossary.insert(key.clone(), glossary::Entry { term: term.trim().to_string(), meaning: meaning.trim().to_string(), scene: scene.trim().to_string() });
        state.terms.remove(&key);
        self.save(inner);
        match &inner.status.store_error {
            Some(e) => Err(ServiceError::Store(e.clone())),
            None => Ok(()),
        }
    }

    /// 画面から足した手動のタスクを manual.md の末尾に1行足し、すぐに状態へ反映する。足したタスクを返す。
    /// manual.md の書き手は利用者・Skill tasks・このアプリの3つになるため、書く直前に読み直し、末尾への追記のみ行う。
    pub fn add_manual(&self, title: &str) -> Result<Task, ServiceError> {
        let title = title.replace(['\n', '\r'], " ").trim().to_string();
        if title.is_empty() {
            return Err(ServiceError::Store("件名が空です".into()));
        }
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        if inner.status.read_only.is_some() {
            return Err(ServiceError::ReadOnly);
        }
        rules::append_manual(&self.cfg.manual_file, &title).map_err(ServiceError::Store)?;
        let Some(state) = inner.state.as_mut() else {
            return Err(ServiceError::Store(inner.status.store_error.clone().unwrap_or_default()));
        };
        let body = std::fs::read_to_string(&self.cfg.manual_file).map_err(|e| ServiceError::Store(format!("手動のタスクを読めません: {}", e.kind())))?;
        engine::apply_manual(state, &rules::parse_manual(&body), &now_iso());
        let key = rules::manual_key(&title);
        let task = state.tasks.iter().find(|t| t.key == key).cloned();
        self.save(inner);
        task.ok_or_else(|| ServiceError::Store("足したタスクが見つかりません".into()))
    }

    /// 会話の画面から始めた依頼のタスクを作る。place は作業の場所。
    pub fn add_session_task(&self, title: &str, place: &str) -> Result<Task, ServiceError> {
        let title = title.replace(['\n', '\r'], " ").trim().to_string();
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        if inner.status.read_only.is_some() {
            return Err(ServiceError::ReadOnly);
        }
        let Some(state) = inner.state.as_mut() else {
            return Err(ServiceError::Store(inner.status.store_error.clone().unwrap_or_default()));
        };
        let id = engine::add_session(state, &title, place, &now_iso());
        let task = state.tasks.iter().find(|t| t.id == id).cloned();
        self.save(inner);
        task.ok_or_else(|| ServiceError::Store("作ったタスクが見つかりません".into()))
    }

    /// AI からの頼み（件名・完了の候補）を当てる。変わったら true。
    pub fn apply_request(&self, task_id: &str, title: Option<&str>, done: bool) -> bool {
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        if inner.status.read_only.is_some() {
            return false;
        }
        let Some(state) = inner.state.as_mut() else { return false };
        let changed = engine::apply_request(state, task_id, title, done, &now_iso());
        if changed {
            self.save(inner);
        }
        changed
    }

    /// 指定した状態のタスク。カンバンに並べるのに使う。
    pub fn tasks_in(&self, states: &[&str]) -> Vec<Task> {
        let inner = self.inner.lock().unwrap();
        inner.state.as_ref().map(|s| engine::sorted(s, states).into_iter().cloned().collect()).unwrap_or_default()
    }

    /// 受け口の常駐の起動の結果を、画面に出す状態へ写す。
    pub fn set_host_state(&self, state: &super::host::HostState) {
        self.inner.lock().unwrap().status.host_error = match state {
            super::host::HostState::Failed(e) => Some(e.clone()),
            _ => None,
        };
    }

    /// 引き継ぎ資料を、保管済みも含めて読む。
    fn handoffs(&self) -> Vec<crate::handoff::Found> {
        let mut docs = crate::handoff::scan(&self.cfg.handoff_dir, false);
        docs.extend(crate::handoff::scan(&self.cfg.handoff_dir, true));
        docs
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.inner.lock().unwrap();
        let mut status = inner.status.clone();
        // create_new は、見本を置く間に利用者が作ったファイルも上書きしない。
        let manual = load_links(&self.cfg.links_file);
        status.links_error = manual.as_ref().err().cloned();
        let manual = manual.unwrap_or_default();
        let Some(state) = &inner.state else {
            return Snapshot { status, ..Default::default() };
        };
        status.judge_queue = state.judge_queue.len();
        let pick = |states: &[&str]| {
            engine::sorted(state, states)
                .into_iter()
                .cloned()
                .map(|mut task| {
                    if let Some(added) = manual.get(&task.key) {
                        links::merge(&mut task.links, added.iter().cloned(), usize::MAX);
                    }
                    task
                })
                .collect::<Vec<Task>>()
        };
        let since = super::now_ts() - AUTO_DONE_DAYS * 86400.0;
        let mut auto_done: Vec<Task> = pick(&[engine::DONE]).into_iter().filter(|t| engine::auto_done_since(t, since)).collect();
        auto_done.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Snapshot {
            handoffs: self.handoffs(),
            active: pick(&[engine::ACTIVE, engine::DONE_SUGGESTED]),
            auto_done,
            terms: engine::pending_terms(state).into_iter().cloned().collect(),
            status,
        }
    }
}

fn load_self_names(path: &std::path::Path) -> Vec<String> {
    type Names = std::collections::BTreeMap<String, std::collections::BTreeMap<String, Vec<String>>>;
    let names = std::fs::read(path).ok().and_then(|body| serde_json::from_slice::<Names>(&body).ok()).unwrap_or_default();
    let mut all: Vec<String> = names.into_values().flat_map(|accounts| accounts.into_values().flatten()).collect();
    all.sort();
    all.dedup();
    all
}

fn load_links(path: &std::path::Path) -> Result<links::ManualLinks, String> {
    use std::io::Write;
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(links::TEMPLATE.as_bytes()).map_err(|e| format!("リンク用のファイルの見本を置けません: {}", e.kind()))?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(format!("リンク用のファイルを読めません: {}", e.kind())),
    }
    links::load(path)
}

/// 残タスクの判定に使う claude の呼び出し。
pub fn ask_claude(model: &str, timeout_sec: u64) -> impl Fn(&str, &str) -> Result<String, String> + '_ {
    move |system, prompt| crate::assist::ask_uncounted(model, system, prompt, Duration::from_secs(timeout_sec))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::inbox::tests::{fake_inbox, temp_dir};
    use serde_json::json;
    use std::cell::RefCell;
    use std::sync::Arc;

    struct Bench {
        service: Service,
        root: PathBuf,
        body: Arc<Mutex<String>>,
    }

    fn bench(name: &str, state_file: Option<&str>) -> Bench {
        let root = temp_dir(&format!("service-{name}"));
        let (state_dir, inbox_dir) = (root.join("jarvis"), root.join("inbox"));
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&inbox_dir).unwrap();
        if let Some(text) = state_file {
            std::fs::write(state_dir.join("tasks.json"), text).unwrap();
        }
        let body = Arc::new(Mutex::new("[]".to_string()));
        fake_inbox(&inbox_dir, body.clone());
        let cfg = TasksConfig {
            glossary_file: state_dir.join("glossary.md"),
            prompts_dir: root.join("prompts"),
            links_file: state_dir.join("links.md"),
            handoff_dir: root.join("handoff"),
            manual_file: root.join("manual.md"),
            state_dir,
            inbox_state_dir: inbox_dir,
            judge_batch_size: 2,
            ..Default::default()
        };
        Bench { service: Service::new(cfg), root, body }
    }

    fn fresh_ts() -> String {
        format!("{}.000100", now_ts() as i64 - 60)
    }

    fn chat(id: &str, kind: &str, body: &str) -> serde_json::Value {
        json!({"id": id, "source": "slack", "kind": kind, "text": body, "latest_text": body, "latest_ts": fresh_ts()})
    }

    fn no_ai(_: &str, _: &str) -> Result<String, String> {
        panic!("この試験では AI を呼ばない")
    }

    fn saved(b: &Bench) -> State {
        Store::new(b.root.join("jarvis")).load().unwrap()
    }

    #[test]
    fn poll_proposes_from_inbox_and_manual_and_saves() {
        let b = bench("poll", None);
        *b.body.lock().unwrap() = json!([{"id": "github:work:owner/repo#12:assigned", "source": "github", "kind": "assigned",
            "repo": "owner/repo", "number": 12, "title": "検索の速度を直す", "latest_ts": fresh_ts()}])
        .to_string();
        std::fs::write(b.root.join("manual.md"), "- [ ] 見積もりの返事を送る\n").unwrap();
        b.service.poll_once(&no_ai);
        let snap = b.service.snapshot();
        assert_eq!(snap.active.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), vec!["検索の速度を直す", "見積もりの返事を送る"]);
        assert!(snap.status.inbox_error.is_none() && snap.status.last_poll_at.is_some() && snap.status.read_only.is_none());
        assert_eq!(saved(&b).tasks.len(), 2);
        assert_eq!(std::fs::read_to_string(b.root.join("jarvis/glossary.md")).unwrap(), glossary::TEMPLATE);
        let id = snap.active[0].id.clone();
        assert_eq!(b.service.decide(&id, "done", Some(engine::ACTIVE)).unwrap().state, engine::DONE);
        assert_eq!(b.service.decide(&id, "done", Some(engine::ACTIVE)), Err(ServiceError::Decide(DecideError::Stale)));
        assert_eq!(saved(&b).tasks.iter().filter(|t| t.state == engine::ACTIVE).count(), 1);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn 画面から足した手動のタスクはすぐ稼働中になり_manual_mdにも残る() {
        let b = bench("add-manual", None);
        b.service.poll_once(&no_ai);
        let task = b.service.add_manual("資料を直す\n").unwrap();
        assert_eq!((task.title.as_str(), task.state.as_str()), ("資料を直す", "active"));
        assert_eq!(std::fs::read_to_string(b.root.join("manual.md")).unwrap(), "- [ ] 資料を直す\n");
        assert!(b.service.tasks_in(&["active"]).iter().any(|t| t.id == task.id));
        assert!(b.service.add_manual("  ").is_err());
    }

    #[test]
    fn chat_is_judged_in_batches_and_done_ones_are_hidden() {
        let b = bench("judge", None);
        let ids = ["slack:example:D1:1.000101", "slack:example:D1:1.000102", "slack:example:C1:1.000103"];
        *b.body.lock().unwrap() =
            json!([chat(ids[0], "dm", "例の件どうなりました"), chat(ids[1], "dm", "雑談です"), chat(ids[2], "mention", "資料の確認をお願いします")]).to_string();
        std::fs::write(b.root.join("jarvis/glossary.md"), "| 用語 | 意味 |\n| --- | --- |\n| 例の件 | 見積もりの相談 |\n").unwrap();
        let prompts = RefCell::new(Vec::new());
        let ask = |system: &str, prompt: &str| {
            assert_eq!(system, judge::SYSTEM_PROMPT);
            prompts.borrow_mut().push(prompt.to_string());
            Ok(json!([{"id": ids[0], "is_task": true, "title": "状況を返す", "reason": "質問", "done": false},
                {"id": ids[1], "is_task": false}, {"id": ids[2], "is_task": true, "title": "資料を確認する", "done": true}])
            .to_string())
        };
        b.service.poll_once(&ask); // 3件のうち2件を判定する
        assert_eq!(prompts.borrow().len(), 1);
        assert!(prompts.borrow()[0].contains(r#""meaning":"見積もりの相談""#) && !prompts.borrow()[0].contains(ids[2]));
        let snap = b.service.snapshot();
        assert_eq!(snap.active.iter().map(|t| (t.title.as_str(), t.decided_by.as_str())).collect::<Vec<_>>(), vec![("状況を返す", "ai")]);
        assert_eq!(snap.status.judge_queue, 1);
        // 残りの1件は、待ち時間が過ぎるまで判定しない
        b.service.poll_once(&ask);
        assert_eq!(prompts.borrow().len(), 1);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn failed_judgement_is_kept_for_retry() {
        let b = bench("judge-fail", None);
        *b.body.lock().unwrap() = json!([chat("slack:example:D1:1.000101", "dm", "例の件"), chat("slack:example:D1:1.000102", "dm", "どう？")]).to_string();
        b.service.poll_once(&|_, _| Err("claude の実行に失敗しました".into()));
        let snap = b.service.snapshot();
        assert_eq!((snap.status.judge_error.as_deref(), snap.status.judge_queue), (Some("claude の実行に失敗しました"), 2));
        assert!(snap.active.is_empty());
        assert!(saved(&b).judge_queue.iter().all(|q| q.attempts == 1));
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn while_the_old_daemon_runs_the_file_is_only_read() {
        let b = bench("readonly", None);
        let state_dir = b.root.join("jarvis");
        // 以前の常駐が動いている印（生きている pid の server.json）
        std::fs::write(state_dir.join("server.json"), format!(r#"{{"port": 1, "pid": {}, "token": "x"}}"#, std::process::id())).unwrap();
        let old = r#"{"version": 1, "tasks": [{"id": "t1", "key": "backlog:PROJ-1", "state": "proposed", "title": "設定",
            "sources": [], "due": null, "reason": "担当の課題", "decided_by": "rule", "created_at": "a", "updated_at": "b"}], "judge_queue": [], "next_id": 2}"#;
        std::fs::write(state_dir.join("tasks.json"), old).unwrap();
        *b.body.lock().unwrap() = json!([chat("slack:example:C1:1.000103", "mention", "資料の確認をお願いします")]).to_string();
        b.service.poll_once(&no_ai);
        let snap = b.service.snapshot();
        assert_eq!(snap.status.read_only, Some(ReadOnly::Legacy));
        assert!(snap.active.is_empty());
        assert_eq!(saved(&b).tasks[0].state, engine::PROPOSED);
        assert_eq!(b.service.decide("t1", "approve", None), Err(ServiceError::ReadOnly));
        assert_eq!(std::fs::read_to_string(state_dir.join("tasks.json")).unwrap(), old);
        // 以前の常駐が止まると、次の回から書き手を引き継ぐ
        std::fs::remove_file(state_dir.join("server.json")).unwrap();
        b.service.poll_once(&no_ai);
        let snap = b.service.snapshot();
        assert_eq!(snap.status.read_only, None);
        assert_eq!(snap.active[0].id, "t1");
        assert_eq!(b.service.decide("t1", "done", None).unwrap().state, engine::DONE);
        assert_eq!(saved(&b).version, crate::tasks::store::STATE_VERSION);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn answered_term_goes_to_the_glossary_and_leaves_the_list() {
        let state = json!({"version": 3, "tasks": [], "judge_queue": [], "next_id": 1,
            "terms": {"zx-01": {"term": "ZX-01", "guess": "社内の案件名", "count": 2},
                "zx-01\ta社の案件": {"term": "ZX-01", "scene": "A社の案件", "guess": "A社との会議", "count": 1}}}).to_string();
        let b = bench("term", Some(&state));
        assert_eq!(b.service.snapshot().terms.len(), 2);
        assert!(matches!(b.service.answer_term("ZX-01", "", " "), Err(ServiceError::Store(_))));
        b.service.answer_term("ZX-01", "", "全社の定例").unwrap();
        // 場面なしの行に答えても、同じ用語の場面付きの行は残る
        assert_eq!(b.service.snapshot().terms.iter().map(|t| t.scene.as_str()).collect::<Vec<_>>(), vec!["A社の案件"]);
        b.service.answer_term("ZX-01", "A社の案件", "A社との週次の会議").unwrap();
        assert!(b.service.snapshot().terms.is_empty());
        let book = glossary::load(&b.root.join("jarvis/glossary.md")).unwrap();
        assert_eq!(book["zx-01"].meaning, "全社の定例");
        assert_eq!(book[&glossary::key("ZX-01", "A社の案件")].meaning, "A社との週次の会議");
        // 次の取得でも、答えた用語は一覧に戻らない
        b.service.poll_once(&no_ai);
        assert!(b.service.snapshot().terms.is_empty());
    }

    #[test]
    fn second_instance_only_reads_until_the_first_one_exits() {
        let b = bench("second", None);
        let writer = b.root.join("jarvis").join(WRITER_FILE);
        assert_eq!(std::fs::read_to_string(&writer).unwrap(), std::process::id().to_string());
        // 先に起動した別のプロセスが書き手になっている（親のプロセスは生きている）
        std::fs::write(&writer, unsafe { libc::getppid() }.to_string()).unwrap();
        *b.body.lock().unwrap() = json!([{"id": "backlog:x:PROJ-1", "source": "backlog", "kind": "assigned", "issue_key": "PROJ-1", "title": "設定"}]).to_string();
        b.service.poll_once(&no_ai);
        assert_eq!(b.service.snapshot().status.read_only, Some(ReadOnly::OtherInstance));
        assert!(!b.root.join("jarvis/tasks.json").exists());
        // 書き手が終わると（生きていない pid）、次の回から引き継ぐ
        std::fs::write(&writer, "2147483646").unwrap();
        b.service.poll_once(&no_ai);
        assert_eq!(b.service.snapshot().status.read_only, None);
        assert_eq!(saved(&b).tasks.len(), 1);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn broken_state_file_stops_writing_until_it_is_readable() {
        let b = bench("broken", Some("{ 壊れた"));
        b.service.poll_once(&no_ai);
        let snap = b.service.snapshot();
        assert!(snap.status.store_error.is_some() && snap.active.is_empty());
        assert!(matches!(b.service.decide("t1", "approve", None), Err(ServiceError::Store(_))));
        assert_eq!(std::fs::read_to_string(b.root.join("jarvis/tasks.json")).unwrap(), "{ 壊れた");
        std::fs::write(b.root.join("jarvis/tasks.json"), r#"{"tasks": []}"#).unwrap();
        b.service.poll_once(&no_ai);
        assert!(b.service.snapshot().status.store_error.is_none());
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn stopped_inbox_keeps_tasks_and_reports_the_error() {
        let b = bench("inbox-down", None);
        *b.body.lock().unwrap() = json!([{"id": "backlog:x:PROJ-1", "source": "backlog", "kind": "assigned", "issue_key": "PROJ-1", "title": "設定"}]).to_string();
        b.service.poll_once(&no_ai);
        std::fs::remove_file(b.root.join("inbox/server.json")).unwrap();
        b.service.poll_once(&no_ai);
        let snap = b.service.snapshot();
        assert!(snap.status.inbox_error.as_deref().unwrap().contains("常駐が止まっています"));
        assert_eq!(snap.active.len(), 1);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn migration_saves_the_new_version_even_without_changed_tasks() {
        let b = bench("migration-version", Some(r#"{"version":3,"tasks":[]}"#));
        assert_eq!(saved(&b).version, crate::tasks::store::STATE_VERSION);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn manual_links_are_live_in_snapshots_and_never_saved_in_state() {
        let b = bench("manual-links", None);
        let path = b.root.join("jarvis/links.md");
        assert!(b.service.snapshot().status.links_error.is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), links::TEMPLATE);
        *b.body.lock().unwrap() =
            json!([{"id": "backlog:x:PROJ-1", "source": "backlog", "kind": "assigned", "issue_key": "PROJ-1", "title": "設定", "permalink": "https://example.com/view/PROJ-1"}])
                .to_string();
        b.service.poll_once(&no_ai);
        let auto = b.service.snapshot().active[0].links.clone();
        std::fs::write(
            &path,
            "## backlog:PROJ-1\n- [課題の資料](https://example.com/view/PROJ-1)\n- [資料](https://example.com/doc)\n## backlog:PROJ-2\n- https://example.com/other\n",
        )
        .unwrap();
        let snap = b.service.snapshot();
        assert_eq!(snap.active[0].links.len(), 2);
        assert_eq!((&*snap.active[0].links[0].label, &*snap.active[0].links[0].kind), ("課題の資料", "manual"));
        b.service.poll_once(&no_ai);
        assert_eq!(saved(&b).tasks[0].links, auto);
        let stored = std::fs::read_to_string(b.root.join("jarvis/tasks.json")).unwrap();
        assert!(!stored.contains("https://example.com/doc") && !stored.contains("課題の資料"));
        // 表示のみでもリンク用のファイルを読み直す。
        std::fs::write(b.root.join("jarvis/writer.pid"), unsafe { libc::getppid() }.to_string()).unwrap();
        b.service.poll_once(&no_ai);
        assert_eq!(b.service.snapshot().active[0].links.len(), 2);
        std::fs::write(&path, "## backlog:PROJ-1\n").unwrap();
        assert_eq!(b.service.snapshot().active[0].links, auto);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let snap = b.service.snapshot();
        assert!(snap.status.links_error.is_some());
        assert_eq!(snap.active[0].links, auto);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn 本人名は判定ごとに全サービスから重複を除き整列して読み込む() {
        let b = bench("self-names", None);
        let path = b.service.cfg.inbox_state_dir.join("self_names.json");
        let batch = [crate::tasks::rules::tests::item(chat("slack:test_account_01:C1:1", "mention", "確認をお願いします"))];
        let check = |expected: Option<serde_json::Value>| {
            b.service.judge(&batch, &|_, prompt| {
                let input: serde_json::Value = serde_json::from_str(prompt.split_once('\n').unwrap().1).unwrap();
                assert_eq!(input.get("me"), expected.as_ref());
                Ok("[]".into())
            });
            assert!(b.service.snapshot().status.judge_error.is_none());
        };
        check(None);
        std::fs::write(&path, json!({"slack": {"test_account_01": ["test_user_03", "test_user_01"],
            "test_account_02": ["test_user_01"]}, "github": {"test_account_03": ["test_user_02", "test_user_03"]},
            "chatwork": {"test_account_04": []}}).to_string()).unwrap();
        check(Some(json!(["test_user_01", "test_user_02", "test_user_03"])));
        std::fs::write(&path, json!({"github": {"test_account_01": ["test_user_04"]}}).to_string()).unwrap();
        check(Some(json!(["test_user_04"])));
        std::fs::write(&path, "{ 不正な形式").unwrap();
        check(None);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        check(None);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    #[test]
    fn 稼働中と完了の候補を同じ一覧に期限順で表示する() {
        let state = json!({"version": crate::tasks::store::STATE_VERSION, "tasks": [
            {"id": "t1", "key": "manual:1", "title": "確認する", "state": "active", "due": "2026-12-05"},
            {"id": "t2", "key": "manual:2", "title": "返答する", "state": "done_suggested", "due": "2026-12-04"},
            {"id": "t4", "key": "manual:4", "title": "完了", "state": "done"},
            {"id": "t5", "key": "manual:5", "title": "除外", "state": "dismissed"}
        ]}).to_string();
        let b = bench("unified-snapshot", Some(&state));
        let snap = b.service.snapshot();
        assert_eq!(snap.active.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec!["t2", "t1"]);
        b.service.decide("t2", "dismiss", Some(engine::DONE_SUGGESTED)).unwrap();
        assert_eq!(b.service.snapshot().active[0].state, engine::ACTIVE);
        b.service.decide("t1", "dismiss", Some(engine::ACTIVE)).unwrap();
        assert_eq!(b.service.snapshot().active.len(), 1);
        let _ = std::fs::remove_dir_all(&b.root);
    }

    /// 手元の受け口を実際に読み、空の状態へ反映した件数を見る。状態ファイルは一時の場所に書き、AI は呼ばない。
    /// `cargo test real_inbox -- --ignored --nocapture` で回す。
    #[test]
    #[ignore]
    fn real_inbox_dry_run() {
        let root = temp_dir("service-real");
        let cfg = TasksConfig { state_dir: root.join("jarvis"), handoff_dir: root.join("handoff"), judge_enabled: false, ..Default::default() };
        let service = Service::new(cfg);
        service.poll_once(&no_ai);
        let snap = service.snapshot();
        println!("active={} queue={} status={:?}", snap.active.len(), snap.status.judge_queue, snap.status);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 見本の文を本物の claude に判定させる。`cargo test real_claude -- --ignored --nocapture` で回す。
    #[test]
    #[ignore]
    fn real_claude_judges_samples() {
        let b = bench("real-claude", None);
        let ids = ["slack:example:C1:1.000101", "slack:example:D1:1.000102"];
        let mut done = chat(ids[0], "mention", "@test_user_02 見積もりの資料の確認をお願いします");
        done["latest_text"] = json!("確認しました。問題ありませんでした");
        *b.body.lock().unwrap() = json!([done, chat(ids[1], "dm", "来週の打ち合わせの日程を教えてもらえますか")]).to_string();
        b.service.poll_once(&ask_claude("haiku", 120));
        let snap = b.service.snapshot();
        println!("judge_error={:?} active={:?}", snap.status.judge_error, snap.active.iter().map(|t| (&t.title, &t.reason)).collect::<Vec<_>>());
        let all = saved(&b);
        println!("all={:?}", all.tasks.iter().map(|t| (&t.state, &t.title, &t.reason)).collect::<Vec<_>>());
        assert!(snap.status.judge_error.is_none());
        assert_eq!(all.tasks.iter().filter(|t| t.state == engine::DISMISSED && t.reason == engine::DONE_INFERRED_REASON).count(), 1);
        assert_eq!(snap.active.len(), 1);
        let _ = std::fs::remove_dir_all(&b.root);
    }
}
