// 利用者が答えた業務用語の意味（用語集）を読む。アプリが書くのは、タスクの画面で利用者が意味を入力したときの1行の追記のみ。
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

static SPACES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("空白の正規表現"));

const OLD_HEADER: &str = "| 用語 | 意味 |\n| --- | --- |\n";
const HEADER: &str = "| 用語 | 意味 | 場面 |\n| --- | --- | --- |\n";
pub const TEMPLATE: &str = "# 業務用語の意味\n\nJarvis の AI の判定に渡す、業務用語の意味の表です。タスクの画面の「用語」で意味を入力すると、ここに1行足されます。手で書き換えても構いません。\n場面は、同じ用語が場面によって別のものを指すときにだけ書きます。\n\n| 用語 | 意味 | 場面 |\n| --- | --- | --- |\n";

/// 用語集の1行。scene が空の行は、場面を問わない意味
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub term: String,
    pub meaning: String,
    pub scene: String,
}

/// 用語と場面の鍵（key） → 用語集の行
pub type Glossary = BTreeMap<String, Entry>;

pub fn normalize(term: &str) -> String {
    SPACES_RE.replace_all(term, " ").trim().to_lowercase()
}

/// 用語と場面の組の鍵。場面が無ければ用語のみ。正規化で空白は1つの空白になるため、タブは区切りにしか現れない。
pub fn key(term: &str, scene: &str) -> String {
    let (term, scene) = (normalize(term), normalize(scene));
    if scene.is_empty() { term } else { format!("{term}\t{scene}") }
}

/// 鍵が、その用語（正規化済み）のものか。場面は問わない。
pub fn is_term(key: &str, term: &str) -> bool {
    key.split('\t').next() == Some(term)
}

/// 画面に出す名前。場面があれば用語の後ろに添える。
pub fn display(term: &str, scene: &str) -> String {
    if scene.trim().is_empty() { term.to_string() } else { format!("{term}〔{}〕", scene.trim()) }
}

/// Markdown の表の行（| 用語 | 意味 | 場面 |）を読む。場面の列は無くてもよい。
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
        let scene = cells.get(2).copied().unwrap_or_default();
        out.insert(key(cells[0], scene), Entry { term: cells[0].to_string(), meaning: cells[1].to_string(), scene: scene.to_string() });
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
/// 場面のある行を足すときに限り、2列の見出しを3列に直す。
pub fn append(path: &Path, term: &str, meaning: &str, scene: &str) -> Result<(), String> {
    let (term, meaning, scene) = (cell(term), cell(meaning), cell(scene));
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
    if scene.is_empty() {
        body.push_str(&format!("| {term} | {meaning} |\n"));
    } else {
        body = body.replacen(OLD_HEADER, HEADER, 1);
        body.push_str(&format!("| {term} | {meaning} | {scene} |\n"));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    // 書きかけの用語集を読まれないよう、隣に書いてから入れ替える
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, body).map_err(fail)?;
    std::fs::rename(&tmp, path).map_err(fail)
}

/// 入力の文に出てくる用語の分だけを返す。判定ごとに用語集を全部渡すと、呼び出しが重くなるため。
/// 同じ用語の行は、場面の違うものも全部返す。
pub fn relevant(entries: &Glossary, texts: &[&str]) -> Vec<Entry> {
    let joined = normalize(&texts.join(" "));
    entries.values().filter(|e| joined.contains(&normalize(&e.term))).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_rows_are_read() {
        let book = parse(&format!("{TEMPLATE}| ZX-01 | 全社の定例 |\n| 空の行 | |\n本文\n"));
        assert_eq!(book.len(), 1);
        let row = Entry { term: "ZX-01".into(), meaning: "全社の定例".into(), scene: String::new() };
        assert_eq!(book["zx-01"], row);
        assert_eq!(relevant(&book, &["zx-01 の件"]), vec![row]);
        assert!(relevant(&book, &["関係のない文"]).is_empty());
    }

    #[test]
    fn appended_row_is_read_back_and_keeps_existing_text() {
        let dir = crate::tasks::inbox::tests::temp_dir("glossary-append");
        let path = dir.join("glossary.md");
        append(&path, "ZX-01", "全社の定例", "").unwrap();
        std::fs::write(&path, format!("{}末尾に改行の無い行", std::fs::read_to_string(&path).unwrap())).unwrap();
        append(&path, " HK ", "検証 | 環境\nの略", "").unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.starts_with(TEMPLATE) && body.contains("末尾に改行の無い行\n| HK | 検証 ｜ 環境 の略 |\n"));
        let book = parse(&body);
        assert_eq!(book.len(), 2);
        assert_eq!(book["hk"].meaning, "検証 ｜ 環境 の略");
        assert!(append(&path, "空", "  ", "").is_err());
    }

    #[test]
    fn same_term_is_kept_per_scene_and_old_header_gains_the_scene_column() {
        let dir = crate::tasks::inbox::tests::temp_dir("glossary-scene");
        let path = dir.join("glossary.md");
        std::fs::write(&path, "前書き\n\n| 用語 | 意味 |\n| --- | --- |\n| 定例 | 全社の定例 |\n").unwrap();
        append(&path, "定例", "A社との週次の会議", " A社の案件 ").unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, "前書き\n\n| 用語 | 意味 | 場面 |\n| --- | --- | --- |\n| 定例 | 全社の定例 |\n| 定例 | A社との週次の会議 | A社の案件 |\n");
        let book = parse(&body);
        assert_eq!(book.len(), 2);
        assert_eq!((book["定例"].meaning.as_str(), book["定例"].scene.as_str()), ("全社の定例", ""));
        assert_eq!(book[&key("定例", "a社の案件")].meaning, "A社との週次の会議");
        assert_eq!(relevant(&book, &["来週の定例の件"]).len(), 2);
        assert!(is_term(&key("定例", "A社の案件"), "定例") && is_term("定例", "定例") && !is_term("定例会", "定例"));
        assert_eq!((display("定例", ""), display("定例", "A社の案件")), ("定例".to_string(), "定例〔A社の案件〕".to_string()));
    }
}
