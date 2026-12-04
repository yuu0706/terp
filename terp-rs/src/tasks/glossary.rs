// 利用者が答えた業務用語の意味（用語集）を読む。アプリが書くのは、タスクの画面で利用者が意味を入力したときの1行の追記のみ。
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

static SPACES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("空白の正規表現"));

pub const TEMPLATE: &str = "# 業務用語の意味\n\nJarvis の AI の判定に渡す、業務用語の意味の表です。タスクの画面の「意味を確かめたい用語」で意味を入力すると、ここに1行足されます。手で書き換えても構いません。\n\n| 用語 | 意味 |\n| --- | --- |\n";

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

/// 表のセルに書ける形にする。改行と縦線は表を壊すため、空白と全角の縦線に置き換える。
fn cell(text: &str) -> String {
    SPACES_RE.replace_all(&text.replace('|', "｜"), " ").trim().to_string()
}

/// 用語集の末尾に1行足す。ファイルが無ければ見出し付きで作る。既にある行は書き換えない。
pub fn append(path: &Path, term: &str, meaning: &str) -> Result<(), String> {
    let (term, meaning) = (cell(term), cell(meaning));
    if term.is_empty() || meaning.is_empty() {
        return Err("用語と意味を入力してください".into());
    }
    let fail = |e: std::io::Error| format!("用語集に書けません: {}", e.kind());
    let mut body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TEMPLATE.to_string(),
        Err(e) => return Err(fail(e)),
    };
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body.push_str(&format!("| {term} | {meaning} |\n"));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    // 書きかけの用語集を読まれないよう、隣に書いてから入れ替える
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, body).map_err(fail)?;
    std::fs::rename(&tmp, path).map_err(fail)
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

    #[test]
    fn appended_row_is_read_back_and_keeps_existing_text() {
        let dir = crate::tasks::inbox::tests::temp_dir("glossary-append");
        let path = dir.join("glossary.md");
        append(&path, "ZX-01", "全社の定例").unwrap();
        std::fs::write(&path, format!("{}末尾に改行の無い行", std::fs::read_to_string(&path).unwrap())).unwrap();
        append(&path, " HK ", "検証 | 環境\nの略").unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.starts_with(TEMPLATE) && body.contains("末尾に改行の無い行\n| HK | 検証 ｜ 環境 の略 |\n"));
        let book = parse(&body);
        assert_eq!(book.len(), 2);
        assert_eq!(book["hk"].1, "検証 ｜ 環境 の略");
        assert!(append(&path, "空", "  ").is_err());
    }
}
