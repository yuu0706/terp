// エージェントの状態の見張り。定期の見回り、知らせ、Dock の件数、読んでいない印、同じリポジトリの重なりを持つ。
use crate::app::*;
use crate::agent::{AgentState, clean};
use crate::appearance::Appearance;
use crate::config::config_path;
use crate::projects::Projects;
use crate::terminal_view::Attention;
use gpui::{
    App, Context, Hsla, Window, };
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

impl TerpApp {
    pub(crate) fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auto_title_scan(cx);
        let focused = window.is_window_active();
        let visible: Vec<u64> = self.layout().map(|l| l.visible()).unwrap_or_default();
        for session in &self.sessions {
            let seen = focused && visible.contains(&session.id) && session.workspace == self.workspace();
            session.view.update(cx, |view, cx| {
                view.refresh_process(cx);
                if seen {
                    view.mark_seen();
                }
            });
        }
        // プロセスを読み直した後に出し分けを決める。前に決めると、起動したての端末が1回分遅れて会話の画面になる
        self.scan_conversations(window, cx);
        self.poll_forms(window, cx);
        let current = mtime(&config_path());
        if current != self.config_mtime {
            self.config_mtime = current;
            self.reload_appearance(window, cx);
        }
        let projects = Projects::load();
        if projects.workspaces != self.projects.workspaces || projects.projects != self.projects.projects {
            // 表示中のワークスペースは、この窓での切り替えを優先する
            let active = self.projects.active_workspace.clone();
            self.projects = projects;
            if self.projects.workspaces.iter().any(|w| w.id == active) {
                self.projects.active_workspace = active;
            }
        }
        self.update_dock(cx);
        self.persist(cx);
        self.update_pets(window, cx);
        // この窓かタスクの窓が前面にあるか。端末は、どちらも前面に無い間は描き直しを粗くする
        let board_active = self.board.window.as_ref().is_some_and(|w| w.update(cx, |_, w, _| w.is_window_active()).unwrap_or(false));
        let app_active = window.is_window_active() || board_active;
        crate::terminal_view::APP_ACTIVE.store(app_active, std::sync::atomic::Ordering::Relaxed);
        self.poll_count += 1;
        // 前面に無い間は読み直さない。窓に戻ったときに読み直す
        if app_active && self.poll_count % 5 == 0 {
            self.refresh_repos(cx);
            self.scan_new_repos(cx);
        }
        // 動き出して 30 秒以内で、記録がまだ見つからないエージェントの端末があるときは、毎回探す。会話の画面を早く出すため。
        // 時間で区切らない案は、記録の見つからない端末が1つあるだけで、プロセスの一覧を毎秒取り続けて重かったため採らない
        // /clear・/resume の直後も、新しい会話へ早く移るために毎回探す
        let unfound = self.sessions.iter().any(|s| {
            let v = s.view.read(cx);
            crate::conversation::is_agent_program(v)
                && ((v.process_since.elapsed() < Duration::from_secs(30) && v.agent_session.as_ref().is_none_or(|a| a.file.is_none()))
                    || crate::conversation::session_moving(v))
        });
        if unfound || self.poll_count % 3 == 0 {
            self.refresh_intel(cx);
        }
        if self.poll_count % 10 == 0 {
            self.remember_window(window, cx);
            self.write_snapshot(cx);
        }
        if self.poll_count % crate::relaunch::CHECK_EVERY == 0 {
            self.check_relaunch(window, cx);
        }
        if self.poll_count % 2 == 0 {
            let waiting: Vec<_> = self.sessions.iter().filter(|s| s.view.read(cx).pending_rename.is_some()).map(|s| s.view.clone()).collect();
            for view in waiting {
                let program = view.read(cx).process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
                if let Some(name) = view.update(cx, |v, _| v.flush_rename()) {
                    self.show_toast(format!("{program} の会話の名前も「{name}」に変えました"), cx);
                }
            }
        }
        if self.toast.as_ref().is_some_and(|(_, at)| at.elapsed() >= Duration::from_secs(6)) {
            self.toast = None;
        }
        // 経過の表示（考え中 1:23 など）を進める
        cx.notify();
    }

    pub(crate) fn attention_ids(&self, cx: &App) -> Vec<(u64, AgentState)> {
        self.sessions
            .iter()
            .map(|s| (s.id, s.view.read(cx).agent_state()))
            .filter(|(_, state)| matches!(state, AgentState::Waiting | AgentState::Done))
            .collect()
    }

    pub(crate) fn update_dock(&mut self, cx: &mut Context<Self>) {
        let count = if cx.global::<Appearance>().config.dock_badge { self.attention_ids(cx).len() } else { 0 };
        if count != self.dock_count {
            self.dock_count = count;
            crate::dock::set_badge(count);
        }
    }

    // 応答の終わり・許可待ち・ベルを、状態の印と macOS の通知にする
    pub(crate) fn on_attention(&mut self, id: u64, kind: Attention, message: String, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.is_window_active();
        let visible = self.is_visible(id);
        let Some(session) = self.session(id) else { return };
        let view = session.view.clone();
        if kind == Attention::Done {
            view.update(cx, |view, cx| view.mark_done(&message, focused && visible, cx));
        }
        let config = &cx.global::<Appearance>().config;
        let allowed = config.notifications
            && match kind {
                Attention::Done => config.notify_agent_done,
                Attention::Bell => config.notify_bell,
            }
            && (config.notify_when_visible || !(focused && visible))
            && session.last_notify.is_none_or(|t| t.elapsed() >= NOTIFY_INTERVAL);
        if allowed {
            let (title, body, record) = {
                let view = view.read(cx);
                // 題の場所は「リポジトリ / ブランチ」、作業の外は ~ 起点の場所
                let place = match self.placement(id, cx) {
                    Some((repo, work)) => {
                        let name = Path::new(&repo).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(repo.clone());
                        let branch = self.repos.get(&repo).and_then(|l| l.iter().find(|w| w.path == work)).map(|w| w.label());
                        match branch {
                            Some(b) => format!("{name} / {b}"),
                            None => name,
                        }
                    }
                    None => short_path(&view.cwd()),
                };
                let text = Some(clean(&message)).filter(|m| !m.is_empty()).unwrap_or_else(|| {
                    match kind {
                        Attention::Done => "応答が終わった",
                        Attention::Bell => "ベルが鳴った",
                    }
                    .to_string()
                });
                let record = (kind == Attention::Done && config.notify_message)
                    .then(|| view.agent_session.as_ref().and_then(|s| s.file.clone().map(|f| (f, s.kind))))
                    .flatten();
                (format!("{} · {place}", clean(&view.display_name())), text.chars().take(200).collect::<String>(), record)
            };
            if let Some(session) = self.sessions.iter_mut().find(|s| s.id == id) {
                session.last_notify = Some(Instant::now());
            }
            match record {
                // 返答の文を本文にする。記録に書き終わるのを最大2秒待つ
                Some((file, kind)) => {
                    let previous = view.read(cx).last_reply;
                    cx.spawn(async move |this, cx| {
                        let mut reply = String::new();
                        for _ in 0..8 {
                            let (f, k) = (file.clone(), kind);
                            let text = cx.background_executor().spawn(async move { crate::transcript::read_reply(&f, k) }).await;
                            let hash = text_hash(&text);
                            if !text.trim().is_empty() && Some(hash) != previous {
                                reply = text;
                                break;
                            }
                            cx.background_executor().timer(Duration::from_millis(250)).await;
                        }
                        let _ = this.update(cx, |app, cx| {
                            let body = if reply.is_empty() { body } else { crate::transcript::format_reply(&reply) };
                            if !reply.is_empty()
                                && let Some(s) = app.session(id)
                            {
                                s.view.update(cx, |v, _| v.last_reply = Some(text_hash(&reply)));
                            }
                            show_notification(id, title, body, cx);
                        });
                    })
                    .detach();
                }
                None => show_notification(id, title, body, cx),
            }
        }
        self.update_dock(cx);
        cx.notify();
    }

    // エージェントの会話の記録から、今していること・編集したファイル・サブエージェントを読み直す
    pub(crate) fn refresh_intel(&mut self, cx: &mut Context<Self>) {
        if self.intel_running {
            return;
        }
        let targets: Vec<(u64, i32, String)> = self
            .sessions
            .iter()
            .filter_map(|s| {
                let v = s.view.read(cx);
                let p = v.process.as_ref()?;
                let shell = p.shell_pid?;
                (v.is_agent() && (p.name == "claude" || p.name == "codex")).then(|| (s.id, shell, p.name.clone()))
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        // 控えに無い claude の端末があれば（起動したて）、控えを使わずに探し直す。
        // /clear・/resume の直後も控えを使わない。シェルの顔ぶれは変わらないまま会話の ID だけが替わるため、
        // 控えを使うと最大 15 秒、前の会話を出し続ける
        let moving = self.sessions.iter().any(|s| crate::conversation::session_moving(s.view.read(cx)));
        let cached = self
            .claude_cache
            .clone()
            .filter(|(at, m)| {
                !moving && at.elapsed() < Duration::from_secs(15) && targets.iter().filter(|x| x.2 == "claude").all(|x| m.contains_key(&x.1))
            })
            .map(|(_, m)| m);
        let fresh = cached.is_none();
        self.intel_running = true;
        cx.spawn(async move |this, cx| {
            let (found, sessions) = cx
                .background_executor()
                .spawn(async move {
                    use crate::transcript::{self as t, Kind};
                    let procs = t::procs();
                    let shells: std::collections::HashSet<i32> = targets.iter().filter(|x| x.2 == "claude").map(|x| x.1).collect();
                    let sessions = cached.unwrap_or_else(|| t::claude_sessions(&shells, &procs));
                    let mut found = Vec::new();
                    for (id, shell, name) in targets {
                        let session = if name == "claude" {
                            sessions.get(&shell).map(|(sid, dir)| t::Session {
                                kind: Kind::Claude,
                                id: Some(sid.clone()),
                                config_dir: dir.clone(),
                                file: t::claude_file(sid, dir.as_deref()),
                            })
                        } else {
                            t::codex_file(shell, &procs).map(|f| t::Session { kind: Kind::Codex, id: None, config_dir: None, file: Some(f) })
                        };
                        let activity = session.as_ref().and_then(|s| s.file.as_ref()).map(|f| t::activity_of(&t::tail_rows(f, t::TAIL_BYTES).0, session.as_ref().unwrap().kind));
                        let subagents = session
                            .as_ref()
                            .filter(|s| s.kind == Kind::Claude)
                            .and_then(|s| s.id.as_ref().map(|id| t::subagents(id, s.config_dir.as_deref())))
                            .unwrap_or_default();
                        found.push((id, session, activity, subagents));
                    }
                    (found, sessions)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.intel_running = false;
                if fresh {
                    app.claude_cache = Some((Instant::now(), sessions));
                }
                for (id, session, activity, subagents) in found {
                    if let Some(s) = app.session(id) {
                        s.view.update(cx, |v, _| {
                            v.agent_session = session;
                            v.activity = activity.as_ref().map(|a| a.text.clone()).filter(|t| !t.is_empty());
                            v.edits = activity.map(|a| a.edits).unwrap_or_default();
                            v.subagents = subagents;
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // 30分以内に、別の端末のエージェントも同じファイルを書き換えたか。（ファイル名, 相手の名前）
    pub(crate) fn clash(&self, id: u64, cx: &App) -> Option<(String, Vec<String>)> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let recent = |edits: &Vec<(PathBuf, i64)>| -> Vec<PathBuf> { edits.iter().filter(|(_, at)| now - at < 1800).map(|(p, _)| p.clone()).collect() };
        let mine = recent(&self.session(id)?.view.read(cx).edits);
        for file in &mine {
            let others: Vec<String> = self
                .sessions
                .iter()
                .filter(|s| s.id != id)
                .filter(|s| recent(&s.view.read(cx).edits).contains(file))
                .map(|s| s.view.read(cx).display_name())
                .collect();
            if !others.is_empty() {
                return Some((file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), others));
            }
        }
        None
    }

    pub(crate) fn record_visit(&mut self, id: u64) {
        let now = Instant::now();
        if let Some((prev, since)) = self.current_visit {
            if prev == id {
                return;
            }
            if now.duration_since(since) >= Duration::from_secs(3) {
                self.visits.entry(prev).or_default().push(since);
            }
        }
        self.current_visit = Some((id, now));
    }

    // 直近30分に戻った回数（3回以上で薄く、5回以上で少し濃く色を付ける）
    pub(crate) fn visit_tint(&self, id: u64, p: &Palette, cx: &App) -> Option<Hsla> {
        if !cx.global::<Appearance>().config.frequent_tabs {
            return None;
        }
        let n = self.visits.get(&id).map(|v| v.iter().filter(|t| t.elapsed() < Duration::from_secs(1800)).count()).unwrap_or(0);
        match n {
            0..3 => None,
            3..5 => Some(p.accent.opacity(0.10)),
            _ => Some(p.accent.opacity(0.18)),
        }
    }

    // 要対応（許可待ちを先に）の端末を、一覧の順に巡る
    pub(crate) fn next_attention(&mut self, _: &NextAttention, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.list_order(cx);
        let attention = self.attention_ids(cx);
        let urgent = if attention.iter().any(|(_, s)| *s == AgentState::Waiting) { AgentState::Waiting } else { AgentState::Done };
        let targets: Vec<u64> = order.iter().copied().filter(|id| attention.contains(&(*id, urgent))).collect();
        if targets.is_empty() {
            return;
        }
        let at = self.active_id().and_then(|a| order.iter().position(|x| *x == a));
        let next = targets
            .iter()
            .copied()
            .find(|id| order.iter().position(|x| x == id) > at)
            .unwrap_or(targets[0]);
        self.select(next, window, cx);
    }
}
