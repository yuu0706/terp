// エージェントの会話の画面。端末の中では claude・codex がそのまま動き、この画面は会話の記録（jsonl）を読み物にして出す。
// 入力欄の文とキーは端末へ打ったのと同じように送るので、スラッシュコマンドや @ のファイル指定は CLI が受ける。
// 選ぶ形のメニューと許可の確認は描き直さず、端末の表示に戻して答えてもらう
use crate::appearance::{Appearance, hsla};
use crate::editor::{EditorEvent, FileEditor};
use crate::input::{InputEvent, TextInput};
use crate::terminal_view::TerminalView;
use crate::transcript::{self, Kind};
use gpui::{AnyElement, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Subscription, Task, Window, div, prelude::*, px};
use serde_json::Value;
use std::fmt::Write as _;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

const POLL: Duration = Duration::from_millis(700);

pub enum ConversationEvent {
    // 端末の表示に固定する（利用者が選んだとき）
    ShowTerminal,
    OpenLink(crate::links::Target, PathBuf, bool),
}

pub struct ConversationView {
    pub terminal: Entity<TerminalView>,
    pub editor: Entity<FileEditor>,
    input: Entity<TextInput>,
    // 読んでいる記録と、前に読んだときの（更新時刻, 大きさ）
    source: Option<(PathBuf, Kind)>,
    seen: Option<(SystemTime, u64)>,
    loading: bool,
    // 送った文の履歴（入力欄が空のとき ↑↓ でたどる）
    sent: Vec<String>,
    sent_at: Option<usize>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

impl EventEmitter<ConversationEvent> for ConversationView {}

impl Focusable for ConversationView {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl ConversationView {
    pub fn new(terminal: Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cwd = terminal.read(cx).cwd();
        let editor = cx.new(|cx| FileEditor::conversation(&cwd, window, cx));
        let input = cx.new(|cx| {
            let mut input = TextInput::new("メッセージ・/コマンド（Enter で送る・⇧Enter で改行・空のまま Esc で中断）", cx);
            input.set_chat(2);
            input
        });
        let subscriptions = vec![
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| this.on_input(*event, cx)),
            cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                if let EditorEvent::OpenLink(target, base, alternate) = event {
                    cx.emit(ConversationEvent::OpenLink(target.clone(), base.clone(), *alternate));
                }
            }),
            cx.observe(&terminal, |_, _, cx| cx.notify()),
        ];
        let poll = cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |view, cx| view.check(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        });
        ConversationView {
            terminal,
            editor,
            input,
            source: None,
            seen: None,
            loading: false,
            sent: Vec::new(),
            sent_at: None,
            _subscriptions: subscriptions,
            _poll: poll,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut gpui::App) {
        window.focus(&self.input.read(cx).focus_handle(cx), cx);
    }

    // 落としたパスを入力欄に足す（端末に落としたときと同じ書き方）
    pub fn input_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let text = crate::terminal_view::terminal_paths(paths);
        if text.is_empty() {
            return;
        }
        self.input.update(cx, |input, cx| {
            let joined = format!("{}{text}", input.text());
            input.set_text(&joined, cx);
        });
    }

    // 記録の場所が変わったか、記録が伸びたら読み直す
    fn check(&mut self, cx: &mut Context<Self>) {
        let session = self.terminal.read(cx).agent_session.clone();
        let source = session.and_then(|s| s.file.map(|f| (f, s.kind)));
        if source != self.source {
            self.source = source.clone();
            self.seen = None;
            if source.is_none() {
                self.editor.update(cx, |e, cx| e.set_markdown("", cx));
                cx.notify();
            }
        }
        let Some((file, kind)) = source else { return };
        let stamp = std::fs::metadata(&file).ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
        if stamp == self.seen || self.loading {
            return;
        }
        self.loading = true;
        cx.spawn(async move |this, cx| {
            let f = file.clone();
            let text = cx
                .background_executor()
                .spawn(async move {
                    let (rows, whole) = transcript::tail_rows(&f, transcript::MAX_BYTES);
                    to_markdown(&rows, kind, !whole)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.loading = false;
                if view.source.as_ref().map(|s| &s.0) == Some(&file) {
                    view.seen = stamp;
                    view.editor.update(cx, |e, cx| e.set_markdown(&text, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    // 文を端末へ送る。メニューを出すコマンドなら、入力欄が消えるので見回りが端末の表示に戻す
    pub fn send(&mut self, text: String, cx: &mut Context<Self>) {
        self.terminal.update(cx, |t, cx| t.submit_line(&text, cx));
        if !text.trim().is_empty() {
            self.sent.retain(|s| s != &text);
            self.sent.push(text.clone());
        }
        self.sent_at = None;
        self.input.update(cx, |i, cx| i.set_text("", cx));
        self.editor.update(cx, |e, cx| e.set_markdown_follow(cx));
    }

    fn on_input(&mut self, event: InputEvent, cx: &mut Context<Self>) {
        let text = self.input.read(cx).text().to_string();
        match event {
            InputEvent::Submit { .. } => self.send(text, cx),
            // 空のまま Esc は、端末で Esc を押したのと同じ（考え中なら中断）
            InputEvent::Cancel if text.is_empty() => self.terminal.update(cx, |t, cx| t.press(b"\x1b", cx)),
            InputEvent::Cancel => self.input.update(cx, |i, cx| i.set_text("", cx)),
            InputEvent::Up | InputEvent::Down if text.is_empty() || self.sent_at.is_some() => {
                let len = self.sent.len();
                if len == 0 {
                    return;
                }
                let next = match (event, self.sent_at) {
                    (InputEvent::Up, None) => Some(len - 1),
                    (InputEvent::Up, Some(i)) => Some(i.saturating_sub(1)),
                    (_, Some(i)) if i + 1 < len => Some(i + 1),
                    _ => None,
                };
                self.sent_at = next;
                let value = next.map(|i| self.sent[i].clone()).unwrap_or_default();
                self.input.update(cx, |i, cx| i.set_text(&value, cx));
            }
            InputEvent::Changed => {
                if self.sent_at.is_some_and(|i| self.sent.get(i).map(String::as_str) != Some(text.as_str())) {
                    self.sent_at = None;
                }
            }
            _ => {}
        }
    }
}

impl Render for ConversationView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chrome = cx.global::<Appearance>().chrome.clone();
        let (text, muted, border, hover) = (hsla(chrome.text, 1.0), hsla(chrome.text_muted, 1.0), hsla(chrome.border, 1.0), hsla(chrome.bg_hover, 1.0));
        let button = |id: &'static str, label: &'static str| {
            div().id(id).flex_none().px_2().py(px(1.0)).rounded_md().border_1().border_color(border).text_xs().text_color(text).hover(move |s| s.bg(hover)).child(label)
        };
        let term = self.terminal.read(cx);
        let state = term.agent.text(std::time::Instant::now());
        let program = term.process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let body: AnyElement = if self.source.is_none() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(if term.is_agent() { "会話の記録を探しています" } else { "この端末で claude・codex が動いていません" })
                .into_any_element()
        } else {
            div().flex_1().min_h_0().child(self.editor.clone()).into_any_element()
        };
        let bar = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(border)
            .text_xs()
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(muted).child(
                [program, state].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
            ))
            .child(button("conv-interrupt", "中断（Esc）").on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.terminal.update(cx, |t, cx| t.press(b"\x1b", cx));
            })))
            .child(button("conv-terminal", "端末の表示（⌘⇧C）").on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ConversationEvent::ShowTerminal))));
        div()
            .size_full()
            .flex()
            .flex_col()
            // 地の色は外側の面が塗る。ここでも塗ると半透明が二重になる
            .child(body)
            .child(bar)
            .child(div().flex_none().px_3().pb_2().text_sm().text_color(text).child(self.input.clone()))
    }
}

// 端末ごとの出し分け。claude・codex が動く端末は会話の画面を出し、CLI が入力欄を出していない間
// （メニュー・許可の確認・起動時の確かめ）は端末を出す。入力欄が無い画面で会話の画面から Enter を送ると、
// メニューの既定の項目が選ばれてしまうため
#[derive(Default)]
pub struct ConversationState {
    // 利用者が端末の表示に固定した端末
    pub off: HashSet<u64>,
    // CLI の入力欄が見えない端末と、続けて見えなかった回数（1回だけの見落としでは切り替えない）
    blocked: HashSet<u64>,
    misses: HashMap<u64, u8>,
    // 前の見回りで会話の画面を出していた端末（切り替わったら入力の向け先を直す）
    shown: HashSet<u64>,
}

impl ConversationState {
    pub fn forget(&mut self, id: u64) {
        self.off.remove(&id);
        self.blocked.remove(&id);
        self.misses.remove(&id);
        self.shown.remove(&id);
    }
}

const BLOCK_AFTER_MISSES: u8 = 2;

fn is_agent_program(view: &TerminalView) -> bool {
    view.is_agent() && view.process.as_ref().is_some_and(|p| p.name == "claude" || p.name == "codex")
}

impl crate::app::TerpApp {
    // 会話の画面を出している端末なら、その画面
    pub(crate) fn shown_conversation(&self, id: u64, cx: &gpui::App) -> Option<Entity<ConversationView>> {
        let st = &self.conversation_state;
        if st.off.contains(&id) || st.blocked.contains(&id) {
            return None;
        }
        let view = self.session(id)?.view.read(cx);
        if !is_agent_program(view) || view.agent_state() == crate::agent::AgentState::Waiting {
            return None;
        }
        // 記録が見つかるまでは端末を出す（起動したての確かめの画面に答えられるように）
        view.agent_session.as_ref()?.file.as_ref()?;
        self.conversations.get(&id).map(|(c, _)| c.clone())
    }

    // 1秒ごとの見回り。エージェントの端末に会話の画面を用意し、入力欄の有無を確かめ、出し分けが変わったら入力の向け先を直す
    pub(crate) fn scan_conversations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agents: Vec<(u64, Entity<TerminalView>, bool)> = self
            .sessions
            .iter()
            .filter(|s| is_agent_program(s.view.read(cx)))
            .map(|s| (s.id, s.view.clone(), s.view.read(cx).agent_input_box().is_some()))
            .collect();
        let alive: HashSet<u64> = agents.iter().map(|(id, _, _)| *id).collect();
        self.conversations.retain(|id, _| alive.contains(id));
        for (id, view, has_box) in agents {
            let st = &mut self.conversation_state;
            if has_box {
                st.misses.remove(&id);
                st.blocked.remove(&id);
            } else {
                let n = st.misses.entry(id).or_default();
                *n = n.saturating_add(1);
                if *n >= BLOCK_AFTER_MISSES {
                    st.blocked.insert(id);
                }
            }
            if !self.conversations.contains_key(&id) {
                let conv = cx.new(|cx| ConversationView::new(view, window, cx));
                let subscription = cx.subscribe_in(&conv, window, move |app, _, event: &ConversationEvent, window, cx| match event {
                    ConversationEvent::ShowTerminal => app.set_conversation_off(id, true, window, cx),
                    ConversationEvent::OpenLink(target, base, alternate) => app.open_link_target(target.clone(), base, None, *alternate, window, cx),
                });
                self.conversations.insert(id, (conv, subscription));
            }
        }
        let shown: HashSet<u64> = alive.iter().copied().filter(|id| self.shown_conversation(*id, cx).is_some()).collect();
        if shown != self.conversation_state.shown {
            let active = self.active_id();
            let changed = active.is_some_and(|a| shown.contains(&a) != self.conversation_state.shown.contains(&a));
            self.conversation_state.shown = shown;
            if changed {
                self.refocus(window, cx);
            }
            cx.notify();
        }
    }

    fn set_conversation_off(&mut self, id: u64, off: bool, window: &mut Window, cx: &mut Context<Self>) {
        if off {
            self.conversation_state.off.insert(id);
        } else {
            self.conversation_state.off.remove(&id);
        }
        let shown = self.shown_conversation(id, cx).is_some();
        if shown {
            self.conversation_state.shown.insert(id);
        } else {
            self.conversation_state.shown.remove(&id);
        }
        self.refocus(window, cx);
        cx.notify();
    }

    // 端末の表示に固定しているか（枠に「会話の表示に戻る」を出す）
    pub(crate) fn conversation_pinned_off(&self, id: u64) -> bool {
        self.conversation_state.off.contains(&id) && self.conversations.contains_key(&id)
    }

    pub(crate) fn back_to_conversation(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.set_conversation_off(id, false, window, cx);
    }

    // 端末の表示と会話の表示を切り替える（⌘⇧C）。不具合で会話の画面から話せないときの逃げ道として当面残す
    pub(crate) fn toggle_active_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active_id().filter(|id| self.conversations.contains_key(id)) else { return };
        let off = !self.conversation_state.off.contains(&id);
        self.set_conversation_off(id, off, window, cx);
    }
}

// ---- 記録を読み物（Markdown）にする ----

// codex の自由形式の道具の呼び出し。exec は中の JavaScript から打ったコマンドとパッチの対象を拾う
fn describe_codex_call(name: &str, input: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static CMD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\bcmd\s*:\s*"((?:[^"\\]|\\.)*)""#).unwrap());
    static FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*\*\* (?:Update|Add|Delete) File: ([^\\\n]+)").unwrap());
    let files: Vec<String> = FILE.captures_iter(input).map(|c| c[1].rsplit('/').next().unwrap_or("").trim().to_string()).collect();
    if !files.is_empty() {
        return format!("編集 {}", files.join(", "));
    }
    if let Some(c) = CMD.captures(input) {
        let command = serde_json::from_str::<String>(&format!("\"{}\"", &c[1])).unwrap_or_else(|_| c[1].to_string());
        return format!("実行 {}", transcript::clip(&command, 60));
    }
    let first = input.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let verb = if name == "exec" || name == "shell" { "実行" } else { name };
    format!("{verb} {}", transcript::clip(first, 60))
}

#[derive(Clone, Copy, PartialEq)]
enum Speaker {
    User,
    Agent,
}

#[derive(Default)]
struct Doc {
    out: String,
    speaker: Option<Speaker>,
    tools: Vec<String>,
}

impl Doc {
    fn speak(&mut self, who: Speaker, label: &str, time: &str) {
        if self.speaker == Some(who) {
            return;
        }
        self.flush_tools();
        self.speaker = Some(who);
        if time.is_empty() {
            let _ = write!(self.out, "#### {label}\n\n");
        } else {
            let _ = write!(self.out, "#### {label}　{time}\n\n");
        }
    }

    fn text(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.flush_tools();
        self.out.push_str(text);
        self.out.push_str("\n\n");
    }

    // 話し手の区切りにしない知らせ（要約した・中断した）
    fn note(&mut self, text: &str) {
        self.flush_tools();
        let _ = write!(self.out, "*{text}*\n\n");
    }

    // 道具の呼び出しは、続けて呼んだ分を1つの箇条書きに畳む
    fn tool(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let item = match line.split_once(' ') {
            Some((verb, rest)) if !rest.trim().is_empty() => format!("{verb} `{}`", rest.trim().replace('`', "'")),
            _ => format!("`{}`", line.replace('`', "'")),
        };
        self.tools.push(item);
    }

    fn flush_tools(&mut self) {
        if self.tools.is_empty() {
            return;
        }
        for t in self.tools.drain(..) {
            let _ = writeln!(self.out, "- {t}");
        }
        self.out.push('\n');
    }

    fn finish(mut self) -> String {
        self.flush_tools();
        self.out.trim_end().to_string() + "\n"
    }
}

// 記録の時刻（UTC の ISO 8601）を手元の時刻の「HH:MM」にする
fn local_time(row: &Value) -> String {
    let Some(secs) = row.get("timestamp").and_then(Value::as_str).and_then(transcript::chrono_like_parse) else { return String::new() };
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

// <name>…</name> の中身
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close).map(|e| start + e).unwrap_or(text.len());
    Some(&text[start..end])
}

fn strip_ansi(text: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap());
    ANSI.replace_all(text, "").into_owned()
}

fn agent_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => "Claude",
        Kind::Codex => "Codex",
    }
}

// 会話の記録の行から読み物を作る。cut は記録の先頭を読めていない（古い発言を省いた）
pub fn to_markdown(rows: &[Value], kind: Kind, cut: bool) -> String {
    let mut doc = Doc::default();
    if cut {
        doc.note("古い発言は省いています");
    }
    for row in rows {
        match kind {
            Kind::Claude => claude_row(&mut doc, row),
            Kind::Codex => codex_row(&mut doc, row),
        }
    }
    doc.finish()
}

fn claude_user_text(doc: &mut Doc, text: &str, time: &str) {
    let text = text.trim();
    if text.is_empty() || text.starts_with("<system-reminder>") || text.starts_with("<local-command-caveat>") {
        return;
    }
    if let Some(command) = tag(text, "command-name") {
        let args = tag(text, "command-args").unwrap_or("").trim();
        doc.speak(Speaker::User, "あなた", time);
        doc.text(&format!("`{}`", format!("{} {args}", command.trim()).trim()));
        return;
    }
    if let Some(out) = tag(text, "local-command-stdout") {
        let out = strip_ansi(out);
        if !out.trim().is_empty() {
            doc.text(&format!("```\n{}\n```", out.trim().replace("```", "'''")));
        }
        return;
    }
    if text.starts_with("[Request interrupted") {
        doc.note("中断しました");
        return;
    }
    doc.speak(Speaker::User, "あなた", time);
    doc.text(text);
}

fn claude_row(doc: &mut Doc, row: &Value) {
    let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
    if flag("isSidechain") || flag("isMeta") {
        return;
    }
    let time = local_time(row);
    let content = row.get("message").and_then(|m| m.get("content"));
    match row.get("type").and_then(Value::as_str) {
        Some("user") => {
            if flag("isCompactSummary") {
                doc.note("ここまでの会話を要約して続けています");
                return;
            }
            match content {
                Some(Value::String(t)) => claude_user_text(doc, t, &time),
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => claude_user_text(doc, b.get("text").and_then(Value::as_str).unwrap_or(""), &time),
                            Some("image") => {
                                doc.speak(Speaker::User, "あなた", &time);
                                doc.text("*（画像）*");
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        Some("assistant") => {
            for b in content.and_then(Value::as_array).into_iter().flatten() {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = b.get("text").and_then(Value::as_str).unwrap_or("");
                        if !t.trim().is_empty() {
                            doc.speak(Speaker::Agent, agent_label(Kind::Claude), &time);
                            doc.text(t);
                        }
                    }
                    Some("tool_use") => {
                        doc.speak(Speaker::Agent, agent_label(Kind::Claude), &time);
                        let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                        doc.tool(&transcript::describe_tool(name, b.get("input").unwrap_or(&Value::Null)));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

// codex が利用者の発言として記録する、利用者が打っていない文（環境・指示の差し込み）
const CODEX_INJECTED: [&str; 6] = ["<environment_context", "<user_instructions", "<permissions", "# AGENTS.md", "<INSTRUCTIONS>", "<turn_aborted"];

fn codex_row(doc: &mut Doc, row: &Value) {
    if row.get("type").and_then(Value::as_str) != Some("response_item") {
        if row.get("type").and_then(Value::as_str) == Some("event_msg") && row.pointer("/payload/type").and_then(Value::as_str) == Some("patch_apply_begin") {
            doc.speak(Speaker::Agent, agent_label(Kind::Codex), &local_time(row));
            doc.tool(&transcript::activity_of(std::slice::from_ref(row), Kind::Codex).text);
        }
        return;
    }
    let Some(p) = row.get("payload") else { return };
    let time = local_time(row);
    let texts = || -> Vec<String> {
        p.get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| matches!(c.get("type").and_then(Value::as_str), Some("input_text" | "output_text" | "text")))
            .filter_map(|c| c.get("text").and_then(Value::as_str).map(String::from))
            .collect()
    };
    match (p.get("type").and_then(Value::as_str), p.get("role").and_then(Value::as_str)) {
        (Some("message"), Some("user")) => {
            for t in texts() {
                let trimmed = t.trim_start();
                if trimmed.is_empty() || CODEX_INJECTED.iter().any(|x| trimmed.starts_with(x)) {
                    continue;
                }
                doc.speak(Speaker::User, "あなた", &time);
                doc.text(&t);
            }
        }
        (Some("message"), Some("assistant")) => {
            for t in texts() {
                if !t.trim().is_empty() {
                    doc.speak(Speaker::Agent, agent_label(Kind::Codex), &time);
                    doc.text(&t);
                }
            }
        }
        (Some("function_call"), _) => {
            doc.speak(Speaker::Agent, agent_label(Kind::Codex), &time);
            doc.tool(&transcript::activity_of(std::slice::from_ref(row), Kind::Codex).text);
        }
        (Some("custom_tool_call"), _) => {
            doc.speak(Speaker::Agent, agent_label(Kind::Codex), &time);
            let name = p.get("name").and_then(Value::as_str).unwrap_or("");
            doc.tool(&describe_codex_call(name, p.get("input").and_then(Value::as_str).unwrap_or("")));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_の発言と返答と道具を読み物にする() {
        let rows = vec![
            json!({"type": "user", "message": {"content": "テストを直して"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "考え"}, {"type": "text", "text": "調べます"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {"command": "cargo test", "description": "テストを回す"}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "ok"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Edit", "input": {"file_path": "/r/a.rs"}}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "直しました"}]}}),
        ];
        assert_eq!(
            to_markdown(&rows, Kind::Claude, false),
            "#### あなた\n\nテストを直して\n\n#### Claude\n\n調べます\n\n- 実行 `テストを回す`\n- 編集 `a.rs`\n\n直しました\n"
        );
    }

    #[test]
    fn claude_のコマンドは打った形で出し_差し込みとサブエージェントは出さない() {
        let rows = vec![
            json!({"type": "user", "isMeta": true, "message": {"content": "<local-command-caveat>注意</local-command-caveat>"}}),
            json!({"type": "user", "message": {"content": "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>"}}),
            json!({"type": "user", "message": {"content": "<local-command-stdout>\u{1b}[1mSet model\u{1b}[22m</local-command-stdout>"}}),
            json!({"type": "user", "isSidechain": true, "message": {"content": "サブへの依頼"}}),
            json!({"type": "user", "message": {"content": "<system-reminder>x</system-reminder>"}}),
            json!({"type": "user", "message": {"content": [{"type": "text", "text": "[Request interrupted by user]"}]}}),
        ];
        assert_eq!(to_markdown(&rows, Kind::Claude, false), "#### あなた\n\n`/model opus`\n\n```\nSet model\n```\n\n*中断しました*\n");
    }

    #[test]
    fn codex_の発言と返答と実行を読み物にし_環境の差し込みは出さない() {
        let rows = vec![
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>cwd</environment_context>"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "指示"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "一覧を出して"}]}}),
            json!({"type": "response_item", "payload": {"type": "custom_tool_call", "name": "exec", "input": "\nls -la\n"}}),
            json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell", "arguments": "{\"command\":[\"git\",\"status\"]}"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "出しました"}]}}),
            json!({"type": "event_msg", "payload": {"type": "agent_message", "message": "出しました"}}),
        ];
        assert_eq!(
            to_markdown(&rows, Kind::Codex, false),
            "#### あなた\n\n一覧を出して\n\n#### Codex\n\n- 実行 `ls -la`\n- 実行 `git status`\n\n出しました\n"
        );
    }

    #[test]
    fn codex_の_exec_はコマンドとパッチの対象を拾う() {
        assert_eq!(describe_codex_call("exec", r#"text(await tools.exec_command({cmd:"sed -n '1,9p' \"a b\".rs", yield_time_ms: 1000}))"#), "実行 sed -n '1,9p' \"a b\".rs");
        assert_eq!(describe_codex_call("exec", "text(await tools.apply_patch(\"*** Begin Patch\\n*** Update File: /r/src/app.rs\\n@@\\n*** Add File: /r/b.rs\\n\"))"), "編集 app.rs, b.rs");
        assert_eq!(describe_codex_call("view_image", "\n/tmp/a.png\n"), "view_image /tmp/a.png");
    }

    #[test]
    fn 先頭を読めていなければ省いたと書く() {
        assert_eq!(to_markdown(&[], Kind::Claude, true), "*古い発言は省いています*\n");
    }

    #[test]
    fn 道具の説明に入った逆引用符は置き換える() {
        let mut doc = Doc::default();
        doc.tool("実行 echo `date`");
        assert_eq!(doc.finish(), "- 実行 `echo 'date'`\n");
    }
}

#[cfg(test)]
mod probe {
    // 手元の会話の記録を読み物にして出す（手で確かめるときだけ動かす）。TERP_PROBE_FILE と TERP_PROBE_KIND（claude・codex）で指定する
    #[test]
    #[ignore]
    fn 手元の記録を読み物にする() {
        let file = std::path::PathBuf::from(std::env::var("TERP_PROBE_FILE").unwrap());
        let kind = if std::env::var("TERP_PROBE_KIND").as_deref() == Ok("codex") { super::Kind::Codex } else { super::Kind::Claude };
        let (rows, whole) = crate::transcript::tail_rows(&file, crate::transcript::MAX_BYTES);
        print!("{}", super::to_markdown(&rows, kind, !whole));
    }
}
