// ドラッグ。枠の境目の移動、タブの並べ替えと移動、ファイルの落とし込みを持つ。
use crate::app::*;
use crate::config::home_dir;
use crate::panes::{Axis, Side, drop_side};
use crate::state::{SIDEBAR_MAX, SIDEBAR_MIN};
use gpui::{
    Context, DragMoveEvent, ExternalPaths, MouseButton, MouseMoveEvent, MouseUpEvent, Window, px,
};
use std::path::PathBuf;

impl TerpApp {
    pub(crate) fn on_drag_move(&mut self, event: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some((start, width)) = self.sidebar_drag {
            if event.pressed_button != Some(MouseButton::Left) {
                self.sidebar_drag = None;
            } else {
                self.sidebar_width = (width + f32::from(event.position.x) - start).clamp(SIDEBAR_MIN, SIDEBAR_MAX).round();
            }
            cx.notify();
            return;
        }
        let Some(drag) = self.drag.as_mut() else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let Some(bounds) = self.split_bounds.borrow().get(&drag.path).copied() else { return };
        let (delta, total) = match drag.axis {
            Axis::Row => (event.position.x - drag.last.x, bounds.size.width),
            Axis::Column => (event.position.y - drag.last.y, bounds.size.height),
        };
        if total <= px(0.0) {
            return;
        }
        drag.last = event.position;
        let (workspace, path, index) = (drag.workspace.clone(), drag.path.clone(), drag.index);
        if let Some(layout) = self.layouts.get_mut(&workspace) {
            layout.resize(&path, index, delta / total);
        }
        cx.notify();
    }

    pub(crate) fn on_drag_end(&mut self, _: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() || self.drop_hint.take().is_some() || self.sidebar_drag.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn drop_position(&self, pane: u64, window: &Window) -> Side {
        let Some(bounds) = self.pane_bounds.get(&pane) else { return Side::Center };
        let at = window.mouse_position() - bounds.origin;
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if w <= 0.0 || h <= 0.0 {
            return Side::Center;
        }
        drop_side(f32::from(at.x) / w, f32::from(at.y) / h)
    }

    pub(crate) fn on_tab_drag_move(&mut self, pane: u64, event: &DragMoveEvent<DraggedTab>, window: &mut Window, cx: &mut Context<Self>) {
        self.pane_bounds.insert(pane, event.bounds);
        let hint = if event.bounds.contains(&event.event.position) {
            Some((pane, self.drop_position(pane, window)))
        } else if self.drop_hint.is_some_and(|(p, _)| p == pane) {
            None
        } else {
            return;
        };
        if hint != self.drop_hint {
            self.drop_hint = hint;
            cx.notify();
        }
    }

    // タブを枠へ落とす。自分の枠の端へ落として元の枠が空いたら、1つ前に見ていた未表示のタブか、新しい端末で埋める
    pub(crate) fn drop_tab(&mut self, tab: u64, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_hint = None;
        // ファイルのタブも動かせる。空いた枠を埋める端末は、そのファイルのフォルダで開く
        let (workspace, cwd) = match (self.session(tab), self.file_tab(tab)) {
            (Some(session), _) => (session.workspace.clone(), session.view.read(cx).cwd()),
            (None, Some(file)) => (file.workspace.clone(), file.editor.read(cx).path.parent().map(PathBuf::from).unwrap_or_else(home_dir)),
            (None, None) => return,
        };
        if workspace != self.workspace() {
            return;
        }
        let side = self.drop_position(pane, window);
        if let Some(empty) = self.layout_mut().move_tab(tab, pane, side) {
            let visible = self.layout().map(|l| l.visible()).unwrap_or_default();
            let ids = self.workspace_ids(&self.workspace());
            let hidden = self.recent.iter().rev().copied().find(|r| *r != tab && ids.contains(r) && !visible.contains(r));
            match hidden {
                Some(other) => {
                    self.layout_mut().move_tab(other, empty, Side::Center);
                }
                None => {
                    if let Some(id) = self.spawn_session(cwd, window, cx) {
                        self.layout_mut().move_tab(id, empty, Side::Center);
                    }
                }
            }
        }
        self.select(tab, window, cx);
    }

    pub(crate) fn drop_paths(&mut self, pane: u64, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.layout().and_then(|l| l.pane(pane)).and_then(|p| p.active) else { return };
        self.select(id, window, cx);
        let paths = paths.paths().to_vec();
        if let Some(conv) = self.shown_conversation(id, cx) {
            conv.update(cx, |c, cx| c.input_paths(&paths, cx));
        } else if let Some(session) = self.session(id) {
            session.view.update(cx, |view, cx| view.input_paths(&paths, cx));
        }
    }
}
