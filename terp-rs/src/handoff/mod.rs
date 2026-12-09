// 引き継ぎ資料（会話を切り替えても作業を続けるための、作業ごとの資料）の形と置き場所。画面を知らない。
// 資料は1件1ファイルの JSON で持ち、会話の AI は cli.rs の命令で読み書きする。タスクの画面も同じ型で読む。
// 採らなかった案: 資料を Markdown のまま持ち、画面が読み取る。資料の書き方を変えるたびに、読み取る側も直す必要があったため。
pub mod cli;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const STATUSES: [&str; 3] = ["作業中", "待ち", "完了"];
pub const MODES: [&str; 2] = ["form", "prompt"];
pub const ARCHIVE: &str = "archive";
const EXT: &str = "json";

/// 残りの作業の1件。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    /// 資料の中で変わらない番号。消しても詰めない
    pub id: u32,
    pub text: String,
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
}

/// 経緯の1件（節目ごとの追記）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub at: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Doc {
    pub version: u32,
    pub project: String,
    pub group: String,
    pub task: String,
    pub title: String,
    pub keys: Vec<String>,
    pub repos: Vec<String>,
    pub branches: Vec<String>,
    /// つながる Jarvis のタスクの番号（課題キーの無いタスクをつなぐとき）
    pub tasks: Vec<u64>,
    pub status: String,
    /// 作業の進め方。form（フォーム）か prompt（プロンプト）。空はフォームとみなす
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    pub created: String,
    pub updated: String,
    /// 目標（1行）
    pub goal: String,
    /// 正本の場所（課題・依頼の文書・会話の合意）
    pub sources: Vec<String>,
    pub decisions: Vec<String>,
    pub rejected: Vec<String>,
    pub remaining: Vec<Item>,
    /// 次に付ける残りの作業の番号。消した番号を使い回さないために持つ
    pub next_item: u32,
    /// 残りの作業を止めている条件
    pub waiting: Vec<String>,
    pub touched: Vec<String>,
    /// この作業に限る指摘
    pub notes: Vec<String>,
    pub related: Vec<String>,
    pub log: Vec<Entry>,
}

impl Default for Doc {
    fn default() -> Self {
        Doc {
            version: 1,
            project: String::new(),
            group: String::new(),
            task: String::new(),
            title: String::new(),
            keys: Vec::new(),
            repos: Vec::new(),
            branches: Vec::new(),
            tasks: Vec::new(),
            status: STATUSES[0].into(),
            mode: String::new(),
            created: String::new(),
            updated: String::new(),
            goal: String::new(),
            sources: Vec::new(),
            decisions: Vec::new(),
            rejected: Vec::new(),
            remaining: Vec::new(),
            next_item: 1,
            waiting: Vec::new(),
            touched: Vec::new(),
            notes: Vec::new(),
            related: Vec::new(),
            log: Vec::new(),
        }
    }
}

impl Doc {
    /// 残りの作業を足し、付けた番号を返す。
    pub fn add_remaining(&mut self, text: String) -> u32 {
        let id = self.next_item.max(self.remaining.iter().map(|i| i.id).max().unwrap_or(0) + 1);
        self.next_item = id + 1;
        self.remaining.push(Item { id, text, done: false, done_at: None });
        id
    }

    pub fn open_remaining(&self) -> impl Iterator<Item = &Item> {
        self.remaining.iter().filter(|i| !i.done)
    }
}

/// 一覧に並べる1件。
#[derive(Debug, Clone)]
pub struct Found {
    /// <案件>/[<まとまり>/]<開始日>-<作業>
    pub name: String,
    pub path: PathBuf,
    pub doc: Option<Doc>,
    pub mtime: u64,
    pub archived: bool,
}

impl Found {
    pub fn status(&self) -> &str {
        self.doc.as_ref().map(|d| d.status.as_str()).unwrap_or("読めない")
    }

    pub fn title(&self) -> &str {
        self.doc.as_ref().map(|d| d.title.as_str()).unwrap_or("題名なし")
    }
}

/// 資料の置き場所。HANDOFF_ROOT で差し替えられる（試験と、別の置き場所で試すとき）。
pub fn root() -> PathBuf {
    std::env::var_os("HANDOFF_ROOT").map(PathBuf::from).unwrap_or_else(|| crate::config::home_dir().join(".local/state/handoff"))
}

pub fn now_stamp() -> String {
    local_stamp(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0), "%Y-%m-%d %H:%M")
}

/// 秒を手元の時刻の文字に直す。書式は %Y・%m・%d・%H・%M だけを置き換える。
pub fn local_stamp(secs: u64, format: &str) -> String {
    let t = secs as libc::time_t;
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format
        .replace("%Y", &format!("{:04}", tm.tm_year + 1900))
        .replace("%m", &format!("{:02}", tm.tm_mon + 1))
        .replace("%d", &format!("{:02}", tm.tm_mday))
        .replace("%H", &format!("{:02}", tm.tm_hour))
        .replace("%M", &format!("{:02}", tm.tm_min))
}

pub fn load(path: &Path) -> Result<Doc, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("資料を読めません（{}）: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("資料の JSON が壊れています（{}）: {e}", path.display()))
}

/// 書きかけを読まれないよう、別名で書いてから置き換える。
pub fn save(path: &Path, doc: &Doc) -> Result<(), String> {
    let body = serde_json::to_string_pretty(doc).map_err(|e| e.to_string())? + "\n";
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| format!("資料を書けません（{}）: {e}", path.display()))
}

fn mtime_of(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).map(|r| r.filter_map(|e| e.ok().map(|e| e.path())).collect()).unwrap_or_default();
    v.sort();
    v
}

fn hidden(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_none_or(|n| n.starts_with('.'))
}

/// 資料を集める。archived が true なら保管済みだけ、false なら保管済みを除く。
/// 並びは <案件>/<資料> と <案件>/<まとまり>/<資料>。保管済みは <案件>/archive/ の下に同じ並びで置く。
pub fn scan(root: &Path, archived: bool) -> Vec<Found> {
    let mut found = Vec::new();
    for project in sorted_entries(root).into_iter().filter(|p| p.is_dir() && !hidden(p)) {
        let pname = project.file_name().unwrap().to_string_lossy().to_string();
        let base = if archived { project.join(ARCHIVE) } else { project.clone() };
        collect(&base, &[pname.as_str()], archived, &mut found, 0);
    }
    found
}

fn collect(dir: &Path, prefix: &[&str], archived: bool, out: &mut Vec<Found>, depth: usize) {
    for path in sorted_entries(dir) {
        if hidden(&path) {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            if depth == 0 && name != ARCHIVE {
                let mut next = prefix.to_vec();
                next.push(&name);
                collect(&path, &next, archived, out, 1);
            }
            continue;
        }
        let Some(stem) = name.strip_suffix(&format!(".{EXT}")) else { continue };
        let mut parts = prefix.to_vec();
        parts.push(stem);
        out.push(Found { name: parts.join("/"), doc: load(&path).ok(), mtime: mtime_of(&path), path, archived });
    }
}

/// 作業の名前（開始日を除いた部分）。
pub fn task_of(stem: &str) -> &str {
    let b = stem.as_bytes();
    let dated = b.len() > 11 && b[4] == b'-' && b[7] == b'-' && b[10] == b'-' && stem[..4].bytes().chain(stem[5..7].bytes()).chain(stem[8..10].bytes()).all(|c| c.is_ascii_digit());
    if dated { &stem[11..] } else { stem }
}

/// 名前（<案件>/<作業> か <案件>/<まとまり>/<作業>。開始日は省いてよい）から、保管済みでない資料を探す。
pub fn resolve(root: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim().trim_matches('/').trim_end_matches(".json").trim_end_matches(".md");
    let parts: Vec<&str> = name.split('/').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty() || *p == "." || *p == ".." || *p == ARCHIVE) {
        return Err(format!("名前は <案件>/<作業> か <案件>/<まとまり>/<作業> で指定してください: {name}"));
    }
    let dir = parts[..parts.len() - 1].iter().fold(root.to_path_buf(), |p, s| p.join(s));
    let last = parts[parts.len() - 1];
    let exact = dir.join(format!("{last}.{EXT}"));
    if exact.is_file() {
        return Ok(exact);
    }
    let same: Vec<PathBuf> = sorted_entries(&dir)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == EXT) && p.file_stem().is_some_and(|s| task_of(&s.to_string_lossy()) == last))
        .collect();
    match same.len() {
        0 => Err(format!("資料が見つかりません: {name}")),
        1 => Ok(same.into_iter().next().unwrap()),
        _ => Err(format!(
            "名前が1つに決まりません。開始日を付けて指定してください: {}",
            same.iter().filter_map(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).collect::<Vec<_>>().join("、")
        )),
    }
}

/// 案件の台帳（<置き場所>/projects.md の表）の1行。
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub name: String,
    pub label: String,
    pub patterns: Vec<String>,
}

pub fn is_slug(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub fn load_registry(root: &Path) -> Vec<Project> {
    let Ok(text) = std::fs::read_to_string(root.join("projects.md")) else { return Vec::new() };
    text.lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.trim().trim_matches('|').split('|').map(str::trim).collect();
            (cells.len() == 3 && is_slug(cells[0])).then(|| Project {
                name: cells[0].into(),
                label: cells[1].into(),
                patterns: cells[2].split(',').map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect(),
            })
        })
        .collect()
}

/// `*` だけを使う型の照合。
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else { return false };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else { return false };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

pub fn project_of(repo: Option<&str>, registry: &[Project]) -> Option<String> {
    let repo = repo?;
    registry.iter().find(|p| p.patterns.iter().any(|pat| glob(pat, repo))).map(|p| p.name.clone())
}

/// cwd を含むリポジトリの名前。worktree なら元のリポジトリの名前を返す。
pub fn repo_of(cwd: &Path) -> Option<String> {
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        let dotgit = dir.join(".git");
        if dotgit.is_dir() {
            return dir.file_name().map(|n| n.to_string_lossy().to_string());
        }
        if dotgit.is_file() {
            // worktree の .git は「gitdir: <元のリポジトリ>/.git/worktrees/<名前>」を指す
            let target = std::fs::read_to_string(&dotgit).unwrap_or_default();
            let target = target.split_once("gitdir:").map(|(_, t)| t.trim().to_string()).unwrap_or_default();
            if let Some((head, _)) = target.split_once("/.git/") {
                return Path::new(head).file_name().map(|n| n.to_string_lossy().to_string());
            }
            return dir.file_name().map(|n| n.to_string_lossy().to_string());
        }
        cur = dir.parent();
    }
    None
}

/// 今のリポジトリを触る資料、同じ案件の資料、その他の順に、更新の新しい順で並べる。関わりの強さも返す。
pub fn ranked(found: Vec<Found>, repo: Option<&str>, project: Option<&str>) -> Vec<(Found, u8)> {
    let mut v: Vec<(Found, u8)> = found
        .into_iter()
        .map(|f| {
            let in_repo = repo.is_some_and(|r| f.doc.as_ref().is_some_and(|d| d.repos.iter().any(|x| x == r)));
            let in_project = project.is_some_and(|p| f.name.split('/').next() == Some(p));
            let rel = if in_repo { 2 } else if in_project { 1 } else { 0 };
            (f, rel)
        })
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.mtime.cmp(&a.0.mtime)));
    v
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("terp-handoff-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn put(root: &Path, rel: &str, doc: &Doc) -> PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        save(&path, doc).unwrap();
        path
    }

    #[test]
    fn scan_separates_archived_and_reads_groups() {
        let root = temp_root("scan");
        let doc = Doc { title: "作業".into(), ..Doc::default() };
        put(&root, "proj-a/2026-12-01-one.json", &doc);
        put(&root, "proj-a/big/2026-12-02-two.json", &doc);
        put(&root, "proj-a/archive/2026-11-01-old.json", &doc);
        std::fs::write(root.join("proj-a/2026-12-03-broken.json"), "{").unwrap();
        std::fs::write(root.join("projects.md"), "# 台帳\n").unwrap();
        let names: Vec<String> = scan(&root, false).into_iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["proj-a/2026-12-01-one", "proj-a/2026-12-03-broken", "proj-a/big/2026-12-02-two"]);
        let archived = scan(&root, true);
        assert_eq!(archived.len(), 1);
        assert!(archived[0].archived && archived[0].name == "proj-a/2026-11-01-old");
        assert!(scan(&root, false)[1].doc.is_none(), "壊れた資料も一覧に出し、読めないと示す");
    }

    #[test]
    fn resolve_accepts_names_without_the_start_date() {
        let root = temp_root("resolve");
        let doc = Doc::default();
        let a = put(&root, "proj-a/2026-12-01-one.json", &doc);
        assert_eq!(resolve(&root, "proj-a/one").unwrap(), a);
        assert_eq!(resolve(&root, "proj-a/2026-12-01-one").unwrap(), a);
        put(&root, "proj-a/2026-12-05-one.json", &doc);
        assert!(resolve(&root, "proj-a/one").unwrap_err().contains("1つに決まりません"));
        assert!(resolve(&root, "proj-a/none").unwrap_err().contains("見つかりません"));
        assert!(resolve(&root, "proj-a/archive/x").is_err());
        assert!(resolve(&root, "one").is_err());
    }

    #[test]
    fn task_name_drops_only_a_real_date() {
        assert_eq!(task_of("2026-12-07-jarvis-self-improve"), "jarvis-self-improve");
        assert_eq!(task_of("no12"), "no12");
        assert_eq!(task_of("abcd-ef-gh-x"), "abcd-ef-gh-x");
    }

    #[test]
    fn registry_and_globs_decide_the_project() {
        let root = temp_root("registry");
        std::fs::write(root.join("projects.md"), "| 案件 | 呼び名 | リポジトリ |\n| --- | --- | --- |\n| proj-a | 案件A | proj-a-*, tool |\n").unwrap();
        let reg = load_registry(&root);
        assert_eq!(reg.len(), 1);
        assert_eq!(project_of(Some("proj-a-api"), &reg).as_deref(), Some("proj-a"));
        assert_eq!(project_of(Some("tool"), &reg).as_deref(), Some("proj-a"));
        assert_eq!(project_of(Some("other"), &reg), None);
        assert!(glob("*-cz", "sample-cz") && !glob("a*b", "ac"));
    }

    #[test]
    fn ranking_puts_this_repo_then_this_project_first() {
        let mk = |name: &str, repos: &[&str], mtime: u64| Found {
            name: name.into(),
            path: PathBuf::new(),
            doc: Some(Doc { repos: repos.iter().map(|s| s.to_string()).collect(), ..Doc::default() }),
            mtime,
            archived: false,
        };
        let v = ranked(vec![mk("x/new", &[], 9), mk("p/mid", &[], 5), mk("x/repo", &["r"], 1)], Some("r"), Some("p"));
        let names: Vec<&str> = v.iter().map(|(f, _)| f.name.as_str()).collect();
        assert_eq!(names, vec!["x/repo", "p/mid", "x/new"]);
    }

    #[test]
    fn remaining_ids_never_shift() {
        let mut doc = Doc::default();
        assert_eq!(doc.add_remaining("一".into()), 1);
        assert_eq!(doc.add_remaining("二".into()), 2);
        doc.remaining.retain(|i| i.id != 1);
        assert_eq!(doc.add_remaining("三".into()), 3);
        doc.remaining.retain(|i| i.id != 3);
        assert_eq!(doc.add_remaining("四".into()), 4, "最後の番号を消しても使い回さない");
    }

    #[test]
    fn old_fields_are_filled_with_defaults() {
        let doc: Doc = serde_json::from_str(r#"{"title":"題名"}"#).unwrap();
        assert_eq!(doc.status, "作業中");
        assert_eq!(doc.version, 1);
    }
}
