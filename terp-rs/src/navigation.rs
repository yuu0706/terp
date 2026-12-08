// 選択の移動。タブ・枠・ワークスペースの切り替えと、入力の戻し先を持つ。
use crate::app::*;
use crate::panes::Direction;
use crate::projects::{self};
use gpui::{
    Context, Focusable, Window, };

impl TerpApp {
    // 操作中の端末へ入力を戻す
    pub(crate) fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_id().and_then(|a| self.file_tab(a)).map(|t| t.editor.clone()) {
            let handle = editor.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
            return;
        }
        if let Some(conv) = self.active_id().and_then(|a| self.shown_conversation(a, cx)) {
            return conv.update(cx, |c, cx| c.focus(window, cx));
        }
        match self.active_id().and_then(|a| self.session(a)).map(|s| s.view.clone()) {
            Some(view) => view.update(cx, |view, cx| view.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    pub(crate) fn set_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects.active_workspace == id || !self.projects.workspaces.iter().any(|w| w.id == id) {
            return;
        }
        self.projects.active_workspace = id.to_string();
        if let Err(err) = projects::save_active_workspace(id) {
            self.notice = Some(format!("ワークスペースの切り替えを記録できない: {err}"));
        }
        match self.active_id().and_then(|a| self.session(a)).map(|s| s.view.clone()) {
            Some(view) => view.update(cx, |view, cx| view.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
        cx.notify();
    }

    // ⌘1〜⌘9 と前後の移動は、操作中の枠のタブの並びに従う
    pub(crate) fn pane_tabs(&self) -> Vec<u64> {
        self.layout().map(|l| l.active().tabs.clone()).unwrap_or_default()
    }

    pub(crate) fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.pane_tabs();
        if ids.is_empty() {
            return;
        }
        let current = self.active_id().and_then(|a| ids.iter().position(|x| *x == a)).unwrap_or(0) as isize;
        let next = (current + step).rem_euclid(ids.len() as isize) as usize;
        self.select(ids[next], window, cx);
    }

    pub(crate) fn select_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.pane_tabs();
        // ⌘9 は最後のタブ
        let target = if index == 8 { ids.last() } else { ids.get(index) };
        if let Some(id) = target.copied() {
            self.select(id, window, cx);
        }
    }

    pub(crate) fn focus_neighbor(&mut self, direction: Direction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout() else { return };
        let Some(pane) = layout.neighbor(direction) else { return };
        if let Some(id) = layout.pane(pane).and_then(|p| p.active) {
            self.select(id, window, cx);
        }
    }

    pub(crate) fn workspace_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.projects.workspaces.get(index).map(|w| w.id.clone()) {
            self.set_workspace(&id, window, cx);
        }
    }

    pub(crate) fn cycle_workspace(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.projects.workspaces;
        let current = list.iter().position(|w| w.id == self.projects.active_workspace).unwrap_or(0) as isize;
        let next = (current + step).rem_euclid(list.len() as isize) as usize;
        let id = list[next].id.clone();
        self.set_workspace(&id, window, cx);
    }

    pub(crate) fn recent_tab(&mut self, _: &RecentTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.overview.is_some() {
            self.cycle_overview_tab(1, cx);
            return;
        }
        let ws = self.workspace();
        let ids = self.workspace_ids(&ws);
        if let Some(id) = self.recent.iter().rev().find(|r| ids.contains(r) && Some(**r) != self.active_id()).copied() {
            self.select(id, window, cx);
        }
    }
}
