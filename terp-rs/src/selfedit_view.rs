// Jarvis に改修を頼む窓口。依頼の入力と改修の履歴のパネル、進み具合と結果の案内、会話の再開、再起動を持つ。処理の中身は selfedit.rs にある。
use crate::app::*;
use crate::input::{InputEvent, TextInput};
use crate::selfedit::{self, Job, Record, Step};
use gpui::{AnyElement, ClickEvent, Context, Entity, Focusable, FontWeight, MouseButton, Subscription, Window, div, prelude::*, px};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct SelfEdit {
    queue: VecDeque<String>,
    running: Option<(Job, Arc<Mutex<Step>>)>,
    // 終わった改修。案内を閉じるまで持つ
    finished: Option<(Job, Result<(String, String), String>)>,
    // 依頼の入力と履歴のパネル。開いている間だけ持つ
    panel: Option<Panel>,
}

pub(crate) struct Panel {
    input: Entity<TextInput>,
    history: Vec<Record>,
    _sub: Subscription,
}

impl TerpApp {
    /// 改修を進めているか、順番待ちがあるか。改修は Jarvis の中で動くため、その間は開き直さない。
    pub(crate) fn selfedit_busy(&self) -> bool {
        self.selfedit.running.is_some() || !self.selfedit.queue.is_empty()
    }

    pub(crate) fn selfedit_panel_open(&self) -> bool {
        self.selfedit.panel.is_some()
    }

    /// 依頼の入力欄と、これまでの改修の履歴を出す。もう一度押すと閉じる。
    pub(crate) fn open_selfedit_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selfedit.panel.is_some() {
            return self.close_selfedit_panel(window, cx);
        }
        let input = cx.new(|cx| TextInput::new("例: タスクの画面の文字を1段大きくする", cx));
        let sub = cx.subscribe_in(&input, window, |app, input, event: &InputEvent, window, cx| match event {
            InputEvent::Submit { .. } => {
                let request = input.read(cx).text().trim().to_string();
                if request.is_empty() {
                    return;
                }
                app.selfedit.queue.push_back(request);
                app.close_selfedit_panel(window, cx);
                // 送った依頼は書きかけではない。閉じるときに残した分を消す
                if let Err(e) = selfedit::save_draft(&selfedit::draft_path(), "") {
                    eprintln!("{e}");
                }
                app.start_next_selfedit(cx);
            }
            InputEvent::Cancel => app.close_selfedit_panel(window, cx),
            _ => {}
        });
        let draft = selfedit::load_draft(&selfedit::draft_path());
        if !draft.is_empty() {
            input.update(cx, |input, cx| input.set_text(&draft, cx));
        }
        window.focus(&input.read(cx).focus_handle(cx), cx);
        let history = selfedit::load_history(&selfedit::history_path());
        self.selfedit.panel = Some(Panel { input, history, _sub: sub });
        cx.notify();
    }

    fn close_selfedit_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 閉じ方（Esc・外側の押下・もう一度のショートカット・差分や会話へ移る）を問わず、入力を書きかけとして残す。
        // Esc のときだけ捨てる案は、うっかり閉じた長い依頼が消えるため採らない。送ったときは呼び出し側で消す。
        if let Some(panel) = self.selfedit.panel.take() {
            if let Err(e) = selfedit::save_draft(&selfedit::draft_path(), panel.input.read(cx).text()) {
                eprintln!("{e}");
            }
            self.refocus(window, cx);
            cx.notify();
        }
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
                if let Err(e) = selfedit::append_history(&selfedit::history_path(), Record::new(&job, &result, selfedit::now_secs())) {
                    app.show_toast(e, cx);
                }
                let title = if result.is_ok() { "Jarvis の改修が入りました" } else { "Jarvis の改修ができませんでした" };
                let body = match &result {
                    Ok((subject, _)) => format!("{subject}。席を外している間に新しい版へ入れ替えます"),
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
        let (worktree, session) = (job.worktree.clone(), job.session.clone());
        self.resume_selfedit(worktree, &session, window, cx);
    }

    // 会話の記録は作業場所ごとに残るため、作業場所で再開する。片付け済みなら開けない
    fn resume_selfedit(&mut self, worktree: std::path::PathBuf, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !worktree.is_dir() {
            return self.show_toast("この改修の作業場所は片付け済みのため、会話を開けません".into(), cx);
        }
        self.close_selfedit_panel(window, cx);
        self.run_in_new_terminal(worktree, format!("claude --resume {session}"), false, window, cx);
    }

    fn show_selfedit_diff(&mut self, commit: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_selfedit_panel(window, cx);
        self.run_in_new_terminal(selfedit::repo(), format!("git show --stat --patch {commit}"), false, window, cx);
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
                d.child(button("selfedit-restart", "今すぐ再起動", true).on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.relaunch_now(window, cx))))
            });
        Some(match result {
            Ok((subject, _)) => card(p.accent)
                .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("改修が入りました: {subject}")))
                .child(div().text_color(p.muted).child("席を外している間に、Jarvis が新しい版へ入れ替えます。すぐ使うときは今すぐ再起動してください。"))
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

    /// 依頼の入力と履歴のパネル。窓の上寄りの中央に出し、外側を押すと閉じる。
    pub(crate) fn render_selfedit_panel(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.selfedit.panel.as_ref()?;
        let small = |id: String, label: &'static str| {
            div().id(gpui::SharedString::from(id)).flex_none().px_2().py(px(2.0)).rounded_md().border_1().border_color(p.border).text_xs().hover(|s| s.bg(p.hover)).child(label)
        };
        let row = |mark: &'static str, mark_color, title: String, sub: String| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(p.border.opacity(0.5))
                .child(div().flex_none().w(px(16.0)).text_color(mark_color).child(mark))
                .child(div().flex_1().min_w_0().flex().flex_col().child(div().text_sm().truncate().child(title)).child(div().text_xs().text_color(p.muted).truncate().child(sub)))
        };
        let mut list = div().id("selfedit-history").flex().flex_col().max_h(px(360.0)).overflow_y_scroll();
        if let Some((job, step)) = &self.selfedit.running {
            list = list.child(row("…", p.accent, job.request.clone(), step.lock().unwrap().label().to_string()));
        }
        for request in &self.selfedit.queue {
            list = list.child(row("・", p.muted, request.clone(), "順番待ち".into()));
        }
        for (i, r) in panel.history.iter().rev().enumerate() {
            let when = selfedit::local_time(r.finished_at);
            let (mark, color, title, sub) = if r.ok {
                ("✓", p.accent, r.summary.clone(), format!("{when}　{}", r.request))
            } else {
                ("×", p.warning, r.request.clone(), format!("{when}　できなかった: {}", r.summary))
            };
            let (worktree, session, commit) = (r.worktree.clone(), r.session.clone(), r.commit.clone());
            list = list.child(
                row(mark, color, title, sub)
                    .when_some(commit, |d, commit| {
                        d.child(small(format!("selfedit-diff-{i}"), "差分").on_click(cx.listener(move |app, _: &ClickEvent, window, cx| app.show_selfedit_diff(commit.clone(), window, cx))))
                    })
                    .child(small(format!("selfedit-resume-{i}"), "会話を開く").on_click(cx.listener(move |app, _: &ClickEvent, window, cx| {
                        app.resume_selfedit(worktree.clone(), &session, window, cx)
                    }))),
            );
        }
        let empty = self.selfedit.running.is_none() && self.selfedit.queue.is_empty() && panel.history.is_empty();
        let card = div()
            .id("selfedit-panel")
            .occlude()
            .w(px(640.0))
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.solid_bg)
            .shadow_lg()
            .text_color(p.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(p.border)
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Jarvis に改修を頼む"))
                    .child(div().px_2().py_1().rounded_md().border_1().border_color(p.accent).bg(p.term_bg).text_sm().child(panel.input.clone()))
                    .child(div().text_xs().text_color(p.muted).child("Enter で頼む。裏で直して試験とビルドを通し、席を外している間に新しい版へ入れ替える")),
            )
            .child(div().px_3().pt_2().pb_1().text_xs().text_color(p.muted).child("これまでの改修"))
            .when(empty, |d| d.child(div().px_3().pb_3().text_sm().text_color(p.muted).child("まだ改修はありません")))
            .when(!empty, |d| d.child(list));
        Some(
            gpui::deferred(
                div()
                    .id("selfedit-panel-backdrop")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .flex()
                    .justify_center()
                    .items_start()
                    .pt(px(72.0))
                    .on_mouse_down(MouseButton::Left, cx.listener(|app, _, window, cx| app.close_selfedit_panel(window, cx)))
                    .child(card),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}
