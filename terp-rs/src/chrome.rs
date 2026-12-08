// 窓の飾りの描画。上の帯、枠とタブの描画、右下の知らせを持つ。
use crate::app::*;
use crate::agent::AgentState;
use crate::panes::{Axis, Node, Side};
use gpui::{
    AnyElement, App, ClickEvent, Context, DragMoveEvent, ExternalPaths, MouseButton,
    MouseDownEvent, SharedString, Window, canvas, div, prelude::*, px,
};
use std::path::Path;
use std::time::Instant;

impl TerpApp {
    pub(crate) fn show_toast(&mut self, text: String, cx: &mut Context<Self>) {
        self.toast = Some((text, Instant::now()));
        cx.notify();
    }

    pub(crate) fn render_toast(&self, p: &Palette) -> Option<AnyElement> {
        let (text, _) = self.toast.as_ref()?;
        Some(
            div()
                .absolute()
                .right(px(16.0))
                .bottom(px(16.0))
                .max_w(px(420.0))
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(p.border)
                .bg(p.solid_bg)
                .shadow_lg()
                .text_sm()
                .text_color(p.text)
                .child(text.clone())
                .into_any_element(),
        )
    }

    // 窓の上の帯。左に新しいタブとメインのエージェント、真ん中にペット、右に右の面の切り替え。空いた所をつかむと窓が動く
    pub(crate) fn render_topbar(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let main_agent = self.main_agent(cx);
        let pane_id = self.layout().map(|l| l.active_pane).unwrap_or(0);
        let open = self.panel.as_ref().map(|panel| panel.kind);
        let changes = self.active_change_count(cx);
        let toggle = |id: &'static str, icon: &'static str, label: &'static str, kind: crate::rightpanel::PanelKind, badge: Option<usize>| {
            let pressed = open == Some(kind);
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .h(px(28.0))
                .px_2()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .text_sm()
                .when(pressed, |d| d.bg(p.active))
                .when(!pressed, |d| d.hover(|s| s.bg(p.hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |app, _: &ClickEvent, w, cx| app.toggle_panel(kind, w, cx)))
                .child(crate::ui::icon(icon, 14.0, p.muted))
                .child(label)
                .when_some(badge.filter(|n| *n > 0), |d, n| {
                    d.child(div().px(px(5.0)).rounded_full().bg(p.active).text_xs().text_color(p.muted).child(n.to_string()))
                })
        };
        let toggles = [
            toggle("files-toggle", "folder", "ファイル", crate::rightpanel::PanelKind::Files, None),
            toggle("git-toggle", "git", "変更", crate::rightpanel::PanelKind::Changes, Some(changes)),
            toggle("history-toggle", "history", "履歴", crate::rightpanel::PanelKind::History, None),
        ];
        let pets = self.render_pets(p, cx);
        div()
            .id("topbar")
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .h(px(TOPBAR_HEIGHT))
            .gap_2()
            .px_2()
            .map(crate::ui::titlebar)
            .when(!self.sidebar, |d| {
                d.pl(px(TRAFFIC_LIGHT_SPACE)).child(
                    crate::ui::icon_button("sidebar-show", "sidebar", "左の一覧を出す（⌘B）", p.muted, p.hover, p.text)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                            app.sidebar = true;
                            cx.notify();
                        })),
                )
            })
            .child(
                crate::ui::icon_button(("new-tab", pane_id), "plus", "新しいタブ", p.muted, p.hover, p.text)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |app, event: &ClickEvent, _, cx| {
                        app.new_tab_menu(event.position(), cx);
                    })),
            )
            .when_some(main_agent, |bar, agent| {
                let tip = format!("{} を起動（⌥ で{}）", agent.label, if self.skip_approvals(cx) { "確認あり" } else { "確認なし" });
                let icon_name = agent.icon.clone();
                bar.child(
                    div()
                        .id("main-agent")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(24.0))
                        .rounded_md()
                        .hover(|s| s.bg(p.hover))
                        .tooltip(move |_, cx| crate::tooltip::text(tip.clone(), cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                            let bypass = app.skip_approvals(cx) != event.modifiers().alt;
                            let place = app.new_terminal_place(cx);
                            app.launch_agent_at(&agent, bypass, place, window, cx);
                        }))
                        .child(crate::ui::agent_icon(&icon_name, 15.0, p.muted)),
                )
            })
            .child(div().flex_1().min_w_0().h_full().flex().children(pets))
            .children(toggles)
            .into_any_element()
    }

    // 操作中のタブがいる作業（worktree）の、変更のあるファイルの数
    pub(crate) fn active_change_count(&self, cx: &App) -> usize {
        let Some(id) = self.active_id() else { return 0 };
        let Some((repo, work)) = self.placement(id, cx) else { return 0 };
        self.repos.get(&repo).and_then(|list| list.iter().find(|w| w.path == work)).map(|w| w.changes).unwrap_or(0)
    }

    pub(crate) fn render_node(&self, node: &Node, path: Vec<usize>, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match node {
            Node::Leaf(pane) => self.render_pane(*pane, p, window, cx),
            Node::Split { axis, children, sizes } => {
                let axis = *axis;
                let record = self.split_bounds.clone();
                let key = path.clone();
                let mut container = div()
                    .relative()
                    .flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .when(axis == Axis::Row, |d| d.flex_row())
                    .when(axis == Axis::Column, |d| d.flex_col())
                    .child(
                        canvas(move |bounds, _, _| { record.borrow_mut().insert(key, bounds); }, |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    );
                for (i, (child, size)) in children.iter().zip(sizes).enumerate() {
                    if i > 0 {
                        let workspace = self.workspace();
                        let path = path.clone();
                        container = container.child(
                            div()
                                .id(SharedString::from(format!("divider-{path:?}-{i}")))
                                .flex_none()
                                .hover(|s| s.bg(p.accent.opacity(0.5)))
                                .when(axis == Axis::Row, |d| d.w(px(DIVIDER)).h_full().cursor_col_resize())
                                .when(axis == Axis::Column, |d| d.h(px(DIVIDER)).w_full().cursor_row_resize())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |app, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        if event.click_count == 2 {
                                            if let Some(layout) = app.layouts.get_mut(&workspace) {
                                                layout.equalize(&path);
                                            }
                                            cx.notify();
                                            return;
                                        }
                                        app.drag = Some(DividerDrag {
                                            workspace: workspace.clone(),
                                            path: path.clone(),
                                            index: i - 1,
                                            axis,
                                            last: event.position,
                                        });
                                    }),
                                ),
                        );
                    }
                    let mut child_path = path.clone();
                    child_path.push(i);
                    container = container.child(
                        div()
                            .flex()
                            .flex_basis(gpui::relative(*size))
                            .flex_grow(0.0)
                            .flex_shrink(1.0)
                            .min_w_0()
                            .min_h_0()
                            .child(self.render_node(child, child_path, p, window, cx)),
                    );
                }
                container.into_any_element()
            }
        }
    }

    pub(crate) fn render_pane(&self, pane_id: u64, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(layout) = self.layout() else { return div().into_any_element() };
        let Some(pane) = layout.pane(pane_id) else { return div().into_any_element() };
        let pane_active = layout.active_pane == pane_id && layout.panes.len() > 1;
        let now = Instant::now();
        let accent = p.accent;

        let bar = div()
            .id(("tab-bar", pane_id))
            .flex()
            .flex_row()
            .items_center()
            .h(px(PANE_TITLE_HEIGHT))
            .flex_none()
            .gap(px(2.0))
            .px_1()
            .border_b_1()
            .border_color(if pane_active { p.accent } else { p.border })
            .overflow_x_hidden();
        // 収まらないタブは横に送って見る（Electron 版と同じく送りの棒は出さない）
        let mut tabs = div().id(("pane-tabs", pane_id)).flex().flex_row().items_center().gap(px(2.0)).h_full().min_w_0().overflow_x_scroll();
        for (index, id) in pane.tabs.iter().copied().enumerate() {
            if self.file_tab(id).is_some() {
                tabs = tabs.child(self.render_file_tab(id, pane.active == Some(id), layout.active_pane == pane_id, p, cx));
                continue;
            }
            let Some(session) = self.session(id) else { continue };
            let view = session.view.read(cx);
            let selected = pane.active == Some(id);
            let tint = self.visit_tint(id, p, cx);
            let label = view.display_name();
            let _ = index;
            let name = self.name_label(id, label);
            let state = view.agent_state();
            let dot = mark_dot(mark_of(view), p);
            let tip = view.agent.text(now);
            tabs = tabs.child(
                div()
                    .id(("tab", id))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .h(px(26.0))
                    .max_w(px(240.0))
                    .px_2()
                    .rounded_md()
                    .text_sm()
                    .text_color(if selected { p.text } else { p.muted })
                    .when(selected, |d| d.bg(if layout.active_pane == pane_id { p.accent_fill } else { p.accent_fill_dim }))
                    .when(!selected, |d| d.when_some(tint, |d, t| d.bg(t)).hover(|s| s.bg(p.hover)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |app, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        app.hide_tab(id, window, cx);
                    }))
                    .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            app.start_rename(id, window, cx);
                        } else {
                            app.select(id, window, cx);
                        }
                    }))
                    .on_drag(DraggedTab { id, label: view.display_name() }, |tab, _, _, cx| cx.new(|_| tab.clone()))
                    .drag_over::<DraggedTab>(move |s, _, _, _| s.border_l_2().border_color(accent))
                    .on_drop(cx.listener(move |app, dragged: &DraggedTab, window, cx| {
                        cx.stop_propagation();
                        app.layout_mut().reorder(dragged.id, id);
                        app.select(dragged.id, window, cx);
                    }))
                    .when_some(dot, |d, dot| d.child(dot))
                    .child(name)
                    .when(!tip.is_empty() && state == AgentState::Working, |d| {
                        d.child(div().flex_none().text_xs().text_color(p.muted).child(tip.trim_start_matches("考え中 ").to_string()))
                    })
                    .child(
                        div()
                            .id(("close", id))
                            .px_1()
                            .rounded_sm()
                            .text_color(p.muted)
                            .hover(|s| s.bg(p.active).text_color(p.text))
                            .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                app.hide_tab(id, window, cx);
                            }))
                            .tooltip(|_, cx| crate::tooltip::text("タブを閉じる（⌘W）", cx))
                            .child("×"),
                    ),
            );
        }
        // 出しているタブの「プログラム名 · リポジトリ / ブランチ」と、枠の錠
        let info = pane.active.and_then(|id| self.session(id)).map(|s| {
            let v = s.view.read(cx);
            let program = v.process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
            let place = match self.placement(s.id, cx) {
                Some((repo, work)) => {
                    let name = Path::new(&repo).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let branch = self.repos.get(&repo).and_then(|l| l.iter().find(|w| w.path == work)).map(|w| w.label());
                    branch.map(|b| format!("{name} / {b}")).unwrap_or(name)
                }
                None => short_path(&v.cwd()),
            };
            [program, place].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ")
        });
        let locked = pane.locked;
        let lock_group = SharedString::from(format!("bar-{pane_id}"));
        let bar = bar
            .child(tabs)
            .group(lock_group.clone())
            .child(div().flex_1().min_w_0().px_2().text_xs().text_color(p.muted).overflow_hidden().text_ellipsis().whitespace_nowrap().children(info));
        let bar = bar.child(
            crate::ui::icon_button(("lock", pane_id), if locked { "lock" } else { "unlock" }, if locked { "枠の固定を外す" } else { "今の枠を固定（一覧から選んでも中身を替えない）" }, p.muted, p.hover, p.text)
                .when(!locked, |d| d.invisible().group_hover(lock_group, |s| s.visible()))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                    app.layout_mut().toggle_lock(pane_id);
                    cx.notify();
                })),
        );
        let hint = self.drop_hint.filter(|(id, _)| *id == pane_id).map(|(_, side)| side);
        let file = pane.active.and_then(|id| self.file_tab(id)).map(|t| t.editor.clone());
        let content: AnyElement = match pane.active.and_then(|id| self.session(id)) {
            // 端末の中身は、その端末が変わったときだけ描き直す。ほかの端末の出力や上の帯の動きでは、前のフレームの絵を使い回す
            // 地の色は外側の面が塗っている。ここでも塗ると半透明が二重になり、枠の中だけ透けなくなる
            Some(session) => match self.shown_conversation(session.id, cx) {
                // 端末と同じく、会話の画面が変わったときだけ描き直す
                Some(conv) => div().size_full().child(gpui::AnyView::from(conv).cached(gpui::StyleRefinement::default().size_full())).into_any_element(),
                // 会話の画面を用意している間は、端末を見せずに待つ。シェルの起動や再開の行の打ち込みが見えないように
                None if self.conversation_pending(session.id, cx) => {
                    let view = session.view.read(cx);
                    let agent = view.opening.is_some_and(|(_, resume)| resume) || view.is_agent();
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(p.muted)
                        .when(agent, |d| d.child("会話を開いています"))
                        .into_any_element()
                }
                None => {
                    let sid = session.id;
                    session.view.read(cx).mark_shown();
                    // 端末の表示に固定した端末には、会話の表示へ戻るボタンを重ねる（⌘⇧C を外した後の戻り道）
                    let back = self.conversation_pinned_off(sid).then(|| {
                        div()
                            .id(("conv-back", sid))
                            .absolute()
                            .top_2()
                            .right_4()
                            .px_2()
                            .py(px(2.0))
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.term_bg)
                            .text_xs()
                            .text_color(p.text)
                            .hover(|s| s.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| app.back_to_conversation(sid, window, cx)))
                            .child("会話の表示に戻る")
                    });
                    div()
                        .relative()
                        .size_full()
                        .child(gpui::AnyView::from(session.view.clone()).cached(gpui::StyleRefinement::default().size_full()))
                        .children(back)
                        .into_any_element()
                }
            },
            None if file.is_some() => div().size_full().children(file).into_any_element(),
            None => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(p.muted)
                .child("このワークスペースにターミナルはありません")
                .child(
                    div()
                        .id("empty-new")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border)
                        .text_color(p.text)
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.new_terminal(&NewTerminal, window, cx)))
                        .child("新しいターミナル（⌘T）"),
                )
                .into_any_element(),
        };
        let _ = window;
        // 落とす位置の予告。端ならその側の半分、真ん中なら全体を薄く塗る
        let preview = hint.map(|side| {
            let d = div().absolute().bg(p.accent.opacity(0.22)).border_2().border_color(p.accent).rounded_md();
            match side {
                Side::Left => d.left_0().top_0().bottom_0().w(gpui::relative(0.5)),
                Side::Right => d.right_0().top_0().bottom_0().w(gpui::relative(0.5)),
                Side::Top => d.left_0().right_0().top_0().h(gpui::relative(0.5)),
                Side::Bottom => d.left_0().right_0().bottom_0().h(gpui::relative(0.5)),
                Side::Center => d.inset_0(),
            }
        });
        let body = div()
            .id(("pane-body", pane_id))
            .relative()
            .flex_1()
            .min_h_0()
            .child(content)
            .children(preview)
            .on_drag_move::<DraggedTab>(cx.listener(move |app, event: &DragMoveEvent<DraggedTab>, window, cx| {
                app.on_tab_drag_move(pane_id, event, window, cx)
            }))
            .on_drop(cx.listener(move |app, dragged: &DraggedTab, window, cx| app.drop_tab(dragged.id, pane_id, window, cx)))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_2().border_color(accent))
            .on_drop(cx.listener(move |app, paths: &ExternalPaths, window, cx| app.drop_paths(pane_id, paths, window, cx)));
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .rounded_md()
            .overflow_hidden()
            .border_1()
            .border_color(if pane_active { p.accent } else { p.border })
            .child(bar)
            .child(body)
            .into_any_element()
    }
}
