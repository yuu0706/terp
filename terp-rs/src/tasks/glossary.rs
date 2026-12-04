// 利用者が答えた業務用語の意味（用語集）を読む。用語集の書き手は利用者のみで、アプリは書かない。
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

static SPACES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("空白の正規表現"));

pub const TEMPLATE: &str = "# 業務用語の意味\n\nJarvis の AI の判定に渡す、業務用語の意味の表です。Jarvis はこのファイルを読むのみで、書き換えません。\n意味を確かめたい用語は、タスクの画面の「意味を確かめたい用語」に出ます。\n\n| 用語 | 意味 |\n| --- | --- |\n";

/// 正規化した用語 → (用語, 意味)
pub type Glossary = BTreeMap<String, (String, String)>;

pub fn normalize(term: &str) -> String {
    SPACES_RE.replace_all(term, " ").trim().to_lowercase()
}

/// Markdown の表の行（| 用語 | 意味 |）を読む。
pub fn parse(body: &str) -> Glossary {
    let mut out = Glossary::new();
    for line in body.lines() {
        let line = line.trim();
        let Some(inner) = line.strip_prefix('|').and_then(|l| l.strip_suffix('|')) else { continue };
        if inner.is_empty() || inner.chars().all(|c| c.is_whitespace() || matches!(c, ':' | '|' | '-')) {
            continue;
        }
        let cells: Vec<&str> = inner.split('|').map(str::trim).collect();
        if cells.len() < 2 || cells[0].is_empty() || matches!(cells[0], "用語" | "term") || cells[1].is_empty() {
            continue;
        }
        out.insert(normalize(cells[0]), (cells[0].to_string(), cells[1].to_string()));
    }
    out
}

/// 用語集を読む。ファイルが無ければ空。読めなければ理由を返す。
pub fn load(path: &Path) -> Result<Glossary, String> {
    match std::fs::read_to_string(path) {
        Ok(body) => Ok(parse(&body)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Glossary::new()),
        Err(e) => Err(format!("用語集を読めません: {}", e.kind())),
    }
}

/// 入力の文に出てくる用語の分だけを返す。判定ごとに用語集を全部渡すと、呼び出しが重くなるため。
pub fn relevant(entries: &Glossary, texts: &[&str]) -> Vec<(String, String)> {
    let joined = normalize(&texts.join(" "));
    entries.iter().filter(|(k, _)| joined.contains(k.as_str())).map(|(_, v)| v.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_rows_are_read() {
        let book = parse(&format!("{TEMPLATE}| ZX-01 | 全社の定例 |\n| 空の行 | |\n本文\n"));
        assert_eq!(book.len(), 1);
        assert_eq!(book["zx-01"], ("ZX-01".to_string(), "全社の定例".to_string()));
        assert_eq!(relevant(&book, &["zx-01 の件"]), vec![("ZX-01".to_string(), "全社の定例".to_string())]);
        assert!(relevant(&book, &["関係のない文"]).is_empty());
    }
}
