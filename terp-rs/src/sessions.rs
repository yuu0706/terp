// 端末の開閉と並び。端末を作る・閉じる・選ぶ、控えへの書き出しと開き直し、閉じたタブの再開を持つ。
use crate::app::*;
use crate::appearance::Appearance;
use crate::config::home_dir;
use crate::panes::Axis;
use crate::ptyhost::SessionSummary;
use crate::state::ClosedTab;
use crate::terminal::{GridSize, Terminal};
use crate::terminal_view::{TerminalEvent, TerminalView};
use gpui::{
    App, Context, Entity, Focusable, Window, };
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

// 起動時に開き直した端末を、会話の画面か端末かが決まるまで隠しておく上限。
// 常駐のプロセスにつなぎ直した端末は、動いているプログラムが分かれば決まる。
// 会話を再開する行を打った端末は、シェルが起きて claude・codex が動き出すまで待つ。上限を過ぎたら端末を見せる（再開に失敗した画面を隠さないため）
const OPENING_ATTACH: Duration = Duration::from_secs(5);
const OPENING_RESUME: Duration = Duration::from_secs(20);

impl TerpApp {
    pub(crate) fn spawn_session(&mut self, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Option<u64> {
        let workspace = self.workspace();
        self.spawn_session_in(cwd, workspace, window, cx)
    }

    pub(crate) fn spawn_session_in(&mut self, cwd: PathBuf, workspace: String, window: &mut Window, cx: &mut Context<Self>) -> Option<u64> {
        let cwd = if cwd.is_dir() { cwd } else { home_dir() };
        let size = GridSize { cols: 80, rows: 24 };
        let meta = serde_json::json!({ "workspace": workspace });
        let created = match &self.host {
            Some(host) => Terminal::create_remote(host, &cwd, size, meta),
            None => Terminal::spawn_local(&cwd, size),
        };
        let (terminal, events) = match created {
            Ok(parts) => parts,
            Err(err) => {
                self.notice = Some(format!("ターミナルを開けない: {err}"));
                cx.notify();
                return None;
            }
        };
        let view = TerminalView::new(terminal, events, &cwd, cx);
        Some(self.add_session(view, workspace, window, cx))
    }

    // 常駐のプロセスごと消えていたら、控えから同じ場所・名前・所属で開き直し、エージェントの会話を再開する
    pub(crate) fn restore_from_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = crate::snapshot::load();
        if saved.is_empty() {
            return;
        }
        let configured = cx.global::<Appearance>().config.agents.clone();
        let agents = crate::agents::detect(&configured, "");
        let mut to_app: HashMap<u64, u64> = HashMap::new();
        for s in saved {
            let workspace = Some(s.workspace.clone())
                .filter(|w| self.projects.workspaces.iter().any(|x| x.id == *w))
                .unwrap_or_else(|| self.workspace());
            let Some(id) = self.spawn_session_in(s.cwd.clone(), workspace.clone(), window, cx) else { continue };
            if let Some(old) = s.id {
                to_app.insert(old, id);
            }
            let line = crate::snapshot::resume_line(&s, &agents);
            if let Some(session) = self.session(id) {
                session.view.update(cx, |v, _| {
                    v.custom_name = s.custom_name.clone();
                    v.work_path = s.work_path.clone();
                    v.bypass = s.bypass && line.is_some();
                    v.opening = Some((std::time::Instant::now() + OPENING_RESUME, line.is_some()));
                    v.save_meta(&workspace);
                    if let Some(line) = &line {
                        v.terminal.write(format!("{line}\r").as_bytes());
                    }
                });
            }
        }
        for (workspace, saved) in self.ui.layouts.clone() {
            let mapped = saved.map_tabs(|t| to_app.get(&t).copied());
            if !mapped.all_tabs().is_empty() {
                self.layouts.insert(workspace, mapped);
            }
        }
        let placed: Vec<u64> = self.layouts.values().flat_map(|l| l.all_tabs()).collect();
        for s in &self.sessions {
            if !placed.contains(&s.id) {
                self.layouts.entry(s.workspace.clone()).or_default().add_tab(s.id);
            }
        }
    }

    // 履歴の会話を、同じ場所の新しい端末で再開する
    pub(crate) fn resume_history(&mut self, e: &crate::snapshot::HistoryEntry, window: &mut Window, cx: &mut Context<Self>) {
        let configured = cx.global::<Appearance>().config.agents.clone();
        let agents = crate::agents::detect(&configured, "");
        let saved = crate::snapshot::Saved {
            cwd: e.cwd.clone(),
            agent: Some(e.agent.clone()),
            agent_session: Some(e.session_id.clone()),
            config_dir: e.config_dir.clone(),
            ..Default::default()
        };
        let Some(line) = crate::snapshot::resume_line(&saved, &agents) else { return };
        if let Some(ws) = e.workspace.clone().filter(|w| self.projects.workspaces.iter().any(|x| x.id == *w)) {
            self.set_workspace(&ws, window, cx);
        }
        self.run_in_new_terminal(e.cwd.clone(), line, false, window, cx);
    }

    // 端末を開き直すための控え
    pub(crate) fn saved_of(&self, id: u64, cx: &App) -> Option<crate::snapshot::Saved> {
        let s = self.session(id)?;
        let v = s.view.read(cx);
        let program = v.process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let agent = (v.is_agent() && (program == "claude" || program == "codex")).then(|| program.clone());
        let (session_id, config_dir) = match (&v.agent_session, agent.as_deref()) {
            (Some(a), Some("claude")) => (a.id.clone(), a.config_dir.clone()),
            (Some(a), Some("codex")) => (a.file.as_deref().and_then(crate::snapshot::codex_id), None),
            _ => (None, None),
        };
        Some(crate::snapshot::Saved {
            id: v.terminal.remote_id(),
            cwd: v.cwd(),
            workspace: s.workspace.clone(),
            custom_name: v.custom_name.clone(),
            agent_title: v.agent_title.clone(),
            work_path: v.work_path.clone(),
            agent: agent.filter(|_| session_id.is_some()),
            agent_session: session_id,
            config_dir,
            bypass: v.bypass,
        })
    }

    // 控えから1枚開き直し、エージェントの会話を再開する
    pub(crate) fn reopen_saved(&mut self, s: &crate::snapshot::Saved, window: &mut Window, cx: &mut Context<Self>) -> Option<u64> {
        let configured = cx.global::<Appearance>().config.agents.clone();
        let agents = crate::agents::detect(&configured, "");
        let workspace = Some(s.workspace.clone()).filter(|w| self.projects.workspaces.iter().any(|x| x.id == *w)).unwrap_or_else(|| self.workspace());
        let id = self.spawn_session_in(s.cwd.clone(), workspace.clone(), window, cx)?;
        let line = crate::snapshot::resume_line(s, &agents);
        if let Some(session) = self.session(id) {
            session.view.update(cx, |v, _| {
                v.custom_name = s.custom_name.clone();
                v.work_path = s.work_path.clone();
                v.bypass = s.bypass && line.is_some();
                v.save_meta(&workspace);
                if let Some(line) = &line {
                    v.terminal.write(format!("{line}\r").as_bytes());
                }
            });
        }
        self.layouts.entry(workspace).or_default().add_tab(id);
        Some(id)
    }

    // 開き直すための控えと、会話の履歴を書く
    pub(crate) fn write_snapshot(&mut self, cx: &App) {
        if self.replacing {
            return;
        }
        let ids: Vec<u64> = self.sessions.iter().map(|s| s.id).collect();
        let saved: Vec<crate::snapshot::Saved> = ids.into_iter().filter_map(|id| self.saved_of(id, cx)).collect();
        if let Err(err) = crate::snapshot::save(&saved) {
            self.notice = Some(format!("開き直すための控えを書けない: {err}"));
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let _ = crate::snapshot::record_history(&saved, now);
    }

    pub(crate) fn add_session(&mut self, view: Entity<TerminalView>, workspace: String, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let events = cx.subscribe_in(&view, window, move |app, _, event, window, cx| match event {
            TerminalEvent::Exited => app.close(id, false, window, cx),
            TerminalEvent::Changed => cx.notify(),
            TerminalEvent::Attention { kind, message } => app.on_attention(id, *kind, message.clone(), window, cx),
            TerminalEvent::OpenLink(target, alternate) => app.open_link(id, target.clone(), *alternate, window, cx),
        });
        // 端末を押して入力を移したら、その枠とタブを選ぶ
        let focus_handle = view.read(cx).focus_handle(cx);
        let focus = cx.on_focus(&focus_handle, window, move |app, window, cx| {
            app.sidebar_state.focused_repo = None;
            app.select(id, window, cx);
        });
        self.sessions.push(Session { id, view, workspace, last_notify: None, _subscriptions: [events, focus] });
        id
    }

    // 前に開いていた端末（PTY ホストに残っているシェル）へつなぎ直し、ワークスペースごとのタブに戻す
    pub(crate) fn restore_sessions(&mut self, sessions: Vec<SessionSummary>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host.clone() else { return };
        let mut restored = Vec::new();
        for summary in sessions {
            let workspace = summary
                .meta
                .get("workspace")
                .and_then(|w| w.as_str())
                .filter(|w| self.projects.workspaces.iter().any(|x| x.id == *w))
                .map(String::from)
                .unwrap_or_else(|| self.workspace());
            let (terminal, events) = Terminal::attach_remote(&host, summary.id, summary.size);
            let view = TerminalView::new(terminal, events, &summary.cwd, cx);
            let name = summary.meta.get("name").and_then(|n| n.as_str()).map(String::from);
            let work_path = summary.meta.get("workPath").and_then(|n| n.as_str()).map(PathBuf::from);
            let bypass = summary.meta.get("bypass").and_then(|n| n.as_bool()).unwrap_or(false);
            let quick = summary.meta.get("quick").and_then(|n| n.as_bool()).unwrap_or(false);
            let jarvis_task = summary.meta.get("jarvisTask").and_then(|n| n.as_str()).map(String::from);
            let ai_title = summary.meta.get("aiTitle").and_then(|n| n.as_str()).filter(|t| !t.is_empty()).map(String::from);
            view.update(cx, |view, _| {
                view.custom_name = name;
                view.ai_title = ai_title;
                view.work_path = work_path;
                view.bypass = bypass;
                view.quick = quick;
                view.jarvis_task = jarvis_task;
                view.opening = Some((std::time::Instant::now() + OPENING_ATTACH, false));
            });
            let id = self.add_session(view, workspace.clone(), window, cx);
            // 小さいターミナルは、枠には戻さず隠したまま持つ
            if quick && self.quick.id.is_none() {
                self.quick.id = Some(id);
                continue;
            }
            restored.push((summary.id, id, workspace));
        }
        // 開いていたファイルも、同じ枠の位置に戻す（消えたファイルは戻さない）
        for saved in self.ui.files.clone() {
            if !saved.path.is_file() || !self.projects.workspaces.iter().any(|w| w.id == saved.workspace) {
                continue;
            }
            let id = self.create_file_tab(saved.path.clone(), None, saved.workspace.clone(), window, cx);
            restored.push((saved.key, id, saved.workspace));
        }
        // 前の枠の配置に戻す。控えにあるワークスペースでは、配置に無い端末は枠のタブから外していたものなので、
        // 左の一覧にだけ残す。控えの無いワークスペース（初めて開いた・Electron 版からの引き継ぎ）だけ、今の枠に足す
        let to_app: HashMap<u64, u64> = restored.iter().map(|(host, app, _)| (*host, *app)).collect();
        let mut saved_workspaces = std::collections::HashSet::new();
        for (workspace, saved) in self.ui.layouts.clone() {
            if !self.projects.workspaces.iter().any(|w| w.id == workspace) {
                continue;
            }
            self.layouts.insert(workspace.clone(), saved.map_tabs(|t| to_app.get(&t).copied()));
            saved_workspaces.insert(workspace);
        }
        for (_, id, workspace) in restored {
            if saved_workspaces.contains(&workspace) {
                continue;
            }
            let layout = self.layouts.entry(workspace).or_default();
            if !layout.all_tabs().contains(&id) {
                layout.add_tab(id);
            }
        }
    }

    // 画面の控えを今の状態にし、変わっていれば書く
    pub(crate) fn persist(&mut self, cx: &App) {
        if self.replacing {
            return;
        }
        let mut to_host: HashMap<u64, u64> =
            self.sessions.iter().filter_map(|s| s.view.read(cx).terminal.remote_id().map(|h| (s.id, h))).collect();
        // ファイルのタブは、シェルの番号と重ならない大きな番号で枠の並びに残す
        self.ui.quick = self.quick.saved();
        self.ui.board = self.board.saved();
        self.ui.files = self
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let key = FILE_TAB_KEY + i as u64;
                to_host.insert(f.id, key);
                crate::state::SavedFile { key, workspace: f.workspace.clone(), path: f.editor.read(cx).path.clone() }
            })
            .collect();
        self.ui.font_delta = self.font_delta as i32;
        self.ui.sidebar_hidden = !self.sidebar;
        self.ui.sidebar_width = self.sidebar_width;
        self.ui.layouts = self
            .layouts
            .iter()
            // タブが1つも無い枠も残す（すべてタブから外した状態を、開き直しても保つため）
            .map(|(ws, l)| (ws.clone(), l.map_tabs(|t| to_host.get(&t).copied())))
            .collect();
        if self.saved_ui.as_ref() != Some(&self.ui) {
            match self.ui.save() {
                Ok(()) => self.saved_ui = Some(self.ui.clone()),
                Err(err) => self.notice = Some(format!("画面の控えを書けない: {err}")),
            }
        }
    }

    pub(crate) fn reopen_closed(&mut self, _: &ReopenClosed, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.closed.is_empty() {
            return;
        }
        let tab = self.ui.closed.remove(0);
        if tab.workspace != self.workspace() && self.projects.workspaces.iter().any(|w| w.id == tab.workspace) {
            self.set_workspace(&tab.workspace, window, cx);
        }
        if let Some(id) = self.spawn_session(tab.cwd, window, cx) {
            if tab.name.is_some() {
                self.set_name(id, tab.name, cx);
            }
            self.layout_mut().add_tab(id);
            self.select(id, window, cx);
        }
    }

    pub fn open_terminal(&mut self, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.spawn_session(cwd, window, cx) {
            self.layout_mut().add_tab(id);
            self.select(id, window, cx);
        }
    }

    pub(crate) fn active_cwd(&self, cx: &App) -> PathBuf {
        self.active_id().and_then(|id| self.session(id)).map(|s| s.view.read(cx).cwd()).unwrap_or_else(home_dir)
    }

    pub(crate) fn split_right(&mut self, _: &SplitRight, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout().is_some_and(|l| l.panes.len() >= crate::panes::MAX_PANES) {
            self.notice = Some(format!("枠は {} つまでです", crate::panes::MAX_PANES));
            cx.notify();
            return;
        }
        let cwd = self.active_cwd(cx);
        if let Some(id) = self.spawn_session(cwd, window, cx) {
            self.layout_mut().split(Axis::Row, id);
            self.select(id, window, cx);
        }
    }

    pub(crate) fn select(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // 小さいターミナルは、隠れていれば出す
        if self.is_quick(id) {
            match self.quick.window {
                Some(handle) => {
                    let _ = handle.update(cx, |_, w, _| w.activate_window());
                }
                None => self.toggle_quick(window, cx),
            }
            return;
        }
        if self.file_tab(id).is_some() {
            return self.select_file(id, window, cx);
        }
        let Some(session) = self.session(id) else { return };
        let workspace = session.workspace.clone();
        let view = session.view.clone();
        if workspace != self.workspace() {
            self.set_workspace(&workspace, window, cx);
        }
        let previous = self.active_id();
        // 端末を選んだら、そのリポジトリ（作業の場所）を選んでいる状態にする。リポジトリの外なら外す
        self.sidebar_state.selected_repo = self.placement(id, cx);
        // 枠のタブに無い端末は、固定していない枠のタブに足して出す
        self.layout_mut().show_tab(id);
        self.record_visit(id);
        if let Some(previous) = previous
            && previous != id
        {
            self.recent.retain(|r| *r != previous);
            self.recent.push(previous);
        }
        view.update(cx, |view, _| view.mark_seen());
        match self.shown_conversation(id, cx) {
            Some(conv) => conv.update(cx, |c, cx| c.focus(window, cx)),
            None => view.update(cx, |view, cx| {
                if !view.focus_handle(cx).is_focused(window) {
                    view.focus(window, cx);
                }
            }),
        }
        self.notice = None;
        cx.notify();
    }

    // 枠のタブから外すだけ。端末は左の一覧に残る（終わらせるのは一覧の行の ×）
    pub(crate) fn hide_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // ファイルは左の一覧に出ないため、タブから外すときは閉じる
        if self.file_tab(id).is_some() {
            return self.close_file(id, window, cx);
        }
        let Some(workspace) = self.session(id).map(|s| s.workspace.clone()) else { return };
        let was_active = self.active_id() == Some(id);
        let recent = self.recent.clone();
        if let Some(layout) = self.layouts.get_mut(&workspace) {
            layout.remove_tab(id, &recent);
        }
        if was_active {
            match self.active_id() {
                Some(next) => self.select(next, window, cx),
                None => window.focus(&self.focus, cx),
            }
        }
        cx.notify();
    }

    // remember なら ⇧⌘T で開き直せるよう覚える（シェルの exit で終わった端末は覚えない）
    pub(crate) fn close(&mut self, id: u64, remember: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_tab(id).is_some() {
            return self.close_file(id, window, cx);
        }
        let Some(workspace) = self.session(id).map(|s| s.workspace.clone()) else { return };
        if remember && let Some(session) = self.session(id) {
            let view = session.view.read(cx);
            self.ui.push_closed(ClosedTab { cwd: view.cwd(), name: view.custom_name.clone(), workspace: workspace.clone() });
        }
        if self.rename.as_ref().is_some_and(|r| r.id == id) {
            self.rename = None;
        }
        if self.is_quick(id) {
            self.drop_quick(cx);
        }
        // タブを閉じたときは、PTY ホストのシェルも終わらせる
        if let Some(session) = self.session(id) {
            session.view.update(cx, |view, _| view.terminal.kill());
        }
        let was_active = self.active_id() == Some(id);
        let recent = self.recent.clone();
        if let Some(layout) = self.layouts.get_mut(&workspace) {
            layout.remove_tab(id, &recent);
        }
        self.sessions.retain(|s| s.id != id);
        self.conversations.remove(&id);
        self.conversation_state.forget(id);
        self.recent.retain(|r| *r != id);
        if was_active {
            match self.active_id() {
                Some(next) => self.select(next, window, cx),
                None => window.focus(&self.focus, cx),
            }
        }
        cx.notify();
    }

    pub(crate) fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        // 表示中のタブの作業の一番上、作業の外ならホームで開く
        let cwd = self.new_terminal_place(cx);
        self.open_terminal(cwd, window, cx);
    }

    pub(crate) fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active_id() {
            self.hide_tab(id, window, cx);
        } else {
            window.remove_window();
        }
    }
}
