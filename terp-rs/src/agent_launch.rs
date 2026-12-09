// エージェントの起動と許可。新しいタブのメニュー、エージェントの起動、別のターミナルでの実行、許可待ちのカードを持つ。
use crate::app::*;
use crate::agent::AgentState;
use crate::appearance::Appearance;
use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, MouseButton, Pixels, Point, SharedString, Window, div, prelude::*, px,
};
use std::path::PathBuf;

impl TerpApp {
    pub(crate) fn refresh_agents(&mut self, cx: &mut Context<Self>) {
        let configured = cx.global::<Appearance>().config.agents.clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    let path = crate::git::login_env().get("PATH").cloned().unwrap_or_default();
                    crate::agents::detect(&configured, &path)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.agents != found {
                    app.agents = found;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // 見つかって、隠していないエージェント
    pub(crate) fn found_agents(&self) -> Vec<crate::agents::Agent> {
        self.agents.iter().filter(|a| a.found() && !a.hidden).cloned().collect()
    }

    pub(crate) fn skip_approvals(&self, cx: &App) -> bool {
        cx.global::<Appearance>().config.skip_approvals
    }

    // 新しい端末を開き、エージェントを起動する1行を打つ。シェルは起動前の入力をためておくため、すぐ送ってよい
    pub(crate) fn launch_agent_at(&mut self, agent: &crate::agents::Agent, bypass: bool, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let bypass = bypass && !agent.bypass_args.is_empty();
        let line = crate::agents::command_line(agent, bypass);
        self.run_in_new_terminal(cwd, line, bypass, window, cx);
    }

    pub(crate) fn run_in_new_terminal(&mut self, cwd: PathBuf, line: String, bypass: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.spawn_session(cwd, window, cx) else { return };
        self.layout_mut().add_tab(id);
        self.select(id, window, cx);
        if let Some(session) = self.session(id) {
            let workspace = session.workspace.clone();
            session.view.update(cx, |view, cx| {
                view.bypass = bypass;
                view.save_meta(&workspace);
                view.terminal.write(format!("{line}\r").as_bytes());
                cx.notify();
            });
        }
    }

    // URL は既定のブラウザ、ファイルは外部のエディタ、フォルダは Finder で開く
    pub(crate) fn open_link(&mut self, id: u64, target: crate::links::Target, alternate: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let crate::links::Target::Url(url) = &target {
            cx.open_url(url);
            return;
        }
        let Some(session) = self.session(id) else { return };
        let cwd = session.view.read(cx).cwd();
        let root = self.placement(id, cx).map(|(_, w)| w);
        self.open_link_target(target, &cwd, root.as_deref(), alternate, window, cx);
    }

    // メインのエージェント。設定の mainAgent、無ければ見つかった最初のもの
    pub(crate) fn main_agent(&self, cx: &App) -> Option<crate::agents::Agent> {
        let found = self.found_agents();
        let main = cx.global::<Appearance>().config.main_agent.clone();
        main.and_then(|m| found.iter().find(|a| a.command == m).cloned()).or_else(|| found.first().cloned())
    }

    // 新しいタブのプルダウン: ターミナル / 見つかったエージェント / 利用者のコマンド
    pub(crate) fn new_tab_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        use crate::overlay::{MenuItem, action};
        let mut items = vec![MenuItem::new("ターミナル", action(|app, window, cx| app.new_terminal(&NewTerminal, window, cx))).hint("⌘T")];
        if cx.global::<Appearance>().config.form_workflow {
            items.push(MenuItem::new(
                "タスクから始める…",
                action(|app, window, cx| {
                    app.work.assign = None;
                    app.show_board(window, cx);
                    app.refresh_board(cx);
                }),
            ));
        }
        let agents = self.found_agents();
        if !agents.is_empty() {
            items.push(MenuItem::separator());
            let skip = self.skip_approvals(cx);
            for agent in agents {
                let a = agent.clone();
                let hint = if agent.bypass_args.is_empty() { String::new() } else if skip { "確認なし".into() } else { String::new() };
                let mut item = MenuItem::new(
                    agent.label.clone(),
                    action(move |app, window, cx| {
                        let bypass = app.skip_approvals(cx) != window.modifiers().alt;
                        let place = app.new_terminal_place(cx);
                        app.launch_agent_at(&a, bypass, place, window, cx);
                    }),
                );
                if !hint.is_empty() {
                    item = item.hint(hint);
                }
                items.push(item);
            }
        }
        items.push(MenuItem::separator());
        let commands = crate::agents::user_commands(&cx.global::<Appearance>().config.commands);
        for command in &commands {
            let line = command.command.clone();
            items.push(MenuItem::new(
                command.label.clone(),
                action(move |app, window, cx| {
                    let place = app.new_terminal_place(cx);
                    app.run_in_new_terminal(place, line.clone(), false, window, cx);
                }),
            ));
        }
        items.push(MenuItem::new(
            if commands.is_empty() { "コマンドを登録" } else { "コマンドを編集" },
            action(|app, window, cx| app.open_settings(window, cx)),
        ));
        self.open_menu(position, items, cx);
    }

    // 表示していないエージェントの許可待ちを、右下のカードで答えられるようにする
    pub(crate) fn render_permission_cards(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !cx.global::<Appearance>().config.permission_card {
            return None;
        }
        let mut cards = Vec::new();
        for s in &self.sessions {
            let view = s.view.read(cx);
            if !view.is_agent() || view.agent_state() != AgentState::Waiting || self.is_visible(s.id) {
                continue;
            }
            let Some(prompt) = crate::permission::parse(&view.screen_text()) else { continue };
            let sig = prompt.signature();
            if self.dismissed_prompts.get(&s.id) == Some(&sig) {
                continue;
            }
            cards.push((s.id, view.display_name(), prompt, sig));
        }
        if cards.is_empty() {
            return None;
        }
        let mut column = div().absolute().right(px(16.0)).bottom(px(64.0)).w(px(360.0)).flex().flex_col().gap_2();
        for (id, name, prompt, sig) in cards {
            let mut options = div().flex().flex_col().gap_1();
            for (i, label) in prompt.options.iter().enumerate() {
                let sig = sig.clone();
                options = options.child(
                    div()
                        .id(SharedString::from(format!("perm-{id}-{i}")))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border)
                        .text_sm()
                        .when(i == prompt.cursor, |d| d.border_color(p.accent))
                        .hover(|s| s.bg(p.hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| app.answer_permission(id, i, sig.clone(), window, cx)))
                        .child(format!("{}. {label}", i + 1)),
                );
            }
            let sig2 = sig.clone();
            column = column.child(
                div()
                    .id(("perm-card", id))
                    .occlude()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(p.warning)
                    .bg(p.solid_bg)
                    .shadow_lg()
                    .text_color(p.text)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .children(mark_dot(Mark::Agent(AgentState::Waiting), p))
                            .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).overflow_hidden().text_ellipsis().whitespace_nowrap().child(name))
                            .child(
                                crate::ui::icon_button(("perm-close", id), "close", "このカードを閉じる（ターミナルの許可待ちは続く）", p.muted, p.hover, p.text)
                                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                                        app.dismissed_prompts.insert(id, sig2.clone());
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().text_sm().child(prompt.question.clone()))
                    .when(!prompt.detail.is_empty(), |d| {
                        d.child(div().px_2().py_1().rounded_md().bg(p.term_bg).text_xs().text_color(p.muted).child(prompt.detail.join("\n")))
                    })
                    .child(options)
                    .child(
                        div()
                            .id(("perm-go", id))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_sm()
                            .text_color(p.muted)
                            .hover(|s| s.bg(p.hover).text_color(p.text))
                            .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| app.select(id, window, cx)))
                            .child("ターミナルへ移る"),
                    ),
            );
        }
        Some(column.into_any_element())
    }

    // 押す直前に画面を読み直し、同じ許可の画面のときだけ矢印と Enter を送る
    pub(crate) fn answer_permission(&mut self, id: u64, index: usize, sig: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.session(id).map(|s| s.view.clone()) else { return };
        let prompt = (view.read(cx).agent_state() == AgentState::Waiting).then(|| crate::permission::parse(&view.read(cx).screen_text())).flatten();
        let Some(prompt) = prompt.filter(|p| p.signature() == sig) else {
            self.show_toast("許可の画面が変わったため、送りませんでした".into(), cx);
            return;
        };
        view.update(cx, |v, cx| {
            v.send_keys(&crate::permission::keys(prompt.cursor, index));
            cx.notify();
        });
        self.dismissed_prompts.insert(id, sig);
        // 「No, and tell Claude …」は続けて文を打つため、そのターミナルへ移る
        let label = prompt.options[index].to_lowercase();
        if label.contains("tell claude") || label.contains("differently") {
            self.select(id, window, cx);
        }
        cx.notify();
    }
}
