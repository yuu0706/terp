// 1行の文字の入力欄。検索欄・名前の変更・設定の画面で使う。入力方式（IME）にも対応する。
use crate::appearance::{Appearance, hsla};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ShapedLine, SharedString, Style, TextRun, UTF16Selection,
    UnderlineStyle, Window, actions, div, fill, point, prelude::*, px, relative, size,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        DeleteToStart,
        DeleteWord,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Submit,
        SubmitShift,
        SubmitCommand,
        Cancel,
        Up,
        Down,
        TabNext,
        TabPrev,
    ]
);

pub fn key_bindings() -> Vec<KeyBinding> {
    let c = Some("TextInput");
    vec![
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("cmd-backspace", DeleteToStart, c),
        KeyBinding::new("alt-backspace", DeleteWord, c),
        KeyBinding::new("ctrl-w", DeleteWord, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("alt-left", WordLeft, c),
        KeyBinding::new("alt-right", WordRight, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("cmd-a", SelectAll, c),
        KeyBinding::new("cmd-left", Home, c),
        KeyBinding::new("ctrl-a", Home, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("cmd-right", End, c),
        KeyBinding::new("ctrl-e", End, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("cmd-v", Paste, c),
        KeyBinding::new("cmd-c", Copy, c),
        KeyBinding::new("cmd-x", Cut, c),
        KeyBinding::new("enter", Submit, c),
        KeyBinding::new("shift-enter", SubmitShift, c),
        KeyBinding::new("cmd-enter", SubmitCommand, c),
        KeyBinding::new("escape", Cancel, c),
        KeyBinding::new("up", Up, c),
        KeyBinding::new("down", Down, c),
        KeyBinding::new("tab", TabNext, c),
        KeyBinding::new("shift-tab", TabPrev, c),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Changed,
    Submit { shift: bool },
    Cancel,
    Up,
    Down,
    Tab { back: bool },
    // 端で ←→ を押した（字の中を動けないとき）
    EdgeLeft,
    EdgeRight,
    // 会話の入力欄で、文でなく画像を写してある状態で貼り付けた（受け手が CLI に画像を取り込ませる）
    PasteImage,
}

// 会話の入力欄で、文の代わりに印を置いた添え物。送るときに印を中身へ戻す
#[derive(Clone)]
pub enum Attachment {
    // 長い貼り付け。印は「[貼り付け #1 +12 行]」
    Text(String),
    // 画像のファイル（Finder で写した・落とした）。送るときはパスにする（CLI がパスの画像を取り込む）
    ImagePath(std::path::PathBuf),
    // 写した画像。貼り付けたときに CLI に取り込ませてあるので、送るときは何も足さない
    ClipImage(std::sync::Arc<gpui::Image>),
}

// 長い貼り付けを印にする境目。CLI の「[Pasted text #1 +N lines]」に合わせる
const PASTE_LINES: usize = 8;
const PASTE_CHARS: usize = 800;

const IMAGE_EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "heic"];

pub struct TextInput {
    focus: FocusHandle,
    // 印とその中身（会話の入力欄だけが使う）
    attachments: Vec<(String, Attachment)>,
    content: String,
    placeholder: SharedString,
    selected: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    // 行ごとの始まりの位置と字形
    last_layout: Vec<(usize, ShapedLine)>,
    last_bounds: Option<Bounds<Pixels>>,
    last_line_height: Pixels,
    // 複数行（コミットメッセージなど）。Enter で改行し、⌘Enter で確定する
    multiline: bool,
    min_rows: usize,
    // 会話の入力欄。複数行だが、Enter で確定し、⇧Enter で改行する
    chat: bool,
    selecting: bool,
    // 範囲を引いている間の最後のポインターの位置。欄の外で止めていても、そこへ向けて送り続ける
    drag_position: Option<Point<Pixels>>,
    // 1行の欄で、左へ送っている幅。カーソルが欄の外へ出ないように描くたびに決める
    scroll_x: Pixels,
}

impl EventEmitter<InputEvent> for TextInput {}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        TextInput {
            focus,
            attachments: Vec::new(),
            content: String::new(),
            placeholder: placeholder.into(),
            selected: 0..0,
            reversed: false,
            marked: None,
            last_layout: Vec::new(),
            last_bounds: None,
            last_line_height: px(18.0),
            multiline: false,
            min_rows: 1,
            chat: false,
            selecting: false,
            drag_position: None,
            scroll_x: px(0.0),
        }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    pub fn set_multiline(&mut self, rows: usize) {
        self.multiline = true;
        self.min_rows = rows.max(1);
    }

    pub fn set_chat(&mut self, rows: usize) {
        self.set_multiline(rows);
        self.chat = true;
    }

    /// 印を中身に戻した文（送る文）
    pub fn expanded_text(&self) -> String {
        let mut text = self.content.clone();
        for (mark, a) in &self.attachments {
            let value = match a {
                Attachment::Text(t) => t.clone(),
                Attachment::ImagePath(p) => crate::terminal_view::escape_path(&p.display().to_string()),
                Attachment::ClipImage(_) => String::new(),
            };
            text = text.replace(mark.as_str(), &value);
        }
        text.trim().to_string()
    }

    /// 欄に印が残っている画像（印, 中身）。入力欄の上に見本を出すため
    pub fn images(&self) -> Vec<(String, Attachment)> {
        self.attachments.iter().filter(|(m, a)| !matches!(a, Attachment::Text(_)) && self.content.contains(m.as_str())).cloned().collect()
    }

    fn next_image_mark(&self) -> String {
        format!("[画像 #{}]", self.attachments.iter().filter(|(_, a)| !matches!(a, Attachment::Text(_))).count() + 1)
    }

    /// パスを入れる。画像のファイルは印にする
    pub fn add_paths(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        let mut parts = Vec::new();
        for p in paths {
            let image = p.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_lowercase().as_str()));
            if image && self.chat {
                let mark = self.next_image_mark();
                self.attachments.push((mark.clone(), Attachment::ImagePath(p.clone())));
                parts.push(mark);
            } else {
                parts.push(crate::terminal_view::escape_path(&p.display().to_string()));
            }
        }
        if parts.is_empty() {
            return;
        }
        let at = self.content.len();
        let lead = if self.content.is_empty() || self.content.ends_with(char::is_whitespace) { "" } else { " " };
        self.replace(at..at, &format!("{lead}{} ", parts.join(" ")), cx);
    }

    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            self.attachments.clear();
        }
        self.content = if self.multiline { text.replace("\r\n", "\n") } else { text.replace(['\n', '\r'], " ") };
        self.selected = self.content.len()..self.content.len();
        self.marked = None;
        cx.notify();
    }

    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected = 0..self.content.len();
        self.reversed = false;
        cx.notify();
    }



    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selected.start } else { self.selected.end }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected = offset..offset;
        self.reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.reversed {
            self.selected.start = offset;
        } else {
            self.selected.end = offset;
        }
        if self.selected.end < self.selected.start {
            self.reversed = !self.reversed;
            self.selected = self.selected.end..self.selected.start;
        }
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).rev().find_map(|(i, _)| (i < offset).then_some(i)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).find_map(|(i, _)| (i > offset).then_some(i)).unwrap_or(self.content.len())
    }

    fn previous_word(&self, offset: usize) -> usize {
        self.content.unicode_word_indices().rev().find_map(|(i, _)| (i < offset).then_some(i)).unwrap_or(0)
    }

    fn next_word(&self, offset: usize) -> usize {
        self.content
            .unicode_word_indices()
            .find_map(|(i, w)| (i + w.len() > offset).then_some(i + w.len()))
            .unwrap_or(self.content.len())
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let text = if self.multiline { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.replace(['\n', '\r'], " ") };
        self.content = format!("{}{}{}", &self.content[..range.start], text, &self.content[range.end..]);
        let end = range.start + text.len();
        self.selected = end..end;
        self.reversed = false;
        self.marked = None;
        self.changed(cx);
    }

    fn delete_selection_or(&mut self, target: usize, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            let at = self.cursor();
            let range = if target < at { target..at } else { at..target };
            if range.is_empty() {
                return;
            }
            self.replace(range, "", cx);
        } else {
            self.replace(self.selected.clone(), "", cx);
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.selecting = true;
        let index = self.index_for_position(event.position);
        if event.click_count == 2 {
            self.selected = crate::textbuf::word_span(&self.content, index);
            self.selecting = false;
            cx.notify();
        } else if event.click_count >= 3 {
            self.selected = crate::textbuf::line_span(&self.content, index);
            self.selecting = false;
            cx.notify();
        } else if event.modifiers.shift {
            self.select_to(index, cx);
        } else {
            self.move_to(index, cx);
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            self.drag_to(event.position, cx);
        }
    }

    fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.drag_position = Some(position);
        let index = self.index_for_position(position);
        if index != self.cursor() {
            self.select_to(index, cx);
        }
    }

    /// 範囲を引いているポインターが、欄の左右の外にあるか。
    fn dragging_outside(&self) -> Option<Point<Pixels>> {
        let (position, bounds) = (self.drag_position?, self.last_bounds.as_ref()?);
        (self.selecting && !self.multiline && (position.x < bounds.left() || position.x > bounds.right())).then_some(position)
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = false;
        self.drag_position = None;
    }

    fn index_for_position(&self, position: Point<Pixels>) -> usize {
        let Some(bounds) = self.last_bounds.as_ref() else { return 0 };
        if self.content.is_empty() || self.last_layout.is_empty() {
            return 0;
        }
        let row = (((position.y - bounds.top()) / self.last_line_height).floor().max(0.0) as usize).min(self.last_layout.len() - 1);
        let (start, line) = &self.last_layout[row];
        (start + line.closest_index_for_x(position.x - bounds.left() + self.scroll_x)).min(self.content.len())
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for c in self.content.chars() {
            if utf16 >= offset {
                break;
            }
            utf16 += c.len_utf16();
            utf8 += c.len_utf8();
        }
        utf8
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.content[..offset.min(self.content.len())].encode_utf16().count()
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(r.start)..self.offset_to_utf16(r.end)
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(r.start)..self.offset_from_utf16(r.end)
    }

}

impl EntityInputHandler for TextInput {
    fn text_for_range(&mut self, range: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = self.range_from_utf16(&range);
        actual.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected), reversed: self.reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|r| self.range_from_utf16(&r)).or(self.marked.clone()).unwrap_or(self.selected.clone());
        self.replace(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        new_selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|r| self.range_from_utf16(&r)).or(self.marked.clone()).unwrap_or(self.selected.clone());
        self.content = format!("{}{}{}", &self.content[..range.start], text, &self.content[range.end..]);
        self.marked = (!text.is_empty()).then(|| range.start..range.start + text.len());
        let start16 = self.offset_to_utf16(range.start);
        let len16 = text.encode_utf16().count();
        self.selected = new_selected
            .map(|s| self.range_from_utf16(&(start16 + s.start.min(len16)..start16 + s.end.min(len16))))
            .unwrap_or_else(|| range.start + text.len()..range.start + text.len());
        self.reversed = false;
        cx.notify();
    }

    fn bounds_for_range(&mut self, range: Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range);
        let row = self.last_layout.iter().rposition(|(s, _)| *s <= range.start)?;
        let (start, layout) = &self.last_layout[row];
        let top = bounds.top() + self.last_line_height * row as f32;
        let end = range.end.min(start + layout.len);
        Some(Bounds::from_corners(
            point(bounds.left() - self.scroll_x + layout.x_for_index(range.start - start), top),
            point(bounds.left() - self.scroll_x + layout.x_for_index(end.saturating_sub(*start)), top + self.last_line_height),
        ))
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.last_bounds?.localize(&p)?;
        Some(self.offset_to_utf16(self.index_for_position(p)))
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("text-input")
            .key_context("TextInput")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .w_full()
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &Backspace, _, cx| {
                let target = this.previous_boundary(this.cursor());
                this.delete_selection_or(target, cx)
            }))
            .on_action(cx.listener(|this, _: &Delete, _, cx| {
                let target = this.next_boundary(this.cursor());
                this.delete_selection_or(target, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteToStart, _, cx| this.delete_selection_or(0, cx)))
            .on_action(cx.listener(|this, _: &DeleteWord, _, cx| {
                let target = this.previous_word(this.cursor());
                this.delete_selection_or(target, cx)
            }))
            .on_action(cx.listener(|this, _: &Left, _, cx| {
                if this.selected.is_empty() && this.cursor() == 0 {
                    cx.emit(InputEvent::EdgeLeft);
                    return;
                }
                let to = if this.selected.is_empty() { this.previous_boundary(this.cursor()) } else { this.selected.start };
                this.move_to(to, cx)
            }))
            .on_action(cx.listener(|this, _: &Right, _, cx| {
                if this.selected.is_empty() && this.cursor() == this.content.len() {
                    cx.emit(InputEvent::EdgeRight);
                    return;
                }
                let to = if this.selected.is_empty() { this.next_boundary(this.cursor()) } else { this.selected.end };
                this.move_to(to, cx)
            }))
            .on_action(cx.listener(|this, _: &WordLeft, _, cx| {
                let to = this.previous_word(this.cursor());
                this.move_to(to, cx)
            }))
            .on_action(cx.listener(|this, _: &WordRight, _, cx| {
                let to = this.next_word(this.cursor());
                this.move_to(to, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| {
                let to = this.previous_boundary(this.cursor());
                this.select_to(to, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| {
                let to = this.next_boundary(this.cursor());
                this.select_to(to, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all_text(cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.move_to(0, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| {
                let end = this.content.len();
                this.move_to(end, cx)
            }))
            .on_action(cx.listener(|this, _: &Paste, _, cx| {
                let Some(item) = cx.read_from_clipboard() else { return };
                if let Some(text) = item.text() {
                    // 会話の入力欄では、長い貼り付けを印にして欄を短く保つ（CLI と同じ）
                    let lines = text.lines().count();
                    if this.chat && (lines > PASTE_LINES || text.chars().count() > PASTE_CHARS) {
                        let n = this.attachments.iter().filter(|(_, a)| matches!(a, Attachment::Text(_))).count() + 1;
                        let mark = format!("[貼り付け #{n} +{lines} 行]");
                        this.attachments.push((mark.clone(), Attachment::Text(text)));
                        this.replace(this.selected.clone(), &mark, cx);
                    } else {
                        this.replace(this.selected.clone(), &text, cx);
                    }
                    return;
                }
                if !this.chat {
                    return;
                }
                // Finder で写したファイルは、端末に落としたときと同じくパスを入れる
                let paths: Vec<std::path::PathBuf> = item
                    .entries()
                    .iter()
                    .filter_map(|e| match e {
                        gpui::ClipboardEntry::ExternalPaths(p) => Some(p.paths().to_vec()),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                if !paths.is_empty() {
                    this.add_paths(&paths, cx);
                } else if let Some(image) = item.entries().iter().find_map(|e| match e {
                    gpui::ClipboardEntry::Image(i) => Some(i.clone()),
                    _ => None,
                }) {
                    let mark = this.next_image_mark();
                    this.attachments.push((mark.clone(), Attachment::ClipImage(std::sync::Arc::new(image))));
                    this.replace(this.selected.clone(), &format!("{mark} "), cx);
                    cx.emit(InputEvent::PasteImage);
                }
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                if !this.selected.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.content[this.selected.clone()].to_string()));
                }
            }))
            .on_action(cx.listener(|this, _: &Cut, _, cx| {
                if !this.selected.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.content[this.selected.clone()].to_string()));
                    this.replace(this.selected.clone(), "", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Submit, _, cx| {
                if this.multiline && !this.chat {
                    this.replace(this.selected.clone(), "\n", cx);
                } else {
                    cx.emit(InputEvent::Submit { shift: false })
                }
            }))
            .on_action(cx.listener(|_, _: &SubmitCommand, _, cx| cx.emit(InputEvent::Submit { shift: false })))
            .on_action(cx.listener(|this, _: &SubmitShift, _, cx| {
                if this.chat {
                    this.replace(this.selected.clone(), "\n", cx);
                } else {
                    cx.emit(InputEvent::Submit { shift: true })
                }
            }))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(InputEvent::Cancel)))
            .on_action(cx.listener(|_, _: &Up, _, cx| cx.emit(InputEvent::Up)))
            .on_action(cx.listener(|_, _: &Down, _, cx| cx.emit(InputEvent::Down)))
            .on_action(cx.listener(|_, _: &TabNext, _, cx| cx.emit(InputEvent::Tab { back: false })))
            .on_action(cx.listener(|_, _: &TabPrev, _, cx| cx.emit(InputEvent::Tab { back: true })))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(TextElement { input: cx.entity() })
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

/// 高さを決めるときに組んだ行。同じ幅なら描くときにそのまま使う
pub struct Laid {
    width: Pixels,
    lines: Vec<(usize, ShapedLine)>,
}

/// 欄の文を、見える行ごとの (文の中の始まりの位置, 字形) に組む。wrap があれば、その幅で折り返す
fn shape_lines(input: &TextInput, wrap: Option<Pixels>, muted: gpui::Hsla, window: &Window) -> Vec<(usize, ShapedLine)> {
    let style = window.text_style();
    let empty = input.content.is_empty();
    let color = if empty { muted } else { style.color };
    let font_size = style.font_size.to_pixels(window.rem_size());
    let source: String = if empty { input.placeholder.to_string() } else { input.content.clone() };
    let mut lines = Vec::new();
    let mut offset = 0;
    for text in source.split('\n') {
        let start = offset;
        offset += text.len() + 1;
        let mut runs = Vec::new();
        let base = TextRun { len: 0, font: style.font(), color, background_color: None, underline: None, strikethrough: None };
        // 変換中の文字は下線を引く
        match input.marked.as_ref().filter(|_| !empty) {
            Some(m) if m.start < start + text.len() && m.end > start => {
                let a = m.start.max(start) - start;
                let b = m.end.min(start + text.len()) - start;
                runs.push(TextRun { len: a, ..base.clone() });
                runs.push(TextRun { len: b - a, underline: Some(UnderlineStyle { color: Some(color), thickness: px(1.0), wavy: false }), ..base.clone() });
                runs.push(TextRun { len: text.len() - b, ..base.clone() });
            }
            _ => runs.push(TextRun { len: text.len(), ..base.clone() }),
        }
        let runs: Vec<TextRun> = runs.into_iter().filter(|r| r.len > 0).collect();
        let shaped = window.text_system().shape_line(SharedString::from(text.to_string()), font_size, &runs, None);
        let Some(width) = wrap.filter(|w| shaped.width > *w) else {
            lines.push((start, shaped));
            continue;
        };
        // 字形の位置から折り返す所を決め、切った断片ごとに組み直す
        // ShapedLine を切り分ける手段が gpui に無いため。WrappedLine（shape_text）は描けるが、行ごとの位置の引き方が
        // 欄の他の処理（カーソル・範囲・変換の窓の位置）と合わないため採らない
        let mut glyphs: Vec<(usize, f32)> = shaped.runs.iter().flat_map(|r| r.glyphs.iter().map(|g| (g.index, f32::from(g.position.x)))).collect();
        glyphs.sort_by_key(|g| g.0);
        let starts = wrap_starts(text, &glyphs, f32::from(shaped.width), f32::from(width) - 2.0);
        for (k, &a) in starts.iter().enumerate() {
            let b = starts.get(k + 1).copied().unwrap_or(text.len());
            let piece = slice_runs(&runs, a, b);
            let shaped = window.text_system().shape_line(SharedString::from(text[a..b].to_string()), font_size, &piece, None);
            lines.push((start + a, shaped));
        }
    }
    lines
}

/// 1つの行を幅 width で折り返したときの、各行の始まりの位置（先頭の 0 を含む）。
/// glyphs は字形の (文の中の位置, 左端の x) を位置の順に並べたもの、total は行全体の幅。
/// 空白があれば空白の後ろで切り、無ければ（日本語など）字の境目で切る
fn wrap_starts(text: &str, glyphs: &[(usize, f32)], total: f32, width: f32) -> Vec<usize> {
    let mut starts = vec![0];
    let (mut row_start, mut x0) = (0usize, 0f32);
    let mut space: Option<(usize, f32)> = None;
    for (k, &(i, x)) in glyphs.iter().enumerate() {
        let right = glyphs.get(k + 1).map(|g| g.1).unwrap_or(total);
        if right - x0 > width && i > row_start {
            let (at, ax) = space.filter(|s| s.0 > row_start && s.0 <= i).unwrap_or((i, x));
            starts.push(at);
            (row_start, x0) = (at, ax);
            space = None;
        }
        if text[i..].starts_with(' ')
            && let Some(&next) = glyphs.get(k + 1)
        {
            space = Some(next);
        }
    }
    starts
}

/// 行全体の書式の並びから、a..b の断片の分を切り出す
fn slice_runs(runs: &[TextRun], a: usize, b: usize) -> Vec<TextRun> {
    let mut out = Vec::new();
    let mut at = 0;
    for run in runs {
        let (s, e) = (at.max(a), (at + run.len).min(b));
        if s < e {
            out.push(TextRun { len: e - s, ..run.clone() });
        }
        at += run.len;
    }
    out
}

pub struct TextPrepaint {
    lines: Vec<(usize, ShapedLine)>,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
    scroll_x: Pixels,
}

impl gpui::Element for TextElement {
    type RequestLayoutState = Option<Laid>;
    type PrepaintState = TextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, Option<Laid>) {
        let muted = hsla(cx.global::<Appearance>().chrome.text_muted, 1.0);
        let input = self.input.read(cx);
        // 複数行の欄は、前に描いた幅で折り返して行の数を決める。幅が変わったときは prepaint で組み直す
        // 幅の決まる前に高さを決める必要があるため。高さを測る関数（request_measured_layout）に字形の組み立てを渡す案は、
        // 欄の中身を 'static の閉包へ写すことになり、打つたびに文全体を写すため採らない
        let laid = match (input.multiline, input.last_bounds) {
            (true, Some(b)) => Some(Laid { width: b.size.width, lines: shape_lines(input, Some(b.size.width), muted, window) }),
            _ => None,
        };
        let rows = match (&laid, input.multiline) {
            (Some(l), _) => l.lines.len().max(input.min_rows),
            (None, true) => input.content.split('\n').count().max(input.min_rows),
            (None, false) => 1,
        };
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = (window.line_height() * rows as f32).into();
        (window.request_layout(style, [], cx), laid)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        laid: &mut Option<Laid>,
        window: &mut Window,
        cx: &mut App,
    ) -> TextPrepaint {
        let chrome = cx.global::<Appearance>().chrome.clone();
        let input = self.input.read(cx);
        let empty = input.content.is_empty();
        let line_height = window.line_height();
        let wrap = input.multiline.then_some(bounds.size.width);
        // 高さを決めたときの行の数。前に描いた幅が無かった最初の1回は、改行の数で決めている
        let planned = match laid {
            Some(l) => l.lines.len(),
            None => input.content.split('\n').count(),
        };
        let lines = match laid.take() {
            Some(l) if Some(l.width) == wrap => l.lines,
            _ => shape_lines(input, wrap, hsla(chrome.text_muted, 1.0), window),
        };
        // 幅が変わって折り返しの行の数が変わったときだけ、高さを決め直すためにもう一度描く。
        // 描いた高さと比べる案は、親が欄を縮めて高さが合わないと、毎フレーム描き直し続けて重くなったため採らない
        if input.multiline && lines.len().max(input.min_rows) != planned.max(input.min_rows) {
            let entity = self.input.entity_id();
            window.on_next_frame(move |_, cx| cx.notify(entity));
        }
        let locate = |i: usize| -> (usize, Pixels) {
            if empty {
                return (0, px(0.0));
            }
            let row = lines.iter().rposition(|(s, _)| *s <= i).unwrap_or(0);
            let (s, l) = &lines[row];
            (row, l.x_for_index(i - s))
        };
        // 1行の欄は、カーソルが欄の中に入るように左右へ送る。欄より短い文は送らない
        // フォーカスの無い欄は、文の先頭から見せる
        let scroll_x = if input.multiline || empty || !input.focus.is_focused(window) {
            px(0.0)
        } else {
            let (x, width) = (locate(input.cursor()).1, bounds.size.width);
            let longest = (lines[0].1.width + px(2.0) - width).max(px(0.0));
            input.scroll_x.max(x + px(2.0) - width).min(x).min(longest).max(px(0.0))
        };
        let left = bounds.left() - scroll_x;
        let mut selection = Vec::new();
        let mut cursor = None;
        if input.selected.is_empty() {
            let (row, x) = locate(input.cursor());
            cursor = Some(fill(
                Bounds::new(point(left + x, bounds.top() + line_height * row as f32), size(px(1.5), line_height)),
                hsla(chrome.accent, 1.0),
            ));
        } else {
            let (r1, x1) = locate(input.selected.start);
            let (r2, x2) = locate(input.selected.end);
            for row in r1..=r2 {
                let from = if row == r1 { x1 } else { px(0.0) };
                let to = if row == r2 { x2 } else { lines[row].1.width.max(px(4.0)) };
                let top = bounds.top() + line_height * row as f32;
                selection.push(fill(Bounds::from_corners(point(left + from, top), point(left + to, top + line_height)), hsla(chrome.selection, 1.0)));
            }
        }
        TextPrepaint { lines, cursor, selection, scroll_x }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Option<Laid>,
        prepaint: &mut TextPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.input.clone()), cx);
        let line_height = window.line_height();
        let lines = std::mem::take(&mut prepaint.lines);
        let scroll_x = prepaint.scroll_x;
        // 送った分が欄の外へはみ出さないように切る
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for quad in prepaint.selection.drain(..) {
                window.paint_quad(quad);
            }
            for (row, (_, line)) in lines.iter().enumerate() {
                let _ = line.paint(point(bounds.left() - scroll_x, bounds.top() + line_height * row as f32), line_height, gpui::TextAlign::Left, None, window, cx);
            }
            if focus.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });
        let empty = self.input.read(cx).content.is_empty();
        self.input.update(cx, |input, _| {
            input.last_layout = if empty { Vec::new() } else { lines };
            input.last_bounds = Some(bounds);
            input.last_line_height = line_height;
            input.scroll_x = scroll_x;
        });
        if self.input.read(cx).selecting {
            // 欄の上の受け口は、ポインターが欄を出ると呼ばれない。引いている間は窓全体で追う
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Bubble && event.pressed_button == Some(MouseButton::Left) {
                    input.update(cx, |input, cx| input.drag_to(event.position, cx));
                }
            });
            // 欄の外で止めている間も、送った分だけ先の文字へ範囲を広げる
            if let Some(position) = self.input.read(cx).dragging_outside() {
                let input = self.input.clone();
                window.on_next_frame(move |_, cx| input.update(cx, |input, cx| input.drag_to(position, cx)));
            }
        }
    }
}


#[cfg(test)]
mod tests {
    #[test]
    fn 欄の幅で折り返す() {
        // 1字 10 の幅で、幅 25 の欄。2字ずつの行になる
        let text = "あいうえおか";
        let glyphs: Vec<(usize, f32)> = text.char_indices().enumerate().map(|(k, (i, _))| (i, k as f32 * 10.0)).collect();
        assert_eq!(super::wrap_starts(text, &glyphs, 60.0, 25.0), vec![0, 6, 12]);
        // 空白があれば、語の途中でなく空白の後ろで切る
        let text = "ab cdef";
        let glyphs: Vec<(usize, f32)> = (0..text.len()).map(|i| (i, i as f32 * 10.0)).collect();
        assert_eq!(super::wrap_starts(text, &glyphs, 70.0, 45.0), vec![0, 3]);
        // 収まる行は切らない
        assert_eq!(super::wrap_starts(text, &glyphs, 70.0, 100.0), vec![0]);
    }

    #[test]
    fn 単語の境目() {
        use unicode_segmentation::UnicodeSegmentation;
        let words: Vec<_> = "git log --all".unicode_word_indices().map(|(i, _)| i).collect();
        assert_eq!(words, vec![0, 4, 10]);
    }
}
