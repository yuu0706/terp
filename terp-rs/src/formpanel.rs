// 右の面のフォーム。Jarvis のタスクから始めた会話の、回答を待っているフォームを出し、回答を書いて会話へ知らせる。
// フォームの形と保存は crate::forms が持ち、ここは画面と、会話への知らせの順番だけを持つ。
// 採らなかった案: 回答をすぐ端末へ打ち込む。AI が作業中に打つと、作業の途中に割り込む文になるため、手番が空くまで待つ。
use crate::agent::AgentState;
use crate::app::*;
use crate::forms::{self, Answer, Form, Question};
use crate::input::{InputEvent, TextInput};
use gpui::{AnyElement, ClickEvent, Context, Entity, FontWeight, SharedString, Subscription, Window, div, prelude::*, px};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// 会話へ打ち込むのを待っている1行。
struct Delivery {
    task: String,
    line: String,
    /// 打ち込んだら知らせ済みの印を付ける回答の連番
    seq: Option<u32>,
}

struct Draft {
    seq: u32,
    form: Form,
    /// 選ぶ問いで選んだ選択肢
    chosen: HashMap<String, Vec<String>>,
    /// 「自分の答えを書く」を選んだ問い
    other_on: HashSet<String>,
    others: HashMap<String, Entity<TextInput>>,
    texts: HashMap<String, Entity<TextInput>>,
    correction: Entity<TextInput>,
    /// 背景を聞く欄を開いている問いと、その入力欄
    btw: Option<(String, Entity<TextInput>)>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

#[derive(Default)]
pub struct FormState {
    drafts: HashMap<String, Draft>,
    deliveries: Vec<Delivery>,
    /// タスクごとの進め方。true がフォーム。引き継ぎ資料の mode を読んで持つ
    modes: HashMap<String, bool>,
    /// 知らせを出したフォームの連番
    notified: HashMap<String, u32>,
}

const ANSWER_NOTICE: &str = "フォームの回答を受け取りました: ";
const TO_PROMPT: &str = "進め方をプロンプトに切り替えました（タスク {task}）。以降の問いは会話の文で出してください。回答を待っているフォームがあれば form withdraw --task {task} で取り下げてください。";
const TO_FORM: &str = "進め方をフォームに切り替えました（タスク {task}）。Skill jarvis-form を読み、以降の問いはフォームで出してください。この会話に環境変数 JARVIS_TASK が無ければ、form の命令に --task {task} を付けてください。";

fn text_input(placeholder: &str, value: &str, rows: usize, cx: &mut Context<TerpApp>) -> Entity<TextInput> {
    let placeholder = placeholder.to_string();
    let value = value.to_string();
    cx.new(move |cx| {
        let mut i = TextInput::new(placeholder, cx);
        if rows > 1 {
            i.set_multiline(rows);
        }
        i.set_text(&value, cx);
        i
    })
}

/// 下書きから回答を組み立てる。足りない答えがあれば理由を返す。
fn build_answer(form: &Form, chosen: &HashMap<String, Vec<String>>, other_on: &HashSet<String>, other_text: &dyn Fn(&str) -> String, text: &dyn Fn(&str) -> String, correction: String) -> Result<Answer, String> {
    let mut answers = serde_json::Map::new();
    for q in &form.questions {
        let other = other_on.contains(&q.id).then(|| other_text(&q.id).trim().to_string());
        if other.as_deref() == Some("") {
            return Err(format!("「{}」の自分の答えを書いてください", q.label));
        }
        let picked = chosen.get(&q.id).cloned().unwrap_or_default();
        let value = match q.kind.as_str() {
            "single" | "yesno" => match (other, picked.first()) {
                (Some(o), _) => json!({ "other": o }),
                (None, Some(p)) => Value::String(p.clone()),
                (None, None) => return Err(format!("「{}」の答えを選んでください", q.label)),
            },
            "multi" => {
                let mut list: Vec<Value> = picked.into_iter().map(Value::String).collect();
                if let Some(o) = other {
                    list.push(json!({ "other": o }));
                }
                Value::Array(list)
            }
            _ => Value::String(text(&q.id)),
        };
        answers.insert(q.id.clone(), value);
    }
    Ok(Answer { answers: answers.into_iter().collect(), correction, ..Default::default() })
}

fn recommended_list(q: &Question) -> Vec<String> {
    match &q.recommended {
        Value::String(s) if !s.is_empty() => vec![s.clone()],
        Value::Array(list) => list.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    }
}

impl TerpApp {
    /// 表示中のタブが Jarvis のタスクの会話なら、そのタスクの番号と端末の番号。
    fn active_task(&self, cx: &gpui::App) -> Option<(String, u64)> {
        let id = self.active_id()?;
        let task = self.session(id)?.view.read(cx).jarvis_task.clone()?;
        Some((task, id))
    }

    fn task_session(&self, task: &str, cx: &gpui::App) -> Option<u64> {
        self.sessions.iter().find(|s| s.view.read(cx).jarvis_task.as_deref() == Some(task)).map(|s| s.id)
    }

    /// 1秒ごとの見回りから呼ぶ。届いたフォームの下書きを作り、手番の空いた会話へ知らせを打ち込む。
    pub(crate) fn poll_forms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.global::<crate::appearance::Appearance>().config.form_workflow {
            return;
        }
        let tasks: Vec<(String, u64)> = self.sessions.iter().filter_map(|s| s.view.read(cx).jarvis_task.clone().map(|t| (t, s.id))).collect();
        if self.poll_count % 5 == 0 && !tasks.is_empty() {
            self.refresh_form_modes(&tasks.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>());
        }
        let root = forms::root();
        for (task, session) in &tasks {
            match forms::pending(&root, task) {
                Some(entry) => {
                    if self.forms.drafts.get(task).map(|d| d.seq) != Some(entry.seq) {
                        let draft = self.new_draft(entry.seq, entry.form, window, cx);
                        self.forms.drafts.insert(task.clone(), draft);
                        cx.notify();
                    }
                    if self.forms.notified.get(task) != Some(&entry.seq) {
                        self.forms.notified.insert(task.clone(), entry.seq);
                        let seen = window.is_window_active() && self.is_visible(*session);
                        if !seen {
                            let title = self.forms.drafts.get(task).map(|d| d.form.title.clone()).unwrap_or_default();
                            if let Some(s) = self.session(*session) {
                                s.view.update(cx, |v, _| v.unread = true);
                            }
                            self.show_toast(format!("フォームが届きました: {title}"), cx);
                            show_notification(*session, "フォームが届きました".into(), title, cx);
                        }
                    }
                }
                None => {
                    if self.forms.drafts.remove(task).is_some() {
                        cx.notify();
                    }
                }
            }
        }
        // 知らせの打ち込み。手番が空くまで待つ。会話が無くなったものは捨てる（次に始めるとき AI が未読の回答を読む）
        let mut keep = Vec::new();
        for d in std::mem::take(&mut self.forms.deliveries) {
            let Some(id) = self.task_session(&d.task, cx) else { continue };
            let Some(view) = self.session(id).map(|s| s.view.clone()) else { continue };
            if view.read(cx).agent_state() == AgentState::Working || !view.read(cx).runs_claude() {
                keep.push(d);
                continue;
            }
            view.update(cx, |v, cx| v.submit_line(&d.line, cx));
            if let Some(seq) = d.seq {
                let _ = forms::mark_delivered(&root, &d.task, seq);
            }
        }
        self.forms.deliveries = keep;
    }

    fn refresh_form_modes(&mut self, tasks: &[String]) {
        let docs = crate::handoff::scan(&crate::handoff::root(), false);
        let all = self.board.service.tasks_in(&[crate::tasks::engine::ACTIVE, crate::tasks::engine::DONE_SUGGESTED, crate::tasks::engine::PROPOSED]);
        for id in tasks {
            let mode = all
                .iter()
                .find(|t| &t.id == id)
                .and_then(|t| crate::tasks::handoff_link::doc_for(t, &docs))
                .and_then(|f| f.doc.as_ref())
                .map(|d| d.mode != "prompt");
            if let Some(mode) = mode {
                self.forms.modes.insert(id.clone(), mode);
            }
        }
    }

    fn new_draft(&mut self, seq: u32, form: Form, window: &mut Window, cx: &mut Context<Self>) -> Draft {
        let mut chosen = HashMap::new();
        let mut others = HashMap::new();
        let mut texts = HashMap::new();
        for q in &form.questions {
            match q.kind.as_str() {
                "single" | "multi" | "yesno" => {
                    chosen.insert(q.id.clone(), recommended_list(q));
                    others.insert(q.id.clone(), text_input("自分の答え", "", 1, cx));
                }
                kind => {
                    let rows = if kind == "longtext" { 4 } else { 1 };
                    let placeholder = if kind == "repo" { "リポジトリ名" } else { "" };
                    texts.insert(q.id.clone(), text_input(placeholder, q.recommended.as_str().unwrap_or_default(), rows, cx));
                }
            }
        }
        let correction = text_input("方針の訂正や補足があれば書きます", "", 3, cx);
        let mut subs = Vec::new();
        for input in texts.values().chain(others.values()) {
            subs.push(cx.subscribe_in(input, window, |_, _, event, _, cx| {
                if let InputEvent::Changed = event {
                    cx.notify();
                }
            }));
        }
        // リポジトリのプルダウンに使う一覧を読んでおく
        if form.questions.iter().any(|q| q.kind == "repo") {
            let _ = self.repo_catalog(cx);
        }
        Draft { seq, form, chosen, other_on: HashSet::new(), others, texts, correction, btw: None, error: None, _subs: subs }
    }

    fn choose(&mut self, task: &str, qid: &str, option: Option<String>, multi: bool, cx: &mut Context<Self>) {
        let Some(d) = self.forms.drafts.get_mut(task) else { return };
        match option {
            None => {
                if !d.other_on.remove(qid) {
                    d.other_on.insert(qid.to_string());
                    if !multi {
                        d.chosen.insert(qid.to_string(), Vec::new());
                    }
                }
            }
            Some(o) => {
                let list = d.chosen.entry(qid.to_string()).or_default();
                if multi {
                    if let Some(i) = list.iter().position(|x| *x == o) {
                        list.remove(i);
                    } else {
                        list.push(o);
                    }
                } else {
                    *list = vec![o];
                    d.other_on.remove(qid);
                }
            }
        }
        d.error = None;
        cx.notify();
    }

    fn submit_form(&mut self, task: String, cx: &mut Context<Self>) {
        let Some(d) = self.forms.drafts.get(&task) else { return };
        let other_text = |id: &str| d.others.get(id).map(|i| i.read(cx).text().to_string()).unwrap_or_default();
        let text = |id: &str| d.texts.get(id).map(|i| i.read(cx).text().to_string()).unwrap_or_default();
        let correction = d.correction.read(cx).text().trim().to_string();
        let built = build_answer(&d.form, &d.chosen, &d.other_on, &other_text, &text, correction);
        let seq = d.seq;
        let result = built.and_then(|answer| forms::put_answer(&forms::root(), &task, seq, answer, &crate::handoff::now_stamp()));
        match result {
            Ok(path) => {
                self.forms.drafts.remove(&task);
                self.forms.deliveries.push(Delivery { task, line: format!("{ANSWER_NOTICE}{}", path.display()), seq: Some(seq) });
                self.show_toast("回答を送りました。AI の手番が空いたら会話に知らせます".into(), cx);
            }
            Err(e) => {
                if let Some(d) = self.forms.drafts.get_mut(&task) {
                    d.error = Some(e);
                }
            }
        }
        cx.notify();
    }

    fn open_btw(&mut self, task: &str, qid: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = text_input("この問いについて聞きたいこと", "", 1, cx);
        let (task_owned, qid_owned) = (task.to_string(), qid.to_string());
        let sub = cx.subscribe_in(&input, window, move |app, _, event, _, cx| match event {
            InputEvent::Submit { .. } => app.send_btw(&task_owned, &qid_owned, cx),
            InputEvent::Cancel => {
                if let Some(d) = app.forms.drafts.get_mut(&task_owned) {
                    d.btw = None;
                }
                cx.notify();
            }
            _ => {}
        });
        if let Some(d) = self.forms.drafts.get_mut(task) {
            d.btw = Some((qid.to_string(), input.clone()));
            d._subs.push(sub);
        }
        window.focus(&gpui::Focusable::focus_handle(input.read(cx), cx), cx);
        cx.notify();
    }

    /// 背景の質問を、その会話の端末に /btw で打ち込む。/btw は本題の作業を止めないため、手番を待たない。
    fn send_btw(&mut self, task: &str, qid: &str, cx: &mut Context<Self>) {
        let Some(d) = self.forms.drafts.get_mut(task) else { return };
        let Some((_, input)) = d.btw.take() else { return };
        let asked = input.read(cx).text().replace('\n', " ").trim().to_string();
        let label = d.form.questions.iter().find(|q| q.id == qid).map(|q| q.label.clone()).unwrap_or_default();
        let seq = d.seq;
        if asked.is_empty() {
            cx.notify();
            return;
        }
        let Some(view) = self.task_session(task, cx).and_then(|id| self.session(id)).map(|s| s.view.clone()) else {
            self.show_toast("このタスクの会話が見つからないため、送れませんでした".into(), cx);
            return;
        };
        view.update(cx, |v, cx| v.submit_line(&format!("/btw フォーム {seq:03} の問い「{label}」について: {asked}"), cx));
        self.show_toast("背景の質問を送りました。答えは端末の上に出ます".into(), cx);
        cx.notify();
    }

    fn toggle_form_mode(&mut self, task: String, cx: &mut Context<Self>) {
        let form = !self.forms.modes.get(&task).copied().unwrap_or(true);
        self.forms.modes.insert(task.clone(), form);
        let docs = crate::handoff::scan(&crate::handoff::root(), false);
        let all = self.board.service.tasks_in(&[crate::tasks::engine::ACTIVE, crate::tasks::engine::DONE_SUGGESTED, crate::tasks::engine::PROPOSED]);
        if let Some(found) = all.iter().find(|t| t.id == task).and_then(|t| crate::tasks::handoff_link::doc_for(t, &docs)) {
            crate::workstart::set_handoff_mode(&found.name, form);
        }
        let line = if form { TO_FORM } else { TO_PROMPT }.replace("{task}", &task);
        self.forms.deliveries.push(Delivery { task, line, seq: None });
        cx.notify();
    }

    /// 端末の右クリックのメニューに出す、進め方の切り替え。claude の会話にだけ出す。
    pub(crate) fn mode_menu_item(&self, id: u64, cx: &gpui::App) -> Option<crate::overlay::MenuItem> {
        if !cx.global::<crate::appearance::Appearance>().config.form_workflow {
            return None;
        }
        let view = self.session(id)?.view.read(cx);
        match view.jarvis_task.clone() {
            Some(task) => {
                let form = self.forms.modes.get(&task).copied().unwrap_or(true);
                let label = if form { "プロンプトで進める" } else { "フォームで進める" };
                Some(crate::overlay::MenuItem::new(label, crate::overlay::action(move |app, _, cx| app.toggle_form_mode(task.clone(), cx))))
            }
            None if view.runs_claude() => Some(crate::overlay::MenuItem::new(
                "フォームで進める…",
                crate::overlay::action(move |app, window, cx| {
                    app.work.assign = Some(id);
                    app.show_board(window, cx);
                    app.refresh_board(cx);
                }),
            )),
            None => None,
        }
    }

    /// 既にある会話をタスクに結び付け、フォームで進める指示を会話へ送る。
    pub(crate) fn link_session(&mut self, session: u64, task: crate::tasks::store::Task, _window: &mut Window, cx: &mut Context<Self>) {
        self.work.assign = None;
        if let Some(other) = self.task_session(&task.id, cx)
            && other != session
        {
            self.show_toast(format!("「{}」は別の会話で進めています。その会話で切り替えてください", task.title), cx);
            cx.notify();
            return;
        }
        let Some(task) = self.approve_if_proposed(task, cx) else { return };
        let Some(s) = self.session(session) else { return };
        let (view, workspace) = (s.view.clone(), s.workspace.clone());
        let place = view.read(cx).cwd();
        view.update(cx, |v, _| {
            v.jarvis_task = Some(task.id.clone());
            v.save_meta(&workspace);
        });
        let docs = crate::handoff::scan(&crate::handoff::root(), false);
        let handoff = crate::tasks::handoff_link::doc_for(&task, &docs).map(|f| f.name.clone());
        if let Some(name) = &handoff {
            crate::workstart::set_handoff_mode(name, true);
        }
        self.forms.modes.insert(task.id.clone(), true);
        let info = crate::workstart::StartInfo { task: &task, handoff, place, reasons: Vec::new(), extras: Vec::new(), form: true };
        let line = crate::workstart::start_prompt(&info, &crate::prompts::system("work-link-form", crate::workstart::LINK_FORM_PROMPT));
        self.forms.deliveries.push(Delivery { task: task.id.clone(), line, seq: None });
        self.show_toast(format!("「{}」に結び付けました。AI の手番が空いたらフォームで進める指示を送ります", task.title), cx);
        cx.notify();
    }

    pub(crate) fn render_form_panel(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !cx.global::<crate::appearance::Appearance>().config.form_workflow {
            return None;
        }
        let (task, session) = self.active_task(cx)?;
        let form_mode = self.forms.modes.get(&task).copied().unwrap_or(true);
        let t = task.clone();
        let toggle = div()
            .id("form-mode")
            .px_2()
            .py(px(2.0))
            .rounded_md()
            .text_xs()
            .border_1()
            .border_color(p.border)
            .hover(|s| s.bg(p.hover))
            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.toggle_form_mode(t.clone(), cx)))
            .child(if form_mode { "プロンプトで進める" } else { "フォームで進める" });
        let frame = |width: f32| {
            div().w(px(width)).flex_none().h_full().flex().flex_col().bg(p.bg).border_l_1().border_color(p.border).text_sm().text_color(p.text)
        };
        if !form_mode {
            return Some(
                frame(220.0)
                    .child(div().flex().flex_row().items_center().gap_2().h(px(38.0)).px_2().border_b_1().border_color(p.border).child(div().flex_1().child("プロンプトで進行中")).child(toggle))
                    .into_any_element(),
            );
        }
        let Some(d) = self.forms.drafts.get(&task) else {
            let working = self.session(session).is_some_and(|s| s.view.read(cx).agent_state() == AgentState::Working);
            let waiting = self.forms.deliveries.iter().any(|x| x.task == task);
            let message = if waiting {
                "回答を送りました。AI の手番が空いたら会話に知らせます"
            } else if working {
                "AI が調べています。フォームが届くとここに出ます"
            } else {
                "回答を待っているフォームはありません。AI がフォームを出すとここに出ます"
            };
            return Some(
                frame(380.0)
                    .child(div().flex().flex_row().items_center().gap_2().h(px(38.0)).px_2().border_b_1().border_color(p.border).child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("フォーム")).child(toggle))
                    .child(div().p_3().text_color(p.muted).child(message))
                    .into_any_element(),
            );
        };
        let t = task.clone();
        let head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(38.0))
            .px_2()
            .border_b_1()
            .border_color(p.border)
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD).child(format!("{:03} {}", d.seq, d.form.title)))
            .child(toggle)
            .child(
                div()
                    .id("form-submit")
                    .px_3()
                    .py(px(2.0))
                    .rounded_md()
                    .bg(p.accent)
                    .text_color(p.on_accent)
                    .hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.submit_form(t.clone(), cx)))
                    .child("提出する"),
            );
        let mut body = div()
            .id("form-body")
            .flex()
            .flex_col()
            .gap_4()
            .p_3()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(div().flex().flex_col().gap_1().child(div().font_weight(FontWeight::SEMIBOLD).child("調べたこと")).child(div().child(d.form.summary.clone())));
        for (qi, q) in d.form.questions.iter().enumerate() {
            body = body.child(self.render_question(&task, d, qi, q, p, cx));
        }
        body = body
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("訂正・補足（任意）"))
                    .child(div().px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).child(d.correction.clone())),
            )
            .children(d.error.clone().map(|e| div().text_color(p.warning).child(e)));
        Some(frame(400.0).child(head).child(body).into_any_element())
    }

    fn render_question(&self, task: &str, d: &Draft, qi: usize, q: &Question, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut block = div().flex().flex_col().gap_1();
        let (t, id) = (task.to_string(), q.id.clone());
        block = block.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap_2()
                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(q.label.clone()))
                .child(
                    div()
                        .id(("form-btw", qi))
                        .flex_none()
                        .text_xs()
                        .px_1()
                        .rounded_sm()
                        .text_color(p.muted)
                        .hover(|s| s.bg(p.hover).text_color(p.text))
                        .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| app.open_btw(&t, &id, window, cx)))
                        .child("背景を聞く"),
                ),
        );
        let multi = q.kind == "multi";
        let options: Vec<String> = match q.kind.as_str() {
            "yesno" => vec![forms::YES.into(), forms::NO.into()],
            "single" | "multi" => q.options.clone(),
            _ => Vec::new(),
        };
        if !options.is_empty() {
            let picked = d.chosen.get(&q.id).cloned().unwrap_or_default();
            for (oi, option) in options.iter().enumerate() {
                let on = picked.contains(option);
                let mark = match (multi, on) {
                    (true, true) => "☑",
                    (true, false) => "☐",
                    (false, true) => "●",
                    (false, false) => "○",
                };
                let (t, id, o) = (task.to_string(), q.id.clone(), option.clone());
                block = block.child(
                    div()
                        .id(SharedString::from(format!("form-opt-{qi}-{oi}")))
                        .flex()
                        .flex_row()
                        .gap_2()
                        .px_2()
                        .py(px(3.0))
                        .rounded_md()
                        .when(on, |d| d.bg(p.accent_fill))
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.choose(&t, &id, Some(o.clone()), multi, cx)))
                        .child(div().w(px(14.0)).flex_none().child(mark))
                        .child(div().flex_1().child(option.clone())),
                );
            }
            let other_on = d.other_on.contains(&q.id);
            let (t, id) = (task.to_string(), q.id.clone());
            block = block.child(
                div()
                    .id(("form-other", qi))
                    .flex()
                    .flex_row()
                    .gap_2()
                    .px_2()
                    .py(px(3.0))
                    .rounded_md()
                    .when(other_on, |d| d.bg(p.accent_fill))
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.choose(&t, &id, None, multi, cx)))
                    .child(div().w(px(14.0)).flex_none().child(match (multi, other_on) {
                        (true, true) => "☑",
                        (true, false) => "☐",
                        (false, true) => "●",
                        (false, false) => "○",
                    }))
                    .child("自分の答えを書く"),
            );
            if other_on && let Some(input) = d.others.get(&q.id) {
                block = block.child(div().ml(px(22.0)).px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).child(input.clone()));
            }
        } else if let Some(input) = d.texts.get(&q.id) {
            block = block.child(div().px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).child(input.clone()));
            if q.kind == "repo" {
                let typed = input.read(cx).text().trim().to_lowercase();
                let catalog = self.work_catalog();
                let exact = catalog.iter().any(|r| r.to_lowercase() == typed);
                if !exact {
                    let matches: Vec<String> = catalog.into_iter().filter(|r| typed.is_empty() || r.to_lowercase().contains(&typed)).take(8).collect();
                    for (ri, name) in matches.into_iter().enumerate() {
                        let input = input.clone();
                        let value = name.clone();
                        block = block.child(
                            div()
                                .id(SharedString::from(format!("form-repo-{qi}-{ri}")))
                                .px_2()
                                .py(px(2.0))
                                .rounded_md()
                                .text_color(p.muted)
                                .hover(|s| s.bg(p.hover).text_color(p.text))
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    input.update(cx, |i, cx| i.set_text(&value, cx));
                                    cx.notify();
                                }))
                                .child(name),
                        );
                    }
                    if !typed.is_empty() {
                        block = block.child(div().text_xs().text_color(p.muted).child("一覧に無い名前は、そのまま答えとして送ります"));
                    }
                }
            }
        }
        let recommended = forms::answer_text(&q.recommended);
        block = block.child(div().text_xs().text_color(p.muted).child(if recommended.is_empty() { format!("理由: {}", q.reason) } else { format!("推し: {recommended}　{}", q.reason) }));
        for (ei, e) in q.evidence.iter().enumerate() {
            let url = e.clone();
            let link = url.starts_with("http://") || url.starts_with("https://");
            block = block.child(
                div()
                    .id(SharedString::from(format!("form-ev-{qi}-{ei}")))
                    .text_xs()
                    .text_color(if link { p.accent } else { p.muted })
                    .when(link, |d| d.hover(|s| s.underline()).on_click(move |_, _, cx| cx.open_url(&url)))
                    .child(format!("根拠: {e}")),
            );
        }
        if let Some((qid, input)) = &d.btw
            && qid == &q.id
        {
            block = block.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(p.muted).child("Enter で /btw として会話に送ります。本題の作業は止まりません"))
                    .child(div().px_2().py_1().rounded_md().border_1().border_color(p.accent).bg(p.term_bg).child(input.clone())),
            );
        }
        block.into_any_element()
    }

    fn work_catalog(&self) -> Vec<String> {
        self.work.catalog_names()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        serde_json::from_value(json!({"title": "t", "kind": "decide", "summary": "s", "questions": [
            {"id": "a", "type": "single", "label": "直し方", "options": ["A", "B"], "recommended": "A", "reason": "r"},
            {"id": "b", "type": "multi", "label": "画面", "options": ["一覧", "詳細"], "recommended": ["一覧"], "reason": "r"},
            {"id": "c", "type": "repo", "label": "基点", "recommended": "sample-api", "reason": "r"}
        ]}))
        .unwrap()
    }

    #[test]
    fn 下書きから回答を組み立て_自分の答えは選択肢の代わりになる() {
        let f = form();
        let chosen: HashMap<String, Vec<String>> = [("a".into(), vec!["B".into()]), ("b".into(), vec!["詳細".into()])].into_iter().collect();
        let other_on: HashSet<String> = ["b".to_string()].into_iter().collect();
        let other = |id: &str| if id == "b" { "設定".to_string() } else { String::new() };
        let text = |_: &str| "sample-web".to_string();
        let a = build_answer(&f, &chosen, &other_on, &other, &text, "補足".into()).unwrap();
        assert_eq!(a.answers["a"], json!("B"));
        assert_eq!(a.answers["b"], json!(["詳細", {"other": "設定"}]));
        assert_eq!(a.answers["c"], json!("sample-web"));
        assert_eq!(a.correction, "補足");
    }

    #[test]
    fn 選んでいない問いと空の自分の答えは提出させない() {
        let f = form();
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let empty = |_: &str| String::new();
        assert!(build_answer(&f, &none, &HashSet::new(), &empty, &empty, String::new()).unwrap_err().contains("直し方"));
        let on: HashSet<String> = ["a".to_string()].into_iter().collect();
        assert!(build_answer(&f, &none, &on, &empty, &empty, String::new()).unwrap_err().contains("自分の答え"));
    }
}
