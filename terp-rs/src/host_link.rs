// シェルを持つ常駐のプロセスの入れ替え。古い版のまま動いているときの案内と、入れ替えの処理を持つ。
use crate::app::*;
use crate::config::home_dir;
use crate::terminal::HostClient;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Window, div, prelude::*, px,
};
use std::time::Duration;

impl TerpApp {
    // 常駐のプロセスを入れ替える前の確認。会話を再開できるものと、できないものを並べる
    pub(crate) fn replace_host_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self.sessions.iter().map(|s| s.id).collect();
        let mut resume = Vec::new();
        let mut missing = Vec::new();
        for id in &ids {
            let Some(saved) = self.saved_of(*id, cx) else { continue };
            let view = self.session(*id).map(|s| s.view.read(cx));
            let name = view.map(|v| v.display_name()).unwrap_or_default();
            let agent = view.is_some_and(|v| v.is_agent());
            if saved.agent_session.is_some() {
                resume.push(name);
            } else if agent {
                missing.push(name);
            }
        }
        let mut body = vec![format!(
            "ターミナル {} 枚を、同じ作業場所・名前・ワークスペースで開き直します。画面に出ていた過去の出力と、返答を書いている途中の処理は戻りません。",
            ids.len()
        )];
        if !resume.is_empty() {
            body.push(format!("会話を再開する（{}）: {}", resume.len(), resume.join("、")));
        }
        if !missing.is_empty() {
            body.push(format!("会話の ID が見つからない（{}）。止めて、同じ場所でシェルだけ開き直す: {}", missing.len(), missing.join("、")));
        }
        let spec = crate::overlay::DialogSpec {
            title: "常駐のプロセスを入れ替えますか？".into(),
            body,
            fields: Vec::new(),
            choice: None,
            confirm: if missing.is_empty() { "入れ替える".into() } else { "会話を再開せずに入れ替える".into() },
            danger: false,
            blocked: None,
        };
        self.open_dialog(
            spec,
            std::rc::Rc::new(|app, _, _, window, cx| {
                app.replace_host(window, cx);
                Ok(())
            }),
            window,
            cx,
        );
    }

    // 控えを書き切ってから古い常駐のプロセスを終わらせ、新しい版で開き直して会話を再開する
    pub(crate) fn replace_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host.clone() else { return };
        self.persist(cx);
        self.write_snapshot(cx);
        self.replacing = true;
        self.host_outdated = false;
        host.terminate();
        cx.spawn_in(window, async move |this, cx| {
            // ソケットのファイルが消えるまで最大10秒待つ
            for _ in 0..50 {
                if !host.socket.exists() {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(200)).await;
            }
            let _ = this.update_in(cx, |app, window, cx| {
                app.sessions.clear();
                app.layouts.clear();
                app.recent.clear();
                app.host = None;
                match HostClient::connect() {
                    Ok((host, _)) => {
                        app.host = Some(host);
                        app.restore_from_snapshot(window, cx);
                    }
                    Err(err) => app.notice = Some(format!("常駐のプロセスを始められない: {err}")),
                }
                app.replacing = false;
                match app.active_id() {
                    Some(id) => app.select(id, window, cx),
                    None => app.open_terminal(home_dir(), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_host_offer(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.host_outdated {
            return None;
        }
        Some(
            div()
                .id("host-offer")
                .occlude()
                .absolute()
                .right(px(16.0))
                .top(px(48.0))
                .w(px(360.0))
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
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("シェルを持つ常駐のプロセスが古い版のまま動いています"))
                .child(div().text_sm().text_color(p.muted).child("入れ替えると、ターミナルを同じ状態で開き直し、claude・codex の会話を再開します。"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(
                            div()
                                .id("host-later")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(p.border)
                                .text_sm()
                                .hover(|s| s.bg(p.hover))
                                .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                                    app.host_outdated = false;
                                    cx.notify();
                                }))
                                .child("今はしない"),
                        )
                        .child(
                            div()
                                .id("host-replace")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .bg(p.accent)
                                .text_color(p.on_accent)
                                .text_sm()
                                .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.replace_host_dialog(window, cx)))
                                .child("入れ替える…"),
                        ),
                )
                .into_any_element(),
        )
    }
}
