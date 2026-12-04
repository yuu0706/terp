// 残タスクの画面。承認を待つもの・今動かすもの・待ち・用語を1枚に出し、行のボタンで決める。
// 端末の窓とは別の窓にし、別の画面に出したままにできる。閉じても取得は裏で続く。
use crate::app::{Palette, TerpApp};
use crate::tasks::Date;
use crate::tasks::engine::{self, DecideError};
use crate::tasks::host::Host;
use crate::tasks::service::{ReadOnly, Service, ServiceError, Snapshot, TasksConfig};
use crate::tasks::store::{Link, Task, TermEntry};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, DisplayId, Hsla, MouseButton, Pixels, Render, SharedString, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, point, prelude::*, px, relative, size,
};
use crate::input::{InputEvent, TextInput};
use gpui::{ClipboardItem, Entity, FocusHandle, HighlightStyle, MouseDownEvent, MouseMoveEvent, MouseUpEvent, StyledText, Subscription};
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BOARD_WIDTH: f32 = 1280.0;
const BOARD_HEIGHT: f32 = 800.0;
const TOAST_SECS: u64 = 5;
// 列の幅。見出しと行で同じ値を使い、縦にそろえる
const KIND_W: f32 = 84.0;
const SOURCE_W: f32 = 72.0;
const DUE_W: f32 = 112.0;
const LINKS_W: f32 = 60.0;
// 操作の列は、ボタン2つの最も広い組み合わせ（完了にする・待ちにする）に合わせる
const ACTIONS_W: f32 = 224.0;
const SIDE_W: f32 = 380.0;
const WIDE_REASON_W: f32 = 280.0;
const TIGHT_REASON_W: f32 = 150.0;
const TITLE_MIN_W: f32 = 180.0;

fn table_min_width(with_kind: bool, reason_w: f32) -> f32 {
    // gap_3 は列間 12、px_3 は左右それぞれ 12。
    TITLE_MIN_W + SOURCE_W + DUE_W + LINKS_W + reason_w + ACTIONS_W + 24.0 + if with_kind { KIND_W + 6.0 * 12.0 } else { 5.0 * 12.0 }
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
    // 確かめたい用語ごとの、意味の入力欄。鍵は用語
    term_inputs: HashMap<String, (Entity<TextInput>, Subscription)>,
    focus: FocusHandle,
    // 窓に掛けてある背景の種類。設定で透過が変わったら掛け直す
    background: Option<gpui::WindowBackgroundAppearance>,
    backdrop: crate::app::Backdrop,
    // 文字の範囲の選択。1つの欄の中で選ぶ
    selection: Option<Selection>,
    expanded: HashSet<String>,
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

fn acts(state: &str) -> &'static [Act] {
    match state {
        engine::PROPOSED => &[
            Act { action: "approve", label: "承認する", icon: "check", done: "承認しました" },
            Act { action: "dismiss", label: "却下する", icon: "close", done: "却下しました" },
        ],
        engine::DONE_SUGGESTED => &[
            Act { action: "approve", label: "完了にする", icon: "check", done: "完了にしました" },
            Act { action: "dismiss", label: "戻す", icon: "undo", done: "今動かすものに戻しました" },
        ],
        engine::ACTIVE => &[
            Act { action: "done", label: "完了にする", icon: "check", done: "完了にしました" },
            Act { action: "wait", label: "待ちにする", icon: "minus", done: "待ちにしました" },
        ],
        engine::WAITING => &[
            Act { action: "resume", label: "再開する", icon: "play", done: "再開しました" },
            Act { action: "done", label: "完了にする", icon: "check", done: "完了にしました" },
        ],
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
    pub fn new(service: Arc<Service>, cx: &mut Context<Self>) -> Self {
        let mut board = BoardWindow { snapshot: service.snapshot(), service, toast: None, term_inputs: HashMap::new(), focus: cx.focus_handle(), background: None, backdrop: Default::default(), selection: None, expanded: HashSet::new() };
        board.sync_term_inputs(cx);
        board
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.snapshot = self.service.snapshot();
        self.sync_term_inputs(cx);
        cx.notify();
    }

    /// 一覧にある用語の分だけ入力欄を持つ。入力の途中の欄は、取得で一覧が新しくなっても作り直さない。
    fn sync_term_inputs(&mut self, cx: &mut Context<Self>) {
        let terms: Vec<(String, String)> = self.snapshot.terms.iter().map(|t| (t.term.clone(), t.guess.clone())).collect();
        self.term_inputs.retain(|term, _| terms.iter().any(|(t, _)| t == term));
        for (term, guess) in terms {
            if self.term_inputs.contains_key(&term) {
                continue;
            }
            // AI の推測を初めの値にし、合っていれば Enter だけで登録できるようにする
            let input = cx.new(|cx| {
                let mut input = TextInput::new("意味を入力", cx);
                input.set_text(&guess, cx);
                input
            });
            let key = term.clone();
            let sub = cx.subscribe(&input, move |board: &mut BoardWindow, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Submit { .. }) {
                    board.answer_term(&key, cx);
                }
            });
            self.term_inputs.insert(term, (input, sub));
        }
    }

    fn answer_term(&mut self, term: &str, cx: &mut Context<Self>) {
        let Some(meaning) = self.term_inputs.get(term).map(|(input, _)| input.read(cx).text().trim().to_string()) else { return };
        if meaning.is_empty() {
            return self.show_toast("意味を入力してください。".into(), Tone::Warning, cx);
        }
        let (text, tone) = match self.service.answer_term(term, &meaning) {
            Ok(()) => (format!("用語集に登録しました：{term}"), Tone::Success),
            Err(ServiceError::ReadOnly) => ("この画面は表示のみのため、登録できません。".into(), Tone::Warning),
            Err(ServiceError::Store(e)) => (format!("登録できませんでした。（{e}）"), Tone::Danger),
            Err(ServiceError::Decide(_)) => return,
        };
        self.snapshot = self.service.snapshot();
        self.sync_term_inputs(cx);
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
        // 各状態の先頭の操作（承認・完了・再開）を強調色で示す
        let primary = enabled && acts(&task.state).first().is_some_and(|first| std::ptr::eq(first, act));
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

    fn actions_cell(&self, task: &Task, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        div().flex().flex_none().items_center().justify_end().gap_2().w(px(ACTIONS_W)).children(acts(&task.state).iter().map(|act| self.act_button(task, act, p, cx))).into_any_element()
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

    /// 広い欄の行。種類の列は、承認を待つものだけに出す。
    fn wide_row(&self, task: &Task, with_kind: bool, reason_w: f32, today: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let kind = if task.state == engine::DONE_SUGGESTED { ("完了の候補", p.success) } else { ("候補", p.accent) };
        let summary = row(p)
            .when(with_kind, |d| d.child(div().flex_none().w(px(KIND_W)).text_xs().text_color(kind.1).child(kind.0)))
            .child(self.title_cell(task, p, cx))
            .child(div().flex_none().w(px(SOURCE_W)).text_sm().child(source_label(&task.key)))
            .child(self.due_cell(task, today, p))
            .child(self.link_count(task, p))
            .child(self.reason_cell(task, reason_w, p, cx))
            .child(self.actions_cell(task, p, cx));
        self.expandable(task, summary, p, cx)
    }

    /// 狭い欄の行。件名を上の段に、出どころ・期限・操作を下の段に置く。
    fn narrow_row(&self, task: &Task, today: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (due, mark) = due_label(task.due.as_deref(), today);
        let summary = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(p.border.opacity(0.5))
            .hover(|s| s.bg(p.hover))
            .child(div().flex().items_center().gap_2().child(self.title_cell(task, p, cx)).child(self.link_count(task, p)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(p.muted)
                    .child(source_label(&task.key))
                    .child(due)
                    .when_some(mark, |d, (label, overdue)| d.child(div().text_color(if overdue { p.danger } else { p.warning }).child(label)))
                    .child(div().flex_1())
                    .child(self.actions_cell(task, p, cx)),
            );
        self.expandable(task, summary, p, cx)
    }

    fn link_count(&self, task: &Task, p: &Palette) -> AnyElement {
        div().flex_none().w(px(LINKS_W)).text_xs().text_color(p.accent).when(!task.links.is_empty(), |d| d.child(format!("リンク {}", task.links.len()))).into_any_element()
    }

    fn expandable(&self, task: &Task, summary: gpui::Div, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let id = task.id.clone();
        let open = self.expanded.contains(&task.id);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .child(summary.when(open, |d| d.bg(p.accent_fill_dim)).id(SharedString::from(format!("task-{}-row", task.id))).on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                if !board.expanded.remove(&id) {
                    board.expanded.insert(id.clone());
                }
                cx.notify();
            })))
            .when(open, |d| d.child(self.details(task, p)))
            .into_any_element()
    }

    fn details(&self, task: &Task, p: &Palette) -> AnyElement {
        let all = ordered_links(task);
        let urls: Vec<String> = all.iter().map(|l| related_url(task, l)).collect();
        let first_group = all.first().and_then(|l| link_group(&l.kind));
        let mut details = div().flex().flex_col().gap_2().px_3().py_2().border_l_2().border_color(p.accent);
        if all.is_empty() {
            return details
                .text_sm()
                .text_color(p.muted)
                .child("関連リンクはありません。リンク用のファイル（~/.local/state/jarvis/links.md）に書くと、ここに出ます。")
                .into_any_element();
        }
        for (group, heading) in [(LinkGroup::Pages, "関連リンク"), (LinkGroup::Issues, "関連課題")] {
            let links: Vec<&Link> = all.iter().copied().filter(|l| link_group(&l.kind) == Some(group)).collect();
            if links.is_empty() {
                continue;
            }
            let targets = urls.clone();
            details = details.child(div().flex().items_center().gap_2().text_sm().child(div().font_weight(gpui::FontWeight::BOLD).child(heading)).child(div().flex_1()).when(
                first_group == Some(group) && targets.len() > 1,
                |d| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("task-{}-open-all", task.id)))
                            .flex_none()
                            .px_2()
                            .h(px(26.0))
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .hover(|s| s.bg(p.hover))
                            .child("すべて開く")
                            .on_click(move |_: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                for url in &targets {
                                    cx.open_url(url);
                                }
                            }),
                    )
                },
            ));
            for (index, link) in links.into_iter().enumerate() {
                let url = related_url(task, link);
                details = details.child(
                    div()
                        .id(SharedString::from(format!("task-{}-link-{:?}-{index}", task.id, group)))
                        .flex()
                        .items_start()
                        .gap_2()
                        .py_1()
                        .text_sm()
                        .hover(|s| s.text_color(p.accent))
                        .child(div().flex_none().text_xs().text_color(p.muted).child(kind_label(&link.kind)))
                        .child(div().flex_1().min_w_0().child(link.label.clone()))
                        .on_click(move |_: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            cx.open_url(&url);
                        }),
                );
            }
        }
        details.into_any_element()
    }

    fn term_row(&self, term: &TermEntry, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let example = term.examples.last().map(|e| e.excerpt.clone()).unwrap_or_default();
        let enabled = self.can_act();
        let name = term.term.clone();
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
                    .child(div().flex_none().font_weight(gpui::FontWeight::BOLD).child(self.selectable(format!("term-{}-name", term.term), term.term.clone(), p, cx)))
                    .child(div().flex_1())
                    .child(div().flex_none().text_xs().text_color(p.muted).child(format!("{}回", term.count))),
            )
            .when(!example.is_empty(), |d| d.child(div().text_xs().text_color(p.muted).child(self.selectable(format!("term-{}-example", term.term), example, p, cx))))
            .when_some(self.term_inputs.get(&term.term).map(|(input, _)| input.clone()), |d, input| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).text_sm().child(input))
                        .child(
                            div()
                                .id(SharedString::from(format!("term-{}-save", term.term)))
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_1()
                                .h(px(26.0))
                                .px_2()
                                .rounded_md()
                                .border_1()
                                .border_color(p.border)
                                .text_xs()
                                .text_color(if enabled { p.text } else { p.muted })
                                .when(!enabled, |d| d.opacity(0.5))
                                .when(enabled, |d| d.hover(|s| s.bg(p.hover)).on_click(cx.listener(move |board, _: &ClickEvent, _, cx| board.answer_term(&name, cx))))
                                .child(crate::ui::icon("check", 12.0, if enabled { p.text } else { p.muted }))
                                .child("登録する"),
                        ),
                )
            })
            .into_any_element()
    }
}

fn row(p: &Palette) -> gpui::Div {
    div().flex().items_center().gap_3().min_h(px(40.0)).px_3().py_1().border_b_1().border_color(p.border.opacity(0.5)).hover(|s| s.bg(p.hover))
}

fn header_row(columns: &[(&'static str, Option<f32>)], p: &Palette) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .h(px(30.0))
        .px_3()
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

/// 紙。1枚に1つの問い（承認を待つもの・今動かすもの・待ち・確かめたい用語）を置く。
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
        // 見出しと行を同じ箱で横に送る。下段の狭い紙でも固定の列幅を保つ。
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

        // 理由の列は、幅のある上の欄では広く、左下の欄では件名に幅を譲る
        let (wide_reason, tight_reason) = (WIDE_REASON_W, TIGHT_REASON_W);
        let approvals: Vec<AnyElement> = snap.approvals.iter().map(|t| self.wide_row(t, true, tight_reason, &today, &p, cx)).collect();
        let active: Vec<AnyElement> = snap.active.iter().map(|t| self.wide_row(t, false, wide_reason, &today, &p, cx)).collect();
        let waiting: Vec<AnyElement> = snap.waiting.iter().map(|t| self.narrow_row(t, &today, &p, cx)).collect();
        let terms: Vec<AnyElement> = snap.terms.iter().map(|t| self.term_row(t, &p, cx)).collect();
        let columns = |reason_w: f32| [("件名", None), ("出どころ", Some(SOURCE_W)), ("期限", Some(DUE_W)), ("", Some(LINKS_W)), ("理由", Some(reason_w)), ("", Some(ACTIONS_W))];
        let approvals_header = header_row(&[&[("種類", Some(KIND_W))][..], &columns(tight_reason)[..]].concat(), &p);
        let active_header = header_row(&columns(wide_reason), &p);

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
            .when_some(banner_text(&snap), |d, (text, tone)| {
                d.child(div().flex_none().px_4().py_2().border_b_1().border_color(p.border).bg(p.term_bg).text_sm().text_color(tone_color(tone, &p)).child(text))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_3()
                    .bg(p.term_bg)
                    .child(
                        paper(
                            "board-active",
                            "今動かすもの",
                            snap.active.len(),
                            None,
                            Some((active_header, table_min_width(false, wide_reason))),
                            active,
                            "今動かすものはありません",
                            &p,
                        )
                        .flex_1(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .gap_3()
                            .child(
                                paper(
                                    "board-approvals",
                                    "承認を待つもの",
                                    snap.approvals.len(),
                                    None,
                                    Some((approvals_header, table_min_width(true, tight_reason))),
                                    approvals,
                                    "承認を待つものはありません",
                                    &p,
                                )
                                .flex_1(),
                            )
                            .child(
                                div()
                                    .w(px(SIDE_W))
                                    .flex_none()
                                    .min_h_0()
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .child(paper("board-waiting", "待ち", snap.waiting.len(), None, None, waiting, "待ちのものはありません", &p).flex_none().h(relative(0.36)))
                                    .child(
                                        paper(
                                            "board-terms",
                                            "用語",
                                            snap.terms.len(),
                                            None,
                                            None,
                                            terms,
                                            "確かめる用語はありません",
                                            &p,
                                        )
                                        .flex_1(),
                                    ),
                            ),
                    ),
            )
            .when_some(self.toast.clone(), |d, (text, tone, _)| {
                d.child(
                    div().absolute().right(px(16.0)).bottom(px(16.0)).max_w(px(480.0)).px_3().py_2().rounded_md().border_1().border_color(tone_color(tone, &p)).bg(p.solid_bg).shadow_md().text_sm().child(text),
                )
            })
;
        div().size_full().relative().children(wallpaper).child(content)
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
            ..Default::default()
        };
        let app = cx.entity().downgrade();
        let service = self.board.service.clone();
        let opened = cx.open_window(options, |w, cx| {
            // 閉じるボタンは、隠すのと同じにする。取得は裏で続く
            let back = app.clone();
            w.on_window_should_close(cx, move |w, cx| {
                remember(&back, w, cx, true);
                true
            });
            w.on_next_frame(|_, cx| crate::app::apply_blur(cx));
            cx.new(|cx| {
                let back = app.clone();
                cx.observe_window_bounds(w, move |_: &mut BoardWindow, w, cx| remember(&back, w, cx, false)).detach();
                BoardWindow::new(service, cx)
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
            let _ = handle.update(cx, |board, _, cx| board.refresh(cx));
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
    fn every_open_state_has_actions_the_engine_allows() {
        for state in [engine::PROPOSED, engine::DONE_SUGGESTED, engine::ACTIVE, engine::WAITING] {
            assert_eq!(acts(state).len(), 2, "{state}");
            for act in acts(state) {
                assert!(engine::transition(act.action, state).is_some(), "{state} {}", act.action);
            }
        }
        assert!(acts(engine::DONE).is_empty());
    }
}
