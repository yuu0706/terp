// 残タスクの画面。今動かすもの・用語を1枚に出し、行のボタンで決める。
// 端末の窓とは別の窓にし、別の画面に出したままにできる。閉じても取得は裏で続く。
use crate::app::{Palette, TerpApp};
use crate::tasks::Date;
use crate::tasks::engine::{self, DecideError};
use crate::tasks::host::Host;
use crate::tasks::service::{ReadOnly, Service, ServiceError, Snapshot, TasksConfig};
use crate::tasks::store::{Link, Task, TermEntry};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, DisplayId, Hsla, MouseButton, Pixels, Render, SharedString, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, point, prelude::*, px, size,
};
use crate::input::{InputEvent, TextInput};
use gpui::{ClipboardItem, Entity, FocusHandle, Focusable, HighlightStyle, MouseDownEvent, MouseMoveEvent, MouseUpEvent, StyledText, Subscription};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BOARD_WIDTH: f32 = 1280.0;
const BOARD_HEIGHT: f32 = 800.0;
const TOAST_SECS: u64 = 5;
// 列の幅。見出しと行で同じ値を使い、縦にそろえる
const SOURCE_W: f32 = 72.0;
const DUE_W: f32 = 112.0;
// 操作の列は、ボタン2つ（完了にする・戻す、または完了にする・外す）に合わせる
const ACTIONS_W: f32 = 300.0;
// リンクの種類の字の幅（最も長い「本文に出てくる課題」に合わせる）
const LINK_KIND_W: f32 = 112.0;
const SIDE_W: f32 = 380.0;
const REASON_W: f32 = 220.0;
// 行のカードの左右の余白と、カード同士の間隔
const CARD_GAP: f32 = 8.0;
// 自動で完了にしたものの紙の高さの上限と、理由の列の幅（右の列の幅に収める）
const AUTO_DONE_MAX_H: f32 = 260.0;
const AUTO_DONE_REASON_W: f32 = 130.0;
const TITLE_MIN_W: f32 = 180.0;

fn table_min_width(reason_w: f32) -> f32 {
    // gap_3 は列間 12、px_3 は左右それぞれ 12。
    TITLE_MIN_W + SOURCE_W + DUE_W + reason_w + ACTIONS_W + 24.0 + 4.0 * 12.0 + 2.0 * (CARD_GAP + 1.0)
}

pub struct Board {
    pub service: Arc<Service>,
    // 受け口（work-inbox）の常駐の見張り
    pub host: Arc<Host>,
    // 出しているときの窓
    pub window: Option<WindowHandle<BoardWindow>>,
    // 最後に置いた位置と大きさと、その画面。次に出すときもそこに出す
    pub bounds: Option<(Bounds<Pixels>, Option<DisplayId>)>,
}

impl Board {
    /// 用語の意味を入力している途中か。開き直すと入力が消えるため、その間は入れ替えない。
    pub fn editing(&self, cx: &gpui::App) -> bool {
        self.window.as_ref().is_some_and(|w| w.read(cx).is_ok_and(|b| b.term_dialog.is_some() || !b.add.read(cx).text().trim().is_empty()))
    }

    pub fn restored(saved: Option<&crate::state::SavedQuick>) -> Self {
        let bounds = saved.map(|s| (Bounds::new(point(px(s.x), px(s.y)), size(px(s.width), px(s.height))), s.display.map(DisplayId::from)));
        let cfg = TasksConfig::default();
        let host = Arc::new(Host::new(cfg.inbox_state_dir.clone()));
        Board { service: Arc::new(Service::new(cfg)), host, window: None, bounds }
    }

    pub fn saved(&self) -> Option<crate::state::SavedQuick> {
        self.bounds.map(|(b, d)| crate::state::SavedQuick {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            width: f32::from(b.size.width),
            height: f32::from(b.size.height),
            display: d.map(u64::from),
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Success,
    Warning,
    Danger,
}

pub struct BoardWindow {
    service: Arc<Service>,
    snapshot: Snapshot,
    toast: Option<(String, Tone, Instant)>,
    // 用語の意味を入力するポップアップ。開いている間だけ持つ
    term_dialog: Option<TermDialog>,
    focus: FocusHandle,
    // 窓に掛けてある背景の種類。設定で透過が変わったら掛け直す
    background: Option<gpui::WindowBackgroundAppearance>,
    backdrop: crate::app::Backdrop,
    // 文字の範囲の選択。1つの欄の中で選ぶ
    selection: Option<Selection>,
    // 端末の窓。「作業を開始」で会話を始める先
    app: WeakEntity<TerpApp>,
    main: gpui::AnyWindowHandle,
    // 手動のタスクを足す欄
    add: Entity<TextInput>,
    _add_sub: Subscription,
    // 作業の始め方の表示。端末の窓の側が値を渡す（描く間に端末の窓を読むと、端末の窓の処理の中で開いたときに二重に借りて落ちるため）
    start: StartView,
}

/// 端末の窓の側の、作業の始め方の状態。行のボタンと上の帯の表示に使う。
#[derive(Default, Clone)]
pub(crate) struct StartView {
    form_mode: bool,
    /// 結び付ける会話を選んでいるときの、その会話の名前
    assigning: Option<String>,
    /// 会話が開いているタスクの番号
    open: std::collections::HashSet<String>,
}

/// 選んでいる範囲。cell は欄の名前、anchor と head は文字列のバイト位置。
struct Selection {
    cell: String,
    text: String,
    anchor: usize,
    head: usize,
    dragging: bool,
}

impl Selection {
    fn range(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

/// 文字の境目に合わない位置を、手前の境目へ寄せる。
fn char_floor(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 行の操作。label は押した結果が分かる動詞、done は成功の知らせの文。
struct Act {
    action: &'static str,
    label: &'static str,
    icon: &'static str,
    done: &'static str,
}

fn acts(task: &Task) -> &'static [Act] {
    match task.state.as_str() {
        engine::PROPOSED => &[
            Act { action: "approve", label: "承認する", icon: "check", done: "承認しました" },
            Act { action: "dismiss", label: "却下する", icon: "close", done: "却下しました" },
        ],
        engine::DONE_SUGGESTED => &[
            Act { action: "approve", label: "完了にする", icon: "check", done: "完了にしました" },
            Act { action: "dismiss", label: "戻す", icon: "undo", done: "今動かすものに戻しました" },
        ],
        engine::ACTIVE if engine::is_chat_task(task) => &[
            Act { action: "done", label: "完了にする", icon: "check", done: "完了にしました" },
            Act { action: "dismiss", label: "外す", icon: "close", done: "一覧から外しました" },
        ],
        engine::ACTIVE => &[Act { action: "done", label: "完了にする", icon: "check", done: "完了にしました" }],
        engine::DONE if task.extra.contains_key(engine::AUTO_DONE) => {
            &[Act { action: "reopen", label: "戻す", icon: "undo", done: "今動かすものに戻しました" }]
        }
        _ => &[],
    }
}

/// タスクの出どころ。鍵の先頭から決める。
pub fn source_label(key: &str) -> &'static str {
    match key.split(':').collect::<Vec<_>>().as_slice() {
        ["backlog", ..] => "Backlog",
        ["github", ..] => "GitHub",
        ["manual", ..] => "手動",
        ["inbox", "slack", ..] => "Slack",
        ["inbox", "chatwork", ..] => "Chatwork",
        _ => "",
    }
}

/// 件名を押したときに開く先。Slack はアプリで直接開くリンクを優先する。
pub fn link_of(task: &Task) -> Option<String> {
    task.sources.iter().find_map(|s| s.app_url.clone()).or_else(|| task.sources.iter().find_map(|s| s.url.clone()))
}

/// 意味の入力欄に全角40字（text_sm の 14px）が1行で入る幅。560px に、欄の余白と枠 18px・「登録する」と間 92px・ポップアップの余白と枠 26px を足して切り上げた
const TERM_POPUP_W: f32 = 720.0;
/// 押した位置からポップアップの上端までの間。押したボタンに重ならないようにする
const TERM_POPUP_GAP: f32 = 18.0;

struct TermDialog {
    term: TermEntry,
    // ポップアップの右上の角を置く位置
    at: gpui::Point<gpui::Pixels>,
    input: Entity<TextInput>,
    _sub: Subscription,
}

/// 用語の行の鍵。同じ用語でも場面が違えば別の行になる。
fn term_key(term: &TermEntry) -> String {
    crate::tasks::glossary::key(&term.term, &term.scene)
}

/// 用語の行に出す使用例と、それを押したときに開く先。いちばん新しい例を使う。
pub fn term_source(term: &TermEntry) -> (String, Option<String>) {
    term.examples.last().map(|e| (e.excerpt.clone(), e.url.clone().filter(|u| !u.is_empty()))).unwrap_or_default()
}

/// 期限の表示（月/日）と、期限切れ・今日までの札。
pub fn due_label(due: Option<&str>, today: &str) -> (String, Option<(&'static str, bool)>) {
    let Some(date) = due.and_then(Date::parse_iso) else {
        return ("—".into(), None);
    };
    let text = format!("{}/{}", date.month, date.day);
    let due = due.unwrap_or_default();
    let mark = if due < today {
        Some(("期限切れ", true))
    } else if due == today {
        Some(("今日まで", false))
    } else {
        None
    };
    (text, mark)
}

fn banner_text(snapshot: &Snapshot) -> Option<(String, Tone)> {
    let s = &snapshot.status;
    if let Some(e) = &s.store_error {
        return Some((format!("タスクの記録を読めません。直るまで操作できません。（{e}）"), Tone::Danger));
    }
    match s.read_only {
        Some(ReadOnly::Legacy) => Some(("以前のJarvisの常駐が動いているため、この画面は表示のみです。常駐を止めると、ここから操作できます。".into(), Tone::Warning)),
        Some(ReadOnly::OtherInstance) => Some(("先に起動した別のJarvisが取得を担当しているため、この画面は表示のみです。".into(), Tone::Warning)),
        None => s
            .host_error
            .as_ref()
            .or(s.inbox_error.as_ref())
            .map(|e| (format!("{e}。今ある一覧は残しています。"), Tone::Warning))
            .or_else(|| s.links_error.as_ref().map(|e| (format!("{e}。追加したリンクは出ていません。"), Tone::Warning))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum LinkGroup {
    Pages,
    Issues,
}

fn link_group(kind: &str) -> Option<LinkGroup> {
    match kind {
        "source" | "text" | "pr" | "manual" => Some(LinkGroup::Pages),
        "parent" | "child" | "sibling" | "issue" => Some(LinkGroup::Issues),
        _ => None,
    }
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "source" => "元の投稿",
        "text" => "本文のリンク",
        "pr" => "プルリクエスト",
        "manual" => "追加したリンク",
        "parent" => "親課題",
        "child" => "子課題",
        "sibling" => "同じ親の課題",
        "issue" => "本文に出てくる課題",
        _ => "",
    }
}

fn related_url(task: &Task, link: &Link) -> String {
    if link.kind == "source" {
        if let Some(url) = task.sources.iter().find(|s| s.url.as_deref() == Some(&link.url)).and_then(|s| s.app_url.as_ref()) {
            return url.clone();
        }
    }
    link.url.clone()
}

fn ordered_links(task: &Task) -> Vec<&Link> {
    [LinkGroup::Pages, LinkGroup::Issues].into_iter().flat_map(|group| task.links.iter().filter(move |l| link_group(&l.kind) == Some(group))).collect()
}

impl BoardWindow {
    pub fn new(service: Arc<Service>, app: WeakEntity<TerpApp>, main: gpui::AnyWindowHandle, start: StartView, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let add = cx.new(|cx| TextInput::new("タスクの件名（課題キーやリポジトリ名を書くと、始めるときの候補に使います）", cx));
        let _add_sub = cx.subscribe_in(&add, window, |board, input, event: &InputEvent, window, cx| match event {
            InputEvent::Submit { .. } => board.add_task(cx),
            InputEvent::Cancel => {
                input.update(cx, |i, cx| i.set_text("", cx));
                window.focus(&board.focus, cx);
            }
            _ => {}
        });
        BoardWindow {
            snapshot: service.snapshot(),
            service,
            toast: None,
            term_dialog: None,
            focus: cx.focus_handle(),
            background: None,
            backdrop: Default::default(),
            selection: None,
            app,
            main,
            add,
            _add_sub,
            start,
        }
    }

    /// 端末の窓の側で処理する。終えたら、この窓の表示を新しくする
    fn with_app(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut TerpApp, &mut Window, &mut Context<TerpApp>) + 'static) {
        let app = self.app.clone();
        let _ = self.main.update(cx, move |_, window, cx| {
            if let Some(app) = app.upgrade() {
                app.update(cx, |app, cx| f(app, window, cx));
            }
        });
        // 端末の窓の処理は終わっているため、ここでは読める
        if let Some(app) = self.app.upgrade() {
            self.start = app.read(cx).start_view(cx);
        }
        self.snapshot = self.service.snapshot();
        cx.notify();
    }

    fn add_task(&mut self, cx: &mut Context<Self>) {
        let title = self.add.read(cx).text().trim().to_string();
        if title.is_empty() {
            return self.show_toast("件名を入力してください。".into(), Tone::Warning, cx);
        }
        let (text, tone) = match self.service.add_manual(&title) {
            Ok(_) => {
                self.add.update(cx, |i, cx| i.set_text("", cx));
                (format!("今動かすものに足しました：{title}"), Tone::Success)
            }
            Err(ServiceError::ReadOnly) => ("この画面は表示のみのため、足せません。".into(), Tone::Warning),
            Err(e) => (format!("足せませんでした。（{e:?}）"), Tone::Danger),
        };
        self.snapshot = self.service.snapshot();
        self.show_toast(text, tone, cx);
    }

    /// 行の「作業を開始」。結び付ける会話を選んでいる間は、その会話に結び付ける。
    fn start_button(&self, task: &Task, view: &StartView, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if task.state != engine::ACTIVE || !self.can_act() {
            return None;
        }
        let open = view.open.contains(&task.id);
        let (label, icon, tip) = match (&view.assigning, open) {
            (Some(_), true) => return None,
            (Some(_), false) => ("結び付ける", "check", "選んでいる会話をこのタスクに結び付け、フォームで進める"),
            (None, true) => ("会話へ移る", "terminal", "このタスクの会話を表示する"),
            (None, false) => ("作業を開始", "play", "作業するリポジトリを探して会話を始める"),
        };
        let assigning = view.assigning.is_some();
        let t = task.clone();
        Some(
            div()
                .id(SharedString::from(format!("task-{}-start", task.id)))
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(26.0))
                .px_2()
                .rounded_md()
                .border_1()
                .border_color(p.accent)
                .text_xs()
                .hover(|s| s.bg(p.accent_fill))
                .tooltip(move |_, cx| crate::tooltip::text(tip, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    let t = t.clone();
                    board.with_app(cx, move |app, window, cx| {
                        match app.work.assign.filter(|_| assigning) {
                            Some(session) => app.link_session(session, t, window, cx),
                            None => app.start_task(t, window, cx),
                        }
                        window.activate_window();
                    });
                }))
                .child(crate::ui::icon(icon, 12.0, p.accent))
                .child(label)
                .into_any_element(),
        )
    }

    /// 上の帯の下の、手動のタスクを足す欄と、作業の始め方。
    fn start_strip(&self, view: &StartView, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let form_mode = view.form_mode;
        let strip = div().flex().flex_none().items_center().gap_3().px_4().py_2().border_b_1().border_color(p.border).bg(p.bg).text_sm();
        if let Some(name) = &view.assigning {
            return strip
                .child(div().text_color(p.warning).child(format!("「{name}」の会話を結び付けるタスクを選んでいます。行の「結び付ける」を押してください")))
                .child(div().flex_1())
                .child(
                    div()
                        .id("assign-cancel")
                        .px_2()
                        .py(px(2.0))
                        .rounded_md()
                        .border_1()
                        .border_color(p.border)
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|board, _: &ClickEvent, _, cx| board.with_app(cx, |app, _, cx| {
                            app.work.assign = None;
                            cx.notify();
                        })))
                        .child("やめる"),
                )
                .into_any_element();
        }
        strip
            .child(div().flex_none().text_color(p.muted).child("タスクを足す"))
            .child(div().w(px(420.0)).px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).child(self.add.clone()))
            .child(
                div()
                    .id("task-add")
                    .px_3()
                    .py(px(2.0))
                    .rounded_md()
                    .border_1()
                    .border_color(p.border)
                    .hover(|s| s.bg(p.hover))
                    .when(self.can_act(), |d| d.on_click(cx.listener(|board, _: &ClickEvent, _, cx| board.add_task(cx))))
                    .child("足す"),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("start-mode")
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py(px(2.0))
                    .rounded_md()
                    .hover(|s| s.bg(p.hover))
                    .tooltip(|_, cx| crate::tooltip::text("「作業を開始」で始める会話を、フォームで進めるか", cx))
                    .on_click(cx.listener(|board, _: &ClickEvent, _, cx| board.with_app(cx, |app, _, cx| {
                        app.work.form_mode = !app.work.form_mode;
                        cx.notify();
                    })))
                    .child(if form_mode { "☑" } else { "☐" })
                    .child("フォームで進める"),
            )
            .into_any_element()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.snapshot = self.service.snapshot();
        cx.notify();
    }

    /// 用語の意味を入力するポップアップを、押した位置のすぐ下に開く。AI の推測を初めの値にし、合っていれば Enter だけで登録できるようにする。
    fn open_term_dialog(&mut self, key: &str, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(term) = self.snapshot.terms.iter().find(|t| term_key(t) == key).cloned() else { return };
        let input = cx.new(|cx| {
            let mut input = TextInput::new("意味を入力", cx);
            input.set_text(&term.guess, cx);
            input.select_all_text(cx);
            input
        });
        let sub = cx.subscribe_in(&input, window, |board, _, event: &InputEvent, window, cx| match event {
            InputEvent::Submit { .. } => board.answer_term(window, cx),
            InputEvent::Cancel => board.close_term_dialog(window, cx),
            _ => {}
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.term_dialog = Some(TermDialog { term, at: gpui::point(at.x, at.y + px(TERM_POPUP_GAP)), input, _sub: sub });
        cx.notify();
    }

    fn close_term_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.term_dialog.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// ポップアップの意味を用語集に登録する。登録できなかったときは、入力を残して開いたままにする。
    fn answer_term(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.term_dialog.as_ref() else { return };
        let meaning = dialog.input.read(cx).text().trim().to_string();
        let (term, scene) = (dialog.term.term.clone(), dialog.term.scene.clone());
        if meaning.is_empty() {
            return self.show_toast("意味を入力してください。".into(), Tone::Warning, cx);
        }
        let (text, tone) = match self.service.answer_term(&term, &scene, &meaning) {
            Ok(()) => (format!("用語集に登録しました：{}", crate::tasks::glossary::display(&term, &scene)), Tone::Success),
            Err(ServiceError::ReadOnly) => ("この画面は表示のみのため、登録できません。".into(), Tone::Warning),
            Err(ServiceError::Store(e)) => (format!("登録できませんでした。（{e}）"), Tone::Danger),
            Err(ServiceError::Decide(_)) => return,
        };
        if tone == Tone::Success {
            self.close_term_dialog(window, cx);
        }
        self.snapshot = self.service.snapshot();
        self.show_toast(text, tone, cx);
    }

    fn show_toast(&mut self, text: String, tone: Tone, cx: &mut Context<Self>) {
        let at = Instant::now();
        self.toast = Some((text, tone, at));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(TOAST_SECS)).await;
            let _ = this.update(cx, |board, cx| {
                if board.toast.as_ref().is_some_and(|t| t.2 == at) {
                    board.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn decide(&mut self, task_id: &str, state: &str, title: &str, act: &Act, cx: &mut Context<Self>) {
        let (text, tone) = match self.service.decide(task_id, act.action, Some(state)) {
            Ok(_) => (format!("{}：{title}", act.done), Tone::Success),
            Err(ServiceError::Decide(DecideError::Stale | DecideError::NotFound)) => ("ほかの画面で状態が変わったため、反映しませんでした。一覧を読み直しました。".into(), Tone::Warning),
            Err(ServiceError::Decide(_)) => ("今の状態ではこの操作はできません。一覧を読み直しました。".into(), Tone::Warning),
            Err(ServiceError::ReadOnly) => ("この画面は表示のみのため、操作できません。".into(), Tone::Warning),
            Err(ServiceError::Store(e)) => (format!("保存できませんでした。（{e}）"), Tone::Danger),
        };
        self.snapshot = self.service.snapshot();
        self.show_toast(text, tone, cx);
    }

    /// 範囲を選べる文字。押して引くと選び、2回押すと欄の全部を選ぶ。⌘C で写す。
    fn selectable(&self, cell: String, text: String, p: &Palette, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let range = self.selection.as_ref().filter(|s| s.cell == cell && s.text == text).map(Selection::range).filter(|r| !r.is_empty());
        let styled = StyledText::new(text.clone())
            .with_highlights(range.map(|r| (r, HighlightStyle { background_color: Some(p.accent.opacity(0.35)), ..Default::default() })));
        let layout = styled.layout().clone();
        let at = move |position| match layout.index_for_position(position) {
            Ok(index) | Err(index) => index,
        };
        let (down_at, move_at) = (at.clone(), at);
        let (down_cell, move_cell, down_text) = (cell.clone(), cell.clone(), text);
        div()
            .id(SharedString::from(format!("select-{cell}")))
            .cursor_text()
            .child(styled)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |board, event: &MouseDownEvent, window, cx| {
                    let index = char_floor(&down_text, down_at(event.position));
                    let (anchor, head) = if event.click_count >= 2 { (0, down_text.len()) } else { (index, index) };
                    board.selection = Some(Selection { cell: down_cell.clone(), text: down_text.clone(), anchor, head, dragging: event.click_count < 2 });
                    window.focus(&board.focus, cx);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |board, event: &MouseMoveEvent, _, cx| {
                let Some(selection) = board.selection.as_mut().filter(|s| s.dragging && s.cell == move_cell) else { return };
                if event.pressed_button != Some(MouseButton::Left) {
                    selection.dragging = false;
                    return;
                }
                let head = char_floor(&selection.text, move_at(event.position));
                if head != selection.head {
                    selection.head = head;
                    cx.notify();
                }
            }))
    }

    /// 選んでいる範囲があるか。件名を押して開く動きと、引いて選ぶ動きを分けるために見る。
    fn has_selection(&self, cell: &str) -> bool {
        self.selection.as_ref().is_some_and(|s| s.cell == cell && !s.range().is_empty())
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.as_ref().filter(|s| !s.range().is_empty()) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(selection.text[selection.range()].to_string()));
    }

    fn can_act(&self) -> bool {
        self.snapshot.status.read_only.is_none() && self.snapshot.status.store_error.is_none()
    }

    fn act_button(&self, task: &Task, act: &'static Act, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let enabled = self.can_act();
        let (id, state, title) = (task.id.clone(), task.state.clone(), task.title.clone());
        // 各状態の先頭の操作（承認・完了）を強調色で示す
        let primary = enabled && acts(task).first().is_some_and(|first| std::ptr::eq(first, act));
        div()
            .id(SharedString::from(format!("task-{}-{}", task.id, act.action)))
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(26.0))
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(if primary { p.accent } else { p.border })
            .text_xs()
            .text_color(if enabled { p.text } else { p.muted })
            .when(!enabled, |d| d.opacity(0.5))
            .when(enabled, |d| {
                d.hover(|s| s.bg(if primary { p.accent_fill } else { p.hover })).on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    board.decide(&id, &state, &title, act, cx);
                }))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!enabled, |d| d.on_click(|_, _, cx| cx.stop_propagation()))
            .child(crate::ui::icon(act.icon, 12.0, if primary { p.accent } else if enabled { p.text } else { p.muted }))
            .child(act.label)
            .into_any_element()
    }

    fn title_cell(&self, task: &Task, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let name = format!("task-{}-title", task.id);
        let cell = div().id(SharedString::from(name.clone())).flex_1().min_w_0().text_sm().child(self.selectable(name.clone(), task.title.clone(), p, cx));
        match link_of(task) {
            Some(url) => cell
                .hover(|s| s.text_color(p.accent))
                .tooltip(|_, cx| crate::tooltip::text("元の投稿・課題を開く（引くと文字を選ぶ）", cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                // 引いて文字を選んだ後の離す動きでは開かない
                .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if !board.has_selection(&name) {
                        cx.open_url(&url);
                    }
                }))
                .into_any_element(),
            None => cell.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(|_, _, cx| cx.stop_propagation()).into_any_element(),
        }
    }

    fn due_cell(&self, task: &Task, today: &str, p: &Palette) -> AnyElement {
        let (text, mark) = due_label(task.due.as_deref(), today);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .w(px(DUE_W))
            .text_sm()
            .child(text)
            .when_some(mark, |d, (label, overdue)| d.child(div().text_xs().text_color(if overdue { p.danger } else { p.warning }).child(label)))
            .into_any_element()
    }

    fn actions_cell(&self, task: &Task, view: Option<&StartView>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .gap_2()
            .w(px(ACTIONS_W))
            .children(view.and_then(|v| self.start_button(task, v, p, cx)))
            .children(acts(task).iter().map(|act| self.act_button(task, act, p, cx)))
            .into_any_element()
    }

    fn reason_cell(&self, task: &Task, width: f32, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .w(px(width))
            .text_xs()
            .text_color(p.muted)
            .when(task.decided_by == "ai", |d| d.child(div().flex_none().text_color(p.info).child("AI")))
            // 理由の文字を引いて選ぶ動きで、行の開閉が起きないようにする
            .child(div().id(SharedString::from(format!("task-{}-reason-cell", task.id))).min_w_0().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(|_, _, cx| cx.stop_propagation()).child(self.selectable(format!("task-{}-reason", task.id), task.reason.clone(), p, cx)))
            .into_any_element()
    }

    /// 一覧の行。完了の候補は件名の前の印で示す。
    fn wide_row(&self, task: &Task, view: Option<&StartView>, reason_w: f32, today: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let summary = row(p)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    // タスクの番号。消さず使い回さないため、会話や引き継ぎ資料からこの番号で指せる
                    .when_some(crate::tasks::handoff_link::number(task), |d, n| d.child(div().flex_none().text_xs().text_color(p.muted).child(format!("#{n}"))))
                    .when(!task_kind(task).is_empty(), |d| {
                        d.child(div().flex_none().px_1().rounded_sm().border_1().border_color(p.success).text_xs().text_color(p.success).child(task_kind(task)))
                    })
                    .child(self.title_cell(task, p, cx)),
            )
            .child(div().flex_none().w(px(SOURCE_W)).text_sm().child(source_label(&task.key)))
            .child(self.due_cell(task, today, p))
            .child(self.reason_cell(task, reason_w, p, cx))
            .child(self.actions_cell(task, view, p, cx));
        self.with_links(task, summary, 12.0, p)
    }

    /// 行の下に、そのタスクの関連リンクを全部並べる。indent は件名の左端までの字下げ。
    fn with_links(&self, task: &Task, summary: gpui::Div, indent: f32, p: &Palette) -> AnyElement {
        let all = ordered_links(task);
        let urls: Vec<String> = all.iter().map(|l| related_url(task, l)).collect();
        let mut links = div().flex().flex_col().pl(px(indent)).pr_3().pb_2();
        for (index, link) in all.iter().enumerate() {
            let url = urls[index].clone();
            links = links.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_h(px(22.0))
                    .text_sm()
                    .child(div().flex_none().w(px(LINK_KIND_W)).text_xs().text_color(p.muted).child(kind_label(&link.kind)))
                    .child(
                        div()
                            .id(SharedString::from(format!("task-{}-link-{index}", task.id)))
                            .min_w_0()
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(p.accent)
                            .hover(|s| s.bg(p.hover))
                            .child(link.label.clone())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.open_url(&url);
                            }),
                    )
                    .child(div().flex_1()),
            );
        }
        let handoff = self.handoff_block(task, indent, p);
        // 行は1件ずつカードにして区切る
        div()
            .flex()
            .flex_col()
            .flex_none()
            .mx(px(CARD_GAP))
            .my(px(CARD_GAP / 2.0))
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(p.card)
            .overflow_hidden()
            .child(summary)
            .children(handoff)
            .when(!all.is_empty(), |d| d.child(links))
            .into_any_element()
    }

    /// つながる引き継ぎ資料の状態・残りの作業・止めている条件。資料が無ければ出さない。
    fn handoff_block(&self, task: &Task, indent: f32, p: &Palette) -> Option<AnyElement> {
        let found = crate::tasks::handoff_link::doc_for(task, &self.snapshot.handoffs)?;
        let doc = found.doc.as_ref()?;
        let open: Vec<&crate::handoff::Item> = doc.open_remaining().collect();
        let status = if found.archived { "保管済み".to_string() } else { doc.status.clone() };
        let head = match open.len() {
            0 => format!("{status}・残りの作業なし"),
            n => format!("{status}・残り {n} 件"),
        };
        let first_line = |t: &str| t.lines().next().unwrap_or_default().to_string();
        let line = |label: &'static str, body: gpui::Div| {
            div().flex().items_start().gap_2().min_h(px(22.0)).text_sm().child(div().flex_none().w(px(LINK_KIND_W)).pt(px(2.0)).text_xs().text_color(p.muted).child(label)).child(body)
        };
        let mut block = div().flex().flex_col().pl(px(indent)).pr_3().pb_2().child(line(
            "引き継ぎ資料",
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap_2()
                .child(div().truncate().child(doc.title.clone()))
                .child(div().flex_none().text_color(if crate::tasks::handoff_link::finished(found) { p.success } else { p.muted }).child(head))
                .child(div().flex_none().text_xs().pt(px(2.0)).text_color(p.muted).child(found.name.clone())),
        ));
        // 多いと行が縦に伸びるため、残りの作業は先頭の3件まで出す
        for item in open.iter().take(3) {
            block = block.child(line("", div().flex_1().min_w_0().truncate().child(format!("{}. {}", item.id, first_line(&item.text)))));
        }
        if open.len() > 3 {
            block = block.child(line("", div().text_xs().text_color(p.muted).child(format!("ほか {} 件", open.len() - 3))));
        }
        for waiting in doc.waiting.iter().take(2) {
            block = block.child(line("止めている条件", div().flex_1().min_w_0().truncate().text_color(p.warning).child(first_line(waiting))));
        }
        Some(block.into_any_element())
    }

    fn example_cell(&self, term: &str, example: String, source: Option<String>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let name = format!("term-{term}-example");
        let cell = div().id(SharedString::from(name.clone())).text_xs().text_color(p.muted).child(self.selectable(name.clone(), example, p, cx));
        match source {
            Some(url) => cell
                .hover(|s| s.text_color(p.accent))
                .tooltip(|_, cx| crate::tooltip::text("元の投稿を開く（引くと文字を選ぶ）", cx))
                // 引いて文字を選んだ後の離す動きでは開かない
                .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                    if !board.has_selection(&name) {
                        cx.open_url(&url);
                    }
                }))
                .into_any_element(),
            None => cell.into_any_element(),
        }
    }

    /// 自動で完了にしたものの行。件名・理由・戻す操作だけを出す。
    fn auto_done_row(&self, task: &Task, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let summary = row(p)
            .child(div().flex().flex_1().min_w_0().items_center().child(self.title_cell(task, p, cx)))
            .child(self.reason_cell(task, AUTO_DONE_REASON_W, p, cx))
            .child(div().flex().flex_none().items_center().children(acts(task).iter().map(|act| self.act_button(task, act, p, cx))));
        div().flex().flex_col().flex_none().mx(px(CARD_GAP)).my(px(CARD_GAP / 2.0)).rounded_md().border_1().border_color(p.border).bg(p.card).overflow_hidden().child(summary).into_any_element()
    }

    fn term_row(&self, term: &TermEntry, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (example, source) = term_source(term);
        let enabled = self.can_act();
        let key = term_key(term);
        let name = key.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(p.border.opacity(0.5))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_none().font_weight(gpui::FontWeight::BOLD).child(self.selectable(format!("term-{key}-name"), crate::tasks::glossary::display(&term.term, &term.scene), p, cx)))
                    .child(div().flex_1())
                    .child(div().flex_none().text_xs().text_color(p.muted).child(format!("{}回", term.count))),
            )
            .when(!example.is_empty(), |d| d.child(self.example_cell(&key, example, source, p, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().min_w_0().child(self.selectable(format!("term-{key}-guess"), if term.guess.is_empty() { "推測なし".to_string() } else { format!("推測：{}", term.guess) }, p, cx)))
                    .child(
                        div()
                            .id(SharedString::from(format!("term-{key}-open")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .h(px(26.0))
                            .px_2()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .text_xs()
                            .text_color(if enabled { p.text } else { p.muted })
                            .when(!enabled, |d| d.opacity(0.5))
                            .when(enabled, |d| d.hover(|s| s.bg(p.hover)).on_click(cx.listener(move |board, event: &ClickEvent, window, cx| board.open_term_dialog(&name, event.position(), window, cx))))
                            .child("意味を入力"),
                    ),
            )
            .into_any_element()
    }

    /// 用語の意味を入力するポップアップ。「意味を入力」を押した位置のすぐ下に、右端をそろえて出す。
    /// 入力欄は、全角40字が1行に収まる幅にする。外側を押すと、登録せずに閉じる。
    fn render_term_dialog(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.term_dialog.as_ref()?;
        let (example, source) = term_source(&d.term);
        let card = div()
            .id("term-popup")
            .occlude()
            .w(crate::ui::size("termPopupWidth", TERM_POPUP_W, cx))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.solid_bg)
            .shadow_lg()
            .text_sm()
            .text_color(p.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().font_weight(gpui::FontWeight::BOLD).child(crate::tasks::glossary::display(&d.term.term, &d.term.scene)))
            .when(!example.is_empty(), |c| c.child(self.example_cell("popup", example, source, p, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().px_2().py_1().rounded_md().border_1().border_color(p.accent).bg(p.term_bg).child(d.input.clone()))
                    .child(
                        div()
                            .id("term-popup-save")
                            .flex()
                            .flex_none()
                            .items_center()
                            .h(px(28.0))
                            .px_3()
                            .rounded_md()
                            .bg(p.accent)
                            .text_color(p.on_accent)
                            .hover(|s| s.opacity(0.9))
                            .on_click(cx.listener(|board, _: &ClickEvent, window, cx| board.answer_term(window, cx)))
                            .child("登録する"),
                    ),
            );
        Some(
            gpui::deferred(
                div()
                    .id("term-popup-backdrop")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .on_mouse_down(MouseButton::Left, cx.listener(|board, _, window, cx| board.close_term_dialog(window, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(|board, _, window, cx| board.close_term_dialog(window, cx)))
                    .child(gpui::anchored().position(d.at).anchor(gpui::Anchor::TopRight).snap_to_window_with_margin(px(8.0)).child(card)),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}

fn task_kind(task: &Task) -> &'static str {
    if task.state == engine::DONE_SUGGESTED { "完了の候補" } else { "" }
}

fn board_body() -> gpui::Div {
    div().flex_1().min_h_0().flex().flex_row().gap_3().p_3()
}

fn side_column(width: f32) -> gpui::Div {
    div().w(px(width)).flex_none().min_h_0().flex().flex_col().gap_3()
}

fn row(p: &Palette) -> gpui::Div {
    div().flex().items_center().gap_3().min_h(px(40.0)).px_3().py_1().hover(|s| s.bg(p.hover))
}

fn header_row(columns: &[(&'static str, Option<f32>)], p: &Palette) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .h(px(30.0))
        // 列を行のカードの中身にそろえる（カードの余白と枠の分だけ内へ寄せる）
        .px(px(12.0 + CARD_GAP + 1.0))
        .border_b_1()
        .border_color(p.border)
        .text_xs()
        .text_color(p.muted)
        .children(columns.iter().map(|(label, width)| match width {
            Some(w) => div().flex_none().w(px(*w)).child(*label),
            None => div().flex_1().min_w_0().child(*label),
        }))
        .into_any_element()
}

/// 紙。1枚に1つの問い（今動かすもの・確かめたい用語）を置く。
fn paper(
    id: &'static str,
    title: &'static str,
    count: usize,
    note: Option<&'static str>,
    header: Option<(AnyElement, f32)>,
    rows: Vec<AnyElement>,
    empty: &'static str,
    p: &Palette,
) -> gpui::Div {
    let body = div().id(id).flex_1().min_h_0().overflow_y_scroll();
    let contents = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .when_some(header.filter(|_| !rows.is_empty()), |d, (header, width)| d.min_w(px(width)).child(header))
        .child(if rows.is_empty() { body.child(div().px_4().py_6().text_sm().text_color(p.muted).child(empty)) } else { body.children(rows) });
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .rounded_lg()
        .border_1()
        .border_color(p.border)
        .bg(p.card)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(p.border)
                .child(div().flex_none().w(px(3.0)).h(px(14.0)).rounded_sm().bg(p.accent))
                .child(div().font_weight(gpui::FontWeight::BOLD).child(title))
                .child(div().text_xs().text_color(p.accent).child(format!("{count}件"))),
        )
        .when_some(note, |d, note| d.child(div().flex_none().px_4().py_1().border_b_1().border_color(p.border.opacity(0.5)).text_xs().text_color(p.muted).child(note)))
        // 見出しと行を同じ箱で横に送る。狭い窓でも固定の列幅を保つ。
        .child(div().id(SharedString::from(format!("{id}-columns"))).flex().flex_col().flex_1().min_h_0().min_w_0().overflow_x_scroll().child(contents))
}

fn tone_color(tone: Tone, p: &Palette) -> Hsla {
    match tone {
        Tone::Success => p.success,
        Tone::Warning => p.warning,
        Tone::Danger => p.danger,
    }
}

impl Render for BoardWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::app::palette(cx);
        let font = cx.global::<crate::appearance::Appearance>().font.clone();
        let background = crate::app::background_appearance(cx);
        if self.background != Some(background) {
            self.background = Some(background);
            window.set_background_appearance(background);
        }
        let today = Date::today().iso();
        let snap = self.snapshot.clone();
        let status = &snap.status;
        let updated = status.last_poll_at.as_deref().and_then(|t| t.get(11..16)).map(|t| format!("{t}に更新"));

        // 理由の列と右の欄の幅は設定の "ui" から読む。見出し・行・最小幅に同じ値を渡し、縦にそろえる
        let reason_w = f32::from(crate::ui::size("taskReasonWidth", REASON_W, cx));
        let side_w = f32::from(crate::ui::size("taskSideWidth", SIDE_W, cx));
        let view = cx.global::<crate::appearance::Appearance>().config.form_workflow.then(|| self.start.clone());
        let active: Vec<AnyElement> = snap.active.iter().map(|t| self.wide_row(t, view.as_ref(), reason_w, &today, &p, cx)).collect();
        let strip = view.as_ref().map(|v| self.start_strip(v, &p, cx));
        let terms: Vec<AnyElement> = snap.terms.iter().map(|t| self.term_row(t, &p, cx)).collect();
        let auto_done: Vec<AnyElement> = snap.auto_done.iter().map(|t| self.auto_done_row(t, &p, cx)).collect();
        let active_header = header_row(&[
            ("件名", None), ("出どころ", Some(SOURCE_W)),
            ("期限", Some(DUE_W)), ("理由", Some(reason_w)), ("", Some(ACTIONS_W)),
        ], &p);

        // 全画面では窓の後ろに何も無いため、端末の窓と同じく壁紙を敷いてから色の面を重ねる
        let wallpaper = crate::app::render_backdrop(|board: &mut BoardWindow| &mut board.backdrop, self, window, cx);
        let content = div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(p.text)
            .font_family(font.family)
            .key_context("TaskBoard")
            .track_focus(&self.focus)
            .on_action(cx.listener(|board, _: &crate::terminal_view::Copy, _, cx| board.copy_selection(cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|board, _: &MouseUpEvent, _, _| {
                    if let Some(selection) = board.selection.as_mut() {
                        selection.dragging = false;
                    }
                }),
            )
            .child(
                div()
                    .id("board-bar")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .h(px(40.0))
                    .pl(px(84.0))
                    .pr_4()
                    .border_b_1()
                    .border_color(p.border)
                    // 帯はサイドバーと同じ枠の地、その下は端末の面と同じ地にする
                    .bg(p.bg)
                    .map(crate::ui::titlebar)
                    .child(div().font_weight(gpui::FontWeight::BOLD).child("タスク"))
                    .child(div().flex_1())
                    .when(status.judge_error.is_some(), |d| d.child(div().text_xs().text_color(p.warning).child("AIの判定に失敗しています")))
                    .when(status.judge_queue > 0, |d| d.child(div().text_xs().text_color(p.muted).child(format!("判定待ち{}件", status.judge_queue))))
                    .when_some(updated, |d, text| d.child(div().text_xs().text_color(p.muted).child(text)))
                    .child(
                        crate::ui::icon_button("board-refresh", "refresh", "表示を読み直す", p.muted, p.hover, p.text)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|board, _: &ClickEvent, _, cx| board.refresh(cx))),
                    ),
            )
            .children(strip)
            .when_some(banner_text(&snap), |d, (text, tone)| {
                d.child(div().flex_none().px_4().py_2().border_b_1().border_color(p.border).bg(p.term_bg).text_sm().text_color(tone_color(tone, &p)).child(text))
            })
            .child(
                board_body()
                    .bg(p.term_bg)
                    .child(
                        paper(
                            "board-active",
                            "今動かすもの",
                            snap.active.len(),
                            None,
                            Some((active_header, table_min_width(reason_w))),
                            active,
                            "今動かすものはありません",
                            &p,
                        )
                        .flex_1(),
                    )
                    .child(
                        side_column(side_w)
                            .when(!auto_done.is_empty(), |d| {
                                d.child(paper("board-auto-done", "自動で完了にしたもの", snap.auto_done.len(), Some("直近7日。誤っていれば戻してください"), None, auto_done, "", &p).flex_none().max_h(px(AUTO_DONE_MAX_H)))
                            })
                            .child(paper("board-terms", "用語", snap.terms.len(), None, None, terms, "確かめる用語はありません", &p).flex_1()),
                    ),
            )
            .when_some(self.toast.clone(), |d, (text, tone, _)| {
                d.child(
                    div().absolute().right(px(16.0)).bottom(px(16.0)).max_w(px(480.0)).px_3().py_2().rounded_md().border_1().border_color(tone_color(tone, &p)).bg(p.solid_bg).shadow_md().text_sm().child(text),
                )
            })
;
        // ポップアップにも窓の書体と文字の色が当たるよう、中身の側に重ねる
        let dialog = self.render_term_dialog(&p, cx);
        div().size_full().relative().children(wallpaper).child(content.children(dialog))
    }
}

impl TerpApp {
    // メニューと ⌘⇧K。タスクの窓を出し入れする
    pub(crate) fn toggle_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.board.window.is_some() {
            self.hide_board(cx);
        } else {
            self.show_board(window, cx);
        }
    }

    pub(crate) fn show_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = &self.board.window {
            let _ = handle.update(cx, |_, w, _| w.activate_window());
            return;
        }
        let (bounds, display_id) = self.board.bounds.filter(|(_, d)| d.is_none_or(|d| cx.find_display(d).is_some())).unwrap_or_else(|| {
            let main = window.bounds();
            (Bounds::new(point(main.origin.x + px(40.0), main.origin.y + px(40.0)), size(px(BOARD_WIDTH), px(BOARD_HEIGHT))), window.display(cx).map(|d| d.id()))
        });
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("タスク".into()), appears_transparent: true, traffic_light_position: Some(point(px(12.0), px(12.0))) }),
            kind: WindowKind::Normal,
            display_id,
            // 透過とぼかしは、端末の窓と同じ設定に従う
            window_background: crate::app::background_appearance(cx),
            window_min_size: Some(size(px(960.0), px(560.0))),
            // 席を外している間に開き直したときは、前に出さない
            focus: !crate::relaunch::background(),
            ..Default::default()
        };
        let app = cx.entity().downgrade();
        let main = window.window_handle();
        let start = self.start_view(cx);
        let service = self.board.service.clone();
        let opened = cx.open_window(options, |w, cx| {
            // 閉じるボタンは、隠すのと同じにする。取得は裏で続く
            let back = app.clone();
            w.on_window_should_close(cx, move |w, cx| {
                remember(&back, w, cx, true);
                true
            });
            w.on_next_frame(|_, cx| crate::app::apply_blur(cx));
            if crate::relaunch::background() {
                crate::relaunch::send_to_back(w);
            }
            cx.new(|cx| {
                let back = app.clone();
                cx.observe_window_bounds(w, move |_: &mut BoardWindow, w, cx| remember(&back, w, cx, false)).detach();
                BoardWindow::new(service, app, main, start.clone(), w, cx)
            })
        });
        match opened {
            Ok(handle) => self.board.window = Some(handle),
            Err(err) => self.show_toast(format!("タスクの画面を開けない: {err}"), cx),
        }
        self.persist(cx);
        cx.notify();
    }

    pub(crate) fn hide_board(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.board.window.take() {
            let _ = handle
                .update(cx, |_, w, cx| {
                    let bounds = (w.bounds(), w.display(cx).map(|d| d.id()));
                    w.remove_window();
                    bounds
                })
                .map(|b| self.board.bounds = Some(b));
            self.persist(cx);
        }
        cx.notify();
    }

    // 取得が1回済むたびに、出している窓の表示を新しくする
    pub(crate) fn refresh_board(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = &self.board.window {
            let start = self.start_view(cx);
            let _ = handle.update(cx, |board, _, cx| {
                board.start = start;
                board.refresh(cx);
            });
        }
    }

    /// タスクの画面に渡す、作業の始め方の状態。
    pub(crate) fn start_view(&self, cx: &gpui::App) -> StartView {
        StartView {
            form_mode: self.work.form_mode,
            assigning: self.work.assign.and_then(|id| self.session(id)).map(|s| s.view.read(cx).display_name()),
            open: self.sessions.iter().filter_map(|s| s.view.read(cx).jarvis_task.clone()).collect(),
        }
    }
}

// 窓の位置と大きさを覚える。closing なら、窓を閉じたことも覚える
fn remember(app: &WeakEntity<TerpApp>, w: &mut Window, cx: &mut gpui::App, closing: bool) {
    let bounds = (w.bounds(), w.display(cx).map(|d| d.id()));
    if let Some(app) = app.upgrade() {
        app.update(cx, |app, cx| {
            app.board.bounds = Some(bounds);
            if closing {
                app.board.window = None;
            }
            app.persist(cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::store::Source;

    #[test]
    fn selection_range_is_ordered_and_stays_on_char_boundaries() {
        let text = "設定を直す";
        // 「定」の途中（4バイト目）は、手前の境目（3）へ寄せる
        assert_eq!(char_floor(text, 4), 3);
        assert_eq!(char_floor(text, 99), text.len());
        let back = Selection { cell: "c".into(), text: text.into(), anchor: 9, head: 3, dragging: false };
        assert_eq!(&text[back.range()], "定を");
    }

    fn task(key: &str, sources: Vec<Source>) -> Task {
        serde_json::from_value(serde_json::json!({"id": "t1", "key": key, "state": "proposed", "title": "設定", "sources": sources})).unwrap()
    }

    #[test]
    fn term_example_and_its_link_come_from_the_latest_example() {
        let term = |examples: serde_json::Value| -> TermEntry { serde_json::from_value(serde_json::json!({"term": "ZX-01", "examples": examples})).unwrap() };
        let two = term(serde_json::json!([{"excerpt": "古い例", "url": "https://example.com/old"}, {"excerpt": "新しい例", "url": "https://example.com/new"}]));
        assert_eq!(term_source(&two), ("新しい例".to_string(), Some("https://example.com/new".to_string())));
        assert_eq!(term_source(&term(serde_json::json!([{"excerpt": "例", "url": ""}]))), ("例".to_string(), None));
        assert_eq!(term_source(&term(serde_json::json!([{"excerpt": "例"}]))), ("例".to_string(), None));
        assert_eq!(term_source(&term(serde_json::json!([]))), (String::new(), None));
    }

    #[test]
    fn source_and_link_come_from_the_task() {
        assert_eq!(source_label("backlog:PROJ-1"), "Backlog");
        assert_eq!(source_label("github:owner/repo#12"), "GitHub");
        assert_eq!(source_label("inbox:slack:example:C1:1.0"), "Slack");
        assert_eq!(source_label("inbox:chatwork:1:2"), "Chatwork");
        assert_eq!(source_label("manual:0123456789abcdef"), "手動");
        let web = Source { kind: "work-inbox".into(), reference: None, url: Some("https://example.com/a".into()), app_url: None };
        let app = Source { app_url: Some("slack://channel?team=T1&id=C1".into()), ..web.clone() };
        assert_eq!(link_of(&task("inbox:slack:example:C1:1.0", vec![web.clone(), app])).as_deref(), Some("slack://channel?team=T1&id=C1"));
        assert_eq!(link_of(&task("backlog:PROJ-1", vec![web])).as_deref(), Some("https://example.com/a"));
        assert_eq!(link_of(&task("manual:0123456789abcdef", vec![])), None);
    }

    #[test]
    fn related_links_are_grouped_named_and_opened_in_display_order() {
        let entries = [
            ("source", "元の投稿", LinkGroup::Pages),
            ("text", "本文のリンク", LinkGroup::Pages),
            ("pr", "プルリクエスト", LinkGroup::Pages),
            ("manual", "追加したリンク", LinkGroup::Pages),
            ("parent", "親課題", LinkGroup::Issues),
            ("child", "子課題", LinkGroup::Issues),
            ("sibling", "同じ親の課題", LinkGroup::Issues),
            ("issue", "本文に出てくる課題", LinkGroup::Issues),
        ];
        for (kind, label, group) in entries {
            assert_eq!(link_group(kind), Some(group));
            assert_eq!(kind_label(kind), label);
        }
        assert_eq!(link_group("unknown"), None);
        assert_eq!(kind_label("unknown"), "");
        let mut task = task(
            "inbox:slack:example:C1:1.0",
            vec![Source { kind: "work-inbox".into(), reference: None, url: Some("https://example.com/post".into()), app_url: Some("slack://channel?team=T1&id=C1".into()) }],
        );
        task.links = ["parent", "source", "issue", "manual"]
            .into_iter()
            .map(|kind| Link {
                url: if kind == "source" { "https://example.com/post".into() } else { format!("https://example.com/{kind}") },
                label: kind.into(),
                kind: kind.into(),
            })
            .collect();
        assert_eq!(ordered_links(&task).iter().map(|l| l.kind.as_str()).collect::<Vec<_>>(), vec!["source", "manual", "parent", "issue"]);
        assert_eq!(related_url(&task, &task.links[1]), "slack://channel?team=T1&id=C1");
        assert_eq!(related_url(&task, &task.links[3]), "https://example.com/manual");
        task.links[1].kind = "manual".into();
        assert_eq!(related_url(&task, &task.links[1]), "https://example.com/post");
    }

    #[test]
    fn links_error_banner_yields_to_existing_banners() {
        let mut snap = Snapshot::default();
        snap.status.links_error = Some("リンク用のファイルを読めません: 理由".into());
        let (text, tone) = banner_text(&snap).unwrap();
        assert_eq!(text, "リンク用のファイルを読めません: 理由。追加したリンクは出ていません。");
        assert!(tone == Tone::Warning);
        snap.status.inbox_error = Some("受け口を読めません".into());
        assert!(!banner_text(&snap).unwrap().0.contains("リンク用"));
        snap.status.read_only = Some(ReadOnly::Legacy);
        assert!(banner_text(&snap).unwrap().0.contains("表示のみ"));
        snap.status.store_error = Some("記録を読めません".into());
        assert!(banner_text(&snap).unwrap().1 == Tone::Danger);
    }

    #[test]
    fn due_is_marked_when_overdue_or_today() {
        assert_eq!(due_label(Some("2026-12-02"), "2026-12-03"), ("12/2".into(), Some(("期限切れ", true))));
        assert_eq!(due_label(Some("2026-12-03"), "2026-12-03"), ("12/3".into(), Some(("今日まで", false))));
        assert_eq!(due_label(Some("2026-12-10"), "2026-12-03"), ("12/10".into(), None));
        assert_eq!(due_label(None, "2026-12-03"), ("—".into(), None));
    }

    #[test]
    fn 一覧は横並びで高さを使い右列の幅と縦並びを維持する() {
        let mut body = board_body();
        assert_eq!(body.style().display, Some(gpui::Display::Flex));
        assert_eq!(body.style().flex_direction, Some(gpui::FlexDirection::Row));
        assert_eq!(body.style().flex_grow, Some(1.0));
        assert_eq!(body.style().min_size.height, Some(px(0.0).into()));
        let mut side = side_column(SIDE_W);
        assert_eq!(side.style().size.width, Some(px(SIDE_W).into()));
        assert_eq!(side.style().flex_direction, Some(gpui::FlexDirection::Column));
        assert_eq!(side.style().flex_grow, Some(0.0));
        assert_eq!(side.style().flex_shrink, Some(0.0));
    }

    #[test]
    fn 種類の印は完了の候補のみ表示し通常のタスクでは空にする() {
        for key in ["inbox:slack:test_account_01:C1:1", "inbox:chatwork:1:2", "backlog:PROJ-1", "github:owner/repo#1", "manual:1"] {
            let mut task = task(key, vec![]);
            task.state = engine::DONE_SUGGESTED.into();
            assert_eq!(task_kind(&task), "完了の候補");
            for state in [engine::ACTIVE, engine::PROPOSED, engine::DONE, engine::DISMISSED] {
                task.state = state.into();
                assert_eq!(task_kind(&task), "");
            }
        }
    }

    #[test]
    fn 自動で完了にしたものだけに戻す操作を出す() {
        let mut task = task("github:owner/repo#12", vec![]);
        task.state = engine::DONE.into();
        assert!(acts(&task).is_empty());
        task.extra.insert(engine::AUTO_DONE.into(), "2026-12-07T10:00:00+09:00".into());
        let names: Vec<(&str, &str)> = acts(&task).iter().map(|a| (a.action, a.label)).collect();
        assert_eq!(names, [("reopen", "戻す")]);
    }

    #[test]
    fn 状態と出どころに対応する操作を表示し会話のみ外す操作を追加する() {
        for key in ["inbox:slack:test_account_01:C1:1.0", "inbox:chatwork:1:2", "backlog:PROJ-1", "github:owner/repo#1", "manual:1"] {
            let mut task = task(key, vec![]);
            for state in [engine::PROPOSED, engine::DONE_SUGGESTED, engine::ACTIVE, engine::DONE] {
                task.state = state.into();
                let expected = if state == engine::DONE { 0 } else if state == engine::ACTIVE && !engine::is_chat_task(&task) { 1 } else { 2 };
                assert_eq!(acts(&task).len(), expected, "{key} {state}");
                for act in acts(&task) {
                    assert!(engine::transition(act.action, state).is_some(), "{state} {}", act.action);
                }
                if state == engine::ACTIVE {
                    assert_eq!(acts(&task).iter().any(|a| a.action == "dismiss"), engine::is_chat_task(&task));
                    if engine::is_chat_task(&task) {
                        let act = &acts(&task)[1];
                        assert_eq!((act.action, act.label, act.icon, act.done), ("dismiss", "外す", "close", "一覧から外しました"));
                    }
                }
            }
        }
    }
}
