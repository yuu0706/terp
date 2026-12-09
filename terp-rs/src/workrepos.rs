// タスクから作業を始めるときの、リポジトリの一覧と候補の探索。画面を知らない。
// 一覧はフォームのプルダウンとリポジトリの選択に、候補はリポジトリの選択に使う。
// 採らなかった案: git の命令を呼んでブランチとリモートを読む。60 本ほどのリポジトリを押すたびに読むと遅いため、.git の中のファイルを直接読む。
use crate::handoff::{Doc, Project};
use crate::tasks::store::Task;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 一覧の1件。
#[derive(Debug, Clone, PartialEq)]
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
    /// リモートの「持ち主/名前」。無ければ空
    pub remote: String,
}

/// 候補の1件。
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub repo: Repo,
    pub reasons: Vec<String>,
    /// AI の推測で見つけたもの
    pub guessed: bool,
}

/// 設定のフォルダの書き方（~ を含む）を実際の場所にする。
pub fn expand(root: &str) -> PathBuf {
    match root.strip_prefix("~/") {
        Some(rest) => crate::config::home_dir().join(rest),
        None if root == "~" => crate::config::home_dir(),
        None => PathBuf::from(root),
    }
}

/// .git/config の origin の URL から「持ち主/名前」を取り出す。
fn remote_of(git_dir: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(git_dir.join("config")) else { return String::new() };
    let mut in_origin = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
        } else if in_origin && let Some(url) = line.strip_prefix("url").map(|r| r.trim_start().trim_start_matches('=').trim()) {
            return slug(url);
        }
    }
    String::new()
}

/// URL（https・ssh）の末尾の「持ち主/名前」。
pub fn slug(url: &str) -> String {
    let url = url.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = url.rsplit(['/', ':']).take(2).collect();
    match parts.as_slice() {
        [name, owner] if !name.is_empty() && !owner.is_empty() => format!("{owner}/{name}"),
        _ => String::new(),
    }
}

/// フォルダの下の git のリポジトリを一覧にする。.git がファイル（worktree）のものは数えない。
/// 同じリモートを指すフォルダが複数あれば、フォルダ名がリモートの名前と同じものを残し、無ければ名前の短いものを残す。
pub fn catalog(roots: &[PathBuf]) -> Vec<Repo> {
    let mut found: Vec<Repo> = Vec::new();
    for root in roots {
        let Ok(read) = std::fs::read_dir(root) else { continue };
        for entry in read.filter_map(|e| e.ok()) {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || !path.join(".git").is_dir() {
                continue;
            }
            found.push(Repo { remote: remote_of(&path.join(".git")), name, path });
        }
    }
    let mut by_remote: BTreeMap<String, Vec<Repo>> = BTreeMap::new();
    let mut out = Vec::new();
    for repo in found {
        if repo.remote.is_empty() {
            out.push(repo);
        } else {
            by_remote.entry(repo.remote.to_lowercase()).or_default().push(repo);
        }
    }
    for (remote, mut group) in by_remote {
        let tail = remote.rsplit('/').next().unwrap_or_default().to_string();
        group.sort_by_key(|r| (r.name.to_lowercase() != tail, r.name.len(), r.name.clone()));
        out.push(group.remove(0));
    }
    out.sort_by_key(|r| r.name.to_lowercase());
    out
}

/// ローカルのブランチの名前。refs/heads の下と packed-refs を読む。
pub fn branches(repo: &Path) -> Vec<String> {
    let git = repo.join(".git");
    let mut names = Vec::new();
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        let Ok(read) = std::fs::read_dir(dir) else { return };
        for e in read.filter_map(|e| e.ok()) {
            let name = format!("{prefix}{}", e.file_name().to_string_lossy());
            if e.path().is_dir() {
                walk(&e.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }
    walk(&git.join("refs/heads"), "", &mut names);
    if let Ok(text) = std::fs::read_to_string(git.join("packed-refs")) {
        names.extend(text.lines().filter_map(|l| l.split_once(" refs/heads/").map(|(_, b)| b.to_string())));
    }
    names.sort();
    names.dedup();
    names
}

/// 課題キー（Backlog の PROJ-123 など）。GitHub の課題・PR のタスクは None。
fn backlog_key(task: &Task) -> Option<&str> {
    task.key.strip_prefix("backlog:")
}

/// GitHub の課題・PR のタスクの「持ち主/名前」。
fn github_repo(task: &Task) -> Option<String> {
    let rest = task.key.strip_prefix("github:")?;
    rest.split_once('#').map(|(r, _)| r.to_lowercase())
}

/// 件名・リンクの文に、リポジトリ名が語として出てくるか。
fn mentions(text: &str, name: &str) -> bool {
    let lower = text.to_lowercase();
    let name = name.to_lowercase();
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.';
    lower.match_indices(&name).any(|(i, _)| {
        let before = lower[..i].chars().next_back();
        let after = lower[i + name.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// 台帳の案件のリポジトリを候補に足す上限。これを超える案件は、ほかの情報源で見つけた候補に理由を添えるのみとする
pub const LEDGER_LIMIT: usize = 5;

/// 規則で候補を集める。並びは理由の多い順、同じなら名前の順。
pub fn candidates(task: &Task, doc: Option<&Doc>, catalog: &[Repo], registry: &[Project]) -> Vec<Candidate> {
    let mut found: BTreeMap<String, Candidate> = BTreeMap::new();
    fn put(found: &mut BTreeMap<String, Candidate>, repo: &Repo, reason: String) {
        let c = found.entry(repo.name.clone()).or_insert_with(|| Candidate { repo: repo.clone(), reasons: Vec::new(), guessed: false });
        if !c.reasons.contains(&reason) {
            c.reasons.push(reason);
        }
    }
    let key = backlog_key(task);
    for repo in catalog {
        if doc.is_some_and(|d| d.repos.iter().any(|r| r.eq_ignore_ascii_case(&repo.name))) {
            put(&mut found, repo, "引き継ぎ資料に作業したリポジトリとして記録あり".into());
        }
        let names = if doc.is_some_and(|d| !d.branches.is_empty()) || key.is_some() { branches(&repo.path) } else { Vec::new() };
        if let Some(doc) = doc {
            for b in doc.branches.iter().filter(|b| names.contains(b) && b.as_str() != "main" && b.as_str() != "master") {
                put(&mut found, repo, format!("引き継ぎ資料のブランチ {b} あり"));
            }
        }
        if let Some(key) = key {
            let lower = key.to_lowercase();
            if let Some(b) = names.iter().find(|b| b.to_lowercase().contains(&lower)) {
                put(&mut found, repo, format!("課題キー {key} を含むブランチ {b} あり"));
            }
        }
        if github_repo(task).is_some_and(|r| r == repo.remote.to_lowercase() || r.rsplit('/').next() == Some(&repo.name.to_lowercase())) {
            put(&mut found, repo, "GitHub の課題・PR のリポジトリ".into());
        }
        let mut texts: Vec<&str> = vec![task.title.as_str()];
        texts.extend(task.links.iter().map(|l| l.url.as_str()));
        texts.extend(task.sources.iter().filter_map(|s| s.url.as_deref()));
        if texts.iter().any(|t| mentions(t, &repo.name)) {
            put(&mut found, repo, "件名・リンクにリポジトリ名の記載あり".into());
        }
    }
    // 台帳: 案件のリポジトリの型に合うもの。多すぎる案件は、見つけた候補に理由を添えるのみにする
    if let Some(project) = doc.and_then(|d| registry.iter().find(|p| p.name == d.project)) {
        let hits: Vec<&Repo> = catalog.iter().filter(|r| project.patterns.iter().any(|pat| crate::handoff::glob(pat, &r.name))).collect();
        let label = if project.label.is_empty() { project.name.clone() } else { project.label.clone() };
        for repo in hits.iter().copied() {
            if hits.len() <= LEDGER_LIMIT || found.contains_key(&repo.name) {
                put(&mut found, repo, format!("案件 {label} のリポジトリ"));
            }
        }
    }
    let mut out: Vec<Candidate> = found.into_values().collect();
    out.sort_by(|a, b| b.reasons.len().cmp(&a.reasons.len()).then_with(|| a.repo.name.cmp(&b.repo.name)));
    out
}

pub const GUESS_PROMPT: &str = "あなたは、作業のタスクから、その作業で触るリポジトリを推す係です。
入力のタスク（件名・リンク）と、手元のリポジトリの一覧を読み、作業で読み書きしそうなリポジトリを最大3つ選びます。
一覧に無い名前は出しません。根拠の薄いものは出しません。選べなければ空の並びを返します。
出力は JSON のみとし、説明の文を付けません。形: [{\"repo\": \"<一覧の名前>\", \"reason\": \"<選んだ理由を30字以内で>\"}]";

/// AI に渡す文。
pub fn guess_input(task: &Task, catalog: &[Repo]) -> String {
    let mut s = format!("タスク: {}\n", task.title);
    for l in &task.links {
        s.push_str(&format!("リンク: {} {}\n", l.label, l.url));
    }
    s.push_str("\nリポジトリの一覧:\n");
    for r in catalog {
        s.push_str(&format!("- {}{}\n", r.name, if r.remote.is_empty() { String::new() } else { format!("（{}）", r.remote) }));
    }
    s
}

/// AI の返答を読み、一覧にあるものだけを推測の候補にする。規則で見つけたものは外す。
pub fn parse_guess(body: &str, catalog: &[Repo], known: &[Candidate]) -> Vec<Candidate> {
    let start = body.find('[');
    let end = body.rfind(']');
    let Some(list) = start.zip(end).filter(|(s, e)| s < e).and_then(|(s, e)| serde_json::from_str::<Vec<serde_json::Value>>(&body[s..=e]).ok()) else {
        return Vec::new();
    };
    let mut out: Vec<Candidate> = Vec::new();
    for v in list {
        let name = v.get("repo").and_then(|x| x.as_str()).unwrap_or_default();
        let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or_default().trim();
        let Some(repo) = catalog.iter().find(|r| r.name.eq_ignore_ascii_case(name)) else { continue };
        if known.iter().chain(out.iter()).any(|c| c.repo.name == repo.name) {
            continue;
        }
        let reason = if reason.is_empty() { "AI の推測".to_string() } else { format!("AI の推測: {reason}") };
        out.push(Candidate { repo: repo.clone(), reasons: vec![reason], guessed: true });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::store::Link;

    fn git_repo(root: &Path, name: &str, url: &str, branches: &[&str]) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(path.join(".git/refs/heads/feature")).unwrap();
        std::fs::write(path.join(".git/config"), format!("[core]\n\tbare = false\n[remote \"origin\"]\n\turl = {url}\n")).unwrap();
        for b in branches {
            let file = path.join(".git/refs/heads").join(b);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "0000\n").unwrap();
        }
        path
    }

    fn task(key: &str, title: &str) -> Task {
        serde_json::from_value(serde_json::json!({"id": "t1", "key": key, "state": "active", "title": title})).unwrap()
    }

    // 試験は並んで動くため、試験ごとに別のフォルダを使う（同じ名前だと互いに消し合う）
    fn sample_root(test: &str) -> PathBuf {
        let root = crate::tasks::inbox::tests::temp_dir(&format!("workrepos-{test}"));
        git_repo(&root, "sample-api", "git@github.com:example-org/sample-api.git", &["main", "feature/PROJ-12"]);
        git_repo(&root, "sample-api-12", "https://github.com/example-org/sample-api.git", &["feature/PROJ-12"]);
        git_repo(&root, "sample-web", "https://github.com/example-org/sample-web", &["main"]);
        git_repo(&root, "tool", "https://github.com/test_user_01/tool.git", &["main"]);
        // worktree（.git がファイル）は数えない
        std::fs::create_dir_all(root.join("wt")).unwrap();
        std::fs::write(root.join("wt/.git"), "gitdir: /x\n").unwrap();
        root
    }

    #[test]
    fn 同じリモートの写しは名前がリモートと同じものだけを残す() {
        let root = sample_root("s1");
        let list = catalog(&[root.clone()]);
        let names: Vec<&str> = list.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["sample-api", "sample-web", "tool"]);
        assert_eq!(list[0].remote, "example-org/sample-api");
        assert_eq!(slug("https://github.com/example-org/sample-web/"), "example-org/sample-web");
    }

    #[test]
    fn 情報源ごとに理由が付き_理由の多い順に並ぶ() {
        let root = sample_root("s2");
        let list = catalog(&[root]);
        let mut t = task("backlog:PROJ-12", "sample-web の画面を直す");
        t.links.push(Link { url: "https://github.com/example-org/tool/pull/3".into(), label: "PR".into(), kind: "pr".into() });
        let doc = Doc { project: "proj".into(), repos: vec!["sample-api".into()], ..Default::default() };
        let registry = vec![Project { name: "proj".into(), label: "案件A".into(), patterns: vec!["sample-*".into()] }];
        let found = candidates(&t, Some(&doc), &list, &registry);
        let names: Vec<&str> = found.iter().map(|c| c.repo.name.as_str()).collect();
        assert_eq!(names, ["sample-api", "sample-web", "tool"]);
        assert!(found[0].reasons.iter().any(|r| r.contains("引き継ぎ資料")));
        assert!(found[0].reasons.iter().any(|r| r.contains("feature/PROJ-12")));
        assert!(found[0].reasons.iter().any(|r| r.contains("案件A")));
        assert!(found[1].reasons.iter().any(|r| r.contains("件名・リンク")));
        assert!(!found.iter().any(|c| c.guessed));
    }

    #[test]
    fn 台帳の案件のリポジトリが多すぎるときは新しい候補にしない() {
        let root = crate::tasks::inbox::tests::temp_dir("workrepos-ledger");
        for i in 0..=LEDGER_LIMIT {
            git_repo(&root, &format!("sample-{i}"), &format!("https://github.com/example-org/sample-{i}.git"), &["main"]);
        }
        let list = catalog(&[root]);
        let doc = Doc { project: "proj".into(), ..Default::default() };
        let registry = vec![Project { name: "proj".into(), label: String::new(), patterns: vec!["sample-*".into()] }];
        assert!(candidates(&task("manual:1", "見積もり"), Some(&doc), &list, &registry).is_empty());
    }

    #[test]
    fn 語の一部に含まれるだけの名前は記載とみなさない() {
        assert!(mentions("sample-api を直す", "sample-api"));
        assert!(!mentions("sample-api-v2 を直す", "sample-api"));
        assert!(mentions("https://github.com/o/tool/pull/1", "tool"));
    }

    #[test]
    fn aiの推測は一覧にある名前だけを_規則の候補と重ねずに受ける() {
        let root = sample_root("s3");
        let list = catalog(&[root]);
        let known = vec![Candidate { repo: list[0].clone(), reasons: vec!["x".into()], guessed: false }];
        let body = "結果です\n[{\"repo\":\"sample-api\",\"reason\":\"a\"},{\"repo\":\"SAMPLE-WEB\",\"reason\":\"画面の改修\"},{\"repo\":\"none\",\"reason\":\"b\"}]";
        let guessed = parse_guess(body, &list, &known);
        assert_eq!(guessed.len(), 1);
        assert_eq!(guessed[0].repo.name, "sample-web");
        assert!(guessed[0].guessed && guessed[0].reasons[0].contains("画面の改修"));
        assert!(parse_guess("わかりません", &list, &known).is_empty());
    }
}
