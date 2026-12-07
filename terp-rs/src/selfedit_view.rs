// Jarvis に改修を頼む窓口。依頼の入力、進み具合と結果の案内、会話の再開、再起動を持つ。処理の中身は selfedit.rs にある。
use crate::app::*;
use crate::selfedit::{self, Job, Step};
use gpui::{AnyElement, ClickEvent, Context, FontWeight, Window, div, prelude::*, px};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct SelfEdit {
    queue: VecDeque<String>,
    running: Option<(Job, Arc<Mutex<Step>>)>,
    // 終わった改修。案内を閉じるまで持つ
    finished: Option<(Job, Result<String, String>)>,
}

impl TerpApp {
    pub(crate) fn open_selfedit_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let spec = crate::overlay::DialogSpec {
            title: "Jarvis に改修を頼む".into(),
            body: vec!["裏で claude が直し、試験とビルドが通れば入れ替えます。動いている Jarvis は止めず、再起動したときから新しい版になります。".into()],
            fields: vec![("依頼".into(), String::new(), "例: タスクの画面の文字を1段大きくする".into())],
            choice: None,
            confirm: "頼む".into(),
            danger: false,
            blocked: None,
        };
        self.open_dialog(
            spec,
            std::rc::Rc::new(|app, values, _, _, cx| {
                let request = values.first().map(|v| v.trim().to_string()).unwrap_or_default();
                if request.is_empty() {
                    return Err("依頼を入力してください".into());
                }
                app.selfedit.queue.push_back(request);
                app.start_next_selfedit(cx);
                Ok(())
            }),
            window,
            cx,
        );
    }

    fn start_next_selfedit(&mut self, cx: &mut Context<Self>) {
        if self.selfedit.running.is_some() {
            if let Some(n) = Some(self.selfedit.queue.len()).filter(|n| *n > 0) {
                self.show_toast(format!("改修を順番待ちに入れました（{n}件待ち）"), cx);
            }
            return;
        }
        let Some(request) = self.selfedit.queue.pop_front() else { return };
        let job = selfedit::new_job(&request);
        let step = Arc::new(Mutex::new(Step::Preparing));
        self.selfedit.running = Some((job.clone(), step.clone()));
        self.selfedit.finished = None;
        cx.notify();
        // 進み具合の表示を更新する
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let alive = this.update(cx, |app, cx| {
                    cx.notify();
                    app.selfedit.running.is_some()
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let work = job.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let report = move |s: Step| *step.lock().unwrap() = s;
                    selfedit::execute(&work, &report)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let title = if result.is_ok() { "Jarvis の改修が入りました" } else { "Jarvis の改修ができませんでした" };
                let body = match &result {
                    Ok(subject) => format!("{subject}。再起動すると反映されます"),
                    Err(e) => e.clone(),
                };
                show_notification(0x5e1f_ed17, title.into(), body, cx);
                app.selfedit.running = None;
                app.selfedit.finished = Some((job, result));
                app.start_next_selfedit(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_selfedit_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((job, _)) = self.selfedit.finished.as_ref() else { return };
        let line = format!("claude --resume {}", job.session);
        self.run_in_new_terminal(job.worktree.clone(), line, false, window, cx);
    }

    // 終わるのを待ってから開き直す。先に開くと、1つだけ動かす決まりで新しい側がすぐ終わるため
    fn restart_for_selfedit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pid = std::process::id();
        let script = format!("while kill -0 {pid} 2>/dev/null; do sleep 0.5; done; open -a /Applications/Jarvis.app");
        if std::process::Command::new("/bin/sh").args(["-c", &script]).spawn().is_err() {
            self.show_toast("再起動を始められませんでした".into(), cx);
            return;
        }
        window.dispatch_action(Box::new(crate::Quit), cx);
    }

    pub(crate) fn render_selfedit(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .when(primary, |d| d.bg(p.accent).text_color(p.on_accent).hover(|s| s.opacity(0.9)))
                .when(!primary, |d| d.border_1().border_color(p.border).hover(|s| s.bg(p.hover)))
                .child(label)
        };
        let card = |border| {
            div()
                .id("selfedit")
                .occlude()
                .absolute()
                .right(px(16.0))
                .top(px(48.0))
                .w(px(380.0))
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(p.solid_bg)
                .shadow_lg()
                .text_sm()
                .text_color(p.text)
        };
        let request = |job: &Job| div().text_color(p.muted).child(job.request.chars().take(80).collect::<String>());
        if let Some((job, step)) = &self.selfedit.running {
            let waiting = self.selfedit.queue.len();
            return Some(
                card(p.border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Jarvis を改修しています"))
                    .child(request(job))
                    .child(div().text_xs().text_color(p.muted).child(match waiting {
                        0 => step.lock().unwrap().label().to_string(),
                        n => format!("{}（ほかに{n}件待ち）", step.lock().unwrap().label()),
                    }))
                    .into_any_element(),
            );
        }
        let (job, result) = self.selfedit.finished.as_ref()?;
        let actions = div()
            .flex()
            .justify_end()
            .gap_2()
            .child(button("selfedit-session", "会話を開く", false).on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.open_selfedit_session(window, cx))))
            .child(button("selfedit-close", if result.is_ok() { "あとで" } else { "閉じる" }, false).on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                app.selfedit.finished = None;
                cx.notify();
            })))
            .when(result.is_ok(), |d| {
                d.child(button("selfedit-restart", "今すぐ再起動", true).on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.restart_for_selfedit(window, cx))))
            });
        Some(match result {
            Ok(subject) => card(p.accent)
                .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("改修が入りました: {subject}")))
                .child(div().text_color(p.muted).child("再起動すると反映されます。今の作業が片付いてからで構いません。"))
                .child(actions)
                .into_any_element(),
            Err(reason) => card(p.warning)
                .child(div().font_weight(FontWeight::SEMIBOLD).child("改修できませんでした"))
                .child(request(job))
                .child(div().text_color(p.muted).child(reason.clone()))
                .child(actions)
                .into_any_element(),
        })
    }
}
