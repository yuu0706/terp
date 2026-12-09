// ターミナルの画面。文字の格子を描き、キー・マウス・入力方式（IME）の入力をシェルへ渡す。
use crate::agent::{self, AgentEvent, AgentState, AgentStatus};
use crate::appearance::{Appearance, hsla};
use crate::config::{Rgb, Theme, ensure_contrast};
use crate::input::{InputEvent, TextInput};
use crate::keys::{self, Mods};
use crate::search;
use crate::terminal::{GridSize, ProcessInfo, TermEvent, Terminal};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as AlacPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::search::Match;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    App, Bounds, ClipboardItem, Context, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, Subscription, Focusable, FontStyle, FontWeight, GlobalElementId, InspectorElementId,
    IntoElement, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    Pixels, Point, Render, ScrollDelta, ScrollEvent, ShapedLine, SharedString, Style, Task, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, StrikethroughStyle, Window, actions, div, fill, outline, point, prelude::*, px,
    relative, size,
};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

actions!(terminal, [Copy, Paste, SelectAll, Clear, Find, FindNext, FindPrev]);

struct Search {
    input: Entity<TextInput>,
    matches: Vec<Match>,
    index: Option<usize>,
    refreshed: Instant,
    _subscription: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Attention {
    Done,
    Bell,
}

pub enum TerminalEvent {
    Changed,
    Exited,
    // 応答の終わり・許可待ち・ベル。通知を出すかは親が決める
    Attention { kind: Attention, message: String },
    // ⌘クリックか右クリックで押したリンク。開き先は親が決める（作業の一番上からも探すため）
    // ⇧ を足して押したときは、設定と別の開き方で開く
    OpenLink(crate::links::Target, bool),
}

// 前の文の右端まで URL・パスの字が続き、次の文がその続きの字で始まるか（自分で改行して折り返した長い URL）
fn continues(prev: &str, prev_cells: &[(i32, usize, usize)], next: &str, cols: usize) -> bool {
    let trimmed = prev.trim_end();
    let Some(last_cell) = prev_cells.get(trimmed.chars().count().saturating_sub(1)) else { return false };
    // 右端の近くまで字が埋まっていること（短い行の後ろの行をつながない）
    if last_cell.2 + 8 < cols {
        return false;
    }
    let token = trimmed.rsplit(char::is_whitespace).next().unwrap_or("");
    if !(token.contains("://") || token.contains('/')) {
        return false;
    }
    let lead = next.trim_start();
    !lead.is_empty() && lead.chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || "/._-~%?#=&+:@".contains(c))
}

// つなぐ側の空白を落とす。head なら後ろの空白、そうでなければ前の空白（字下げ）
fn trim_join(text: &str, cells: &[(i32, usize, usize)], head: bool) -> (String, Vec<(i32, usize, usize)>) {
    let chars: Vec<char> = text.chars().collect();
    let (from, to) = if head {
        (0, chars.iter().rposition(|c| !c.is_whitespace()).map(|i| i + 1).unwrap_or(0))
    } else {
        (chars.iter().position(|c| !c.is_whitespace()).unwrap_or(chars.len()), chars.len())
    };
    (chars[from..to].iter().collect(), cells[from.min(cells.len())..to.min(cells.len())].to_vec())
}

#[derive(Clone, PartialEq)]
struct HoverLink {
    // 行と桁の範囲（折り返しで複数の行にまたがる）
    cells: Vec<(i32, usize, usize)>,
    target: crate::links::Target,
}

#[derive(Clone, Copy, Default)]
struct Layout {
    bounds_origin: Point<Pixels>,
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    cols: usize,
    rows: usize,
}

pub struct TerminalView {
    pub terminal: Terminal,
    focus: FocusHandle,
    pub title: Option<String>,
    pub process: Option<ProcessInfo>,
    pub start_cwd: PathBuf,
    pub unseen_bell: bool,
    // 見ていない間に出力があった
    pub unread: bool,
    last_output: Option<Instant>,
    last_input: Option<Instant>,
    created: Instant,
    pub created_at: std::time::SystemTime,
    pub agent: AgentStatus,
    pub agent_title: Option<String>,
    // ダブルクリックで付けた名前
    pub custom_name: Option<String>,
    // Jarvis のタスクから始めた会話のタスクの番号（t42 など）。フォームとカンバンが会話を探すのに使う
    pub jarvis_task: Option<String>,
    // 一覧でまとめた作業の場所（シェルの作業場所は変えない）
    pub work_path: Option<PathBuf>,
    // エージェントを確認なしで起動した
    pub bypass: bool,
    // 小さいターミナル（左の一覧に出さない）
    pub quick: bool,
    // エージェントが今していること（「編集 app.rs」など）
    pub activity: Option<String>,
    // 動いているエージェントの会話（記録の場所）
    pub agent_session: Option<crate::transcript::Session>,
    // 起動時に開き直した端末の、端末を隠して待つ期限と、エージェントの再開を打ったか。
    // 会話の画面を出すか端末を出すかが決まるまでは、端末を描かない
    pub opening: Option<(Instant, bool)>,
    // 動いているプログラムが替わった時刻（エージェントが動き出した直後だけ記録を急いで探すため）
    pub process_since: Instant,
    // 会話が替わりうる操作（/clear・/resume など）をした時刻。この後しばらくは、控えを使わずに記録を探し直す
    pub session_moved: Option<Instant>,
    // 枠に置かれた回の番号（FRAME）。描画中に書くため、通知の要らない Cell にする
    shown_frame: std::cell::Cell<u64>,
    // エージェントが編集したファイルと時刻（秒）
    pub edits: Vec<(PathBuf, i64)>,
    pub subagents: Vec<crate::transcript::Subagent>,
    // 前に通知へ使った返答（同じ返答を2回使わない）
    pub last_reply: Option<u64>,
    // 会話へ /rename で写すのを待っている名前
    pub pending_rename: Option<String>,
    // AI で名前を付けている間
    pub ai_naming: bool,
    // 無地のターミナルの、AI が画面から予測した題名と、予測した時刻・そのときの画面
    pub ai_title: Option<String>,
    pub ai_title_at: Option<Instant>,
    pub ai_title_screen: Option<String>,
    // ⌘A で入力欄だけを選んだとき、写すのは印と字下げを除いた文
    input_selection: Option<String>,
    blink_on: bool,
    _blink: Task<()>,
    // 出力での描き直しを、次の刻みまで待ってから知らせる予約
    output_pending: Option<Task<()>>,
    title_working: bool,
    marked_text: Option<String>,
    layout: Layout,
    selecting: bool,
    // 選びながら枠の端の近くか外へ出たときの、送る向きと深さ（上が負）と、最後の指の位置
    drag_edge: Option<(f32, Point<Pixels>)>,
    drag_task: Option<gpui::Task<()>>,
    last_motion_cell: Option<(i32, usize)>,
    scroll_remainder: f32,
    replaying: bool,
    search: Option<Search>,
    hover_link: Option<HoverLink>,
    _events: Task<()>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    // シェルは呼び出し側で先に起動し（またはつなぎ直し）、起動できたときだけ画面を作る
    pub fn new(terminal: Terminal, events: UnboundedReceiver<TermEvent>, cwd: &Path, cx: &mut App) -> Entity<Self> {
        let cwd = cwd.to_path_buf();
        cx.new(|cx| {
            let task = cx.spawn(async move |this, cx| Self::pump(this, events, cx).await);
            TerminalView {
                terminal,
                focus: cx.focus_handle(),
                title: None,
                process: None,
                start_cwd: cwd,
                unseen_bell: false,
                unread: false,
                last_output: None,
                last_input: None,
                created: Instant::now(),
                created_at: std::time::SystemTime::now(),
                agent: AgentStatus::default(),
                agent_title: None,
                custom_name: None,
                jarvis_task: None,
                work_path: None,
                bypass: false,
                quick: false,
                activity: None,
                agent_session: None,
                opening: None,
                process_since: Instant::now(),
                session_moved: None,
                shown_frame: std::cell::Cell::new(0),
                edits: Vec::new(),
                subagents: Vec::new(),
                last_reply: None,
                pending_rename: None,
                ai_naming: false,
                ai_title: None,
                ai_title_at: None,
                ai_title_screen: None,
                input_selection: None,
                blink_on: true,
                output_pending: None,
                _blink: cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(std::time::Duration::from_millis(530)).await;
                        let alive = this
                            .update(cx, |view, cx| {
                                if cx.global::<Appearance>().config.cursor_blink {
                                    view.blink_on = !view.blink_on;
                                    cx.notify();
                                } else if !view.blink_on {
                                    view.blink_on = true;
                                    cx.notify();
                                }
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                }),
                title_working: false,
                marked_text: None,
                layout: Layout::default(),
                selecting: false,
                drag_edge: None,
                drag_task: None,
                last_motion_cell: None,
                scroll_remainder: 0.0,
                replaying: false,
                search: None,
                hover_link: None,
                _events: task,
            }
        })
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    async fn pump(this: gpui::WeakEntity<Self>, mut events: UnboundedReceiver<TermEvent>, cx: &mut gpui::AsyncApp) {
        while let Some(event) = events.next().await {
            let alive = this.update(cx, |view, cx| view.handle_event(event, cx)).is_ok();
            if !alive {
                break;
            }
        }
    }

    fn handle_event(&mut self, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::Wakeup => {
                self.terminal.clear_wakeup();
                if !self.replaying {
                    if self.is_agent() {
                        self.agent.apply(AgentEvent::Output, Instant::now());
                    }
                    // 開いた直後のプロンプトは出力に数えない
                    if self.created.elapsed().as_millis() > 1500 && !self.typed_recently() {
                        self.last_output = Some(Instant::now());
                        self.unread = true;
                    }
                }
                // 出力で行がずれるため、探している間は当たりを数え直す（間を空けて）
                if self.search.as_ref().is_some_and(|s| s.refreshed.elapsed().as_millis() >= 300) {
                    self.refresh_matches(false, cx);
                }
                // 出力での描き直しは、全部の端末で共通の刻みにそろえる。打った直後は、文字の表示を遅らせないためすぐ描く
                let gap = if !self.shown() {
                    OUTPUT_REDRAW_GAP_HIDDEN
                } else if APP_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
                    OUTPUT_REDRAW_GAP
                } else {
                    OUTPUT_REDRAW_GAP_INACTIVE
                };
                let epoch = *OUTPUT_EPOCH.get_or_init(Instant::now);
                match output_redraw(epoch.elapsed(), gap, self.typed_recently(), self.output_pending.is_some()) {
                    OutputRedraw::Now => {
                        self.output_pending = None;
                        cx.notify();
                    }
                    OutputRedraw::After(wait) => {
                        self.output_pending = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(wait).await;
                            let _ = this.update(cx, |view, cx| {
                                view.output_pending = None;
                                cx.notify();
                            });
                        }));
                    }
                    OutputRedraw::Pending => {}
                }
            }
            TermEvent::Title(title) => {
                let parsed = agent::parse_title(&title);
                if parsed.text.is_some() {
                    self.agent_title = parsed.text;
                }
                self.title = Some(title).filter(|t| !t.trim().is_empty());
                // 作業中から入力待ちに変わったら、応答が終わったことを知らせる
                let finished = self.title_working && !parsed.working;
                self.title_working = parsed.working;
                self.agent.apply(AgentEvent::Title { working: parsed.working }, Instant::now());
                if finished && !self.replaying {
                    cx.emit(TerminalEvent::Attention { kind: Attention::Done, message: String::new() });
                }
                cx.emit(TerminalEvent::Changed);
            }
            TermEvent::ReplayStart => self.replaying = true,
            TermEvent::ReplayEnd => {
                self.replaying = false;
                // 流し直しで崩れた画面を、プログラムに描き直させる
                self.terminal.redraw();
                cx.notify();
            }
            TermEvent::Notify(message) => {
                cx.emit(TerminalEvent::Attention { kind: Attention::Done, message });
            }
            TermEvent::ResetTitle => {
                self.title = None;
                cx.emit(TerminalEvent::Changed);
            }
            TermEvent::Bell if self.replaying => {}
            TermEvent::Bell => {
                self.unseen_bell = true;
                cx.emit(TerminalEvent::Attention { kind: Attention::Bell, message: String::new() });
            }
            TermEvent::Clipboard(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            TermEvent::Exit => cx.emit(TerminalEvent::Exited),
        }
    }

    pub fn refresh_process(&mut self, cx: &mut Context<Self>) {
        let process = self.terminal.foreground();
        if process != self.process {
            let before = self.process.as_ref().map(|p| p.name.clone());
            let after = process.as_ref().map(|p| p.name.clone());
            // 別のプログラムに替わったら、前のエージェントの状態を捨てる
            if before != after && agent::is_agent(before.as_deref()) {
                self.agent.apply(AgentEvent::Reset, Instant::now());
                self.agent_title = None;
                self.title_working = false;
                self.activity = None;
                self.agent_session = None;
                self.subagents.clear();
            }
            if before != after {
                self.process_since = Instant::now();
            }
            self.process = process;
            cx.emit(TerminalEvent::Changed);
        }
    }

    pub fn cwd(&self) -> PathBuf {
        self.process.as_ref().and_then(|p| p.cwd.clone()).unwrap_or_else(|| self.start_cwd.clone())
    }

    /// 前面で claude が動いているか。フォームの知らせを打ち込んでよい相手かを見分ける
    pub fn runs_claude(&self) -> bool {
        self.process.as_ref().is_some_and(|p| p.name == "claude")
    }

    pub fn is_agent(&self) -> bool {
        agent::is_agent(self.process.as_ref().map(|p| p.name.as_str()))
    }

    /// 起動時に開き直していて、まだ端末を見せない間か。動いているプログラムが分かるまで待ち、
    /// エージェントの再開を打った端末は、エージェントが動き出すまで待つ。期限を過ぎたら端末を見せる
    pub fn is_opening(&self) -> bool {
        let Some((until, resume)) = self.opening else { return false };
        if Instant::now() >= until {
            return false;
        }
        match &self.process {
            None => true,
            Some(p) => resume && !agent::is_agent(Some(&p.name)),
        }
    }

    /// 主の窓の枠に置いたことを控える（窓を描くたびに、置いた端末について呼ぶ）
    pub fn mark_shown(&self) {
        self.shown_frame.set(FRAME.load(std::sync::atomic::Ordering::Relaxed));
    }

    // 今、画面に出ているか。小さいターミナルは別の窓に出すため、出ているものとして扱う
    fn shown(&self) -> bool {
        self.quick || self.shown_frame.get() == FRAME.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn agent_state(&self) -> AgentState {
        if self.is_agent() { self.agent.state(Instant::now()) } else { AgentState::Idle }
    }

    // 応答の終わり・許可待ちの知らせを状態に写す。seen は利用者が今その端末を見ているか
    pub fn mark_done(&mut self, message: &str, seen: bool, cx: &mut Context<Self>) {
        self.agent.apply(AgentEvent::Notification { message, seen }, Instant::now());
        cx.notify();
    }

    pub fn mark_seen(&mut self) {
        self.agent.apply(AgentEvent::Seen, Instant::now());
        self.unseen_bell = false;
        self.unread = false;
    }

    // 直近2秒以内に出力があった
    pub fn outputting(&self) -> bool {
        self.last_output.is_some_and(|t| t.elapsed().as_millis() < 2000)
    }

    fn typed_recently(&self) -> bool {
        self.last_input.is_some_and(|t| t.elapsed().as_millis() < 500)
    }

    // 一覧とタブに出す名前。付けた名前 > エージェントなどが出した題名 > 作業場所のフォルダ名の順。
    // 題名は前面がシェルでないときだけ使う（シェルの題名は作業場所の繰り返しで、見分けの役に立たない）
    pub fn display_name(&self) -> String {
        if let Some(name) = self.custom_name.as_ref().filter(|n| !n.trim().is_empty()) {
            return name.clone();
        }
        if self.ai_naming {
            return "名前を考え中…".into();
        }
        if self.is_agent() {
            if let Some(title) = &self.agent_title {
                return title.clone();
            }
            if let Some(title) = self.title.as_ref().map(|t| agent::parse_title(t)).and_then(|t| t.text) {
                return title;
            }
        } else if let Some(title) = self.ai_title.as_ref().filter(|t| !t.trim().is_empty()) {
            return title.clone();
        }
        folder_name(&self.cwd())
    }

    // 画面の1画面分の文字（許可の画面を読むため）
    pub fn screen_text(&self) -> String {
        let (lines, _, _) = self.screen_lines();
        lines.into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n")
    }

    // 書き込む（キーとして送る）
    pub fn send_keys(&mut self, text: &str) {
        self.agent.apply(AgentEvent::Input, Instant::now());
        self.terminal.write(text.as_bytes());
    }

    // 会話の入力欄の文を、打って Enter を押したのと同じように送る。
    // 複数行は貼り付けとして送る（改行で確定させないため）。Enter は貼り付けを CLI が取り込んだ後に送る
    pub fn submit_line(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.replace("\r\n", "\n");
        if !text.is_empty() {
            let bytes = if text.contains('\n') && self.mode().contains(TermMode::BRACKETED_PASTE) {
                format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
            } else {
                text.replace('\x1b', "").replace('\n', "\r").into_bytes()
            };
            self.write_input(&bytes, cx);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(80)).await;
            let _ = this.update(cx, |view, cx| view.write_input(b"\r", cx));
        })
        .detach();
    }

    // 会話の入力欄から送るキー（Esc での中断・メニューの選択など）
    pub fn press(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.write_input(bytes, cx);
    }

    // AI に渡す画面の末尾（最大40行・2,000字）
    // 最後に出力があってからの時間。出力が無ければ None
    pub fn since_output(&self) -> Option<std::time::Duration> {
        self.last_output.map(|t| t.elapsed())
    }

    pub fn screen_tail(&self) -> String {
        let text = self.tail_lines(40).join("\n");
        let chars: Vec<char> = text.chars().collect();
        chars[chars.len().saturating_sub(2000)..].iter().collect()
    }

    // 画面の末尾 n 行（末尾の空行を除く）。全体の一覧の縮小表示に使う
    pub fn tail_lines(&self, n: usize) -> Vec<String> {
        let term = self.terminal.term.lock();
        let grid = term.grid();
        let rows = grid.screen_lines();
        let cols = grid.columns();
        let mut lines: Vec<String> = (0..rows)
            .map(|row| {
                let line = &grid[Line(row as i32)];
                let mut text = String::with_capacity(cols);
                for col in 0..cols {
                    let cell = &line[Column(col)];
                    if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        text.push(cell.c);
                    }
                }
                text.trim_end().to_string()
            })
            .collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        let start = lines.len().saturating_sub(n);
        lines.split_off(start)
    }

    // 待っている名前を、手が空いていて入力欄が空なら /rename で送る。送れたら名前を返す
    pub fn flush_rename(&mut self) -> Option<String> {
        let name = self.pending_rename.clone()?;
        let program = self.process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        if !self.is_agent() || !(program == "claude" || program == "codex") {
            self.pending_rename = None;
            return None;
        }
        if matches!(self.agent_state(), AgentState::Working | AgentState::Waiting) {
            return None;
        }
        let (found, _) = self.agent_input_box()?;
        if !found.text.is_empty() {
            return None;
        }
        self.pending_rename = None;
        self.terminal.write(format!("/rename {name}\r").as_bytes());
        Some(name)
    }

    // 開き直したときに戻す情報を、常駐のプロセスに預ける
    pub fn save_meta(&self, workspace: &str) {
        let mut meta = serde_json::json!({ "workspace": workspace });
        if let Some(name) = &self.custom_name {
            meta["name"] = serde_json::Value::String(name.clone());
        }
        if let Some(title) = &self.ai_title {
            meta["aiTitle"] = serde_json::Value::String(title.clone());
        }
        if let Some(path) = &self.work_path {
            meta["workPath"] = serde_json::Value::String(path.display().to_string());
        }
        if self.bypass {
            meta["bypass"] = serde_json::Value::Bool(true);
        }
        if let Some(task) = &self.jarvis_task {
            meta["jarvisTask"] = serde_json::Value::String(task.clone());
        }
        if self.quick {
            meta["quick"] = serde_json::Value::Bool(true);
        }
        self.terminal.set_meta(&meta);
    }

    // Finder などから落としたパスを、打ったのと同じように送る
    pub fn input_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let text = terminal_paths(paths);
        if !text.is_empty() {
            self.write_input(text.as_bytes(), cx);
        }
    }

    fn mode(&self) -> TermMode {
        *self.terminal.term.lock().mode()
    }

    fn write_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.agent.apply(AgentEvent::Input, Instant::now());
        self.last_input = Some(Instant::now());
        self.blink_on = true;
        self.input_selection = None;
        {
            let mut term = self.terminal.term.lock();
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
        }
        self.terminal.write(bytes);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 検索欄など、中の部品に入力があるときはシェルへ送らない
        if !self.focus.is_focused(window) {
            return;
        }
        // 変換中の文字があるときは、確定・取り消しのキーを入力方式に任せる
        if self.marked_text.is_some() {
            return;
        }
        let m = &event.keystroke.modifiers;
        let mods = Mods { ctrl: m.control, alt: m.alt, shift: m.shift, cmd: m.platform };
        let app_cursor = self.mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = keys::to_bytes(&event.keystroke.key, mods, app_cursor) {
            self.write_input(&bytes, cx);
            cx.stop_propagation();
        }
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.input_selection.clone() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            return;
        }
        if let Some(text) = self.terminal.term.lock().selection_to_string() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
        let bytes = if self.mode().contains(TermMode::BRACKETED_PASTE) {
            // 貼り付けの終わりの印を中に含めると、残りがコマンドとして動くため取り除く
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        };
        self.write_input(&bytes, cx);
    }

    // 画面の各行（入力欄を探すため）
    fn screen_lines(&self) -> (Vec<crate::inputbox::LineInfo>, usize, usize) {
        let term = self.terminal.term.lock();
        let grid = term.grid();
        let (rows, cols) = (grid.screen_lines(), grid.columns());
        let offset = grid.display_offset() as i32;
        let mut lines = Vec::with_capacity(rows);
        for r in 0..rows {
            let line = &grid[Line(r as i32 - offset)];
            let mut text = String::new();
            let mut col_of = Vec::new();
            let mut dim = Vec::new();
            for c in 0..cols {
                let cell = &line[Column(c)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                text.push(cell.c);
                col_of.push(c);
                dim.push(cell.flags.contains(Flags::DIM));
            }
            let mid = &line[Column(cols / 2)];
            let bg = match mid.bg {
                Color::Named(NamedColor::Background) => None,
                Color::Named(n) => Some(0x1000_0000 | n as u32),
                Color::Indexed(i) => Some(0x2000_0000 | i as u32),
                Color::Spec(c) => Some(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32),
            };
            lines.push(crate::inputbox::LineInfo { text: text.trim_end().to_string(), cols: col_of, bg, dim });
        }
        let cursor = grid.cursor.point;
        let row = (cursor.line.0 + offset).max(0) as usize;
        (lines, cols, row)
    }

    /// 画面の下から探して、needle（小文字で比べる）を含む行の、最初の文字の色。
    /// 会話の画面で、CLI が出している許可のモードを端末と同じ色で出すため
    pub fn line_color(&self, needle: &str, theme: &Theme) -> Option<Rgb> {
        let term = self.terminal.term.lock();
        let grid = term.grid();
        let (rows, cols) = (grid.screen_lines(), grid.columns());
        let offset = grid.display_offset() as i32;
        for r in (0..rows).rev() {
            let line = &grid[Line(r as i32 - offset)];
            let text: String = (0..cols).map(|c| line[Column(c)].c).collect();
            if !text.to_lowercase().contains(needle) {
                continue;
            }
            let cell = (0..cols).map(|c| &line[Column(c)]).find(|cell| cell.c.is_alphanumeric())?;
            return Some(resolve_color(cell.fg, term.colors(), theme));
        }
        None
    }

    pub fn agent_input_box(&self) -> Option<(crate::inputbox::InputBox, Vec<Vec<usize>>)> {
        let (lines, cols, row) = self.screen_lines();
        let found = crate::inputbox::find(&lines, cols, row)?;
        Some((found, lines.into_iter().map(|l| l.cols).collect()))
    }

    fn select_all(&mut self, _: &SelectAll, _window: &mut Window, cx: &mut Context<Self>) {
        // エージェントの画面では、入力欄だけを選ぶ（見つからなければ全体）
        if self.is_agent() && cx.global::<Appearance>().config.agent_input_select
            && let Some((found, cols)) = self.agent_input_box()
        {
            let mut term = self.terminal.term.lock();
            term.selection = None;
            self.input_selection = None;
            if !found.text.is_empty() {
                let offset = term.grid().display_offset() as i32;
                let col = |row: usize, ch: usize| cols.get(row).and_then(|c| c.get(ch).copied()).unwrap_or(ch);
                let start = AlacPoint::new(Line(found.start.0 as i32 - offset), Column(col(found.start.0, found.start.1)));
                let end_ch = found.end.1.saturating_sub(1);
                let end = AlacPoint::new(Line(found.end.0 as i32 - offset), Column(col(found.end.0, end_ch)));
                let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
                selection.update(end, Side::Right);
                term.selection = Some(selection);
                self.input_selection = Some(found.text);
            }
            drop(term);
            cx.notify();
            return;
        }
        self.input_selection = None;
        let mut term = self.terminal.term.lock();
        let top = AlacPoint::new(Line(-(term.history_size() as i32)), Column(0));
        let bottom = AlacPoint::new(Line(term.screen_lines() as i32 - 1), Column(term.columns().saturating_sub(1)));
        let mut selection = Selection::new(SelectionType::Simple, top, Side::Left);
        selection.update(bottom, Side::Right);
        term.selection = Some(selection);
        drop(term);
        cx.notify();
    }

    fn clear(&mut self, _: &Clear, _window: &mut Window, cx: &mut Context<Self>) {
        let alt_screen = {
            let mut term = self.terminal.term.lock();
            term.grid_mut().clear_history();
            term.selection = None;
            term.mode().contains(TermMode::ALT_SCREEN)
        };
        // 全画面のプログラムには ⌃L を送らない（プログラムの操作として受け取られるため）
        if !alt_screen {
            self.terminal.write(b"\x0c");
        }
        cx.notify();
    }

    fn open_search(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.terminal.term.lock().selection_to_string().filter(|t| !t.contains('\n') && !t.is_empty());
        if self.search.is_none() {
            let input = cx.new(|cx| TextInput::new("端末の中を探す", cx));
            let subscription = cx.subscribe_in(&input, window, |view, _, event, window, cx| match event {
                InputEvent::Changed => view.refresh_matches(true, cx),
                InputEvent::Submit { shift } => view.step_search(!shift, cx),
                InputEvent::Cancel => view.close_search(window, cx),
                _ => {}
            });
            self.search = Some(Search { input, matches: Vec::new(), index: None, refreshed: Instant::now(), _subscription: subscription });
        }
        let Some(search) = &self.search else { return };
        let input = search.input.clone();
        input.update(cx, |input, cx| {
            if let Some(text) = &selected {
                input.set_text(text, cx);
            }
            input.select_all_text(cx);
        });
        window.focus(&input.focus_handle(cx), cx);
        self.refresh_matches(true, cx);
    }

    fn find_next(&mut self, _: &FindNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_none() {
            self.open_search(&Find, window, cx);
        }
        self.step_search(true, cx);
    }

    fn find_prev(&mut self, _: &FindPrev, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_none() {
            self.open_search(&Find, window, cx);
        }
        self.step_search(false, cx);
    }

    // 当たりを数え直す。pick なら表示している範囲の最初の当たりを選び直す
    fn refresh_matches(&mut self, pick: bool, cx: &mut Context<Self>) {
        let Some(search) = self.search.as_mut() else { return };
        let query = search.input.read(cx).text().to_string();
        let term = self.terminal.term.lock();
        let previous = search.index.and_then(|i| search.matches.get(i)).map(|m| *m.start());
        search.matches = search::find_all(&term, &query);
        search.refreshed = Instant::now();
        search.index = if pick {
            search::first_visible(&search.matches, Line(-(term.grid().display_offset() as i32)))
        } else {
            previous
                .and_then(|p| search.matches.iter().position(|m| *m.start() >= p))
                .or_else(|| search::first_visible(&search.matches, Line(0)))
        };
        drop(term);
        if pick {
            self.reveal_match();
        }
        cx.notify();
    }

    fn step_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(search) = self.search.as_mut() else { return };
        search.index = search::step(search.index, search.matches.len(), forward);
        self.reveal_match();
        cx.notify();
    }

    fn reveal_match(&mut self) {
        let Some(search) = &self.search else { return };
        if let Some(m) = search.index.and_then(|i| search.matches.get(i)) {
            self.terminal.term.lock().scroll_to_point(*m.start());
        }
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    // 指を置いているリンクの下に、開き方を出す
    fn render_link_hint(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let link = self.hover_link.as_ref()?;
        let chrome = cx.global::<Appearance>().chrome.clone();
        let l = self.layout;
        let offset = self.terminal.term.lock().grid().display_offset() as i32;
        let (line, col, _) = *link.cells.last()?;
        let row = line + offset + 1;
        let x = l.origin.x - l.bounds_origin.x + l.cell_width * col as f32;
        let mut y = l.origin.y - l.bounds_origin.y + l.line_height * row as f32 + px(2.0);
        if row as usize >= l.rows {
            y = l.origin.y - l.bounds_origin.y + l.line_height * (row - 2) as f32 - px(22.0);
        }
        Some(
            div()
                .absolute()
                .left(x)
                .top(y)
                .px_2()
                .py(px(2.0))
                .rounded_md()
                .border_1()
                .border_color(hsla(chrome.border, 1.0))
                .bg(hsla(chrome.bg_active, 1.0))
                .text_color(hsla(chrome.text, 1.0))
                .text_xs()
                .child("⌘クリックか右クリックで開く")
                .into_any_element(),
        )
    }

    fn render_search(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let search = self.search.as_ref()?;
        let chrome = cx.global::<Appearance>().chrome.clone();
        let query = search.input.read(cx).text().to_string();
        let label = search::count_label(search.index, search.matches.len(), &query);
        let button = |id: &'static str, text: &'static str, tip: &'static str| {
            div()
                .id(id)
                .px_1()
                .rounded_sm()
                .text_color(hsla(chrome.text_muted, 1.0))
                .hover(|s| s.bg(hsla(chrome.bg_hover, 1.0)).text_color(hsla(chrome.text, 1.0)))
                .tooltip(move |_, cx| crate::tooltip::text(tip, cx))
                .child(text)
        };
        Some(
            div()
                .id("term-search")
                .absolute()
                .top(px(6.0))
                .right(px(14.0))
                .w(px(320.0))
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(hsla(chrome.border, 1.0))
                .bg(hsla(chrome.bg, 1.0))
                .text_sm()
                .text_color(hsla(chrome.text, 1.0))
                .shadow_md()
                .cursor_default()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(div().flex_1().min_w_0().child(search.input.clone()))
                .child(div().flex_none().text_xs().text_color(hsla(chrome.text_muted, 1.0)).child(label))
                .child(button("search-prev", "↑", "前へ（⇧Enter）").on_click(cx.listener(|v, _, _, cx| v.step_search(false, cx))))
                .child(button("search-next", "↓", "次へ（Enter・⌘G）").on_click(cx.listener(|v, _, _, cx| v.step_search(true, cx))))
                .child(button("search-close", "×", "閉じる（Esc）").on_click(cx.listener(|v, _, w, cx| v.close_search(w, cx))))
                .into_any_element(),
        )
    }

    fn grid_point(&self, position: Point<Pixels>, display_offset: usize) -> (AlacPoint, Side) {
        let l = self.layout;
        if l.cols == 0 || l.rows == 0 {
            return (AlacPoint::new(Line(0), Column(0)), Side::Left);
        }
        let x = ((position.x - l.origin.x) / l.cell_width).max(0.0);
        let y = ((position.y - l.origin.y) / l.line_height).max(0.0);
        let col = (x.floor() as usize).min(l.cols - 1);
        let row = (y.floor() as usize).min(l.rows - 1);
        let side = if x.fract() > 0.5 { Side::Right } else { Side::Left };
        (AlacPoint::new(Line(row as i32 - display_offset as i32), Column(col)), side)
    }

    fn mouse_report(&self, button: u8, pressed: bool, position: Point<Pixels>, mods: &gpui::Modifiers) -> Option<Vec<u8>> {
        let mode = self.mode();
        if !mode.intersects(TermMode::MOUSE_MODE) {
            return None;
        }
        let (point, _) = self.grid_point(position, 0);
        let (col, row) = (point.column.0 + 1, point.line.0.max(0) as usize + 1);
        let code = button + if mods.shift { 4 } else { 0 } + if mods.alt { 8 } else { 0 } + if mods.control { 16 } else { 0 };
        if mode.contains(TermMode::SGR_MOUSE) {
            return Some(format!("\x1b[<{code};{col};{row}{}", if pressed { 'M' } else { 'm' }).into_bytes());
        }
        if col > 223 || row > 223 {
            return None;
        }
        let code = if pressed { code } else { 3 + (code & !3) };
        Some(vec![0x1b, b'[', b'M', 32 + code, 32 + col as u8, 32 + row as u8])
    }

    fn uses_mouse(&self, mods: &gpui::Modifiers) -> bool {
        // ⇧ か ⌥ を押しているときは、プログラムがマウスを使っていても文字を選べるようにする（Electron 版の macOptionClickForcesSelection と同じ）
        !mods.shift && !mods.alt && self.mode().intersects(TermMode::MOUSE_MODE)
    }

    // ボタンを押したままの移動（1002）か、すべての移動（1003）を求められていれば、移動を送る。
    // 同じ桁・行の中の移動は送らない
    fn report_motion(&mut self, event: &MouseMoveEvent) {
        let mode = self.mode();
        let button = match event.pressed_button {
            Some(MouseButton::Left) => 0,
            Some(MouseButton::Middle) => 1,
            Some(MouseButton::Right) => 2,
            Some(_) => return,
            None if mode.contains(TermMode::MOUSE_MOTION) => 3,
            None => return,
        };
        if button != 3 && !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
            return;
        }
        let (point, _) = self.grid_point(event.position, 0);
        let cell = (point.line.0, point.column.0);
        if self.last_motion_cell == Some(cell) {
            return;
        }
        self.last_motion_cell = Some(cell);
        if let Some(bytes) = self.mouse_report(button + 32, true, event.position, &event.modifiers) {
            self.terminal.write(&bytes);
        }
    }

    // 折り返しでつながった1行の文字と、各文字の行・桁
    fn logical_line(&self, line: Line) -> (String, Vec<(i32, usize, usize)>) {
        let term = self.terminal.term.lock();
        let grid = term.grid();
        let cols = grid.columns();
        let top = term.topmost_line();
        let bottom = term.bottommost_line();
        if line < top || line > bottom {
            return (String::new(), Vec::new());
        }
        let wrapped = |l: Line| l >= top && l <= bottom && grid[l][Column(cols - 1)].flags.contains(Flags::WRAPLINE);
        let mut first = line;
        while first > top && wrapped(first - 1) {
            first = first - 1;
        }
        let mut last = line;
        while last < bottom && wrapped(last) {
            last = last + 1;
        }
        let mut text = String::new();
        let mut cells = Vec::new();
        let mut l = first;
        while l <= last {
            for col in 0..cols {
                let cell = &grid[l][Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
                text.push(cell.c);
                cells.push((l.0, col, col + width));
            }
            l = l + 1;
        }
        (text, cells)
    }

    // claude や codex は長い行を自分で改行して折り返すため、端末の折り返しの印が付かない。
    // 行の右端まで URL やパスの字が続き、次の行が字下げの後にその続きで始まるときは、1つの文としてつなぐ
    fn linked_text(&self, line: Line) -> (String, Vec<(i32, usize, usize)>) {
        let cols = self.terminal.term.lock().grid().columns();
        let (mut text, mut cells) = self.logical_line(line);
        let first = cells.first().map(|c| Line(c.0)).unwrap_or(line);
        let last = cells.last().map(|c| Line(c.0)).unwrap_or(line);
        let mut up = first;
        for _ in 0..6 {
            let (prev, prev_cells) = self.logical_line(up - 1);
            if prev_cells.is_empty() || !continues(&prev, &prev_cells, &text, cols) {
                break;
            }
            let (head, head_cells) = trim_join(&prev, &prev_cells, true);
            let (tail, tail_cells) = trim_join(&text, &cells, false);
            text = head + &tail;
            cells = head_cells.into_iter().chain(tail_cells).collect();
            up = Line(prev_cells[0].0);
        }
        let mut down = last;
        for _ in 0..6 {
            let (next, next_cells) = self.logical_line(down + 1);
            if next_cells.is_empty() || !continues(&text, &cells, &next, cols) {
                break;
            }
            let (head, head_cells) = trim_join(&text, &cells, true);
            let (tail, tail_cells) = trim_join(&next, &next_cells, false);
            text = head + &tail;
            cells = head_cells.into_iter().chain(tail_cells).collect();
            down = Line(next_cells.last().map(|c| c.0).unwrap_or(down.0));
        }
        (text, cells)
    }

    fn link_at(&self, position: Point<Pixels>) -> Option<HoverLink> {
        let offset = self.terminal.term.lock().grid().display_offset();
        let (point, _) = self.grid_point(position, offset);
        let (text, cells) = self.linked_text(point.line);
        let at = cells.iter().position(|(l, from, to)| *l == point.line.0 && (*from..*to).contains(&point.column.0))?;
        let found = crate::links::find(&text).into_iter().find(|f| (f.start..f.end).contains(&at))?;
        // パスは、実際にあるものだけをリンクにする（形だけ似た語に下線を引かない）
        if matches!(found.target, crate::links::Target::Path { .. })
            && crate::links::resolve(&found.target, &self.cwd(), self.work_path.as_deref(), &crate::config::home_dir()).is_none()
        {
            return None;
        }
        // 行ごとの桁の範囲にまとめる
        let mut spans: Vec<(i32, usize, usize)> = Vec::new();
        for (l, from, to) in &cells[found.start..found.end.min(cells.len())] {
            match spans.last_mut() {
                Some((sl, _, end)) if sl == l => *end = *to,
                _ => spans.push((*l, *from, *to)),
            }
        }
        Some(HoverLink { cells: spans, target: found.target })
    }

    fn update_hover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let hover = self.link_at(position);
        if hover != self.hover_link {
            self.hover_link = hover;
            cx.notify();
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // ⌘クリックか右クリックでリンクを開く。リンクの外の右クリックは止めない
        if (event.button == MouseButton::Left && event.modifiers.platform) || event.button == MouseButton::Right {
            if let Some(link) = self.link_at(event.position) {
                cx.emit(TerminalEvent::OpenLink(link.target, event.modifiers.shift));
                return;
            }
        }
        if self.uses_mouse(&event.modifiers) {
            let button = match event.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            self.last_motion_cell = None;
            if let Some(bytes) = self.mouse_report(button, true, event.position, &event.modifiers) {
                self.terminal.write(&bytes);
            }
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        let mut term = self.terminal.term.lock();
        let (point, side) = self.grid_point(event.position, term.grid().display_offset());
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        term.selection = Some(Selection::new(kind, point, side));
        drop(term);
        self.input_selection = None;
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button.is_none() {
            self.update_hover(event.position, cx);
        }
        if !self.selecting && self.uses_mouse(&event.modifiers) {
            self.report_motion(event);
            return;
        }
    }

    // 選んでいる間の指の動き。枠の外へ出ても届くよう、窓全体の動きから呼ぶ（要素の上の動きは、外へ出ると届かない）
    fn drag_update(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.selecting {
            return;
        }
        self.extend_selection(position, cx);
        // 上下の端から1行以内か外にいれば、深く入るほど速く、過去の出力のほうへ送り続ける
        let l = self.layout;
        let (top, bottom) = (l.origin.y, l.origin.y + l.line_height * l.rows as f32);
        let d = if position.y < top + l.line_height {
            -f32::from(top + l.line_height - position.y)
        } else if position.y > bottom - l.line_height {
            f32::from(position.y - (bottom - l.line_height))
        } else {
            0.0
        };
        if d == 0.0 {
            self.drag_edge = None;
            return;
        }
        self.drag_edge = Some((d, position));
        if self.drag_task.is_some() {
            return;
        }
        self.drag_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(40)).await;
                let go_on = this
                    .update(cx, |v, cx| {
                        let Some((d, at)) = v.drag_edge.filter(|_| v.selecting) else {
                            v.drag_task = None;
                            return false;
                        };
                        let lines = (d.abs() / f32::from(v.layout.line_height).max(1.0)).ceil().clamp(1.0, 6.0) as i32;
                        // Delta は正で過去の出力（上）へ送る
                        v.terminal.term.lock().scroll_display(Scroll::Delta(if d < 0.0 { lines } else { -lines }));
                        v.extend_selection(at, cx);
                        true
                    })
                    .unwrap_or(false);
                if !go_on {
                    break;
                }
            }
        }));
    }

    fn extend_selection(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let mut term = self.terminal.term.lock();
        let (point, side) = self.grid_point(position, term.grid().display_offset());
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
        drop(term);
        cx.notify();
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.uses_mouse(&event.modifiers) {
            let button = match event.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            if let Some(bytes) = self.mouse_report(button, false, event.position, &event.modifiers) {
                self.terminal.write(&bytes);
            }
            return;
        }
        if self.selecting {
            self.selecting = false;
            self.drag_edge = None;
            self.drag_task = None;
            let mut term = self.terminal.term.lock();
            if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                term.selection = None;
            }
            drop(term);
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let line_height = self.layout.line_height.max(px(1.0));
        let delta = match event.delta {
            ScrollDelta::Pixels(p) => p.y / line_height,
            ScrollDelta::Lines(l) => l.y,
        };
        self.scroll_remainder += delta;
        let lines = self.scroll_remainder.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_remainder -= lines as f32;
        let mode = self.mode();
        if self.uses_mouse(&event.modifiers) {
            let button = if lines > 0 { 64 } else { 65 };
            for _ in 0..lines.unsigned_abs() {
                if let Some(bytes) = self.mouse_report(button, true, event.position, &event.modifiers) {
                    self.terminal.write(&bytes);
                }
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // 全画面のプログラム（less など）には、上下のキーとして送る
            let key = if lines > 0 { b'A' } else { b'B' };
            let prefix: &[u8] = if mode.contains(TermMode::APP_CURSOR) { b"\x1bO" } else { b"\x1b[" };
            let mut bytes = Vec::new();
            for _ in 0..lines.unsigned_abs() {
                bytes.extend_from_slice(prefix);
                bytes.push(key);
            }
            self.terminal.write(&bytes);
        } else {
            self.terminal.term.lock().scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .cursor(gpui::CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear))
            .on_action(cx.listener(Self::open_search))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_prev))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .relative()
            .child(TerminalElement { view: cx.entity() })
            .children(self.render_link_hint(cx))
            .children(self.render_search(cx))
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let len = self.marked_text.as_ref().map(|t| t.encode_utf16().count()).unwrap_or(0);
        Some(UTF16Selection { range: len..len, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_text.as_ref().map(|t| 0..t.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked_text = None;
        cx.notify();
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked_text = None;
        if !text.is_empty() {
            self.write_input(text.as_bytes(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    // 変換候補の窓をカーソルの位置に出す
    fn bounds_for_range(&mut self, _: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let l = self.layout;
        let term = self.terminal.term.lock();
        let cursor = term.grid().cursor.point;
        let row = cursor.line.0 + term.grid().display_offset() as i32;
        Some(Bounds::new(
            point(l.origin.x + l.cell_width * cursor.column.0 as f32, l.origin.y + l.line_height * row as f32),
            size(l.cell_width, l.line_height),
        ))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

struct TerminalElement {
    view: Entity<TerminalView>,
}

struct TextPiece {
    origin: Point<Pixels>,
    line: ShapedLine,
    color: gpui::Hsla,
    // 下線・取り消し線が付くものと、ほかの文字の上に重ねるものは、gpui の1行の描画に任せて別の層にする
    separate: bool,
}

// gpui の1行の描画（ShapedLine::paint）は1回ごとに層を1つ作り、層の数だけ描く順の計算が走る。
// 色分けの多い画面では層が数千になるため、飾りの無い文字は呼び出し側の1つの層へ字形をじかに置く
fn paint_glyphs(piece: &TextPiece, line_height: Pixels, window: &mut Window) {
    let baseline = (line_height - piece.line.ascent - piece.line.descent) / 2. + piece.line.ascent;
    for run in &piece.line.runs {
        for glyph in &run.glyphs {
            let origin = point(piece.origin.x + glyph.position.x, piece.origin.y + baseline + glyph.position.y);
            let _ = if glyph.is_emoji {
                window.paint_emoji(origin, run.font_id, glyph.id, piece.line.font_size)
            } else {
                window.paint_glyph(origin, run.font_id, glyph.id, piece.line.font_size, piece.color)
            };
        }
    }
}

// 描く順: 背景 → カーソルの四角 → 文字 → 変換中の文字
pub struct Frame {
    layout: Layout,
    quads: Vec<PaintQuad>,
    cursor: Vec<PaintQuad>,
    texts: Vec<TextPiece>,
    overlay_quads: Vec<PaintQuad>,
    overlay_texts: Vec<TextPiece>,
}

fn indexed_color(index: u8, theme: &Theme) -> Rgb {
    match index {
        0..=15 => theme.palette[index as usize],
        16..=231 => {
            const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let i = index - 16;
            Rgb(STEPS[(i / 36) as usize], STEPS[(i / 6 % 6) as usize], STEPS[(i % 6) as usize])
        }
        _ => {
            let v = 8 + 10 * (index - 232);
            Rgb(v, v, v)
        }
    }
}

fn resolve_color(color: Color, colors: &Colors, theme: &Theme) -> Rgb {
    let from = |c: alacritty_terminal::vte::ansi::Rgb| Rgb(c.r, c.g, c.b);
    match color {
        Color::Spec(c) => from(c),
        Color::Indexed(i) => colors[i as usize].map(from).unwrap_or_else(|| indexed_color(i, theme)),
        Color::Named(name) => {
            if let Some(c) = colors[name as usize] {
                return from(c);
            }
            let index = name as usize;
            match name {
                NamedColor::Foreground | NamedColor::BrightForeground => theme.foreground,
                NamedColor::DimForeground => theme.foreground.mix(theme.background, 0.33),
                NamedColor::Background => theme.background,
                NamedColor::Cursor => theme.cursor,
                _ if index < 16 => theme.palette[index],
                _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&index) => {
                    theme.palette[index - NamedColor::DimBlack as usize].mix(theme.background, 0.33)
                }
                _ => theme.foreground,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct CellStyle {
    fg: Rgb,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Frame;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Frame {
        let appearance = cx.global::<Appearance>();
        let theme = appearance.theme.clone();
        let selection_bg = appearance.chrome.selection;
        let accent = appearance.chrome.accent;
        let font = appearance.font.clone();
        let font_size = appearance.font_size;
        let padding = point(px(appearance.config.padding_x), px(appearance.config.padding_y));
        let cursor_style = appearance.config.cursor_style.clone();
        let minimum_contrast = appearance.config.minimum_contrast;
        let mut contrast_cache: std::collections::HashMap<(Rgb, Rgb), Rgb> = std::collections::HashMap::new();
        let text_system = window.text_system().clone();
        let font_id = text_system.resolve_font(&font);
        let cell_width = text_system.advance(font_id, font_size, 'm').map(|s| s.width).unwrap_or(font_size * 0.6);
        let line_height = (text_system.ascent(font_id, font_size) + text_system.descent(font_id, font_size).abs()).ceil();
        let origin = bounds.origin + padding;
        let cols = (((bounds.size.width - padding.x * 2.0) / cell_width).floor() as usize).max(2);
        let rows = (((bounds.size.height - padding.y * 2.0) / line_height).floor() as usize).max(1);
        let layout = Layout { bounds_origin: bounds.origin, origin, cell_width, line_height, cols, rows };

        let focused = self.view.read(cx).focus.is_focused(window);
        let blink_hidden = focused && !self.view.read(cx).blink_on;
        let marked = self.view.read(cx).marked_text.clone();
        self.view.update(cx, |view, _| {
            view.layout = layout;
            view.terminal.resize(GridSize { cols: cols as u16, rows: rows as u16 }, f32::from(cell_width) as u16, f32::from(line_height) as u16);
        });

        let view = self.view.read(cx);
        let term = view.terminal.term.lock();
        let content = term.renderable_content();
        let display_offset = content.display_offset as i32;
        let selection = content.selection;
        let colors = content.colors;
        let mut quads = Vec::new();
        let mut texts = Vec::new();
        let cell_origin = |row: i32, col: usize| point(origin.x + cell_width * col as f32, origin.y + line_height * row as f32);

        // 行ごとに、同じ見た目の続く文字をまとめて1回で描く
        let mut run: Option<(i32, usize, CellStyle, String)> = None;
        let mut bg_run: Option<(i32, usize, usize, Rgb)> = None;
        let flush_text = |run: &mut Option<(i32, usize, CellStyle, String)>, texts: &mut Vec<TextPiece>, force: Option<Pixels>| {
            if let Some((row, col, style, text)) = run.take() {
                if text.trim().is_empty() {
                    return;
                }
                let mut f = font.clone();
                if style.bold {
                    f.weight = FontWeight::BOLD;
                }
                if style.italic {
                    f.style = FontStyle::Italic;
                }
                let color = hsla(style.fg, 1.0);
                let text_run = TextRun {
                    len: text.len(),
                    font: f,
                    color,
                    background_color: None,
                    underline: style.underline.then(|| UnderlineStyle { color: Some(color), thickness: px(1.0), wavy: false }),
                    strikethrough: style.strike.then(|| StrikethroughStyle { color: Some(color), thickness: px(1.0) }),
                };
                let line = text_system.shape_line(SharedString::from(text), font_size, &[text_run], force);
                texts.push(TextPiece { origin: cell_origin(row, col), line, color, separate: style.underline || style.strike });
            }
        };
        let flush_bg = |bg_run: &mut Option<(i32, usize, usize, Rgb)>, quads: &mut Vec<PaintQuad>| {
            if let Some((row, start, end, color)) = bg_run.take() {
                let o = cell_origin(row, start);
                quads.push(fill(Bounds::new(o, size(cell_width * (end - start) as f32, line_height)), hsla(color, 1.0)));
            }
        };

        for indexed in content.display_iter {
            let cell = indexed.cell;
            let row = indexed.point.line.0 + display_offset;
            let col = indexed.point.column.0;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let mut fg = resolve_color(cell.fg, colors, &theme);
            let mut bg = resolve_color(cell.bg, colors, &theme);
            let mut default_bg = matches!(cell.bg, Color::Named(NamedColor::Background));
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
                default_bg = false;
            }
            if cell.flags.contains(Flags::DIM) {
                fg = fg.mix(bg, 0.33);
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            } else if minimum_contrast > 1.0 {
                fg = *contrast_cache.entry((fg, bg)).or_insert_with(|| ensure_contrast(fg, bg, minimum_contrast));
            }
            if selection.is_some_and(|s| s.contains(indexed.point)) {
                bg = selection_bg;
                default_bg = false;
            }
            let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };

            // 背景
            match (&mut bg_run, default_bg) {
                (Some((r, _, end, color)), false) if *r == row && *end == col && *color == bg => *end = col + width,
                (_, false) => {
                    flush_bg(&mut bg_run, &mut quads);
                    bg_run = Some((row, col, col + width, bg));
                }
                (_, true) => flush_bg(&mut bg_run, &mut quads),
            }

            // 文字
            let style = CellStyle {
                fg,
                bold: cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strike: cell.flags.contains(Flags::STRIKEOUT),
            };
            let mut text = cell.c.to_string();
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra);
            }
            if width == 2 {
                // 全角の文字は1字ずつ、2マスの位置に置く
                flush_text(&mut run, &mut texts, Some(cell_width));
                run = Some((row, col, style, text));
                flush_text(&mut run, &mut texts, None);
                continue;
            }
            match &mut run {
                Some((r, start, s, t)) if *r == row && *s == style && *start + t.chars().filter(|c| !is_zero_width(*c)).count() == col => {
                    t.push_str(&text)
                }
                _ => {
                    flush_text(&mut run, &mut texts, Some(cell_width));
                    run = Some((row, col, style, text));
                }
            }
        }
        flush_text(&mut run, &mut texts, Some(cell_width));
        flush_bg(&mut bg_run, &mut quads);

        // 指を置いているリンクの下線
        if let Some(link) = &view.hover_link {
            let color = hsla(accent, 1.0);
            for (line, from, to) in &link.cells {
                let row = line + display_offset;
                if (0..rows as i32).contains(&row) {
                    let o = cell_origin(row, *from);
                    quads.push(fill(Bounds::new(point(o.x, o.y + line_height - px(1.5)), size(cell_width * (to - from) as f32, px(1.0))), color));
                }
            }
        }

        // 探している文字の当たり。選んでいる当たりは強調色で示す
        if let Some(search) = &view.search {
            let match_bg = hsla(selection_bg, 0.85);
            let active_bg = hsla(accent.mix(theme.background, 0.35), 1.0);
            for (i, m) in search.matches.iter().enumerate() {
                let (start, end) = (*m.start(), *m.end());
                let first = start.line.0 + display_offset;
                let last = end.line.0 + display_offset;
                if last < 0 || first >= rows as i32 {
                    continue;
                }
                let color = if Some(i) == search.index { active_bg } else { match_bg };
                for row in first.max(0)..=last.min(rows as i32 - 1) {
                    let from = if row == first { start.column.0 } else { 0 };
                    let to = if row == last { end.column.0 + 1 } else { cols };
                    if to > from {
                        quads.push(fill(Bounds::new(cell_origin(row, from), size(cell_width * (to - from) as f32, line_height)), color));
                    }
                }
            }
        }

        // カーソル
        let mut cursor = Vec::new();
        let cursor_point = content.cursor.point;
        let cursor_row = cursor_point.line.0 + display_offset;
        if content.cursor.shape != CursorShape::Hidden && !blink_hidden && (0..rows as i32).contains(&cursor_row) && marked.is_none() {
            let o = cell_origin(cursor_row, cursor_point.column.0);
            let wide = term.grid()[cursor_point].flags.contains(Flags::WIDE_CHAR);
            let w = if wide { cell_width * 2.0 } else { cell_width };
            let color = hsla(theme.cursor, 1.0);
            let shape = match (content.cursor.shape, cursor_style.as_str()) {
                (CursorShape::Block, "bar") => CursorShape::Beam,
                (CursorShape::Block, "underline") => CursorShape::Underline,
                (shape, _) => shape,
            };
            match shape {
                _ if !focused => cursor.push(outline(Bounds::new(o, size(w, line_height)), color, gpui::BorderStyle::Solid)),
                CursorShape::Beam => cursor.push(fill(Bounds::new(o, size(px(2.0), line_height)), color)),
                CursorShape::Underline => {
                    cursor.push(fill(Bounds::new(point(o.x, o.y + line_height - px(2.0)), size(w, px(2.0))), color))
                }
                _ => {
                    cursor.push(fill(Bounds::new(o, size(w, line_height)), color));
                    let cell = &term.grid()[cursor_point];
                    if cell.c != ' ' {
                        let text_run = TextRun {
                            len: cell.c.len_utf8(),
                            font: font.clone(),
                            color: hsla(theme.cursor_text, 1.0),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line = text_system.shape_line(SharedString::from(cell.c.to_string()), font_size, &[text_run], None);
                        // カーソルの下の文字は、元の文字の上に重ねる
                        texts.push(TextPiece { origin: o, line, color: hsla(theme.cursor_text, 1.0), separate: true });
                    }
                }
            }
        }

        // 変換中の文字は、カーソルの位置に下線付きで重ねる
        let mut overlay_quads = Vec::new();
        let mut overlay_texts = Vec::new();
        if let Some(marked) = marked
            && (0..rows as i32).contains(&cursor_row)
        {
            let o = cell_origin(cursor_row, cursor_point.column.0);
            let color = hsla(theme.foreground, 1.0);
            let text_run = TextRun {
                len: marked.len(),
                font: font.clone(),
                color,
                background_color: None,
                underline: Some(UnderlineStyle { color: Some(color), thickness: px(1.0), wavy: false }),
                strikethrough: None,
            };
            let line = text_system.shape_line(SharedString::from(marked), font_size, &[text_run], None);
            overlay_quads.push(fill(Bounds::new(o, size(line.width, line_height)), hsla(theme.background, 1.0)));
            overlay_texts.push(TextPiece { origin: o, line, color, separate: true });
        }

        Frame { layout, quads, cursor, texts, overlay_quads, overlay_texts }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        frame: &mut Frame,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.view.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);
        // 選んでいる間は、枠の外の指の動きも受ける
        if self.view.read(cx).selecting {
            let view = self.view.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Bubble && event.pressed_button == Some(MouseButton::Left) {
                    view.update(cx, |v, cx| v.drag_update(event.position, cx));
                }
            });
        }
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for quad in frame.quads.drain(..) {
                window.paint_quad(quad);
            }
            let line_height = frame.layout.line_height;
            for quad in frame.cursor.drain(..) {
                window.paint_quad(quad);
            }
            let mut separate = Vec::new();
            window.paint_layer(|window| {
                for piece in frame.texts.drain(..) {
                    if piece.separate {
                        separate.push(piece);
                    } else {
                        paint_glyphs(&piece, line_height, window);
                    }
                }
            });
            for piece in separate {
                let _ = piece.line.paint(piece.origin, line_height, TextAlign::Left, None, window, cx);
            }
            for quad in frame.overlay_quads.drain(..) {
                window.paint_quad(quad);
            }
            for piece in frame.overlay_texts.drain(..) {
                let _ = piece.line.paint(piece.origin, line_height, TextAlign::Left, None, window, cx);
            }
        });
    }
}

// 作業場所のフォルダ名。ホームは「ターミナル」と出す（「~」だけでは何の行か分かりにくい）
pub fn folder_name(cwd: &Path) -> String {
    if cwd == crate::config::home_dir() || cwd.as_os_str().is_empty() || cwd == Path::new("/") {
        return "ターミナル".into();
    }
    cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "ターミナル".into())
}

pub fn escape_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if " \t'\"\\$`!&*()[]{};<>?|#~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub fn terminal_paths(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    let mut text = paths.iter().map(|p| escape_path(&p.display().to_string())).collect::<Vec<_>>().join(" ");
    text.push(' ');
    text
}

// 出力での描き直しの刻み。このアプリのどの窓も前面に無い間は粗くする
const OUTPUT_REDRAW_GAP: Duration = Duration::from_millis(33);
const OUTPUT_REDRAW_GAP_INACTIVE: Duration = Duration::from_millis(200);
// 枠に出していない端末（別のタブ・会話の画面の裏）の刻み。左の一覧の状態が追えれば足りる。
// 端末の出力は、左の一覧がその端末を読むため窓全体を描き直す。考え中の claude が多いと、出していない端末の出力だけで
// 窓を毎秒 30 回描き直し、PC 全体の入力が遅れていた
const OUTPUT_REDRAW_GAP_HIDDEN: Duration = Duration::from_millis(1000);
// 主の窓を描いた回の番号。枠に置いた端末は、その回の番号を控える。控えが今の回なら、枠に出ている
static FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 主の窓を描き始めるときに呼ぶ
pub(crate) fn next_frame() {
    FRAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}
// 刻みの起点。全部の端末で共通にし、同じフレームで描き直す
static OUTPUT_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
// このアプリのどれかの窓が前面にあるか。TerpApp が1秒ごとに書く
pub(crate) static APP_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[derive(Debug, PartialEq)]
enum OutputRedraw {
    Now,
    After(Duration),
    Pending,
}

// since_epoch は刻みの起点からの時間。出力は次の刻みまで待って1回にまとめる
fn output_redraw(since_epoch: Duration, gap: Duration, typed_recently: bool, pending: bool) -> OutputRedraw {
    if typed_recently {
        OutputRedraw::Now
    } else if pending {
        OutputRedraw::Pending
    } else {
        let into = Duration::from_nanos((since_epoch.as_nanos() % gap.as_nanos()) as u64);
        OutputRedraw::After(gap - into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 出力での描き直しは次の刻みで1回にまとめる() {
        let ms = Duration::from_millis;
        assert_eq!(output_redraw(ms(10), ms(33), false, false), OutputRedraw::After(ms(23)));
        assert_eq!(output_redraw(ms(76), ms(33), false, false), OutputRedraw::After(ms(23)));
        assert_eq!(output_redraw(ms(10), ms(33), false, true), OutputRedraw::Pending);
        // 前面に無い間の粗い刻み
        assert_eq!(output_redraw(ms(250), ms(200), false, false), OutputRedraw::After(ms(150)));
        // 打った直後は待たない
        assert_eq!(output_redraw(ms(10), ms(33), true, true), OutputRedraw::Now);
    }

    fn cells_of(line: i32, text: &str) -> Vec<(i32, usize, usize)> {
        text.chars().enumerate().map(|(i, _)| (line, i, i + 1)).collect()
    }

    #[test]
    fn 右端まで続く_url_は次の行の続きとつなぐ() {
        let a = "  see https://github.com/azooKey/azooKey-Desktop/blob/";
        let b = "  main/Core/Sources.swift)";
        assert!(continues(a, &cells_of(0, a), b, a.len() + 2));
        // 右端まで届いていない行はつながない
        assert!(!continues(a, &cells_of(0, a), b, a.len() + 30));
        // URL でもパスでもない語はつながない
        let c = "  これは普通の文章でございます";
        assert!(!continues(c, &cells_of(0, c), b, c.chars().count()));
        let (head, _) = trim_join(a, &cells_of(0, a), true);
        let (tail, tail_cells) = trim_join(b, &cells_of(1, b), false);
        assert_eq!(head + &tail, "  see https://github.com/azooKey/azooKey-Desktop/blob/main/Core/Sources.swift)");
        assert_eq!(tail_cells[0], (1, 2, 3));
    }

    #[test]
    fn 落としたパスは空白と記号を逃がして並べる() {
        let paths = vec![PathBuf::from("/tmp/a b/(x).txt"), PathBuf::from("/tmp/c")];
        assert_eq!(terminal_paths(&paths), "/tmp/a\\ b/\\(x\\).txt /tmp/c ");
    }
}

fn is_zero_width(c: char) -> bool {
    matches!(c as u32, 0x200b..=0x200f | 0x0300..=0x036f | 0xfe00..=0xfe0f | 0x20d0..=0x20ff)
}
