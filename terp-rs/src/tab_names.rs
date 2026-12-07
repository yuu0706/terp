// タブの名前。手で付ける名前、AI に付けさせる名前、画面の文字から拾う名前を持つ。
use crate::app::*;
use crate::appearance::Appearance;
use crate::input::{InputEvent, TextInput};
use gpui::{
    AnyElement, Context, Focusable, Window, div, prelude::*, px,
};
use std::time::{Duration, Instant};

impl TerpApp {
    // 1秒ごとに、動いているプログラム・作業場所・設定・ワークスペースの変更と、見た端末の印を確かめる
    // 無地のターミナルの題名を、画面が変わって落ち着いたときに予測する。トークンを抑えるため、
    // 1分に1枚だけ、同じ端末は10分あけ、画面が前と同じなら呼ばない。上限などで断られたら30分休む
    pub(crate) fn auto_title_scan(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if now < self.auto_title_next {
            return;
        }
        self.auto_title_next = now + Duration::from_secs(60);
        let config = cx.global::<Appearance>().config.clone();
        if !config.ai_assist || !config.ai_auto_title || self.auto_title_paused_until.is_some_and(|t| now < t) {
            return;
        }
        let gap = Duration::from_secs(10 * 60);
        let found = self.sessions.iter().find_map(|s| {
            let v = s.view.read(cx);
            if v.is_agent() || v.custom_name.is_some() || v.ai_naming || v.ai_title_at.is_some_and(|t| now.duration_since(t) < gap) {
                return None;
            }
            if !v.since_output().is_some_and(|d| d > Duration::from_secs(5)) {
                return None;
            }
            let screen = v.screen_tail();
            if screen.trim().is_empty() || v.ai_title_screen.as_deref() == Some(screen.as_str()) {
                return None;
            }
            let program = v.process.as_ref().map(|p| p.name.clone()).unwrap_or_default();
            Some((s.view.clone(), screen, short_path(&v.cwd()), program))
        });
        let Some((view, screen, cwd, program)) = found else { return };
        view.update(cx, |v, _| {
            v.ai_title_at = Some(now);
            v.ai_title_screen = Some(screen.clone());
        });
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { crate::assist::terminal_name(&config, &screen, &cwd, &program, true) }).await;
            let _ = this.update(cx, |app, cx| match result {
                Ok(title) => {
                    let workspace = app.sessions.iter().find(|s| s.view == view).map(|s| s.workspace.clone());
                    view.update(cx, |v, _| {
                        v.ai_title = Some(title);
                        if let Some(ws) = &workspace {
                            v.save_meta(ws);
                        }
                    });
                    cx.notify();
                }
                Err(_) => app.auto_title_paused_until = Some(Instant::now() + Duration::from_secs(30 * 60)),
            });
        })
        .detach();
    }

    pub(crate) fn set_name(&mut self, id: u64, name: Option<String>, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else { return };
        let workspace = session.workspace.clone();
        let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        let rename = cx.global::<Appearance>().config.agent_rename;
        session.view.update(cx, |view, cx| {
            view.custom_name = name.clone();
            view.save_meta(&workspace);
            // 付けた名前を claude・codex の会話の名前にも写す（手が空くまで待つ）
            if rename && let Some(name) = &name {
                view.pending_rename = Some(name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect());
            }
            cx.notify();
        });
        cx.notify();
    }

    pub(crate) fn start_rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else { return };
        let current = session.view.read(cx).custom_name.clone().unwrap_or_else(|| session.view.read(cx).display_name());
        let input = cx.new(|cx| {
            let mut input = TextInput::new("名前（空にすると自動の名前に戻す）", cx);
            input.set_text(&current, cx);
            input.select_all_text(cx);
            input
        });
        let subscription = cx.subscribe_in(&input, window, move |app, input, event, window, cx| match event {
            InputEvent::Submit { .. } => {
                let text = input.read(cx).text().to_string();
                app.rename = None;
                app.set_name(id, Some(text), cx);
                app.select(id, window, cx);
            }
            InputEvent::Cancel => {
                app.rename = None;
                app.select(id, window, cx);
            }
            _ => {}
        });
        window.focus(&input.focus_handle(cx), cx);
        self.rename = Some(Rename { id, input, _subscription: subscription });
        cx.notify();
    }

    pub(crate) fn rename_active(&mut self, _: &RenameTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active_id() {
            self.start_rename(id, window, cx);
        }
    }

    // 名前の欄。名前を変えている端末なら入力欄を、そうでなければ名前を出す
    pub(crate) fn name_label(&self, id: u64, name: String) -> AnyElement {
        match self.rename.as_ref().filter(|r| r.id == id) {
            Some(r) => div().flex_1().min_w(px(80.0)).child(r.input.clone()).into_any_element(),
            None => div().flex_1().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name).into_any_element(),
        }
    }

    // 画面の末尾を渡して、claude に名前を付けさせる
    pub(crate) fn name_with_ai(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else { return };
        let view = session.view.clone();
        let (screen, cwd, program) = {
            let v = view.read(cx);
            (v.screen_tail(), short_path(&v.cwd()), v.process.as_ref().map(|p| p.name.clone()).unwrap_or_default())
        };
        let config = cx.global::<Appearance>().config.clone();
        view.update(cx, |v, cx| {
            v.ai_naming = true;
            cx.notify();
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { crate::assist::terminal_name(&config, &screen, &cwd, &program, false) }).await;
            let _ = this.update(cx, |app, cx| {
                view.update(cx, |v, _| v.ai_naming = false);
                match result {
                    Ok(name) => app.set_name(id, Some(name), cx),
                    Err(err) => app.show_toast(err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
