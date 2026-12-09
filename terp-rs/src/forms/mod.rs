// フォーム（AI が利用者に判断を求めるときに出す問いの集まり）の形・検査・置き場所。画面を知らない。
// AI は cli.rs の命令でフォームを書き出し、Jarvis は右の面で出して回答を書く。どちらもこのファイルの関数を通す。
// 採らなかった案: 端末の画面の文字から選択肢を読み取る。画面の形が Claude Code の版で変わると読めなくなるため、決まった形のファイルで受け渡す。
pub mod cli;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const KINDS: [&str; 3] = ["start", "decide", "review"];
pub const TYPES: [&str; 6] = ["single", "multi", "yesno", "text", "longtext", "repo"];
pub const YES: &str = "はい";
pub const NO: &str = "いいえ";
/// はい・いいえの問いに画面が足す、曖昧な答え。strict の問い（本番・push・削除の確認）には足さない
pub const VAGUE: [&str; 3] = ["たぶんそう", "たぶん違う", "分からない"];

/// はい・いいえの問いの選択肢。
pub fn yesno_options(q: &Question) -> Vec<String> {
    let mut out = vec![YES.to_string()];
    if !q.strict {
        out.extend(VAGUE.iter().map(|v| v.to_string()));
    }
    out.push(NO.to_string());
    out
}
/// review のフォームに命令が足す問い
pub const RESULT_ID: &str = "result";
pub const RESULT_OPTIONS: [&str; 3] = ["完了", "差し戻し", "続きがある"];
const FORM_EXT: &str = ".form.json";
const ANSWER_EXT: &str = ".answer.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Question {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// 推しの答え。multi は文字列の並び、ほかは文字列
    pub recommended: Value,
    pub reason: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// はい・いいえの問いで、曖昧な答えを出さない（取り返しのつかない操作の確認）
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strict: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Form {
    pub version: u32,
    pub task: String,
    pub title: String,
    pub kind: String,
    pub summary: String,
    pub questions: Vec<Question>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    /// 問いの id から答えへの対応。自分で書いた答えは {"other": "<文>"}
    pub answers: BTreeMap<String, Value>,
    pub correction: String,
    pub submitted_at: String,
    /// 回答を受け取った知らせを会話へ打ち込んだか。打ち込めなかった回答は、次に会話を始めるときに読ませる
    pub delivered: bool,
    /// AI が取り下げたフォーム。画面には出さない
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
}

/// 置いてあるフォームの1件。
#[derive(Debug, Clone)]
pub struct Entry {
    pub seq: u32,
    pub form: Form,
    pub answer: Option<Answer>,
}

/// フォームの置き場所。JARVIS_STATE_HOME で状態の置き場所ごと差し替えられる（試験と、別の置き場所で試すとき）。
pub fn root() -> PathBuf {
    std::env::var_os("JARVIS_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::config::home_dir().join(".local/state"))
        .join("jarvis/forms")
}

/// タスクの番号はフォルダ名になるため、英数字と - _ だけを許す。
pub fn check_task(task: &str) -> Result<(), String> {
    if task.is_empty() || !task.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(format!("タスクの番号が正しくありません: {task:?}（英数字と - _ のみ）"));
    }
    Ok(())
}

pub fn task_dir(root: &Path, task: &str) -> PathBuf {
    root.join(task)
}

/// AI から Jarvis へのタスクの直しの頼み（件名・完了の候補）。命令が書き、Jarvis が見回りで読んで消す。
/// タスクの状態は Jarvis が持つファイルにあり、命令から直接書くと Jarvis の書き込みとぶつかるため、頼みの形で渡す
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

fn request_path(root: &Path, task: &str) -> PathBuf {
    task_dir(root, task).join("task-request.json")
}

/// 頼みを足す。前の頼みが読まれていなければ、重ねて書く（件名は新しいものにする）。
pub fn put_task_request(root: &Path, task: &str, title: Option<String>, done: bool) -> Result<(), String> {
    check_task(task)?;
    let path = request_path(root, task);
    let mut req: TaskRequest = read_json(&path).unwrap_or_default();
    if let Some(t) = title {
        let t = t.replace(['\n', '\r'], " ").trim().to_string();
        if t.is_empty() {
            return Err("件名が空です".into());
        }
        req.title = Some(t);
    }
    req.done |= done;
    write_json(&path, &req)
}

/// 頼みを読んで消す。
pub fn take_task_request(root: &Path, task: &str) -> Option<TaskRequest> {
    let path = request_path(root, task);
    let req: TaskRequest = read_json(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    Some(req)
}

fn form_path(dir: &Path, seq: u32) -> PathBuf {
    dir.join(format!("{seq:03}{FORM_EXT}"))
}

fn answer_path(dir: &Path, seq: u32) -> PathBuf {
    dir.join(format!("{seq:03}{ANSWER_EXT}"))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("読めません（{}）: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("JSON が壊れています（{}）: {e}", path.display()))
}

/// 書きかけを読まれないよう、別名で書いてから置き換える。フォルダは 0700、ファイルは 0600 で作る。
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("フォルダを作れません（{}）: {e}", dir.display()))?;
    }
    let body = serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n";
    let tmp = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(body.as_bytes())?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| format!("書けません（{}）: {e}", path.display()))
}

/// タスクのフォームを連番の順に返す。読めないファイルは飛ばす。
pub fn entries(root: &Path, task: &str) -> Vec<Entry> {
    let dir = task_dir(root, task);
    let Ok(read) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut seqs: Vec<u32> = read
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(FORM_EXT)).and_then(|n| n.parse().ok()))
        .collect();
    seqs.sort_unstable();
    seqs.into_iter()
        .filter_map(|seq| {
            let form = read_json(&form_path(&dir, seq)).ok()?;
            let answer = read_json(&answer_path(&dir, seq)).ok();
            Some(Entry { seq, form, answer })
        })
        .collect()
}

/// 回答を待っているフォーム（最新のもので、回答が無いもの）。
pub fn pending(root: &Path, task: &str) -> Option<Entry> {
    entries(root, task).into_iter().last().filter(|e| e.answer.is_none())
}

fn is_text(v: &Value) -> bool {
    v.is_string()
}

/// フォームを検査し、命令が足すもの（review の結果の問い・時刻）を補う。誤りはまとめて返す。
pub fn normalize(mut form: Form, task: &str, now: &str) -> Result<Form, String> {
    let mut errors = Vec::new();
    form.version = 1;
    form.task = task.to_string();
    form.created_at = now.to_string();
    if form.title.trim().is_empty() {
        errors.push("title が空です".to_string());
    }
    if form.summary.trim().is_empty() {
        errors.push("summary（調べたことの要約）が空です".to_string());
    }
    if !KINDS.contains(&form.kind.as_str()) {
        errors.push(format!("kind は {} のどれかにしてください: {:?}", KINDS.join("・"), form.kind));
    }
    if form.kind == "review" && !form.questions.iter().any(|q| q.id == RESULT_ID) {
        form.questions.insert(
            0,
            Question {
                id: RESULT_ID.into(),
                kind: "single".into(),
                label: "作業の結果をどう扱いますか".into(),
                options: RESULT_OPTIONS.iter().map(|s| s.to_string()).collect(),
                recommended: Value::String(RESULT_OPTIONS[0].into()),
                reason: "作業の区切りに達したため".into(),
                evidence: Vec::new(),
                strict: false,
            },
        );
    }
    if form.questions.is_empty() {
        errors.push("questions が空です".to_string());
    }
    let mut seen = std::collections::HashSet::new();
    for (i, q) in form.questions.iter_mut().enumerate() {
        let at = if q.id.is_empty() { format!("{}番目の問い", i + 1) } else { format!("問い {}", q.id) };
        if q.id.trim().is_empty() {
            errors.push(format!("{at}: id が空です"));
        } else if !seen.insert(q.id.clone()) {
            errors.push(format!("{at}: id が重複しています"));
        }
        if q.label.trim().is_empty() {
            errors.push(format!("{at}: label が空です"));
        }
        if q.reason.trim().is_empty() {
            errors.push(format!("{at}: reason（推しの理由）が空です"));
        }
        match q.kind.as_str() {
            "single" => {
                if q.options.is_empty() {
                    errors.push(format!("{at}: single には options が要ります"));
                }
                if !q.recommended.as_str().is_some_and(|r| q.options.iter().any(|o| o == r)) {
                    errors.push(format!("{at}: recommended が options にありません"));
                }
            }
            "multi" => {
                if q.options.is_empty() {
                    errors.push(format!("{at}: multi には options が要ります"));
                }
                match q.recommended.as_array() {
                    Some(list) if list.iter().all(|r| r.as_str().is_some_and(|r| q.options.iter().any(|o| o == r))) => {}
                    _ => errors.push(format!("{at}: multi の recommended は options の中の文字列の並びにしてください")),
                }
            }
            "yesno" => {
                q.options.clear();
                if !matches!(q.recommended.as_str(), Some(YES) | Some(NO)) {
                    errors.push(format!("{at}: yesno の recommended は「{YES}」か「{NO}」にしてください"));
                }
            }
            "text" | "longtext" | "repo" => {
                if q.recommended.is_null() {
                    q.recommended = Value::String(String::new());
                }
                if !is_text(&q.recommended) {
                    errors.push(format!("{at}: recommended は文字列にしてください"));
                }
            }
            other => errors.push(format!("{at}: type は {} のどれかにしてください: {other:?}", TYPES.join("・"))),
        }
    }
    if errors.is_empty() { Ok(form) } else { Err(errors.join("\n")) }
}

/// フォームを置き、付けた連番を返す。回答を待つフォームがあれば置かない。
pub fn put_form(root: &Path, task: &str, form: Form, now: &str) -> Result<u32, String> {
    check_task(task)?;
    if let Some(p) = pending(root, task) {
        return Err(format!("回答を待っているフォーム（{:03}「{}」）があります。回答が届くまで次のフォームは出せません", p.seq, p.form.title));
    }
    let form = normalize(form, task, now)?;
    let seq = entries(root, task).last().map(|e| e.seq + 1).unwrap_or(1);
    write_json(&form_path(&task_dir(root, task), seq), &form)?;
    Ok(seq)
}

/// 答えの形を問いに照らす。選ぶ問いは選択肢か {"other": 文}、複数選ぶ問いはその並び、文の問いは文字列。
fn check_answer(q: &Question, v: &Value) -> bool {
    let other = |v: &Value| v.get("other").is_some_and(Value::is_string);
    let option = |v: &Value| v.as_str().is_some_and(|s| q.options.iter().any(|o| o == s)) || other(v);
    match q.kind.as_str() {
        "single" => option(v),
        "multi" => v.as_array().is_some_and(|list| list.iter().all(option)),
        "yesno" => v.as_str().is_some_and(|s| yesno_options(q).iter().any(|o| o == s)) || other(v),
        _ => v.is_string(),
    }
}

/// 回答を書く。回答を待っているフォームにだけ書き、同じフォームへの2回目は受けない。
pub fn put_answer(root: &Path, task: &str, seq: u32, mut answer: Answer, now: &str) -> Result<PathBuf, String> {
    check_task(task)?;
    let Some(entry) = entries(root, task).into_iter().find(|e| e.seq == seq) else {
        return Err(format!("フォーム {seq:03} がありません"));
    };
    if entry.answer.is_some() {
        return Err(format!("フォーム {seq:03} には回答済みです"));
    }
    let mut errors = Vec::new();
    for q in &entry.form.questions {
        match answer.answers.get(&q.id) {
            Some(v) if check_answer(q, v) => {}
            Some(_) => errors.push(format!("問い {}: 答えの形が合いません", q.id)),
            None => errors.push(format!("問い {}: 答えがありません", q.id)),
        }
    }
    if let Some(extra) = answer.answers.keys().find(|k| !entry.form.questions.iter().any(|q| &q.id == *k)) {
        errors.push(format!("フォームに無い問いへの答えです: {extra}"));
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    answer.submitted_at = now.to_string();
    answer.delivered = false;
    let path = answer_path(&task_dir(root, task), seq);
    write_json(&path, &answer)?;
    Ok(path)
}

/// 回答を受け取った知らせを会話へ打ち込んだ印を付ける。
pub fn mark_delivered(root: &Path, task: &str, seq: u32) -> Result<(), String> {
    let path = answer_path(&task_dir(root, task), seq);
    let mut answer: Answer = read_json(&path)?;
    answer.delivered = true;
    write_json(&path, &answer)
}

/// 回答を待っているフォームを取り下げる。方針の訂正で問いが要らなくなったときに使う。
pub fn withdraw(root: &Path, task: &str, now: &str) -> Result<u32, String> {
    check_task(task)?;
    let Some(entry) = pending(root, task) else { return Err("回答を待っているフォームはありません".into()) };
    let answer = Answer { submitted_at: now.to_string(), delivered: true, withdrawn: true, ..Default::default() };
    write_json(&answer_path(&task_dir(root, task), entry.seq), &answer)?;
    Ok(entry.seq)
}

/// 推しの答えをそのまま答えにした回答。
#[cfg(test)]
pub fn recommended_answer(form: &Form) -> Answer {
    Answer { answers: form.questions.iter().map(|q| (q.id.clone(), q.recommended.clone())).collect(), ..Default::default() }
}

/// 答え1つを読める文にする。
pub fn answer_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(list) => list.iter().map(answer_text).collect::<Vec<_>>().join("、"),
        Value::Object(o) => o.get("other").and_then(Value::as_str).map(|s| format!("（自分の答え）{s}")).unwrap_or_default(),
        other => other.to_string(),
    }
}

/// 回答を受け取ったことを会話へ知らせる文の頭。続けて回答のファイルの場所を書く。
pub const ANSWER_NOTICE: &str = "フォームの回答を受け取りました: ";

/// Jarvis が会話へ打ち込む知らせ（回答の受け取り・進め方の切り替え）か。
pub fn is_notice(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with(ANSWER_NOTICE) || line.starts_with("進め方をフォームに切り替えました（タスク") || line.starts_with("進め方をプロンプトに切り替えました（タスク")
}

/// 回答のファイルの場所から、連番と、同じ連番のフォームと回答を読む。
pub fn read_answered(answer: &Path) -> Option<(u32, Form, Answer)> {
    let stem = answer.file_name()?.to_str()?.strip_suffix(ANSWER_EXT)?;
    let seq = stem.parse().ok()?;
    let form = read_json(&answer.with_file_name(format!("{stem}{FORM_EXT}"))).ok()?;
    let ans = read_json(answer).ok()?;
    Some((seq, form, ans))
}

/// 改行1つの区切りも段落として出るよう、空行で区切り直す。
fn paragraphs(text: &str) -> String {
    text.trim().lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// `form new` の結果の文（「フォーム 001 を置きました（タスク t1）」）から、連番とタスクを読む。
pub fn placed_in(result: &str) -> Option<(u32, String)> {
    use std::sync::LazyLock;
    static PLACED: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"フォーム (\d+) を置きました（タスク (t\d+)）").unwrap());
    let c = PLACED.captures(result)?;
    Some((c[1].parse().ok()?, c[2].to_string()))
}

/// 置いたフォームの1件を読む。
pub fn entry(root: &Path, task: &str, seq: u32) -> Option<Entry> {
    let dir = task_dir(root, task);
    let form = read_json(&form_path(&dir, seq)).ok()?;
    let answer = read_json(&answer_path(&dir, seq)).ok();
    Some(Entry { seq, form, answer })
}

/// 会話の読み物に、AI の返答として出すフォーム。回答があれば、選んだ答えに印を付けて同じ塊に出す。
/// 回答を利用者の発言に置き換えず、フォームのまま会話の流れに残すため
pub fn form_markdown(e: &Entry) -> String {
    let form = &e.form;
    let answer = e.answer.as_ref().filter(|a| !a.withdrawn);
    let mut out = format!("**フォーム {:03}：{}**\n\n", e.seq, form.title.trim());
    if !form.summary.trim().is_empty() {
        out.push_str(&paragraphs(&form.summary));
        out.push_str("\n\n");
    }
    for q in &form.questions {
        out.push_str(&format!("**{}**\n\n", q.label.trim()));
        let multi = q.kind == "multi";
        let options: Vec<String> = match q.kind.as_str() {
            "yesno" => yesno_options(q),
            _ => q.options.clone(),
        };
        let list = |v: &Value| -> Vec<Value> {
            match v {
                Value::Array(l) => l.clone(),
                Value::Null => Vec::new(),
                v => vec![v.clone()],
            }
        };
        let recommended: Vec<String> = list(&q.recommended).iter().map(answer_text).collect();
        let given: Option<Vec<Value>> = answer.map(|a| a.answers.get(&q.id).map(list).unwrap_or_default());
        let chosen: Vec<String> = given.iter().flatten().filter(|v| v.is_string()).map(answer_text).collect();
        let own: Vec<String> = given.iter().flatten().filter(|v| v.is_object()).map(answer_text).collect();
        let mark = |on: bool| match (answer.is_some(), multi, on) {
            (false, _, _) => "",
            (true, true, true) => "☑ ",
            (true, true, false) => "☐ ",
            (true, false, true) => "● ",
            (true, false, false) => "○ ",
        };
        for o in &options {
            let on = chosen.contains(o);
            let text = if on { format!("**{o}**") } else { o.clone() };
            out.push_str(&format!("- {}{text}{}\n", mark(on), if recommended.contains(o) { "（推し）" } else { "" }));
        }
        for o in &own {
            out.push_str(&format!("- {}**{o}**\n", mark(true)));
        }
        if !options.is_empty() || !own.is_empty() {
            out.push('\n');
        }
        if options.is_empty() {
            let rec = recommended.join("、");
            if !rec.trim().is_empty() {
                out.push_str(&format!("推し：{rec}\n\n"));
            }
            if let Some(a) = chosen.first().filter(|a| !a.trim().is_empty()) {
                out.push_str(&format!("回答：**{a}**\n\n"));
            }
        }
        if !q.reason.trim().is_empty() {
            out.push_str(&format!("理由：{}\n\n", q.reason.trim()));
        }
        if !q.evidence.is_empty() {
            out.push_str(&format!("根拠：{}\n\n", q.evidence.join("、")));
        }
    }
    match &e.answer {
        Some(a) if a.withdrawn => out.push_str("*取り下げました*\n"),
        Some(a) => {
            if !a.correction.trim().is_empty() {
                out.push_str(&format!("訂正・補足：**{}**\n\n", a.correction.trim()));
            }
            out.push_str(&format!("*{} に回答しました*\n", a.submitted_at));
        }
        None => out.push_str("*回答を待っています*\n"),
    }
    out.trim_end().to_string()
}

/// フォームと回答を読みやすい形にする。会話の AI が `form show` で読む。
pub fn render(e: &Entry) -> String {
    let f = &e.form;
    let mut out = format!("# {:03} {}（{}）\n\n- タスク: {}\n- 作成: {}\n\n## 調べたこと\n\n{}\n\n## 問い\n\n", e.seq, f.title, f.kind, f.task, f.created_at, f.summary);
    for q in &f.questions {
        out.push_str(&format!("### {}（{}・{}）\n\n", q.label, q.id, q.kind));
        if !q.options.is_empty() {
            out.push_str(&format!("- 選択肢: {}\n", q.options.join("／")));
        }
        out.push_str(&format!("- 推し: {}（{}）\n", answer_text(&q.recommended), q.reason));
        if let Some(a) = &e.answer {
            out.push_str(&format!("- 回答: {}\n", a.answers.get(&q.id).map(answer_text).unwrap_or_else(|| "（なし）".into())));
        }
        out.push('\n');
    }
    match &e.answer {
        Some(a) if a.withdrawn => out.push_str(&format!("取り下げ: {}\n", a.submitted_at)),
        Some(a) => {
            out.push_str(&format!("## 訂正・補足\n\n{}\n\n回答: {}\n", if a.correction.trim().is_empty() { "（なし）" } else { a.correction.trim() }, a.submitted_at));
        }
        None => out.push_str("回答: まだありません\n"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_root(name: &str) -> PathBuf {
        crate::tasks::inbox::tests::temp_dir(&format!("forms-{name}"))
    }

    fn form(v: Value) -> Form {
        serde_json::from_value(v).unwrap()
    }

    fn sample() -> Form {
        form(json!({
            "title": "直し方を決める",
            "kind": "start",
            "summary": "課題と関係するコードを読んだ",
            "questions": [
                {"id": "way", "type": "single", "label": "直し方", "options": ["A", "B"], "recommended": "A", "reason": "小さく済む"},
                {"id": "pages", "type": "multi", "label": "試す画面", "options": ["一覧", "詳細"], "recommended": ["一覧"], "reason": "変わる画面"},
                {"id": "push", "type": "yesno", "label": "push してよいか", "recommended": "はい", "reason": "作業ブランチのため"},
                {"id": "base", "type": "repo", "label": "基点", "recommended": "sample-api", "reason": "課題の本文にある"}
            ]
        }))
    }

    #[test]
    fn 正しいフォームは連番で置かれ_回答があるまで次は置けない() {
        let root = temp_root("put");
        assert_eq!(put_form(&root, "t1", sample(), "2026-01-01 10:00").unwrap(), 1);
        let err = put_form(&root, "t1", sample(), "2026-01-01 10:01").unwrap_err();
        assert!(err.contains("回答を待っている"), "{err}");
        let answer = recommended_answer(&entries(&root, "t1")[0].form);
        put_answer(&root, "t1", 1, answer.clone(), "2026-01-01 10:02").unwrap();
        assert!(put_answer(&root, "t1", 1, answer, "2026-01-01 10:03").unwrap_err().contains("回答済み"));
        assert_eq!(put_form(&root, "t1", sample(), "2026-01-01 10:04").unwrap(), 2);
        assert_eq!(pending(&root, "t1").map(|e| e.seq), Some(2));
    }

    #[test]
    fn 推しが選択肢に無い_idが重複する_必須が欠けるフォームは理由を並べて拒む() {
        let mut f = sample();
        f.questions[0].recommended = json!("C");
        f.questions[1].id = "way".into();
        f.questions[2].reason.clear();
        f.summary.clear();
        let err = normalize(f, "t1", "now").unwrap_err();
        for part in ["recommended が options にありません", "id が重複しています", "reason（推しの理由）が空です", "summary"] {
            assert!(err.contains(part), "{part} が無い: {err}");
        }
        let mut f = sample();
        f.kind = "other".into();
        assert!(normalize(f, "t1", "now").unwrap_err().contains("kind"));
    }

    #[test]
    fn 結果の確認のフォームには結果の問いが先頭に足される() {
        let mut f = sample();
        f.kind = "review".into();
        let f = normalize(f, "t1", "now").unwrap();
        assert_eq!(f.questions[0].id, RESULT_ID);
        assert_eq!(f.questions[0].options, RESULT_OPTIONS.to_vec());
    }

    #[test]
    fn 回答は問いの形に合うものだけを受ける() {
        let root = temp_root("answer");
        put_form(&root, "t2", sample(), "now").unwrap();
        let mut a = recommended_answer(&sample());
        a.answers.insert("way".into(), json!({"other": "両方を少しずつ"}));
        a.answers.insert("pages".into(), json!(["詳細", {"other": "設定"}]));
        let mut bad = a.clone();
        bad.answers.insert("push".into(), json!("たぶん"));
        assert!(put_answer(&root, "t2", 1, bad, "now").unwrap_err().contains("問い push"));
        let mut missing = a.clone();
        missing.answers.remove("base");
        assert!(put_answer(&root, "t2", 1, missing, "now").unwrap_err().contains("答えがありません"));
        let path = put_answer(&root, "t2", 1, a, "now").unwrap();
        assert!(path.ends_with("t2/001.answer.json"));
        mark_delivered(&root, "t2", 1).unwrap();
        assert!(entries(&root, "t2")[0].answer.as_ref().unwrap().delivered);
        assert!(render(&entries(&root, "t2")[0]).contains("（自分の答え）両方を少しずつ"));
    }

    #[test]
    fn 取り下げたフォームは回答を受けず_次のフォームを置ける() {
        let root = temp_root("withdraw");
        assert!(withdraw(&root, "t3", "now").is_err());
        put_form(&root, "t3", sample(), "now").unwrap();
        assert_eq!(withdraw(&root, "t3", "now").unwrap(), 1);
        assert!(put_answer(&root, "t3", 1, recommended_answer(&sample()), "now").unwrap_err().contains("回答済み"));
        assert!(render(&entries(&root, "t3")[0]).contains("取り下げ"));
        assert_eq!(put_form(&root, "t3", sample(), "now").unwrap(), 2);
    }

    #[test]
    fn タスクの番号にはフォルダを抜ける文字を使えない() {
        let root = temp_root("task");
        assert!(put_form(&root, "../x", sample(), "now").is_err());
        assert!(put_form(&root, "", sample(), "now").is_err());
    }

    #[test]
    fn はい_いいえの問いには曖昧な答えを足し_厳密な問いには足さない() {
        let q = |strict: bool| Question { id: "ok".into(), kind: "yesno".into(), label: "進めてよいか".into(), options: Vec::new(), recommended: Value::String(YES.into()), reason: String::new(), evidence: Vec::new(), strict };
        assert_eq!(yesno_options(&q(false)), vec!["はい", "たぶんそう", "たぶん違う", "分からない", "いいえ"]);
        assert_eq!(yesno_options(&q(true)), vec!["はい", "いいえ"]);
        assert!(check_answer(&q(false), &Value::String("たぶんそう".into())));
        assert!(!check_answer(&q(true), &Value::String("たぶんそう".into())));
        let f: Form = serde_json::from_str(r#"{"title":"t","kind":"decide","questions":[{"id":"push","type":"yesno","label":"push してよいか","recommended":"いいえ","reason":"r","strict":true}]}"#).unwrap();
        assert!(f.questions[0].strict);
    }
}
