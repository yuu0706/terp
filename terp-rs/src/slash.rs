// 会話の画面の入力欄で / を打ったときに出すコマンドの候補。CLI の組み込みのコマンドと、スキル・自作のコマンド・プロンプトのファイルから集める
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    // 先頭の / を除いた名前
    pub name: String,
    pub description: String,
}

// claude の組み込みのコマンド（よく使うもの）。公式の資料の一覧から選んだ。
// 全部を載せる案は、候補が長くなり、使わないものが上に並ぶため採らない。足りないものは打てばそのまま送れる
const CLAUDE: &[(&str, &str)] = &[
    ("clear", "会話を消して新しく始める"),
    ("compact", "会話を要約して文脈を空ける"),
    ("model", "モデルを切り替える"),
    ("effort", "考える深さを変える"),
    ("resume", "前の会話を再開する"),
    ("rewind", "コードと会話を前の時点へ戻す"),
    ("context", "文脈の使用量を見る"),
    ("usage", "料金と利用の上限を見る"),
    ("status", "設定と状態を見る"),
    ("config", "設定を開く"),
    ("permissions", "許可・確認・拒否の規則を管理する"),
    ("plan", "計画のモードに入る"),
    ("memory", "CLAUDE.md とメモリを編集する"),
    ("init", "CLAUDE.md を作る"),
    ("agents", "サブエージェントを管理する"),
    ("mcp", "MCP サーバーを管理する"),
    ("hooks", "フックの設定を見る"),
    ("skills", "スキルの一覧を見る"),
    ("plugin", "プラグインを管理する"),
    ("add-dir", "作業するフォルダを足す"),
    ("cd", "作業するフォルダを移る"),
    ("diff", "作業中の変更を見る"),
    ("code-review", "変更をレビューする"),
    ("security-review", "変更のセキュリティを点検する"),
    ("export", "会話を書き出す"),
    ("copy", "最後の返答を写す"),
    ("rename", "会話の名前を変える"),
    ("branch", "会話を分けて別の方向を試す"),
    ("fork", "会話を写した別の会話を裏で始める"),
    ("btw", "履歴に残さずに横から聞く"),
    ("fast", "速いモードを切り替える"),
    ("output-style", "出力の型を切り替える"),
    ("tasks", "裏で動いている作業を見る"),
    ("doctor", "設定を点検する"),
    ("help", "使い方を見る"),
    ("exit", "CLI を終わる"),
];

// codex の組み込みのコマンド（よく使うもの）
const CODEX: &[(&str, &str)] = &[
    ("new", "同じ CLI で新しい会話を始める"),
    ("clear", "画面を消して新しい会話を始める"),
    ("compact", "会話を要約して文脈を空ける"),
    ("model", "モデルと考える深さを選ぶ"),
    ("permissions", "確認なしで許す範囲を決める"),
    ("resume", "保存した会話を再開する"),
    ("review", "作業中の変更をレビューする"),
    ("diff", "Git の差分を見る"),
    ("status", "設定と使用量を見る"),
    ("plan", "計画のモードに入る"),
    ("mention", "ファイルを添える"),
    ("skills", "スキルを見て使う"),
    ("init", "AGENTS.md の雛形を作る"),
    ("mcp", "MCP のツールを見る"),
    ("fork", "会話を分ける"),
    ("rename", "会話の名前を変える"),
    ("export", "会話を Markdown で書き出す"),
    ("cd", "作業するフォルダを移る"),
    ("quit", "CLI を終わる"),
];

/// 候補を集める。program は claude か codex、config_dir は claude の設定のフォルダ（無ければ ~/.claude）
pub fn load(program: &str, config_dir: Option<&Path>, cwd: &Path, home: &Path) -> Vec<Command> {
    let mut out: Vec<Command> = Vec::new();
    let builtins = if program == "codex" { CODEX } else { CLAUDE };
    out.extend(builtins.iter().map(|(n, d)| Command { name: n.to_string(), description: d.to_string() }));
    if program == "codex" {
        for (name, description) in markdown_files(&home.join(".codex/prompts"), "") {
            out.push(Command { name: format!("prompts:{name}"), description });
        }
    } else {
        let config = config_dir.map(Path::to_path_buf).unwrap_or_else(|| home.join(".claude"));
        let project = cwd.join(".claude");
        for base in [&project, &config] {
            out.extend(skills(&base.join("skills"), ""));
            out.extend(markdown_files(&base.join("commands"), "").into_iter().map(|(name, description)| Command { name, description }));
        }
        // claude.ai から同期したスキル（skills/synced/<id>/<名前>/SKILL.md）
        if let Ok(dirs) = std::fs::read_dir(config.join("skills/synced")) {
            for dir in dirs.flatten() {
                out.extend(skills(&dir.path(), "anthropic-skills:"));
            }
        }
    }
    // 同じ名前は1つにまとめ、並びは先に集めたもの（組み込み・プロジェクト）の位置に置く。
    // 説明は、組み込みと同じ名前のスキル・自作のコマンドがあればそちらにする。CLI は同じ名前なら組み込みより
    // スキルを動かすため（/tasks で自作の tasks のスキルが動く）。組み込みの説明のまま出す案は、押すと別のものが動くため採らない
    let builtin_count = builtins.len();
    let mut merged: Vec<Command> = Vec::new();
    for (i, c) in out.into_iter().enumerate() {
        match merged.iter_mut().position(|m| m.name == c.name) {
            Some(at) if at < builtin_count && i >= builtin_count && !c.description.is_empty() => merged[at].description = c.description,
            Some(_) => {}
            None => merged.push(c),
        }
    }
    merged
}

/// 打った文（先頭の / を除く）に合う候補。名前の頭が合うものを先に、名前の途中に含むものを後に並べる
pub fn matches<'a>(all: &'a [Command], typed: &str) -> Vec<&'a Command> {
    let typed = typed.to_lowercase();
    let mut head: Vec<&Command> = all.iter().filter(|c| c.name.to_lowercase().starts_with(&typed)).collect();
    let rest = all.iter().filter(|c| !c.name.to_lowercase().starts_with(&typed) && c.name.to_lowercase().contains(&typed));
    head.extend(rest);
    head
}

// <dir>/<名前>/SKILL.md。名前は前付けの name、無ければフォルダの名前
fn skills(dir: &Path, prefix: &str) -> Vec<Command> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<Command> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let text = std::fs::read_to_string(path.join("SKILL.md")).ok()?;
            let (name, description) = front_matter(&text);
            let folder = path.file_name()?.to_string_lossy().to_string();
            Some(Command { name: format!("{prefix}{}", name.unwrap_or(folder)), description: description.unwrap_or_default() })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

// <dir> の下の *.md。下のフォルダは「:」でつなぐ（commands/frontend/component.md は frontend:component）
fn markdown_files(dir: &Path, prefix: &str) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
        if path.is_dir() {
            out.extend(markdown_files(&path, &format!("{prefix}{stem}:")));
        } else if path.extension().is_some_and(|e| e == "md") {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            out.push((format!("{prefix}{stem}"), front_matter(&text).1.unwrap_or_default()));
        }
    }
    out
}

// 前付け（--- で囲んだ所）の name と description。長い説明は頭だけにする
fn front_matter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let (mut name, mut description) = (None, None);
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        let value = |key: &str| line.strip_prefix(key).map(|v| v.trim().trim_matches(['"', '\'']).to_string()).filter(|v| !v.is_empty());
        if let Some(v) = value("name:") {
            name = Some(v);
        } else if let Some(v) = value("description:") {
            description = Some(v.chars().take(90).collect());
        }
    }
    (name, description)
}

/// 作業場所のファイルの一覧（@ の候補）。git の管理下なら git に聞き、そうでなければ浅くたどる
pub fn list_files(cwd: &Path) -> Vec<String> {
    const MAX: usize = 20000;
    let out = std::process::Command::new("git").arg("-C").arg(cwd).args(["ls-files", "--cached", "--others", "--exclude-standard"]).output();
    if let Ok(out) = out.ok().filter(|o| o.status.success()).ok_or(()) {
        return String::from_utf8_lossy(&out.stdout).lines().take(MAX).map(String::from).collect();
    }
    let mut files = Vec::new();
    let mut stack = vec![(cwd.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let path = e.path();
            if path.is_dir() {
                if depth < 3 {
                    stack.push((path, depth + 1));
                }
            } else if let Ok(rel) = path.strip_prefix(cwd) {
                files.push(rel.display().to_string());
                if files.len() >= MAX {
                    return files;
                }
            }
        }
    }
    files
}

/// ファイルの候補。ファイル名の頭が合うものを先に、パスに含むものを後に、短いパスほど先に並べる
pub fn match_files<'a>(files: &'a [String], typed: &str) -> Vec<&'a String> {
    let typed = typed.to_lowercase();
    let mut hits: Vec<(u8, usize, &String)> = files
        .iter()
        .filter_map(|f| {
            let lower = f.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            if name.starts_with(&typed) {
                Some((0, f.len(), f))
            } else if lower.contains(&typed) {
                Some((1, f.len(), f))
            } else {
                None
            }
        })
        .collect();
    hits.sort();
    hits.into_iter().map(|(_, _, f)| f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn スキルと自作のコマンドを候補に集める() {
        let home = std::env::temp_dir().join(format!("terp-slash-{}", std::process::id()));
        let config = home.join(".claude");
        std::fs::create_dir_all(config.join("skills/deploy")).unwrap();
        std::fs::write(config.join("skills/deploy/SKILL.md"), "---\nname: deploy\ndescription: 本番へ出す\n---\n本文").unwrap();
        std::fs::create_dir_all(config.join("commands/frontend")).unwrap();
        std::fs::write(config.join("commands/frontend/component.md"), "---\ndescription: 部品を作る\n---\n").unwrap();
        let all = load("claude", None, &home.join("project"), &home);
        let find = |n: &str| all.iter().find(|c| c.name == n).map(|c| c.description.clone());
        assert_eq!(find("deploy").as_deref(), Some("本番へ出す"));
        assert_eq!(find("frontend:component").as_deref(), Some("部品を作る"));
        assert!(find("clear").is_some());
        // 組み込みと同じ名前のスキルは、CLI がスキルを動かすため、1つにまとめてスキルの説明を出す
        std::fs::create_dir_all(config.join("skills/tasks")).unwrap();
        std::fs::write(config.join("skills/tasks/SKILL.md"), "---\nname: tasks\ndescription: 残りの作業をまとめる\n---\n").unwrap();
        let all = load("claude", None, &home.join("project"), &home);
        let tasks: Vec<&Command> = all.iter().filter(|c| c.name == "tasks").collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].description, "残りの作業をまとめる");
        let names: Vec<&str> = matches(&all, "co").iter().map(|c| c.name.as_str()).collect();
        // 頭が合うものが先、途中に含むものが後
        assert_eq!(names.first(), Some(&"compact"));
        assert!(names.contains(&"frontend:component"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn ファイルの候補は名前の頭が合うものを先に出す() {
        let files: Vec<String> = ["src/app.rs", "docs/mapping.md", "src/main.rs", "README.md"].iter().map(|s| s.to_string()).collect();
        let hits: Vec<&str> = match_files(&files, "ma").iter().map(|s| s.as_str()).collect();
        assert_eq!(hits, vec!["src/main.rs", "docs/mapping.md"]);
    }
}
