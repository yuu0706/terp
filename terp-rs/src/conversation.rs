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
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

// 記録を見に行く間隔。見るのは大きさと時刻だけで、伸びたときだけ読み足すため、短くしても軽い。
// 返答が記録に載ってから画面に出るまでの遅れを縮めるため、700ms から縮めた
const POLL: Duration = Duration::from_millis(200);
// 考え中の印の点滅の間隔（記録を見る間隔とは別に保つ）
const PULSE: Duration = Duration::from_millis(700);

pub enum ConversationEvent {
    // 端末の表示に固定する（利用者が選んだとき）
    ShowTerminal,
    OpenLink(crate::links::Target, PathBuf, bool),
    // タスクの無い新しい claude の会話の最初の依頼。Jarvis がタスクを作り、フォームで進める指示を添えて送る
    FirstRequest(String),
}

/// 自動で作ったタスクの指示と、利用者の依頼の境目。読み物には境目の後ろ（依頼）だけを出す
pub const REQUEST_MARK: &str = "\n―――― 依頼 ――――\n";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FormKey {
    Up,
    Down,
    // 選んで次の問いへ進む
    Enter,
    // 選ぶだけで進まない
    Space,
    // 次の問いの頭へ
    Tab,
    // 前の問いの頭へ
    BackTab,
}

pub struct ConversationView {
    pub terminal: Entity<TerminalView>,
    pub editor: Entity<FileEditor>,
    input: Entity<TextInput>,
    // 読んでいる記録と、前に読んだときの（更新時刻, 大きさ）
    source: Option<(PathBuf, Kind)>,
    seen: Option<(SystemTime, u64)>,
    loading: bool,
    // 読んだ記録（読み物に使う行だけ）と、読んだ所
    log: Log,
    // 送った文の履歴（入力欄が空のとき ↑↓ でたどる）
    sent: Vec<String>,
    sent_at: Option<usize>,
    // 前に描いたときの端末の様子（状態の文・活動・プログラム・エージェントか）。変わったときだけ描き直す
    shown_state: Option<(String, Option<String>, Option<String>, bool)>,
    // 考え中の印の濃淡（見回りごとに替える）
    pulse: bool,
    pulse_at: std::time::Instant,
    // この画面から一度でも送ったか（最初の依頼を見分ける）
    first_sent: bool,
    // CLI が出している選択肢（許可の確認など）。会話の画面の中に出して選ばせる
    menu: Option<Menu>,
    // 選択肢が消えた時刻。消えた直後の ↑↓ は、選択肢を動かしていた手の続きなので、入力欄の履歴をたどらない
    menu_closed_at: Option<std::time::Instant>,
    // CLI の今のモード（「accept edits on」など。⇧Tab で切り替わる）。普段のモードは None
    mode: Option<String>,
    // モードの文字の色（端末で CLI が塗っている色）
    mode_color: Option<crate::config::Rgb>,
    // / で始めたときのコマンドの候補（打ち始めに読む）・選んでいる候補・Esc で閉じたか
    commands: Vec<crate::slash::Command>,
    suggest_at: usize,
    suggest_closed: bool,
    // 下の帯（ステータスライン）から読んだ 5 時間と 1 週間の利用の枠
    screen_limits: (Option<crate::usage::Limit>, Option<crate::usage::Limit>),
    // 設定のモデルが 1M の文脈か（記録の場所が変わったときに読む）
    one_million: bool,
    // @ のファイルの候補に使う、作業場所のファイルの一覧（@ を打ち始めたときに読む）
    files: Vec<String>,
    // CLI の入力の履歴（history.jsonl）を ↑ の履歴に足したか
    history_loaded: bool,
    // 送ったが、まだ記録に載っていない文と送った時刻。考え中に送った文は、CLI が次の区切りで受け取るまで記録に載らず、
    // 握りつぶされたように見えるため、載るまで入力欄の上に出しておく
    pending: Vec<(String, std::time::Instant)>,
    /// 札の中で押したか。押したときは、指を離しても入力を入力欄へ移さない
    pub card_pressed: std::rc::Rc<std::cell::Cell<bool>>,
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
            let mut input = TextInput::new("返信", cx);
            input.set_chat(1);
            input
        });
        let subscriptions = vec![
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| this.on_input(*event, cx)),
            cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                if let EditorEvent::OpenLink(target, base, alternate) = event {
                    cx.emit(ConversationEvent::OpenLink(target.clone(), base.clone(), *alternate));
                }
            }),
            // 端末は出力のたびに知らせるため、この画面に出すもの（状態・活動・プログラム）が変わったときだけ描き直す
            cx.observe(&terminal, |view: &mut Self, terminal, cx| {
                let theme = cx.global::<Appearance>().theme.clone();
                let t = terminal.read(cx);
                let shown = (t.agent.text(std::time::Instant::now()), t.activity.clone(), t.process.as_ref().map(|p| p.name.clone()), t.is_agent());
                let screen = if t.is_agent() { t.screen_text() } else { String::new() };
                let (menu, mode) = (menu_of(&screen), mode_of(&screen));
                let mode_color = mode.as_ref().and_then(|_| t.line_color("shift+tab", &theme));
                let limits = crate::usage::limits_from_screen(&screen);
                if limits != view.screen_limits && (limits.0.is_some() || limits.1.is_some()) {
                    view.screen_limits = limits;
                    cx.notify();
                }
                if view.shown_state.as_ref() != Some(&shown) || view.menu != menu || view.mode != mode || view.mode_color != mode_color {
                    view.shown_state = Some(shown);
                    if view.menu.is_some() && menu.is_none() {
                        view.menu_closed_at = Some(std::time::Instant::now());
                    }
                    view.menu = menu;
                    view.mode = mode;
                    view.mode_color = mode_color;
                    cx.notify();
                }
            }),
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
            log: Log::default(),
            sent: Vec::new(),
            sent_at: None,
            shown_state: None,
            pulse: true,
            pulse_at: std::time::Instant::now(),
            first_sent: false,
            menu: None,
            menu_closed_at: None,
            mode: None,
            mode_color: None,
            commands: Vec::new(),
            suggest_at: 0,
            suggest_closed: false,
            files: Vec::new(),
            screen_limits: (None, None),
            one_million: false,
            history_loaded: false,
            pending: Vec::new(),
            card_pressed: Default::default(),
            _subscriptions: subscriptions,
            _poll: poll,
        }
    }

    // 入力欄へ移す。読み物を押して選んでいる間（読み物に入力がある間）は移さない
    // いつでも入力欄へ移す。読み物で範囲を選んだときは、選び終えた時点で写してあるため、読み物に入力を残す必要は無い
    /// 入力欄が空で、入力を持っているか。届いたフォームの札へ入力を移してよいかを見る
    pub fn input_idle(&self, window: &Window, cx: &gpui::App) -> bool {
        self.input.read(cx).text().trim().is_empty() && gpui::Focusable::focus_handle(self.input.read(cx), cx).is_focused(window)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut gpui::App) {
        let input = self.input.read(cx).focus_handle(cx);
        if !input.is_focused(window) {
            window.focus(&input, cx);
        }
    }

    // 入力が移ったら枠とタブを選ぶために、親が見張る入力の受け口
    pub fn focus_handles(&self, cx: &gpui::App) -> [FocusHandle; 2] {
        [self.input.read(cx).focus_handle(cx), self.editor.read(cx).focus_handle(cx)]
    }

    // 落としたパスを入力欄に足す（端末に落としたときと同じ書き方）
    pub fn input_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        // 画像のファイルは「[画像 #1]」の印にし、入力欄の上に見本を出す。送るときにパスへ戻す
        self.input.update(cx, |input, cx| input.add_paths(paths, cx));
    }

    /// 記録が伸びていなくても、次の見回りで読み物を作り直す。フォームの回答を書いた直後に、
    /// 読み物のフォームへ答えの印を付けるため（印は回答のファイルから読む）
    pub fn reload(&mut self) {
        self.seen = None;
    }

    // 記録の場所が変わったか、記録が伸びたら、前に読んだ所から後ろを読み足して読み物を作り直す
    fn check(&mut self, cx: &mut Context<Self>) {
        let session = self.terminal.read(cx).agent_session.clone();
        let source = session.and_then(|s| s.file.map(|f| (f, s.kind)));
        if source != self.source {
            self.source = source.clone();
            self.one_million = crate::usage::one_million(&self.config_dir(cx));
            self.seen = None;
            self.log = Log::default();
            if source.is_none() {
                self.editor.update(cx, |e, cx| e.set_markdown("", cx));
                cx.notify();
            }
        }
        // 考え中の経過の時間を進める。端末は黙って考えている間は描き直しを知らせないため
        let working = self.terminal.read(cx).agent_state() == crate::agent::AgentState::Working;
        if working && self.pulse_at.elapsed() >= PULSE {
            self.pulse = !self.pulse;
            self.pulse_at = std::time::Instant::now();
            cx.notify();
        }
        // 記録に載らないまま考え中でなくなった文は、CLI が受け取り済み（コマンドなど記録の形が違うもの）とみなして下げる。
        // 考え中のままなら、CLI が受け取るまで出し続ける
        let before = self.pending.len();
        self.pending.retain(|(_, at)| working || at.elapsed() < Duration::from_secs(8));
        if self.pending.len() != before {
            cx.notify();
        }
        let Some((file, kind)) = source else { return };
        let stamp = std::fs::metadata(&file).ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
        if stamp == self.seen || self.loading {
            return;
        }
        self.loading = true;
        let mut log = std::mem::take(&mut self.log);
        cx.spawn(async move |this, cx| {
            let f = file.clone();
            let (log, text) = cx
                .background_executor()
                .spawn(async move {
                    log.read_more(&f, kind);
                    let text = to_markdown(&log.rows, kind, false);
                    (log, text)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.loading = false;
                if view.source.as_ref().map(|s| &s.0) == Some(&file) {
                    view.seen = stamp;
                    view.log = log;
                    // 送ったばかりの文が記録に載ったら、末尾まで送る。送った時点でも末尾へ送っているが、その後に入力欄の上に
                    // 順番待ちの吹き出しが出て読み物の枠が縮むと、末尾を見ている判定（末尾から 24px 以内）から外れ、
                    // 載った文を追わなくなるため。考え中に送って後から渡った文は、読み返している途中で飛ばないように追わない
                    let mut follow = false;
                    if !view.pending.is_empty() {
                        let said = user_texts(&view.log.rows);
                        view.pending.retain(|(text, at)| {
                            let landed = said_already(&said, text);
                            follow |= landed && at.elapsed() < Duration::from_secs(15);
                            !landed
                        });
                    }
                    view.editor.update(cx, |e, cx| {
                        e.set_markdown(&text, cx);
                        if follow {
                            e.set_markdown_follow(cx);
                        }
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    // 文を端末へ送る。メニューを出すコマンドなら、入力欄が消えるので見回りが端末の表示に戻す
    pub fn send(&mut self, text: String, cx: &mut Context<Self>) {
        // 端末で CLI の入力欄に打ちかけの文があると、送った文がその後ろにつながる。消してから送り、消した文は ↑ の履歴に残す。
        // 打ちかけを送る文の前に足す案は、端末を見ていない利用者には見えない文が混ざるため採らない
        // 写した画像を貼ったときは、CLI の入力欄に画像の印（[Image #1]）が入っている。消すと画像も外れるため、そのときは消さない
        static IMAGE_MARK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\[Image #\d+\]").unwrap());
        let pasted_image = self.input.read(cx).images().iter().any(|(_, a)| matches!(a, crate::input::Attachment::ClipImage(_)));
        let leftover = self
            .terminal
            .read(cx)
            .agent_input_box()
            .map(|(b, _)| b.text)
            .filter(|t| !pasted_image && !IMAGE_MARK.replace_all(t, "").trim().is_empty());
        if let Some(left) = leftover {
            let count = left.chars().count() + 1;
            let mut keys = b"\x05".to_vec();
            keys.extend(std::iter::repeat_n(0x7f, count));
            self.terminal.update(cx, |t, cx| t.press(&keys, cx));
            self.sent.retain(|s| s != &left);
            self.sent.push(left);
        }
        // ! で始まる文は、CLI のシェルのモードで打つ。! は打ち込みとして送らないとモードが切り替わらないため、
        // ! だけを先に打ち、CLI がモードを替えてから残りを送る
        match text.strip_prefix('!').filter(|rest| !rest.trim().is_empty()) {
            Some(rest) => {
                let rest = rest.to_string();
                self.terminal.update(cx, |t, cx| t.press(b"!", cx));
                let terminal = self.terminal.clone();
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(Duration::from_millis(120)).await;
                    let _ = terminal.update(cx, |t, cx| t.submit_line(&rest, cx));
                })
                .detach();
            }
            None if self.first_request(&text, cx) => {
                self.first_sent = true;
                cx.emit(ConversationEvent::FirstRequest(text.clone()));
            }
            None => self.terminal.update(cx, |t, cx| t.submit_line(&text, cx)),
        }
        self.first_sent = true;
        // / のコマンドの後は、会話が替わったか（/clear・/resume など）を急いで確かめる。
        // 会話を替えるコマンドだけに絞る案は、スキルや自作のコマンドの中で替わるものを漏らすため採らない。急ぐのは 20 秒だけである
        if text.starts_with('/') {
            self.terminal.update(cx, |t, _| t.session_moved = Some(std::time::Instant::now()));
        }
        if !text.trim().is_empty() {
            self.sent.retain(|s| s != &text);
            self.sent.push(text.clone());
            self.pending.push((text.clone(), std::time::Instant::now()));
            cx.notify();
        }
        self.sent_at = None;
        self.input.update(cx, |i, cx| i.set_text("", cx));
        self.editor.update(cx, |e, cx| e.set_markdown_follow(cx));
    }

    /// タスクの無い、新しく始めた claude の会話の最初の依頼か。続きから開いた会話（記録に発言がある）と、
    /// / のコマンドは除く。端末の画面に直接打った依頼は、ここを通らないため切り替わらない
    fn first_request(&self, text: &str, cx: &gpui::App) -> bool {
        let t = self.terminal.read(cx);
        !self.first_sent
            && !text.trim().is_empty()
            && !text.starts_with('/')
            && t.runs_claude()
            && t.jarvis_task.is_none()
            && cx.global::<Appearance>().config.form_workflow
            && !self.log.rows.iter().any(|r| r.get("type").and_then(Value::as_str) == Some("user"))
    }

    // 順番待ちの文を入力欄に戻せるか。claude が考え中で、送った文がまだ記録に載っていないとき。
    // codex は順番待ちを呼び戻すキーを確かめていないため、claude だけにする
    fn can_take_back(&self, cx: &gpui::App) -> bool {
        !self.pending.is_empty()
            && self.source.as_ref().is_some_and(|s| s.1 == Kind::Claude)
            && self.terminal.read(cx).agent_state() == crate::agent::AgentState::Working
    }

    // 順番待ちの文を入力欄に戻す。claude は CLI の入力欄が空のときに ↑ で順番待ちの文を入力欄へ呼び戻す
    // （「Press up to edit queued messages」）。呼び戻した文を CLI の入力欄から読んで消し、こちらの入力欄に移す。
    // こちらで控えた文だけを入力欄に戻す案は、CLI の順番待ちに文が残って二重に送られるため採らない
    fn take_back(&mut self, cx: &mut Context<Self>) {
        if !self.can_take_back(cx) {
            return;
        }
        let ours: Vec<String> = self.pending.drain(..).map(|(t, _)| t).collect();
        let typed = self.input.read(cx).text().to_string();
        self.terminal.update(cx, |t, cx| t.press(b"\x1b[A", cx));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |view, cx| {
                let drafted = view.terminal.read(cx).agent_input_box().map(|(b, _)| b.text).unwrap_or_default();
                if !drafted.trim().is_empty() {
                    let mut keys = b"\x05".to_vec();
                    keys.extend(std::iter::repeat_n(0x7f, drafted.chars().count() + 1));
                    view.terminal.update(cx, |t, cx| t.press(&keys, cx));
                }
                // CLI が呼び戻した文がこちらの控えと合えば、CLI の文（複数なら CLI がつないだ形）を使う。
                // 合わなければ（順番待ちがすでに渡っていて、↑ が履歴を出した）、控えの文を戻す
                let first = ours.first().map(String::as_str).unwrap_or("");
                let back = if said_already(&[squash(&drafted)], first) { drafted.trim().to_string() } else { ours.join("\n") };
                let text = if typed.trim().is_empty() { back } else { format!("{back}\n{typed}") };
                view.input.update(cx, |i, cx| i.set_text(&text, cx));
                cx.notify();
            });
        })
        .detach();
    }

    // 入力欄の文に合う候補（多くて8件）。/ で始めたときはコマンド、最後の語が @ で始まるときはファイル
    fn suggestions(&self, cx: &gpui::App) -> Vec<Suggestion> {
        let text = self.input.read(cx).text();
        if self.suggest_closed || self.menu.is_some() {
            return Vec::new();
        }
        if text.starts_with('/') && !text.contains(char::is_whitespace) {
            return crate::slash::matches(&self.commands, &text[1..])
                .into_iter()
                .take(8)
                .map(|c| Suggestion { label: format!("/{}", c.name), description: c.description.clone(), file_at: None })
                .collect();
        }
        let token = text.rsplit(char::is_whitespace).next().unwrap_or("");
        let Some(needle) = token.strip_prefix('@') else { return Vec::new() };
        let at = text.len() - token.len();
        crate::slash::match_files(&self.files, needle)
            .into_iter()
            .take(8)
            .map(|f| Suggestion { label: format!("@{f}"), description: String::new(), file_at: Some(at) })
            .collect()
    }

    // 候補を選んだ。コマンドは送り（Tab のときは名前を埋める）、ファイルは @ の語を置き換える
    fn accept(&mut self, s: &Suggestion, send: bool, cx: &mut Context<Self>) {
        match s.file_at {
            Some(at) => {
                let text = format!("{}{} ", &self.input.read(cx).text()[..at], s.label);
                self.input.update(cx, |i, cx| i.set_text(&text, cx));
            }
            None if send => self.send(s.label.clone(), cx),
            None => self.input.update(cx, |i, cx| i.set_text(&format!("{} ", s.label), cx)),
        }
    }

    // この端末の claude の設定のフォルダ（無ければ ~/.claude）
    fn config_dir(&self, cx: &gpui::App) -> PathBuf {
        let t = self.terminal.read(cx);
        t.agent_session.as_ref().and_then(|s| s.config_dir.clone()).unwrap_or_else(|| crate::config::home_dir().join(".claude"))
    }

    // 入力欄の下に出す使用量。claude の利用の枠は下の帯から読み、出ていなければ usage-gate の控えを使う
    fn usage(&self, cx: &gpui::App) -> crate::usage::Usage {
        let (mut five, mut week) = self.log.usage.limits();
        if five.is_none() && week.is_none() {
            (five, week) = self.screen_limits.clone();
        }
        if self.source.as_ref().is_some_and(|s| s.1 == Kind::Claude) {
            // 下の帯が割合だけ（「5h 23% · 7d 14%」）のときは、戻る時刻を控えから補う
            let (file_five, file_week) = crate::usage::limits_from_file(&self.config_dir(cx));
            five = crate::usage::with_resets(five, file_five);
            week = crate::usage::with_resets(week, file_week);
        }
        let (model, effort) = self.log.usage.model();
        crate::usage::Usage { context: self.log.usage.context(self.one_million), five_hour: five, week, model, effort }
    }

    // 候補を読む。スキルを足しても拾えるように、/ を打ち始めるたびに読み直す
    fn load_commands(&mut self, cx: &gpui::App) {
        let t = self.terminal.read(cx);
        let program = t.process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let config = t.agent_session.as_ref().and_then(|s| s.config_dir.clone());
        self.commands = crate::slash::load(&program, config.as_deref(), &t.cwd(), &crate::config::home_dir());
    }

    fn on_input(&mut self, event: InputEvent, cx: &mut Context<Self>) {
        let text = self.input.read(cx).text().to_string();
        // 画像の貼り付けは、端末で Ctrl+V を押したのと同じにする（CLI が写しの画像を取り込む）
        if let InputEvent::PasteImage = event {
            self.terminal.update(cx, |t, cx| t.press(b"\x16", cx));
            cx.notify();
            return;
        }
        // 考え中に送って順番待ちの文があれば、空の入力欄での ↑ はその文を呼び戻す（端末の claude と同じ）
        if matches!(event, InputEvent::Up) && text.is_empty() && self.sent_at.is_none() && self.menu.is_none() && self.can_take_back(cx) {
            self.take_back(cx);
            return;
        }
        // 履歴を初めてたどるときに、CLI の入力の履歴（この作業場所の分）を前に足す。端末の ↑ と同じものをたどれるように
        if matches!(event, InputEvent::Up) && !self.history_loaded && (text.is_empty() || self.sent_at.is_some()) {
            self.history_loaded = true;
            let t = self.terminal.read(cx);
            let config = t.agent_session.as_ref().and_then(|s| s.config_dir.clone()).unwrap_or_else(|| crate::config::home_dir().join(".claude"));
            let mut past = cli_history(&config.join("history.jsonl"), &t.cwd());
            past.retain(|p| !self.sent.contains(p));
            if let Some(at) = self.sent_at.as_mut() {
                *at += past.len();
            }
            past.append(&mut self.sent);
            self.sent = past;
        }
        if let InputEvent::Changed = event {
            if text == "/" {
                self.load_commands(cx);
            }
            let token = text.rsplit(char::is_whitespace).next().unwrap_or("");
            if token == "@" {
                self.files = crate::slash::list_files(&self.terminal.read(cx).cwd());
            }
            if !text.starts_with('/') && !token.starts_with('@') {
                self.suggest_closed = false;
            }
            self.suggest_at = 0;
            cx.notify();
        }
        let suggestions = self.suggestions(cx);
        if !suggestions.is_empty() {
            let at = self.suggest_at.min(suggestions.len() - 1);
            let chosen = suggestions[at].clone();
            match event {
                InputEvent::Up | InputEvent::Down => {
                    let n = suggestions.len();
                    self.suggest_at = if matches!(event, InputEvent::Up) { (at + n - 1) % n } else { (at + 1) % n };
                    cx.notify();
                    return;
                }
                // Tab は名前を埋めて、続けて打てるようにする
                InputEvent::Tab { back: false } => {
                    self.accept(&chosen, false, cx);
                    return;
                }
                // Enter はコマンドなら送り（CLI の候補と同じ）、ファイルなら埋める
                InputEvent::Submit { .. } => {
                    self.accept(&chosen, true, cx);
                    return;
                }
                InputEvent::Cancel => {
                    self.suggest_closed = true;
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        if let Some(menu) = &self.menu {
            let key: Option<Vec<u8>> = match event {
                InputEvent::Submit { .. } if text.is_empty() => Some(b"\r".to_vec()),
                InputEvent::Up if text.is_empty() => Some(b"\x1b[A".to_vec()),
                InputEvent::Down if text.is_empty() => Some(b"\x1b[B".to_vec()),
                InputEvent::Tab { back: false } if text.is_empty() => Some(b"\t".to_vec()),
                // 問いが複数ある質問は、←→ で問いを替える
                InputEvent::EdgeLeft if text.is_empty() => Some(b"\x1b[D".to_vec()),
                InputEvent::EdgeRight if text.is_empty() => Some(b"\x1b[C".to_vec()),
                // 数字を1つ打ったら、その番号の選択肢を選ぶ
                InputEvent::Changed if menu.options.iter().any(|o| o.key == text.trim()) => {
                    self.input.update(cx, |i, cx| i.set_text("", cx));
                    Some(text.trim().as_bytes().to_vec())
                }
                _ => None,
            };
            if let Some(key) = key {
                self.terminal.update(cx, |t, cx| t.press(&key, cx));
                return;
            }
        }
        match event {
            // ⇧Tab は CLI のモードの切り替え（通常・編集を自動で許可・計画など）。端末で押したのと同じにする
            InputEvent::Tab { back: true } => self.terminal.update(cx, |t, cx| t.press(b"\x1b[Z", cx)),
            InputEvent::Submit { .. } => {
                let full = self.input.read(cx).expanded_text();
                self.send(full, cx)
            }
            // 空のまま Esc は、端末で Esc を押したのと同じ（考え中なら中断）
            InputEvent::Cancel if text.is_empty() => self.terminal.update(cx, |t, cx| t.press(b"\x1b", cx)),
            InputEvent::Cancel => self.input.update(cx, |i, cx| i.set_text("", cx)),
            // 選択肢が消えた直後の ↑↓ は何もしない。選択肢を矢印で動かしている途中で選択肢が閉じると、続けて押した ↑ が
            // 前に送った文を入力欄に出し、選択肢が消えて前の文が出てきたように見えるため。
            // 端末へ送り続ける案は、閉じた後の CLI の入力欄でも ↑ が前の文を呼び出すため採らない
            InputEvent::Up | InputEvent::Down if text.is_empty() && self.menu_closed_at.is_some_and(|at| at.elapsed() < Duration::from_millis(1500)) => {}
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
        let a = cx.global::<Appearance>();
        let chrome = a.chrome.clone();
        let base = f32::from(a.font_size);
        let (text, muted, border, hover, field, accent) =
            (hsla(chrome.text, 1.0), hsla(chrome.text_muted, 1.0), hsla(chrome.border, 1.0), hsla(chrome.bg_hover, 1.0), hsla(chrome.bg_hover, 1.0), hsla(chrome.accent, 1.0));
        let width = column_width(cx);
        let small = |id: &'static str, label: &'static str| {
            div().id(id).flex_none().px_2().py(px(1.0)).rounded_md().text_color(muted).hover(move |s| s.bg(hover).text_color(text)).child(label)
        };
        let term = self.terminal.read(cx);
        let state = term.agent.text(std::time::Instant::now());
        let program = term.process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let working = term.agent_state() == crate::agent::AgentState::Working;
        let activity = term.activity.clone();
        let empty = self.input.read(cx).text().trim().is_empty();
        let body: AnyElement = if self.source.is_none() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(base))
                .text_color(muted)
                .child(if !term.is_agent() {
                    "この端末で claude・codex が動いていません"
                } else if term.agent_session.as_ref().is_some_and(|s| s.id.is_some()) {
                    // /clear の直後など、会話の ID は分かったが、まだ何も話していないため記録が無い
                    "新しい会話です"
                } else {
                    "会話を開いています"
                })
                .into_any_element()
        } else {
            // 読み物は、読み物が変わったときだけ組み直す。この画面は考え中の時計や端末の出力で頻繁に描き直すため、
            // 使い回さないと長い会話の全文を毎回組み直して重くなる
            div().flex_1().min_h_0().child(gpui::AnyView::from(self.editor.clone()).cached(gpui::StyleRefinement::default().size_full())).into_any_element()
        };
        // 入力欄は、Claude のアプリと同じく角の丸い枠に入れ、右に送るボタンを置く。状態と補助の操作は枠の下の1行にまとめる
        let send = div()
            .id("conv-send")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(base * 2.0))
            .rounded_lg()
            .when(!empty, |d| d.bg(accent))
            .when(empty, |d| d.border_1().border_color(border))
            .child(crate::ui::icon("arrow-up", base * 1.1, if empty { muted } else { hsla(chrome.term_bg, 1.0) }))
            .tooltip(|_, cx| crate::tooltip::text("送る（Enter）", cx))
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                let text = view.input.read(cx).expanded_text();
                view.send(text, cx);
            }));
        let field = div()
            .flex()
            .flex_row()
            .items_end()
            .gap_2()
            .w_full()
            .pl_4()
            .pr_2()
            .py_2()
            .rounded_xl()
            .border_1()
            .border_color(border)
            .bg(field)
            .child(div().flex_1().min_w_0().py_1().text_size(px(base)).text_color(text).child(self.input.clone()))
            .child(send);
        // 使用量の帯。文脈・5 時間・1 週間を1行に1本ずつ、欄の幅いっぱいに出し、使った割合で緑・黄・赤に塗る
        // （ステータスラインの色の分け方に合わせる）。横に3本並べる案は、1本が短く割合の差が読み取りにくかったため採らない
        let usage = self.usage(cx);
        let palette = cx.global::<Appearance>().theme.palette;
        let meter = |label: &'static str, percent: f32, note: Option<String>| {
            let color = hsla(if percent >= 80.0 { palette[1] } else if percent >= 50.0 { palette[3] } else { palette[2] }, 1.0);
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .w_full()
                // 名前・割合・補足の幅をそろえ、3本のバーの左右の端を縦にそろえる
                .child(div().flex_none().w(px(base * 3.2)).text_color(muted).child(label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(base * 0.5))
                        .rounded_full()
                        .bg(hsla(chrome.border, 1.0))
                        .child(div().h_full().rounded_full().bg(color).w(gpui::relative((percent / 100.0).clamp(0.0, 1.0)))),
                )
                .child(div().flex_none().w(px(base * 2.6)).flex().justify_end().text_color(text).child(format!("{:.0}%", percent)))
                .child(div().flex_none().w(px(base * 7.5)).whitespace_nowrap().text_color(muted).child(note.unwrap_or_default()))
        };
        let usage_row = (usage.context.is_some() || usage.five_hour.is_some() || usage.week.is_some()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(base * 0.3))
                .py_1()
                .w_full()
                .px_1()
                .text_size(px(base * 0.86))
                .children(usage.context.map(|(used, window)| {
                    let k = |n: u64| if n >= 1_000_000 { format!("{}M", n / 1_000_000) } else { format!("{}k", n / 1000) };
                    meter("文脈", used as f32 * 100.0 / window as f32, Some(format!("{}/{}", k(used), k(window))))
                }))
                .children(usage.five_hour.map(|l| meter("5時間", l.percent, l.resets.map(|r| format!("→{r}")))))
                .children(usage.week.map(|l| meter("1週間", l.percent, l.resets.map(|r| format!("→{r}")))))
        });
        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .w_full()
            .px_1()
            .text_size(px(base * 0.86))
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(muted).child(
                // 考え中は入力欄の上の帯に出すため、ここには繰り返さない
                [
                    program,
                    usage.model.clone().map(|m| m.strip_prefix("claude-").map(str::to_string).unwrap_or(m)).unwrap_or_default(),
                    usage.effort.clone().map(|e| format!("effort {e}")).unwrap_or_default(),
                    if working { String::new() } else { state.clone() },
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            ))
            .child(
                div()
                    .id("conv-mode")
                    .flex_none()
                    .px_2()
                    .py(px(1.0))
                    .rounded_md()
                    // 端末で CLI が塗っている色にそろえる（編集を自動で許可は紫、計画は青緑など）
                    .text_color(match (&self.mode, self.mode_color) {
                        (Some(_), Some(c)) => hsla(c, 1.0),
                        (Some(_), None) => accent,
                        _ => muted,
                    })
                    .hover(move |s| s.bg(hover).text_color(text))
                    .child(format!("{}（⇧Tab）", self.mode.clone().unwrap_or_else(|| "通常のモード".into())))
                    .tooltip(|_, cx| crate::tooltip::text("モードを切り替える", cx))
                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                        view.terminal.update(cx, |t, cx| t.press(b"\x1b[Z", cx));
                        view.focus(window, cx);
                    })),
            )
            .child(small("conv-interrupt", "中断（Esc）").on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.terminal.update(cx, |t, cx| t.press(b"\x1b", cx));
            })))
            .child(small("conv-terminal", "端末の表示（⌘⇧C）").on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ConversationEvent::ShowTerminal))));
        // 考え中は、入力欄のすぐ上に、色の付いた点滅する印と経過の時間、いま行っていることを出す。
        // 下の帯の小さな薄い文字だけでは、応答を待っているのか終わったのかが見分けにくかったため
        let thinking = working.then(|| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .w_full()
                .px_3()
                .py_1()
                .text_size(px(base))
                .child(
                    div()
                        .flex_none()
                        .size(px(base * 0.6))
                        .rounded_full()
                        .bg(accent)
                        // 見回り（0.7 秒）ごとに濃淡を替える。gpui の連続の動き（with_animation）は、動いている間ずっと窓全体を毎フレーム
                        // 描き直し、PC 全体の入力が遅れるほど重かったため採らない
                        .opacity(if self.pulse { 1.0 } else { 0.35 }),
                )
                .child(div().flex_none().text_color(accent).font_weight(gpui::FontWeight::SEMIBOLD).child(state.clone()))
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(text).children(activity))
        });
        // 送ったが、まだ記録に載っていない文。読み物の最後と同じ右寄せの吹き出しで、受け取り待ちであることを添えて出す
        let can_take_back = self.can_take_back(cx);
        let pending = (!self.pending.is_empty()).then(|| {
            div().flex().flex_col().gap_1().w_full().text_size(px(base)).children(self.pending.iter().enumerate().map(|(i, (t, _))| {
                let shown: String = t.lines().next().unwrap_or("").chars().take(200).collect();
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .items_center()
                    .gap_2()
                    .child(div().flex_none().text_size(px(base * 0.86)).text_color(muted).child(if working { "送信済み・区切りで渡します" } else { "送信済み" }))
                    .child(div().max_w(gpui::relative(0.7)).px_3().py_1().rounded_xl().bg(hover).border_1().border_color(hsla(chrome.accent, 0.5)).text_color(text).overflow_hidden().text_ellipsis().whitespace_nowrap().child(shown))
                    .when(can_take_back, |d| {
                        d.child(
                            div()
                                .id(("conv-take-back", i))
                                .flex_none()
                                .px_2()
                                .py(px(1.0))
                                .rounded_md()
                                .text_size(px(base * 0.86))
                                .text_color(accent)
                                .hover(move |s| s.bg(hover))
                                .child("戻す（↑）")
                                .tooltip(|_, cx| crate::tooltip::text("入力欄に戻して書き直す", cx))
                                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                                    view.take_back(cx);
                                    view.focus(window, cx);
                                })),
                        )
                    })
            }))
        });
        let menu = self.menu.clone().map(|menu| {
            let mut card = div()
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .p_3()
                .rounded_xl()
                .border_1()
                .border_color(accent)
                .bg(hover)
                .text_size(px(base))
                .text_color(text);
            for line in &menu.question {
                card = card.child(div().child(line.clone()));
            }
            for (i, option) in menu.options.iter().enumerate() {
                let key = option.key.clone();
                card = card.child(
                    div()
                        .id(("conv-menu", i))
                        .flex()
                        .flex_row()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if option.selected { accent } else { border })
                        .when(option.selected, |d| d.bg(hover))
                        .hover(move |s| s.bg(hover))
                        .child(div().flex_none().text_color(accent).child(format!("{}.", option.key)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(option.label.clone())
                                .children(option.detail.iter().map(|d| div().text_size(px(base * 0.86)).text_color(muted).child(d.clone()))),
                        )
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            view.terminal.update(cx, |t, cx| t.press(key.as_bytes(), cx));
                            view.focus(window, cx);
                        })),
                );
            }
            // 選択肢の無い札（Enter で先へ進むだけの画面）は、「続ける」のボタンで Enter を送る
            let card = card.when(menu.options.is_empty(), |card| {
                card.child(
                    div()
                        .id("conv-menu-continue")
                        .flex_none()
                        .self_start()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(accent)
                        .text_color(accent)
                        .hover(move |s| s.bg(hover))
                        .cursor_pointer()
                        .child("続ける")
                        .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                            view.terminal.update(cx, |t, cx| t.press(b"\r", cx));
                            view.focus(window, cx);
                        })),
                )
            });
            let how = if menu.options.is_empty() { "続ける・Enter で先へ進む" } else { "数字・クリック・↑↓ と Enter で選ぶ · Esc で取り消す" };
            card.child(div().text_size(px(base * 0.86)).text_color(muted).child(
                std::iter::once(how.to_string()).chain(menu.hint.iter().cloned()).collect::<Vec<_>>().join(" · "),
            ))
        });
        // 添えた画像の見本。入力欄の印（[画像 #1]）と同じ名前を下に添える
        let attached = self.input.read(cx).images();
        let images = (!attached.is_empty()).then(|| {
            div().flex().flex_row().flex_wrap().gap_2().px_1().children(attached.into_iter().map(|(mark, a)| {
                let source: Option<gpui::ImageSource> = match a {
                    crate::input::Attachment::ClipImage(i) => Some(i.into()),
                    crate::input::Attachment::ImagePath(p) => Some(p.into()),
                    crate::input::Attachment::Text(_) => None,
                };
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(2.0))
                    .children(source.map(|s| gpui::img(s).size(px(base * 5.0)).rounded_md().object_fit(gpui::ObjectFit::Cover)))
                    .child(div().text_size(px(base * 0.78)).text_color(muted).child(mark))
            }))
        });
        let suggestions = self.suggestions(cx);
        let suggest_at = self.suggest_at.min(suggestions.len().saturating_sub(1));
        let suggest = (!suggestions.is_empty()).then(|| {
            let mut list = div().flex().flex_col().w_full().py_1().rounded_xl().border_1().border_color(border).bg(hover).text_size(px(base));
            for (i, c) in suggestions.iter().enumerate() {
                let name = c.label.clone();
                let chosen = c.clone();
                list = list.child(
                    div()
                        .id(("conv-slash", i))
                        .flex()
                        .flex_row()
                        .gap_3()
                        .px_3()
                        .py(px(3.0))
                        .when(i == suggest_at, |d| d.bg(hsla(chrome.selection, 1.0)))
                        .hover(|s| s.bg(hsla(chrome.selection, 0.6)))
                        .child(div().flex_none().text_color(accent).child(name.clone()))
                        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(muted).child(c.description.clone()))
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            view.accept(&chosen, true, cx);
                            view.focus(window, cx);
                        })),
                );
            }
            let hint = if suggestions.first().is_some_and(|s| s.file_at.is_some()) {
                "↑↓ で選ぶ · Enter か Tab で入れる · Esc で閉じる"
            } else {
                "↑↓ で選ぶ · Enter で送る · Tab で名前を埋める · Esc で閉じる"
            };
            list.child(div().px_3().pt_1().text_size(px(base * 0.86)).text_color(muted).child(hint))
        });
        div()
            .id("conversation")
            .size_full()
            .flex()
            .flex_col()
            // 読み物と入力欄の外（帯・余白）を押しても、入力欄へ移して枠を選ぶ
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|view, _, window, cx| view.focus(window, cx)))
            // 読み物の上で押した・範囲を選んだときも、指を離したら入力欄へ移す。押した所に関わらず、すぐ打てるように。
            // 読み物は押したときに自分へ入力を移し、親へ伝えないため、離したときに先回りして（capture）受ける
            .capture_any_mouse_up(cx.listener(|view, event: &gpui::MouseUpEvent, window, cx| {
                if event.button == gpui::MouseButton::Left && !view.card_pressed.replace(false) {
                    view.focus(window, cx);
                }
            }))
            // Ctrl+B（動いているコマンドを裏へ回す）は端末で押したのと同じにする。
            // Ctrl+O・Ctrl+T・Ctrl+R は CLI の画面の中の表示を替えるだけで、この画面からは見えないため送らない
            .capture_key_down(cx.listener(|view, e: &gpui::KeyDownEvent, _, cx| {
                let k = &e.keystroke;
                if k.modifiers.control && !k.modifiers.platform && !k.modifiers.alt && !k.modifiers.shift && k.key == "b" {
                    view.terminal.update(cx, |t, cx| t.press(b"\x02", cx));
                    cx.stop_propagation();
                }
            }))
            // 地の色は外側の面が塗る。ここでも塗ると半透明が二重になる
            .child(body)
            .child(div().flex_none().flex().flex_col().items_center().px_3().pt_2().pb_3().child(
                div().w_full().max_w(width).flex().flex_col().gap_1().children(pending).children(menu).children(suggest).children(thinking).children(images).child(field).children(usage_row).child(footer),
            ))
    }
}

// 端末ごとの出し分け。claude・codex が動く端末は会話の画面を出し、CLI がメニュー・許可の確認・起動時の確かめを
// 出している間は端末を出す。メニューの画面で会話の画面から Enter を送ると、既定の項目が選ばれてしまうため
#[derive(Default)]
pub struct ConversationState {
    // 利用者が端末の表示に固定した端末
    pub off: HashSet<u64>,
    // CLI がメニュー・確認を出している端末
    blocked: HashSet<u64>,
    // 前の見回りで会話の画面を出していた端末（切り替わったら入力の向け先を直す）
    shown: HashSet<u64>,
}

impl ConversationState {
    pub fn forget(&mut self, id: u64) {
        self.off.remove(&id);
        self.blocked.remove(&id);
        self.shown.remove(&id);
    }
}

// CLI が選ぶ形のメニュー・確認を出しているか。画面の下の行に、印の付いた番号付きの選択肢か、操作の案内があるときだけそう見なす。
// 入力欄が見えないことで判定する案は、考え中や出力中に CLI がカーソルを入力欄の外へ動かすと、メニューが無くても端末に戻ってしまったため採らない。
// claude の入力欄も ❯ で始まるため、番号の無い ❯ の行はメニューと見なさない
pub fn shows_menu(screen: &str) -> bool {
    use regex::Regex;
    use std::sync::LazyLock;
    static OPTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s│┃]*[❯›>]\s*\d+[.)]\s+\S").unwrap());
    static HINT: LazyLock<Regex> =
        LazyLock::new(|| {
            Regex::new(r"(?i)enter to (confirm|select|continue|resume)|esc to (cancel|go back|exit|close|clear)|press enter to|↑/?↓ to|to navigate|←/?→ to switch")
                .unwrap()
        });
    static RULE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[╭┌]?[─━]{3,}").unwrap());
    // claude が入力欄の代わりに出す画面（/config・/resume など）の上端の線。案内の行が画面の外に出ていても見分けるため。
    // 案内の文言だけで見分ける案は、画面やタブごとに文言が違い（「Esc to close」「←/→ to switch」）、漏れた画面で
    // 会話の画面に戻ってしまい、利用者には打っても反応しないように見えたため、線でも見分ける
    static PANEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*▔{10,}").unwrap());
    static PROMPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s│┃]*[❯›>]\s").unwrap());
    let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(12)..];
    // 下のほうに入力欄（横線のすぐ下の、番号の無い ❯ の行）が見えていれば、メニューではない。
    // 返答の文に「Enter to confirm」などが入っていても、取り違えないため
    let input_shown = tail.windows(2).any(|w| RULE.is_match(w[0]) && PROMPT.is_match(w[1]) && !OPTION.is_match(w[1]));
    if input_shown {
        return false;
    }
    crate::permission::parse(screen).is_some() || tail.iter().any(|l| OPTION.is_match(l) || HINT.is_match(l)) || lines.iter().any(|l| PANEL.is_match(l))
}

// 入力欄の上に出す候補。file_at は、置き換える @ の語の始まり（ファイルの候補のとき）
#[derive(Clone)]
struct Suggestion {
    label: String,
    description: String,
    file_at: Option<usize>,
}

// CLI が出している選択肢の札。問い（例「Do you want to proceed?」と実行するコマンド）・番号付きの選択肢・操作の案内
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub question: Vec<String>,
    pub options: Vec<MenuOption>,
    pub hint: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MenuOption {
    // 押すキー（番号）
    pub key: String,
    pub label: String,
    // CLI の印（❯）が付いている、Enter で選ばれる項目
    pub selected: bool,
    // 選択肢の下の説明の行（質問の選択肢の説明など）
    pub detail: Vec<String>,
}

/// 画面の下に出ている選択肢を読み取る。番号付きの選択肢が読み取れないメニューは None（端末に戻して操作させる）
pub fn menu_of(screen: &str) -> Option<Menu> {
    use regex::Regex;
    use std::sync::LazyLock;
    static NUMBERED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s│┃]*([❯›>])?\s*(\d+)[.)]\s+(.*\S)").unwrap());
    // ▔ は /login などで claude が入力欄の代わりに出す画面の上端の線。含めないと、問いの始まりが見つからず、前の返答の行まで問いに入る
    static RULE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[╭┌└╰]?[─━▔]{3,}").unwrap());
    if !shows_menu(screen) {
        return None;
    }
    let clean = |l: &str| l.trim_matches(|c: char| c == '│' || c == '┃' || c.is_whitespace()).to_string();
    let lines: Vec<&str> = screen.lines().collect();
    let end = lines.iter().rposition(|l| !clean(l).is_empty())?;
    let from = end.saturating_sub(40);
    // 最後に出てくる「1.」から、番号が1つずつ増える行を選択肢とする
    let Some(first) = (from..=end).rev().find(|&i| NUMBERED.captures(lines[i]).is_some_and(|c| &c[2] == "1")) else {
        return continue_of(&lines, from, end, &RULE, &clean);
    };
    let mut options: Vec<MenuOption> = Vec::new();
    let mut last = first;
    let mut details: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate().take(end + 1).skip(first) {
        let Some(c) = NUMBERED.captures(line) else {
            // 選択肢の下に字下げして続く説明は、その選択肢に添える
            let text = clean(line);
            if !text.is_empty() && !RULE.is_match(line) && line.starts_with("    ") {
                details.push(text);
            }
            continue;
        };
        if c[2].parse::<usize>().ok() != Some(options.len() + 1) {
            break;
        }
        if let Some(prev) = options.last_mut() {
            prev.detail = std::mem::take(&mut details);
        }
        details.clear();
        options.push(MenuOption { key: c[2].to_string(), label: c[3].trim().to_string(), selected: c.get(1).is_some(), detail: Vec::new() });
        last = i;
    }
    // 問いは、選択肢の上の横線の下から
    let top = (first.saturating_sub(15)..first).rev().find(|&i| RULE.is_match(lines[i])).map(|i| i + 1).unwrap_or(first.saturating_sub(15));
    let question = lines[top..first].iter().map(|l| clean(l)).filter(|l| !l.is_empty()).collect();
    let hint = lines[last + 1..=end].iter().filter(|l| !RULE.is_match(l)).map(|l| clean(l)).filter(|l| !l.is_empty()).collect();
    Some(Menu { question, options, hint })
}

/// 選択肢が無く、Enter で先へ進むだけの画面（/login の「Login successful. Press Enter to continue」など）。
/// 選択肢の無い札にして、会話の画面の中で「続ける」を押させる。端末の表示に戻す案は、
/// 会話の画面から急に端末へ切り替わり、どこにいるか分からなくなるため採らない
fn continue_of(lines: &[&str], from: usize, end: usize, rule: &regex::Regex, clean: &dyn Fn(&str) -> String) -> Option<Menu> {
    use std::sync::LazyLock;
    static CONTINUE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)(press )?enter to continue").unwrap());
    let at = (from..=end).rev().find(|&i| CONTINUE.is_match(lines[i]))?;
    let top = (at.saturating_sub(15)..at).rev().find(|&i| rule.is_match(lines[i])).map(|i| i + 1).unwrap_or(at.saturating_sub(15));
    let question = lines[top..at].iter().map(|l| clean(l)).filter(|l| !l.is_empty() && !rule.is_match(l)).collect();
    Some(Menu { question, options: Vec::new(), hint: vec![clean(lines[at])] })
}

/// CLI の入力の履歴（history.jsonl）のうち、作業場所が cwd のもの。古い順
fn cli_history(file: &std::path::Path, cwd: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    let cwd = cwd.to_string_lossy();
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
        if row.get("project").and_then(Value::as_str) != Some(cwd.as_ref()) {
            continue;
        }
        // Jarvis が打ち込んだフォームの知らせは、利用者が打った文ではないため履歴に出さない
        if let Some(d) = row.get("display").and_then(Value::as_str).filter(|d| !d.trim().is_empty() && !crate::forms::is_notice(d)) {
            out.retain(|x| x != d);
            out.push(d.to_string());
        }
    }
    let keep = out.len().saturating_sub(200);
    out.split_off(keep)
}

/// CLI の下の帯から、今のモードを読む（claude の「⏵⏵ accept edits on (shift+tab to cycle)」など）。
/// 普段のモードでは帯にモードが出ないため None
pub fn mode_of(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(6)..].iter().rev().find_map(|line| {
        let at = line.to_lowercase().find("shift+tab")?;
        let head = &line[..at];
        let head = head.rsplit('·').next().unwrap_or(head);
        let label = head.trim_end_matches(|c: char| c == '(' || c.is_whitespace()).trim_start_matches(|c: char| !c.is_alphanumeric());
        (!label.is_empty()).then(|| label.trim().to_string())
    })
}

/// 会話が替わりうる操作の直後か（記録を急いで探し直す間）
pub(crate) fn session_moving(view: &TerminalView) -> bool {
    view.session_moved.is_some_and(|at| at.elapsed() < Duration::from_secs(20))
}

pub(crate) fn is_agent_program(view: &TerminalView) -> bool {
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
        if !is_agent_program(view) {
            return None;
        }
        // 記録が見つかる前から会話の画面を出し、「会話を開いています」と出す。起動したての確かめの画面はメニューとして端末に戻す
        self.conversations.get(&id).map(|(c, _)| c.clone())
    }

    /// 会話の画面か端末かが決まるまで、端末を隠して待つか。起動時に開き直している間と、
    /// エージェントが動き出してから会話の画面を用意するまで（次の見回りまで）の間
    pub(crate) fn conversation_pending(&self, id: u64, cx: &gpui::App) -> bool {
        let st = &self.conversation_state;
        if st.off.contains(&id) || st.blocked.contains(&id) {
            return false;
        }
        let Some(session) = self.session(id) else { return false };
        let view = session.view.read(cx);
        view.is_opening() || (is_agent_program(view) && !self.conversations.contains_key(&id))
    }

    // 1秒ごとの見回り。エージェントの端末に会話の画面を用意し、メニューが出ているかを確かめ、出し分けが変わったら入力の向け先を直す
    pub(crate) fn scan_conversations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agents: Vec<(u64, Entity<TerminalView>, bool)> = self
            .sessions
            .iter()
            .filter(|s| is_agent_program(s.view.read(cx)))
            .map(|s| {
                let screen = s.view.read(cx).screen_text();
                // 選択肢を読み取れるメニューは会話の画面の中に出す。読み取れないものだけ端末に戻す
                (s.id, s.view.clone(), shows_menu(&screen) && menu_of(&screen).is_none())
            })
            .collect();
        // 待つのを終えた端末は印を消して描き直す（期限切れは端末から知らせが来ないため）
        let settled: Vec<Entity<TerminalView>> =
            self.sessions.iter().filter(|s| s.view.read(cx).opening.is_some() && !s.view.read(cx).is_opening()).map(|s| s.view.clone()).collect();
        if !settled.is_empty() {
            for view in settled {
                view.update(cx, |v, _| v.opening = None);
            }
            cx.notify();
        }
        let alive: HashSet<u64> = agents.iter().map(|(id, _, _)| *id).collect();
        self.conversations.retain(|id, _| alive.contains(id));
        for (id, view, menu) in agents {
            let st = &mut self.conversation_state;
            if menu {
                st.blocked.insert(id);
            } else if st.blocked.remove(&id) {
                // 端末で答えたメニュー（/resume の一覧など）が閉じたら、会話が替わったかを急いで確かめる
                view.update(cx, |v, _| v.session_moved = Some(std::time::Instant::now()));
            }
            if !self.conversations.contains_key(&id) {
                let conv = cx.new(|cx| ConversationView::new(view, window, cx));
                let subscription = cx.subscribe_in(&conv, window, move |app, _, event: &ConversationEvent, window, cx| match event {
                    ConversationEvent::ShowTerminal => app.set_conversation_off(id, true, window, cx),
                    ConversationEvent::OpenLink(target, base, alternate) => app.open_link_target(target.clone(), base, None, *alternate, window, cx),
                    ConversationEvent::FirstRequest(text) => app.start_auto_form(id, text, cx),
                });
                // 端末と同じく、会話の画面に入力が移ったら、その枠とタブを選ぶ
                let mut subs = vec![subscription];
                for handle in conv.read(cx).focus_handles(cx) {
                    subs.push(cx.on_focus(&handle, window, move |app, window, cx| {
                        app.sidebar_state.focused_repo = None;
                        app.select(id, window, cx);
                    }));
                }
                // Jarvis のフォームに答える札を、会話の画面の入力欄の上に置く
                let app = cx.entity();
                let (pressed, editor) = (conv.read(cx).card_pressed.clone(), conv.read(cx).editor.clone());
                let card = cx.new(|cx| crate::formpanel::FormCard::new(&app, id, pressed, &editor, window, cx));
                // 読み物の中のフォームの塊を、この札に差し替えさせる
                let slot = (gpui::AnyView::from(card.clone()), card.read(cx).pending.clone());
                slot.1.set(self.pending_card_seq(id, cx));
                editor.update(cx, |e, _| e.form_slot = Some(slot));
                self.forms.cards.insert(id, card);
                self.conversations.insert(id, (conv, subs));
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

// ---- 記録を読む ----

// 会話の記録の全文。読み物に使う行だけを持ち、次は読んだ所から後ろだけを読む
// （毎回全部を読み直すと、長い会話で記録が伸びるたびに数十 MB を読み直すことになるため）
#[derive(Default)]
pub struct Log {
    pub rows: Vec<Value>,
    offset: u64,
    // 使用量の手がかり（読み物に使わない行からも拾う）
    pub usage: crate::usage::Tracker,
}

impl Log {
    pub fn read_more(&mut self, file: &std::path::Path, kind: Kind) {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(file) else { return };
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        if size < self.offset {
            // 記録が短くなった（作り直された）ら、初めから読む
            *self = Log::default();
        }
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(self.offset)).is_err() || f.read_to_end(&mut buf).is_err() {
            return;
        }
        // 書きかけの最後の行は、次に読む
        let Some(end) = buf.iter().rposition(|b| *b == b'\n') else { return };
        for line in buf[..end].split(|b| *b == b'\n') {
            if let Ok(row) = serde_json::from_slice::<Value>(line) {
                self.usage.observe(&row);
                if wanted(&row, kind) {
                    self.rows.push(row);
                }
            }
        }
        self.offset += end as u64 + 1;
    }
}

// 読み物に使う行か。道具の結果だけの行（大きい）は持たない
fn wanted(row: &Value, kind: Kind) -> bool {
    let ty = row.get("type").and_then(Value::as_str);
    match kind {
        Kind::Claude => match ty {
            Some("assistant") => true,
            Some("attachment") => queued_prompt(row).is_some(),
            Some("system") => matches!(row.get("subtype").and_then(Value::as_str), Some("local_command" | "informational" | "away_summary")),
            // 道具の結果は読まない。ただし、利用者の答え（質問・計画・許可の拒否）は端末に出るため読む
            Some("user") => match row.pointer("/message/content") {
                // フォームを置いた結果は、読み物にフォームを出すため読む
                Some(Value::Array(blocks)) => blocks.iter().any(|b| b.get("type").and_then(Value::as_str) != Some("tool_result") || user_answer(b).is_some() || result_text(b).is_some_and(|t| crate::forms::placed_in(&t).is_some())),
                _ => true,
            },
            _ => false,
        },
        Kind::Codex => {
            ty == Some("response_item") && !matches!(row.pointer("/payload/type").and_then(Value::as_str), Some("function_call_output" | "custom_tool_call_output" | "reasoning"))
                || ty == Some("event_msg") && matches!(row.pointer("/payload/type").and_then(Value::as_str), Some("patch_apply_begin" | "turn_aborted"))
        }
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

// 読み物の区切りの印。行の頭に置き、続く Markdown がどの塊かを示す。描くとき（editor.rs の会話の読み物）に読み、画面には出さない
/// 読み物と入力欄の列の最大の幅。既定は上限なしで、窓の幅いっぱいに使う。中央に細い列を置く案は、
/// 端末より1行に入る量が減って読みにくく、文字を小さくしても余白が広がるだけのため採らない。
/// 列を絞りたいときだけ、設定（ui の conversationWidth）で上限を付ける
pub fn column_width(cx: &gpui::App) -> gpui::Pixels {
    crate::ui::size("conversationWidth", 4000.0, cx)
}

pub const MARK: char = '\u{1}';

#[derive(Clone, Copy, PartialEq)]
enum Part {
    User,
    Agent,
    Tools,
    Note,
    // Jarvis のフォーム。AI の返答と見分けられるよう、枠で囲んで描く
    Form,
}

impl Part {
    fn letter(self) -> char {
        match self {
            Part::User => 'U',
            Part::Agent => 'A',
            Part::Tools => 'T',
            Part::Note => 'N',
            Part::Form => 'F',
        }
    }
}

#[derive(Default)]
struct Doc {
    out: String,
    speaker: Option<Speaker>,
    part: Option<Part>,
    tools: Vec<String>,
}

impl Doc {
    fn open(&mut self, part: Part) {
        if self.part == Some(part) {
            return;
        }
        self.part = Some(part);
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
        let _ = writeln!(self.out, "{MARK}{}", part.letter());
    }

    // 話し手が変わったら区切る。同じ話し手の続きはまとめる
    fn speak(&mut self, who: Speaker, _label: &str, _time: &str) {
        if self.speaker == Some(who) {
            return;
        }
        self.flush_tools();
        self.speaker = Some(who);
        self.part = None;
    }

    fn text(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.flush_tools();
        self.open(if self.speaker == Some(Speaker::User) { Part::User } else { Part::Agent });
        self.out.push_str(text);
        self.out.push_str("\n\n");
    }

    // フォームの塊。前後の返答とは別の塊にする
    fn form(&mut self, text: &str) {
        self.flush_tools();
        self.open(Part::Form);
        self.out.push_str(text.trim());
        self.out.push_str("\n\n");
    }

    // 話し手の区切りにしない知らせ（要約した・中断した）
    fn note(&mut self, text: &str) {
        self.flush_tools();
        self.open(Part::Note);
        let _ = write!(self.out, "{text}\n\n");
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

    // 道具の呼び出しに添える塊（差分など）。直前の呼び出しの下に置く
    fn block(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.flush_tools();
        self.open(Part::Tools);
        self.out.push_str(text.trim());
        self.out.push_str("\n\n");
    }

    fn flush_tools(&mut self) {
        if self.tools.is_empty() {
            return;
        }
        self.open(Part::Tools);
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
    // Jarvis が自動で作ったタスクの指示を添えた依頼は、依頼だけを出す
    let text = text.split_once(REQUEST_MARK.trim()).map(|(_, request)| request.trim()).unwrap_or(text);
    // 利用者が打っていない差し込み（指示・ブラウザの手引き）は出さない
    if text.is_empty() || ["<system-reminder>", "<local-command-caveat>", "<browser_instruction>"].iter().any(|t| text.starts_with(t)) {
        return;
    }
    // 裏の作業の知らせ。端末では1行の知らせとして出る
    if text.starts_with("<task-notification>") {
        let what = tag(text, "summary").or_else(|| tag(text, "status")).unwrap_or("").trim();
        doc.note(&format!("裏の作業の知らせ：{}", transcript::clip(what, 120)));
        return;
    }
    // ! で打ったシェルのコマンドと、その出力
    if let Some(command) = tag(text, "bash-input") {
        doc.speak(Speaker::User, "あなた", time);
        doc.text(&format!("`! {}`", command.trim().replace('`', "'")));
        return;
    }
    if text.starts_with("<bash-stdout>") || text.starts_with("<bash-stderr>") {
        let out = [tag(text, "bash-stdout"), tag(text, "bash-stderr")].into_iter().flatten().map(strip_ansi).collect::<Vec<_>>().join("\n");
        if !out.trim().is_empty() {
            doc.text(&format!("```\n{}\n```", out.trim().replace("```", "'''")));
        }
        return;
    }
    // IDE で選んだ範囲・開いたファイル。端末では「⧉ Selected …」の1行で出る
    if text.starts_with("<ide_") {
        let first = text.lines().next().unwrap_or("").trim_start_matches(|c| c != '>').trim_start_matches('>');
        doc.note(&format!("IDE：{}", transcript::clip(first, 120)));
        return;
    }
    // 貼り付けた文の囲みを外す
    let unwrapped;
    let text = if text.contains("<pasted_content") {
        static PASTED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"</?pasted_content[^>]*>").unwrap());
        unwrapped = PASTED.replace_all(text, "").trim().to_string();
        unwrapped.as_str()
    } else {
        text
    };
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
    // フォームの回答の知らせは出さない。回答はフォームの塊に印を付けて出している
    if let Some(path) = text.strip_prefix(crate::forms::ANSWER_NOTICE)
        && crate::forms::read_answered(std::path::Path::new(path.lines().next().unwrap_or("").trim())).is_some()
    {
        return;
    }
    doc.speak(Speaker::User, "あなた", time);
    doc.text(text);
}


// 道具の結果の文
fn result_text(block: &Value) -> Option<String> {
    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
        return None;
    }
    match block.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(items)) => Some(items.iter().filter_map(|i| i.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n")),
        _ => None,
    }
}

// 道具の結果が `form new` の「フォーム 001 を置きました」なら、そのフォームを読み物の塊にする
fn form_placed(block: &Value, root: &std::path::Path) -> Option<String> {
    let (seq, task) = crate::forms::placed_in(&result_text(block)?)?;
    crate::forms::entry(root, &task, seq).map(|e| crate::forms::form_markdown(&e))
}

// 道具の結果のうち、利用者の答え（質問への答え・計画の承認・許可の拒否）。端末に出る形の文にする
fn user_answer(block: &Value) -> Option<Answer> {
    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
        return None;
    }
    let text = match block.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items.iter().filter_map(|i| i.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
        _ => return None,
    };
    if text.starts_with("User has answered your question") {
        static PAIR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r#""([^"]*)"="([^"]*)""#).unwrap());
        let pairs: Vec<String> = PAIR.captures_iter(&text).map(|c| format!("{} → **{}**", c[1].trim(), c[2].trim())).collect();
        return Some(Answer::Said(if pairs.is_empty() { text } else { pairs.join("\n\n") }));
    }
    if text.starts_with("User has approved your plan") || text.starts_with("User approved Claude's plan") {
        return Some(Answer::Note("計画を承認しました".into()));
    }
    if text.starts_with("The user doesn't want to proceed") || text.starts_with("The user doesn't want to take this action") {
        return Some(Answer::Note("許可しませんでした".into()));
    }
    None
}

enum Answer {
    Said(String),
    Note(String),
}

// 考え中に送った文。claude は user の行でなく、添え物（attachment の queued_command）として記録する
// 記録の終わりの方にある、利用者が送った文（送った文が記録に載ったかを見るため）
fn user_texts(rows: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for row in rows.iter().rev().take(200) {
        if let Some(q) = queued_prompt(row) {
            out.push(squash(q));
        }
        let content = row.pointer("/message/content").or_else(|| (row.pointer("/payload/role").and_then(Value::as_str) == Some("user")).then(|| row.pointer("/payload/content")).flatten());
        match content {
            Some(Value::String(t)) => out.push(squash(t)),
            Some(Value::Array(blocks)) => out.extend(blocks.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).map(squash)),
            _ => {}
        }
        if row.get("type").and_then(Value::as_str) == Some("system") {
            out.extend(row.get("content").and_then(Value::as_str).map(squash));
        }
    }
    out
}

// 空白を除いた文。CLI は貼った文を包み直したり、改行を整えたりするため、空白を無視して比べる
fn squash(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

// 送った文の頭（空白を除いて 40 字）が、記録のどれかに含まれるか
fn said_already(said: &[String], text: &str) -> bool {
    let head: String = squash(text).chars().take(40).collect();
    !head.is_empty() && said.iter().any(|s| s.contains(&head))
}

fn queued_prompt(row: &Value) -> Option<&str> {
    let a = row.get("attachment")?;
    if a.get("type").and_then(Value::as_str) != Some("queued_command") || a.pointer("/origin/kind").and_then(Value::as_str) != Some("human") {
        return None;
    }
    a.get("typed").and_then(Value::as_str).or_else(|| a.get("prompt").and_then(Value::as_str))
}

// 端末で道具の呼び出しの下に出る中身。編集は差分、質問は問いと選択肢、計画は計画の全文
fn tool_detail(doc: &mut Doc, name: &str, input: &Value) {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    match name {
        "Edit" => doc.block(&diff_block(s("old_string"), s("new_string"))),
        "MultiEdit" => {
            for e in input.get("edits").and_then(Value::as_array).into_iter().flatten() {
                let g = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("");
                doc.block(&diff_block(g("old_string"), g("new_string")));
            }
        }
        "Write" => doc.block(&diff_block("", s("content"))),
        "ExitPlanMode" if !s("plan").trim().is_empty() => {
            doc.speak(Speaker::Agent, agent_label(Kind::Claude), "");
            doc.text(&format!("**計画**\n\n{}", s("plan")));
        }
        "AskUserQuestion" => {
            let mut out = String::new();
            for q in input.get("questions").and_then(Value::as_array).into_iter().flatten() {
                let _ = writeln!(out, "**{}**\n", q.get("question").and_then(Value::as_str).unwrap_or(""));
                for (i, o) in q.get("options").and_then(Value::as_array).into_iter().flatten().enumerate() {
                    let label = o.get("label").and_then(Value::as_str).unwrap_or("");
                    let desc = o.get("description").and_then(Value::as_str).unwrap_or("");
                    let _ = writeln!(out, "{}. {label}{}", i + 1, if desc.is_empty() { String::new() } else { format!(" — {desc}") });
                }
                out.push('\n');
            }
            if !out.trim().is_empty() {
                doc.speak(Speaker::Agent, agent_label(Kind::Claude), "");
                doc.text(&out);
            }
        }
        _ => {}
    }
}

// 端末と同じく、消した行を -、足した行を + で並べる。長い差分は頭だけ出す
fn diff_block(old: &str, new: &str) -> String {
    const MAX: usize = 24;
    let lines: Vec<String> = old.lines().map(|l| format!("-{l}")).chain(new.lines().map(|l| format!("+{l}"))).collect();
    if lines.is_empty() {
        return String::new();
    }
    let mut body = lines.iter().take(MAX).cloned().collect::<Vec<_>>().join("\n").replace("```", "'''");
    if lines.len() > MAX {
        let _ = write!(body, "\n… ほか {} 行", lines.len() - MAX);
    }
    format!("```diff\n{body}\n```")
}

fn claude_row(doc: &mut Doc, row: &Value) {
    let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
    if flag("isSidechain") || flag("isMeta") {
        return;
    }
    let time = local_time(row);
    let content = row.get("message").and_then(|m| m.get("content"));
    match row.get("type").and_then(Value::as_str) {
        Some("system") => {
            let text = row.get("content").and_then(Value::as_str).unwrap_or("");
            match row.get("subtype").and_then(Value::as_str) {
                Some("local_command") => claude_user_text(doc, text, &time),
                Some("away_summary") => doc.note(&format!("まとめ：{}", text.trim_end_matches("(disable recaps in /config)").trim())),
                _ => doc.note(text),
            }
        }
        Some("attachment") => {
            if let Some(text) = queued_prompt(row) {
                claude_user_text(doc, text, &time);
            }
        }
        Some("user") => {
            if flag("isCompactSummary") {
                doc.note("ここまでの会話を要約して続けています");
                return;
            }
            match content {
                Some(Value::String(t)) => claude_user_text(doc, t, &time),
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        // AI が書き出したフォームは、返答と同じく読み物の中に出す。回答があれば同じ塊に印を付ける
                        if let Some(text) = form_placed(b, &crate::forms::root()) {
                            doc.speak(Speaker::Agent, agent_label(Kind::Claude), &time);
                            doc.form(&text);
                            continue;
                        }
                        if let Some(answer) = user_answer(b) {
                            match answer {
                                Answer::Said(text) => {
                                    doc.speak(Speaker::User, "あなた", &time);
                                    doc.text(&text);
                                }
                                Answer::Note(text) => doc.note(&text),
                            }
                            continue;
                        }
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
        // 使用の上限などの誤り。端末では返答でなく知らせとして出る
        Some("assistant") if flag("isApiErrorMessage") => {
            for b in content.and_then(Value::as_array).into_iter().flatten() {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    doc.note(&format!("エラー：{t}"));
                }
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
                        let input = b.get("input").unwrap_or(&Value::Null);
                        doc.tool(&transcript::describe_tool(name, input));
                        tool_detail(doc, name, input);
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
        // 中断。端末では「Conversation interrupted」の知らせとして出る
        if row.get("type").and_then(Value::as_str) == Some("event_msg") && row.pointer("/payload/type").and_then(Value::as_str) == Some("turn_aborted") {
            doc.note("中断しました");
            return;
        }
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
    #[test]
    fn 考え中に送った文も発言として出す() {
        let rows: Vec<serde_json::Value> = [
            r#"{"type":"user","message":{"role":"user","content":"最初の依頼"},"timestamp":"2026-01-01T00:00:00Z"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","typed":"途中で足した依頼","prompt":"途中で足した依頼","origin":{"kind":"human"}},"timestamp":"2026-01-01T00:00:05Z"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>完了</task-notification>","origin":{"kind":"task"}},"timestamp":"2026-01-01T00:00:06Z"}"#,
        ]
        .iter()
        .map(|r| serde_json::from_str(r).unwrap())
        .collect();
        assert!(rows.iter().filter(|r| super::wanted(r, crate::transcript::Kind::Claude)).count() == 2);
        let text = super::to_markdown(&rows, crate::transcript::Kind::Claude, false);
        assert!(text.contains("途中で足した依頼"), "{text}");
        assert!(!text.contains("task-notification"), "{text}");
    }

    #[test]
    fn 質問の選択肢の説明を添える() {
        let screen = "────\n ☐ 置き場所\n\nどこに作りますか？\n\n❯ 1. 中に足す\n     既存の部品を使う\n  2. 別に作る\n     新しく作る\n  3. Type something.\n\nEnter to select · ↑/↓ to navigate · Esc to cancel\n";
        let menu = super::menu_of(screen).expect("選択肢");
        assert_eq!(menu.options[0].detail, vec!["既存の部品を使う"]);
        assert_eq!(menu.options[1].detail, vec!["新しく作る"]);
        assert_eq!(menu.options.len(), 3);
        assert_eq!(menu.question, vec!["☐ 置き場所", "どこに作りますか？"]);
    }

    #[test]
    fn 下の帯からモードを読む() {
        assert_eq!(super::mode_of("────\n❯ \n────\n  ⏵⏵ accept edits on (shift+tab to cycle)\n").as_deref(), Some("accept edits on"));
        assert_eq!(super::mode_of("────\n❯ \n────\n  ⏸ plan mode on (shift+tab to cycle) · ctrl+t to hide\n").as_deref(), Some("plan mode on"));
        assert_eq!(super::mode_of("────\n❯ \n────\n  ? for shortcuts\n"), None);
    }

    #[test]
    fn 許可の確認の選択肢を読み取る() {
        let screen = "● 一覧を見る\n\n────────────────────\n Bash command\n\n   tool --help\n   一覧を見る\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for: tool --help\n   3. No\n\n Esc to cancel · Tab to amend\n";
        let menu = super::menu_of(screen).expect("選択肢");
        assert_eq!(menu.question, vec!["Bash command", "tool --help", "一覧を見る", "Do you want to proceed?"]);
        assert_eq!(menu.options.iter().map(|o| (o.key.as_str(), o.label.as_str(), o.selected)).collect::<Vec<_>>(), vec![
            ("1", "Yes", true),
            ("2", "Yes, and don't ask again for: tool --help", false),
            ("3", "No", false),
        ]);
        assert_eq!(menu.hint, vec!["Esc to cancel · Tab to amend"]);
        // 入力欄が見えている普段の画面は、選択肢ではない
        assert!(super::menu_of("● 1. Yes と答えた\n────\n❯ \n────\n").is_none());
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn 書き出したフォームは回答の印を付けて流れに残し_回答の知らせは出さない() {
        let root = crate::tasks::inbox::tests::temp_dir("conv-form");
        let seq = crate::forms::put_form(&root, "t1", serde_json::from_value(json!({"title": "置き場所", "kind": "decide", "summary": "調べた", "questions": [
            {"id": "way", "type": "single", "label": "どこに出しますか", "options": ["A", "B"], "recommended": "A", "reason": "近い"}
        ]})).unwrap(), "2026-01-01 00:00").unwrap();
        let placed = json!({"type": "tool_result", "content": format!("フォーム {seq:03} を置きました（タスク t1）。手番を終えて、回答の知らせを待ってください。")});
        let waiting = super::form_placed(&placed, &root).unwrap();
        assert!(waiting.starts_with("**フォーム 001：置き場所**\n\n調べた\n\n**どこに出しますか**\n\n- A（推し）\n- B\n\n理由：近い"), "{waiting}");
        assert!(waiting.ends_with("*回答を待っています*"), "{waiting}");

        let answer = crate::forms::Answer { answers: [("way".to_string(), json!("B"))].into_iter().collect(), correction: "文も直す".into(), ..Default::default() };
        let path = crate::forms::put_answer(&root, "t1", seq, answer, "2026-01-01 00:01").unwrap();
        let answered = super::form_placed(&placed, &root).unwrap();
        assert!(answered.contains("- ○ A（推し）\n- ● **B**\n"), "{answered}");
        assert!(answered.contains("訂正・補足：**文も直す**"), "{answered}");

        let rows = vec![json!({"type": "user", "message": {"content": format!("{}{}", crate::forms::ANSWER_NOTICE, path.display())}})];
        assert_eq!(to_markdown(&rows, Kind::Claude, false).trim(), "");
    }

    #[test]
    fn フォームは返答と別の塊の印で出す() {
        let mut doc = super::Doc::default();
        doc.speak(super::Speaker::Agent, "Claude", "");
        doc.text("調べます");
        doc.form("**フォーム 001：t**");
        doc.text("出しました");
        assert_eq!(doc.finish(), "\u{1}A\n調べます\n\n\u{1}F\n**フォーム 001：t**\n\n\u{1}A\n出しました\n");
    }

    #[test]
    fn 読めない回答の知らせとフォームでない結果はそのまま出す() {
        let root = crate::tasks::inbox::tests::temp_dir("conv-form-none");
        assert!(super::form_placed(&json!({"type": "tool_result", "content": "ok"}), &root).is_none());
        assert!(super::form_placed(&json!({"type": "tool_result", "content": "フォーム 009 を置きました（タスク t1）"}), &root).is_none());
        let rows = vec![json!({"type": "user", "message": {"content": format!("{}/nowhere/001.answer.json", crate::forms::ANSWER_NOTICE)}})];
        assert!(to_markdown(&rows, Kind::Claude, false).contains("フォームの回答を受け取りました: /nowhere/001.answer.json"));
    }

    #[test]
    fn 打ち込んだフォームの知らせは入力の履歴に出さない() {
        let dir = crate::tasks::inbox::tests::temp_dir("conv-history");
        let file = dir.join("history.jsonl");
        let rows = [
            json!({"project": "/w", "display": "テストを直して"}),
            json!({"project": "/w", "display": format!("{}/s/001.answer.json", crate::forms::ANSWER_NOTICE)}),
            json!({"project": "/w", "display": "進め方をフォームに切り替えました（タスク t1）。Skill jarvis-form を読み"}),
        ];
        std::fs::write(&file, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")).unwrap();
        assert_eq!(super::cli_history(&file, std::path::Path::new("/w")), vec!["テストを直して"]);
    }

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
            "\u{1}U\nテストを直して\n\n\u{1}A\n調べます\n\n\u{1}T\n- 実行 `テストを回す`\n- 編集 `a.rs`\n\n\u{1}A\n直しました\n"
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
        assert_eq!(to_markdown(&rows, Kind::Claude, false), "\u{1}U\n`/model opus`\n\n```\nSet model\n```\n\n\u{1}N\n中断しました\n");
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
            "\u{1}U\n一覧を出して\n\n\u{1}T\n- 実行 `ls -la`\n- 実行 `git status`\n\n\u{1}A\n出しました\n"
        );
    }

    #[test]
    fn codex_の_exec_はコマンドとパッチの対象を拾う() {
        assert_eq!(describe_codex_call("exec", r#"text(await tools.exec_command({cmd:"sed -n '1,9p' \"a b\".rs", yield_time_ms: 1000}))"#), "実行 sed -n '1,9p' \"a b\".rs");
        assert_eq!(describe_codex_call("exec", "text(await tools.apply_patch(\"*** Begin Patch\\n*** Update File: /r/src/app.rs\\n@@\\n*** Add File: /r/b.rs\\n\"))"), "編集 app.rs, b.rs");
        assert_eq!(describe_codex_call("view_image", "\n/tmp/a.png\n"), "view_image /tmp/a.png");
    }

    #[test]
    fn 記録は読んだ所から後ろだけを読み足し_書きかけの行は次に読む() {
        let dir = std::env::temp_dir().join(format!("terp-conv-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.jsonl");
        std::fs::write(&file, "{\"type\":\"user\",\"message\":{\"content\":\"一つ目\"}}\n{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\"}]}}\n{\"type\":\"assi").unwrap();
        let mut log = Log::default();
        log.read_more(&file, Kind::Claude);
        assert_eq!(log.rows.len(), 1);
        let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        std::io::Write::write_all(&mut f, "stant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"二つ目\"}]}}\n".as_bytes()).unwrap();
        log.read_more(&file, Kind::Claude);
        assert_eq!(log.rows.len(), 2);
        assert_eq!(to_markdown(&log.rows, Kind::Claude, false), "\u{1}U\n一つ目\n\n\u{1}A\n二つ目\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn メニューと確認は端末に戻し_入力欄だけの画面は戻さない() {
        let prompt = "● 直しました\n\n────────────────\n❯ 次は何を\n────────────────\n  ⏵⏵ bypass permissions on";
        assert!(!shows_menu(prompt));
        let quoted = "● 確認の窓には Enter to confirm · Esc to cancel と出ます\n────────────────\n❯ \n────────────────\n  ? for shortcuts";
        assert!(!shows_menu(quoted));
        let trust = "Quick safety check: Is this a project you trust?\n\n❯ No, exit\n  Yes, I trust this folder\n\nEnter to confirm · Esc to cancel";
        assert!(shows_menu(trust));
        let model = " Select model\n\n   1. Default\n ❯ 2. Opus 5.5 ✔\n   3. Haiku\n";
        assert!(shows_menu(model));
        let permission = " Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)\n";
        assert!(shows_menu(permission));
        let codex = "› 1. Approve and run now\n  2. Cancel\n\nPress enter to confirm or esc to cancel";
        assert!(shows_menu(codex));
    }

    #[test]
    fn enter_で進むだけの画面は選択肢の無い札にする() {
        let rule = "▔".repeat(40);
        let screen = format!("❯ OK\n{rule}\n Login\n\n Logged in as test_user_01@example.com\n ✓ Login successful. Press Enter to continue\n");
        assert!(shows_menu(&screen));
        let menu = menu_of(&screen).expect("札");
        assert!(menu.options.is_empty());
        assert_eq!(menu.question, vec!["Login", "Logged in as test_user_01@example.com"]);
        assert_eq!(menu.hint, vec!["✓ Login successful. Press Enter to continue"]);
    }

    #[test]
    fn 上端の線より上の返答の行は問いに入れない() {
        let rule = "▔".repeat(40);
        let screen = format!("✻ Brewed for 24s\n❯ OK\n  ⎿  1 skill available\n\n{rule}\n Login\n\n Select login method:\n\n ❯ 1. Claude account with subscription\n   2. Anthropic Console account\n   3. 3rd-party platform\n\n Esc to cancel");
        let menu = menu_of(&screen).expect("選択肢");
        assert_eq!(menu.question, vec!["Login", "Select login method:"]);
        assert_eq!(menu.options.len(), 3);
    }

    #[test]
    fn 入力欄の代わりに出る一覧と設定の画面は端末に戻す() {
        let rule = "▔".repeat(40);
        let resume = format!("❯ /clear\n{rule}\n  Resume session (1 of 3)\n\n  ⌕ type to search\n  ❯ 会話の名前\n    main · 2.5MB · /tmp/example\n\n  Enter to resume · Esc to close");
        assert!(shows_menu(&resume));
        assert!(menu_of(&resume).is_none());
        let status = format!("{rule}\n  Settings  Status   Config   Usage   Stats\n\n  Version: 2.1.0\n\n  ←/→ to switch · Esc to close");
        assert!(shows_menu(&status));
        // 案内の行が画面の外に出ている長い画面も、上端の線で見分ける
        let usage = format!("{rule}\n  Settings  Status   Config   Usage   Stats\n{}", "  /example-skill   1%\n".repeat(20));
        assert!(shows_menu(&usage));
        let searching = format!("{rule}\n  ⌕ clear\n  No settings match \"clear\"\n\n  ↓ to navigate · ↑ to switch tabs · Esc to clear");
        assert!(shows_menu(&searching));
    }

    #[test]
    fn 送った文が記録に載ったかを空白を無視して見る() {
        let rows = vec![
            json!({"type": "attachment", "attachment": {"type": "queued_command", "origin": {"kind": "human"}, "prompt": "テストも\n直して"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "一覧を出して"}]}}),
        ];
        let said = user_texts(&rows);
        assert!(said_already(&said, "テストも 直して"));
        assert!(said_already(&said, "一覧を出して"));
        assert!(!said_already(&said, "別の依頼"));
    }

    #[test]
    fn 先頭を読めていなければ省いたと書く() {
        assert_eq!(to_markdown(&[], Kind::Claude, true), "\u{1}N\n古い発言は省いています\n");
    }

    #[test]
    fn 道具の説明に入った逆引用符は置き換える() {
        let mut doc = Doc::default();
        doc.tool("実行 echo `date`");
        assert_eq!(doc.finish(), "\u{1}T\n- 実行 `echo 'date'`\n");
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
        let t = std::time::Instant::now();
        let mut log = super::Log::default();
        log.read_more(&file, kind);
        let text = super::to_markdown(&log.rows, kind, false);
        eprintln!("rows={} chars={} elapsed={:?}", log.rows.len(), text.chars().count(), t.elapsed());
        print!("{text}");
    }

    #[test]
    fn 自動で作ったタスクの指示を添えた依頼は_依頼だけを出す() {
        let text = crate::workstart::auto_form_prompt(crate::workstart::AUTO_FORM_PROMPT, "t90", "90", std::path::Path::new("/w"), "色を直して");
        let rows = vec![serde_json::json!({"type": "user", "timestamp": "2026-12-09T07:00:00Z", "message": {"role": "user", "content": text}})];
        let md = super::to_markdown(&rows, crate::transcript::Kind::Claude, false);
        assert!(md.contains("色を直して"));
        assert!(!md.contains("Skill jarvis-form"));
    }
}
