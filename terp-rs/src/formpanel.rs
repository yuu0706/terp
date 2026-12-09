// 会話の端末の上に重ねるフォーム。Jarvis のタスクから始めた会話の、回答を待っているフォームを出し、回答を書いて会話へ知らせる。
// フォームの形と保存は crate::forms が持ち、ここは画面と、会話への知らせの順番だけを持つ。
// 採らなかった案: 回答をすぐ端末へ打ち込む。AI が作業中に打つと、作業の途中に割り込む文になるため、手番が空くまで待つ。
// 採らなかった案: 窓の右端の列に出す。選んでいる端末が会話でないと消え、会話と離れた所に出るため、会話の端末の枠の中に重ねる。
use crate::agent::AgentState;
use crate::app::*;
use crate::forms::{self, Answer, Form, Question};
use crate::input::{InputEvent, TextInput};
use gpui::{AnyElement, ClickEvent, Context, Entity, FontWeight, SharedString, Subscription, WeakEntity, Window, div, prelude::*, px};
use std::cell::Cell;
use std::rc::Rc;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

gpui::actions!(form_card, [CardUp, CardDown, CardEnter, CardSpace, CardTab, CardBackTab, CardEscape, CardCopy]);

/// 札にフォーカスがある間のキー。札は会話の読み物（FileEditor）の中にあり、読み物の割り当て（↑↓・Enter・Tab）は
/// キーを押した時の on_key_down より先に効くため、札の文脈の割り当てとして、読み物より深い所で受ける
pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    let c = Some("FormCard");
    vec![
        gpui::KeyBinding::new("up", CardUp, c),
        gpui::KeyBinding::new("down", CardDown, c),
        gpui::KeyBinding::new("enter", CardEnter, c),
        gpui::KeyBinding::new("space", CardSpace, c),
        gpui::KeyBinding::new("tab", CardTab, c),
        gpui::KeyBinding::new("shift-tab", CardBackTab, c),
        gpui::KeyBinding::new("escape", CardEscape, c),
        gpui::KeyBinding::new("cmd-c", CardCopy, c),
    ]
}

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
    /// ↑↓ で動かす札の位置（nav_items の番号）
    cursor: usize,
    /// 札の文の選択（札の文をつないだ文の中の位置）と、引いている途中か
    sel: Option<(usize, usize)>,
    selecting: bool,
    /// 最後に描いた札の文をつないだもの（⌘C で写す元）
    sel_text: std::cell::RefCell<String>,
    _subs: Vec<Subscription>,
}

/// ↑↓ で動かせる札の行。選択肢・自分の答えを書く・提出する
#[derive(Clone, Debug, PartialEq)]
enum Nav {
    Choice(usize, String),
    Other(usize),
    Submit,
}

/// 次の問いの頭の行。最後の問いからは提出するの行、提出するの行からは最初の問いへ。
fn next_question(items: &[Nav], at: usize) -> usize {
    match &items[at] {
        Nav::Choice(qi, _) | Nav::Other(qi) => items.iter().position(|n| matches!(n, Nav::Choice(i, _) | Nav::Other(i) if i > qi) || *n == Nav::Submit).unwrap_or(at),
        Nav::Submit => 0,
    }
}

/// 前の問いの頭の行。問いの途中なら、その問いの頭へ。提出するの行からは最後の問いへ。
fn previous_question(items: &[Nav], at: usize) -> usize {
    let question = |n: &Nav| match n {
        Nav::Choice(i, _) | Nav::Other(i) => Some(*i),
        Nav::Submit => None,
    };
    let head = |qi: usize| items.iter().position(|n| question(n) == Some(qi)).unwrap_or(0);
    match question(&items[at]) {
        Some(qi) if head(qi) < at => head(qi),
        Some(qi) => items[..at].iter().rev().find_map(question).filter(|p| *p < qi).map(head).unwrap_or(at),
        None => items[..at].iter().rev().find_map(question).map(head).unwrap_or(at),
    }
}

fn nav_items(form: &Form) -> Vec<Nav> {
    let mut out = Vec::new();
    for (qi, q) in form.questions.iter().enumerate() {
        let options: Vec<String> = match q.kind.as_str() {
            "yesno" => forms::yesno_options(q),
            "single" | "multi" => q.options.clone(),
            _ => continue,
        };
        out.extend(options.into_iter().map(|o| Nav::Choice(qi, o)));
        if q.kind != "yesno" {
            out.push(Nav::Other(qi));
        }
    }
    out.push(Nav::Submit);
    out
}

#[derive(Default)]
pub struct FormState {
    drafts: HashMap<String, Draft>,
    deliveries: Vec<Delivery>,
    /// タスクごとの進め方。true がフォーム。引き継ぎ資料の mode を読んで持つ
    modes: HashMap<String, bool>,
    /// 知らせを出したフォームの連番
    notified: HashMap<String, u32>,
    /// 利用者が畳んだフォームの連番。次の連番が届くと、また開いて出す
    closed: HashMap<String, u32>,
    /// 会話ごとの札（端末の番号から）
    pub(crate) cards: HashMap<u64, Entity<FormCard>>,
}

use crate::forms::ANSWER_NOTICE;
const TO_PROMPT: &str = "進め方をプロンプトに切り替えました（タスク {task}）。以降の問いは会話の文で出してください。回答を待っているフォームがあれば form withdraw --task {task} で取り下げてください。";
const TO_FORM: &str = "進め方をフォームに切り替えました（タスク {task}）。Skill jarvis-form を読み、以降は方針の採否と、取り返しのつかない操作の確認をフォームで出してください。この会話に環境変数 JARVIS_TASK が無ければ、form の命令に --task {task} を付けてください。";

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

/// 会話の画面の入力欄の上に置く回答の札。中身は TerpApp のフォームの下書きから描く。
pub struct FormCard {
    app: WeakEntity<TerpApp>,
    session: u64,
    /// 札の中で押したか。会話の画面が、指を離したときに入力欄へ入力を移すのを止める
    pressed: Rc<Cell<bool>>,
    /// 回答を待っているフォームの連番。読み物は、この連番のフォームの塊を札に差し替える
    pub(crate) pending: Rc<Cell<Option<u32>>>,
    /// 札を差し込んでいる読み物。札が変わったら描き直させる（読み物は変わったときだけ描き直すため）
    editor: WeakEntity<crate::editor::FileEditor>,
    pub(crate) focus: gpui::FocusHandle,
    signature: u64,
    _subs: Vec<Subscription>,
}

impl FormCard {
    pub fn new(app: &Entity<TerpApp>, session: u64, pressed: Rc<Cell<bool>>, editor: &Entity<crate::editor::FileEditor>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let pending: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));
        // TerpApp は端末の出力のたびに描き直すため、札に関わる所が変わったときだけ描き直す
        let observe = cx.observe(app, move |card: &mut FormCard, app, cx| card.refresh(&app, cx));
        // 札にフォーカスがあるかで枠の色を変えるため、出入りのたびに描き直す
        let on_focus = cx.on_focus(&focus, window, |card: &mut FormCard, _, cx| card.redraw(cx));
        let on_blur = cx.on_blur(&focus, window, |card: &mut FormCard, _, cx| card.redraw(cx));
        // ここで TerpApp を読まない。札は TerpApp の更新の途中（会話を作る所）で作るため、読むと二重の貸し出しで落ちる。
        // 最初の連番は作った側が入れ、その後は observe で読む
        Self { app: app.downgrade(), session, pressed, pending, editor: editor.downgrade(), focus, signature: 0, _subs: vec![observe, on_focus, on_blur] }
    }

    fn refresh(&mut self, app: &Entity<TerpApp>, cx: &mut Context<Self>) {
        let a = app.read(cx);
        let signature = a.form_signature(self.session, cx);
        self.pending.set(a.pending_card_seq(self.session, cx));
        if signature != self.signature {
            self.signature = signature;
            self.redraw(cx);
        }
    }

    fn redraw(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if let Some(editor) = self.editor.upgrade() {
            editor.update(cx, |_, cx| cx.notify());
        }
    }

    /// 札そのものにフォーカスがある間のキー。None は Esc（会話の入力欄へ戻る）
    fn key(&mut self, key: Option<crate::conversation::FormKey>, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session;
        let _ = self.app.update(cx, |a, cx| match key {
            Some(key) => a.form_key(session, key, window, cx),
            None => a.focus_conversation(session, window, cx),
        });
    }
}

impl gpui::Render for FormCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(app) = self.app.upgrade() else { return div().into_any_element() };
        let focused = self.focus.is_focused(window);
        let card = app.read(cx).render_form_card(self.session, &self.app, &self.pressed, &self.focus, focused, cx);
        match card {
            Some(card) => {
                use crate::conversation::FormKey as K;
                div()
                    .key_context("FormCard")
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|c, _: &CardUp, w, cx| c.key(Some(K::Up), w, cx)))
                    .on_action(cx.listener(|c, _: &CardDown, w, cx| c.key(Some(K::Down), w, cx)))
                    .on_action(cx.listener(|c, _: &CardEnter, w, cx| c.key(Some(K::Enter), w, cx)))
                    .on_action(cx.listener(|c, _: &CardSpace, w, cx| c.key(Some(K::Space), w, cx)))
                    .on_action(cx.listener(|c, _: &CardTab, w, cx| c.key(Some(K::Tab), w, cx)))
                    .on_action(cx.listener(|c, _: &CardBackTab, w, cx| c.key(Some(K::BackTab), w, cx)))
                    .on_action(cx.listener(|c, _: &CardEscape, w, cx| c.key(None, w, cx)))
                    .on_action(cx.listener(|c, _: &CardCopy, _, cx| {
                        let session = c.session;
                        let text = c.app.upgrade().and_then(|a| a.read(cx).card_selection(session, cx));
                        if let Some(text) = text.filter(|t| !t.is_empty()) {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        }
                    }))
                    .child(card)
                    .into_any_element()
            }
            None => div().into_any_element(),
        }
    }
}

impl TerpApp {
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
        // AI からの頼み（件名・完了の候補）を当てる
        for (task, _) in &tasks {
            if let Some(req) = forms::take_task_request(&root, task)
                && self.board.service.apply_request(task, req.title.as_deref(), req.done)
            {
                cx.notify();
            }
        }
        for (task, session) in &tasks {
            match forms::pending(&root, task) {
                Some(entry) => {
                    if self.forms.drafts.get(task).map(|d| d.seq) != Some(entry.seq) {
                        let draft = self.new_draft(entry.seq, entry.form, window, cx);
                        self.forms.drafts.insert(task.clone(), draft);
                        // 会話の入力欄が空のまま入力を持っていれば、届いた札へ移してキーで答えられるようにする。
                        // 文を打っている途中や、別の枠にいるときは移さない
                        let idle = self.conversations.get(session).is_some_and(|(c, _)| c.read(cx).input_idle(window, cx));
                        if idle && self.forms.modes.get(task).copied().unwrap_or(true) {
                            self.focus_card(*session, window, cx);
                        }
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
        self.deliver_notices(cx);
    }

    // 知らせの打ち込み。手番が空くまで待つ。会話が無くなったものは捨てる（次に始めるとき AI が未読の回答を読む）
    fn deliver_notices(&mut self, cx: &mut Context<Self>) {
        let root = forms::root();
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
        // 札の中の入力欄から、キーで札の操作へ戻れるようにする。戻らないと、↑↓ がその欄に留まり札が動かなくなる
        let single: Vec<&Entity<TextInput>> = others.values().chain(form.questions.iter().filter(|q| q.kind != "longtext").filter_map(|q| texts.get(&q.id))).collect();
        for input in texts.values().chain(others.values()).chain(std::iter::once(&correction)) {
            let task = form.task.clone();
            let one_line = single.iter().any(|s| s.entity_id() == input.entity_id());
            subs.push(cx.subscribe_in(input, window, move |app, _, event, window, cx| {
                use crate::conversation::FormKey;
                let back = match event {
                    InputEvent::Changed => {
                        cx.notify();
                        return;
                    }
                    InputEvent::Cancel => None,
                    InputEvent::Tab { back: false } => Some(FormKey::Tab),
                    InputEvent::Submit { .. } if one_line => Some(FormKey::Tab),
                    InputEvent::Up if one_line => Some(FormKey::Up),
                    InputEvent::Down if one_line => Some(FormKey::Down),
                    _ => return,
                };
                app.leave_card_input(&task, back, window, cx);
            }));
        }
        // リポジトリのプルダウンに使う一覧を読んでおく
        if form.questions.iter().any(|q| q.kind == "repo") {
            let _ = self.repo_catalog(cx);
        }
        Draft { seq, form, chosen, other_on: HashSet::new(), others, texts, correction, btw: None, error: None, cursor: 0, sel: None, selecting: false, sel_text: Default::default(), _subs: subs }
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
                // 読み物のフォームに、すぐ答えの印を付ける
                if let Some(id) = self.task_session(&task, cx)
                    && let Some((conv, _)) = self.conversations.get(&id)
                {
                    conv.update(cx, |c, _| c.reload());
                }
                self.forms.deliveries.push(Delivery { task, line: format!("{ANSWER_NOTICE}{}", path.display()), seq: Some(seq) });
                // 手番が空いていれば、1秒ごとの見回りを待たずに知らせる
                self.deliver_notices(cx);
                if !self.forms.deliveries.is_empty() {
                    self.show_toast("回答を送りました。AI の手番が空いたら会話に知らせます".into(), cx);
                }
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

    /// タスクの無い新しい claude の会話の最初の依頼。タスクを作って会話を結び付け、依頼にフォームで進める指示を添えて送る。
    /// タスクを作れなければ、依頼をそのまま送る（依頼を落とさない）
    pub(crate) fn start_auto_form(&mut self, session: u64, request: &str, cx: &mut Context<Self>) {
        let Some(s) = self.session(session) else { return };
        let (view, workspace) = (s.view.clone(), s.workspace.clone());
        let place = view.read(cx).cwd();
        let title: String = request.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("会話の依頼").chars().take(40).collect();
        let task = match self.board.service.add_session_task(&title, &place.display().to_string()) {
            Ok(task) => task,
            Err(e) => {
                view.update(cx, |v, cx| v.submit_line(request, cx));
                self.show_toast(format!("タスクを作れないため、プロンプトで進めます: {e:?}"), cx);
                return;
            }
        };
        view.update(cx, |v, _| {
            v.jarvis_task = Some(task.id.clone());
            v.save_meta(&workspace);
        });
        self.forms.modes.insert(task.id.clone(), true);
        let number = crate::tasks::handoff_link::number(&task).map(|n| n.to_string()).unwrap_or_else(|| task.id.clone());
        let template = crate::prompts::system("work-auto-form", crate::workstart::AUTO_FORM_PROMPT);
        let line = crate::workstart::auto_form_prompt(&template, &task.id, &number, &place, request);
        view.update(cx, |v, cx| v.submit_line(&line, cx));
        self.show_toast(format!("タスク {} を作り、フォームで進めます", task.id), cx);
        cx.notify();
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

    pub(crate) fn close_form(&mut self, task: String, seq: u32, cx: &mut Context<Self>) {
        self.forms.closed.insert(task, seq);
        cx.notify();
    }

    pub(crate) fn reopen_form(&mut self, task: &str, cx: &mut Context<Self>) {
        self.forms.closed.remove(task);
        cx.notify();
    }

    /// 札で選んでいる文。
    fn card_selection(&self, session: u64, cx: &gpui::App) -> Option<String> {
        let task = self.session(session)?.view.read(cx).jarvis_task.clone()?;
        let d = self.forms.drafts.get(&task)?;
        let (a, b) = d.sel?;
        let text = d.sel_text.borrow();
        text.get(a.min(b)..a.max(b).min(text.len())).map(str::to_string)
    }

    /// 札の文の選択を変える。
    fn set_card_selection(&mut self, task: &str, sel: Option<(usize, usize)>, selecting: bool, cx: &mut Context<Self>) {
        if let Some(d) = self.forms.drafts.get_mut(task) {
            d.sel = sel;
            d.selecting = selecting;
            cx.notify();
        }
    }

    /// 回答を待っているフォームの連番（フォームで進めていて、下書きがあるとき）。
    pub(crate) fn pending_card_seq(&self, session: u64, cx: &gpui::App) -> Option<u32> {
        if !cx.global::<crate::appearance::Appearance>().config.form_workflow {
            return None;
        }
        let task = self.session(session)?.view.read(cx).jarvis_task.clone()?;
        if !self.forms.modes.get(&task).copied().unwrap_or(true) {
            return None;
        }
        self.forms.drafts.get(&task).map(|d| d.seq)
    }

    /// 会話の入力欄へ入力を移す。
    pub(crate) fn focus_conversation(&mut self, session: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((conv, _)) = self.conversations.get(&session) {
            conv.clone().update(cx, |v, cx| v.focus(window, cx));
        }
    }

    /// 札そのものへ入力を移す。
    fn focus_card(&mut self, session: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(card) = self.forms.cards.get(&session) {
            let handle = card.read(cx).focus.clone();
            window.focus(&handle, cx);
        }
    }

    /// 札を押したとき、札の会話の枠とタブを選ぶ。
    fn select_from_card(&mut self, session: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_id() != Some(session) {
            self.select(session, window, cx);
        }
    }

    /// 札の中の書く欄から、札そのものへ入力を戻し、続けて札のキーの操作をする。
    fn leave_card_input(&mut self, task: &str, key: Option<crate::conversation::FormKey>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.task_session(task, cx) else { return };
        self.focus_card(session, window, cx);
        if let Some(key) = key {
            self.form_key(session, key, window, cx);
        }
    }

    /// 札にフォーカスがある間の ↑↓・Enter・Space・Tab・⇧Tab。↑↓ で札の行を動かし、Enter で選ぶ。
    /// 1つ選ぶ問いは、選んだら次の問いの頭へ進む。提出するの行で Enter を押すと提出する
    pub(crate) fn form_key(&mut self, session: u64, key: crate::conversation::FormKey, window: &mut Window, cx: &mut Context<Self>) {
        use crate::conversation::FormKey;
        let Some(task) = self.session(session).and_then(|s| s.view.read(cx).jarvis_task.clone()) else { return };
        let Some(d) = self.forms.drafts.get_mut(&task) else { return };
        let items = nav_items(&d.form);
        let at = d.cursor.min(items.len() - 1);
        match key {
            FormKey::Up => d.cursor = at.saturating_sub(1),
            FormKey::Down => d.cursor = (at + 1).min(items.len() - 1),
            FormKey::Tab => d.cursor = next_question(&items, at),
            FormKey::BackTab => d.cursor = previous_question(&items, at),
            FormKey::Space | FormKey::Enter => match items[at].clone() {
                Nav::Choice(qi, option) => {
                    let q = &d.form.questions[qi];
                    let (qid, multi) = (q.id.clone(), q.kind == "multi");
                    if !multi && key == FormKey::Enter {
                        d.cursor = next_question(&items, at);
                    }
                    self.choose(&task, &qid, Some(option), multi, cx);
                }
                Nav::Other(qi) => {
                    let q = &d.form.questions[qi];
                    let (qid, multi) = (q.id.clone(), q.kind == "multi");
                    self.choose(&task, &qid, None, multi, cx);
                    // 自分の答えを書く欄を開いたら、その欄へ入力を移して打てるようにする
                    if let Some(input) = self.forms.drafts.get(&task).filter(|d| d.other_on.contains(&qid)).and_then(|d| d.others.get(&qid)).cloned() {
                        window.focus(&gpui::Focusable::focus_handle(input.read(cx), cx), cx);
                    }
                }
                Nav::Submit if key == FormKey::Enter => {
                    self.submit_form(task, cx);
                    // 札が消えると入力の行き先が無くなるため、会話の入力欄へ戻す
                    self.focus_conversation(session, window, cx);
                }
                Nav::Submit => {}
            },
        }
        cx.notify();
    }

    /// 札の描き直しが要るかを見るための印。下書きの選んだ答え・開閉・進め方が変わると変わる。
    /// 入力欄の文は入力欄が自分で描き直すため含めない
    fn form_signature(&self, session: u64, cx: &gpui::App) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        cx.global::<crate::appearance::Appearance>().config.form_workflow.hash(&mut h);
        let task = self.session(session).and_then(|s| s.view.read(cx).jarvis_task.clone());
        task.hash(&mut h);
        if let Some(task) = &task {
            self.forms.modes.get(task).hash(&mut h);
            self.forms.closed.get(task).hash(&mut h);
            if let Some(d) = self.forms.drafts.get(task) {
                d.seq.hash(&mut h);
                let mut chosen: Vec<_> = d.chosen.iter().collect();
                chosen.sort();
                chosen.hash(&mut h);
                let mut other: Vec<_> = d.other_on.iter().collect();
                other.sort();
                other.hash(&mut h);
                d.btw.as_ref().map(|(q, _)| q).hash(&mut h);
                d.error.hash(&mut h);
                d.cursor.hash(&mut h);
                d.sel.hash(&mut h);
                // リポジトリの問いの候補は、打った文で絞るため、その文も見る
                for q in d.form.questions.iter().filter(|q| q.kind == "repo") {
                    d.texts.get(&q.id).map(|i| i.read(cx).text().to_string()).hash(&mut h);
                }
            }
        }
        h.finish()
    }

    /// 読み物の中の、回答を待っているフォームの塊に差し替えて出す札。題・調べたこと・根拠もここに出す
    fn render_form_card(&self, session: u64, app: &WeakEntity<TerpApp>, pressed: &Rc<Cell<bool>>, focus: &gpui::FocusHandle, focused: bool, cx: &gpui::App) -> Option<AnyElement> {
        if !cx.global::<crate::appearance::Appearance>().config.form_workflow {
            return None;
        }
        let task = self.session(session)?.view.read(cx).jarvis_task.clone()?;
        if !self.forms.modes.get(&task).copied().unwrap_or(true) {
            return None;
        }
        let d = self.forms.drafts.get(&task)?;
        let p = crate::app::palette(cx);
        let appearance = cx.global::<crate::appearance::Appearance>();
        // 字は会話の文と同じ大きさにする（会話の文は端末の文字の大きさ）
        let base = f32::from(appearance.font_size);
        let sel = SelCtx {
            task: task.clone(),
            app: app.clone(),
            acc: Default::default(),
            sel: d.sel.map(|(a, b)| a.min(b)..a.max(b)).filter(|r| !r.is_empty()),
            color: gpui::Hsla { a: 0.35, ..p.accent },
            bold: crate::appearance::hsla(appearance.theme.palette[3], 1.0),
        };
        let act = |f: Rc<dyn Fn(&mut TerpApp, &mut Window, &mut Context<TerpApp>)>| {
            let app = app.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut gpui::App| {
                let f = f.clone();
                let _ = app.update(cx, |a, cx| f(a, window, cx));
            }
        };
        let small = |id: SharedString, label: &str| {
            div().id(id).flex_none().px_2().py(px(1.0)).rounded_md().border_1().border_color(p.border).text_xs().text_color(p.text).hover(|s| s.bg(p.hover)).child(label.to_string())
        };
        let flag = pressed.clone();
        let owner = app.clone();
        let card_focus = focus.clone();
        let frame = div()
            .id(("form-card", session))
            .w_full()
            .flex()
            .flex_col()
            .rounded_xl()
            .border_1()
            .border_color(p.accent)
            .when(focused, |d| d.border_2())
            .when(!focused, |d| d.border_l_4())
            // 答え終えたフォームのカードと同じ、強調色の薄い地
            .bg(gpui::Hsla { a: 0.10, ..p.accent })
            .text_size(px(base))
            .text_color(p.text)
            // 札の中で押したときは、会話の画面が入力を入力欄へ移さないようにする（札の入力欄に打てるように）
            // 子より先（capture）に札そのものへ入力を移す。書く欄を押したときは、その欄が後から自分へ移す。
            // 子の後で決めると、前に書く欄へ入っていたときに、選択肢を押しても書く欄に入力が残る
            .capture_any_mouse_down(move |e, window, cx| {
                if e.button != gpui::MouseButton::Left {
                    return;
                }
                flag.set(true);
                // 別の枠の札を押したときも、その枠とタブを選ぶ（会話の画面を押したときと同じ）。
                // 前に選んだ文は外す（押した所が文なら、その文が後から選び直す）
                let _ = owner.update(cx, |a, cx| {
                    a.select_from_card(session, window, cx);
                    if let Some(task) = a.session(session).and_then(|s| s.view.read(cx).jarvis_task.clone()) {
                        a.set_card_selection(&task, None, false, cx);
                    }
                });
                window.focus(&card_focus, cx);
            })
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(gpui::MouseButton::Left, {
                let (owner, task) = (app.clone(), task.clone());
                move |_, _, cx| {
                    let _ = owner.update(cx, |a, _| {
                        if let Some(d) = a.forms.drafts.get_mut(&task) {
                            d.selecting = false;
                        }
                    });
                }
            });
        let title = format!("フォーム {:03}：{}", d.seq, d.form.title);
        if self.forms.closed.get(&task) == Some(&d.seq) {
            let t = task.clone();
            return Some(
                frame
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(p.muted).child(format!("{title}（回答を待っています）")))
                            .child(small(SharedString::from(format!("form-open-{session}")), "開く").on_click(act(Rc::new(move |a, _, cx| a.reopen_form(&t, cx))))),
                    )
                    .into_any_element(),
            );
        }
        let (t1, t2, seq) = (task.clone(), task.clone(), d.seq);
        let head = div()
            .flex()
            .flex_row()
            .items_start()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(p.border)
            .child(div().flex_1().min_w_0().font_weight(FontWeight::SEMIBOLD).child(sel_text(&sel, title, &[])))
            .child(small(SharedString::from(format!("form-mode-{session}")), "プロンプトで進める").on_click(act(Rc::new(move |a, _, cx| a.toggle_form_mode(t1.clone(), cx)))))
            .child(small(SharedString::from(format!("form-fold-{session}")), "畳む").on_click(act(Rc::new(move |a, _, cx| a.close_form(t2.clone(), seq, cx)))));
        // 送る面の中を縦の flex にすると、子が面の高さに縮んで見切れ、送る量も無くなる。中身は縮まない列に入れて、外の面で送る
        let mut body = div().flex().flex_col().flex_none().gap_4().px_3().py_2();
        if !d.form.summary.trim().is_empty() {
            body = body.child(div().w_full().min_w_0().flex().flex_col().gap_2().children(sel_markdown(&sel, &d.form.summary)));
        }
        for (qi, q) in d.form.questions.iter().enumerate() {
            body = body.child(self.render_question(&task, d, qi, q, &p, app, &sel, base, cx));
        }
        let items = nav_items(&d.form);
        let cursor = items.get(d.cursor.min(items.len() - 1)).cloned();
        let t = task.clone();
        body = body
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("訂正・補足（任意）"))
                    .child(div().px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).child(d.correction.clone())),
            )
            .children(d.error.clone().map(|e| div().text_color(p.warning).child(e)))
            .child(
                div().flex().flex_row().items_center().justify_end().gap_3().child(div().flex_1().min_w_0().text_xs().text_color(p.muted).child("札を押すと、↑↓ で動かす · Space で選ぶ · Enter で選んで次へ · Tab / ⇧Tab で問いを移る · Esc で入力欄へ")).child(
                    div()
                        .id(("form-submit", session))
                        .px_3()
                        .py(px(4.0))
                        .rounded_md()
                        .border_2()
                        .border_color(if cursor == Some(Nav::Submit) { p.text } else { p.accent })
                        .bg(p.accent)
                        .text_color(p.on_accent)
                        .hover(|s| s.opacity(0.9))
                        .on_click(act(Rc::new(move |a, window, cx| {
                            a.submit_form(t.clone(), cx);
                            a.focus_conversation(session, window, cx);
                        })))
                        .child("提出する"),
                ),
            );
        *d.sel_text.borrow_mut() = sel.acc.into_inner();
        Some(frame.child(head).child(body).into_any_element())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_question(&self, task: &str, d: &Draft, qi: usize, q: &Question, p: &Palette, app: &WeakEntity<TerpApp>, sel: &SelCtx, base: f32, cx: &gpui::App) -> AnyElement {
        let act = |f: Rc<dyn Fn(&mut TerpApp, &mut Window, &mut Context<TerpApp>)>| {
            let app = app.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut gpui::App| {
                let f = f.clone();
                let _ = app.update(cx, |a, cx| f(a, window, cx));
            }
        };
        let mark = |multi: bool, on: bool| match (multi, on) {
            (true, true) => "☑",
            (true, false) => "☐",
            (false, true) => "●",
            (false, false) => "○",
        };
        // 問い・選択肢・推しの文は札の幅で折り返す。背景を聞くボタンは問いの次の行に置き、長い問いでも隠れないようにする
        let mut block = div().flex().flex_col().gap_1().w_full().min_w_0();
        let (t, id) = (task.to_string(), q.id.clone());
        block = block.child(div().w_full().min_w_0().font_weight(FontWeight::SEMIBOLD).child(sel_text(sel, q.label.clone(), &[]))).child(
            div().flex().flex_row().child(
                div()
                    .id(("form-btw", qi))
                    .text_xs()
                    .px_2()
                    .py(px(1.0))
                    .rounded_sm()
                    .border_1()
                    .border_color(p.border)
                    .text_color(p.muted)
                    .hover(|s| s.bg(p.hover).text_color(p.text))
                    .on_click(act(Rc::new(move |a, window, cx| a.open_btw(&t, &id, window, cx))))
                    .child("背景を聞く"),
            ),
        );
        let multi = q.kind == "multi";
        let options: Vec<String> = match q.kind.as_str() {
            "yesno" => forms::yesno_options(q),
            "single" | "multi" => q.options.clone(),
            _ => Vec::new(),
        };
        let items = nav_items(&d.form);
        let cursor = items.get(d.cursor.min(items.len() - 1)).cloned();
        let option_row = |id: SharedString, on: bool, text: AnyElement, nav: Nav| {
            let here = cursor.as_ref() == Some(&nav);
            div()
                .id(id)
                .border_1()
                .border_color(if here { p.accent } else { gpui::transparent_black() })
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_start()
                .gap_2()
                .px_2()
                .py(px(3.0))
                .rounded_md()
                .when(on, |d| d.bg(p.accent_fill))
                .hover(|s| s.bg(p.hover))
                .child(div().w(px(14.0)).flex_none().child(mark(multi, on)))
                .child(div().flex_1().min_w_0().child(text))
        };
        if !options.is_empty() {
            let picked = d.chosen.get(&q.id).cloned().unwrap_or_default();
            for (oi, option) in options.iter().enumerate() {
                let (t, id, o) = (task.to_string(), q.id.clone(), option.clone());
                block = block.child(
                    option_row(SharedString::from(format!("form-opt-{qi}-{oi}")), picked.contains(option), sel_text(sel, option.clone(), &[]), Nav::Choice(qi, option.clone()))
                        // 選択肢の文を引いて選んだときは、選択肢を選ばない
                        .on_click(act(Rc::new(move |a, _, cx| {
                            if a.forms.drafts.get(&t).and_then(|d| d.sel).is_none_or(|(x, y)| x == y) {
                                a.choose(&t, &id, Some(o.clone()), multi, cx);
                            }
                        }))),
                );
            }
            let other_on = d.other_on.contains(&q.id);
            let (t, id) = (task.to_string(), q.id.clone());
            block = block.child(
                option_row(SharedString::from(format!("form-other-{qi}")), other_on, div().child("自分の答えを書く").into_any_element(), Nav::Other(qi))
                    .on_click(act(Rc::new(move |a, _, cx| a.choose(&t, &id, None, multi, cx)))),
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
                                .on_click(move |_, _, cx| input.update(cx, |i, cx| i.set_text(&value, cx)))
                                .child(name),
                        );
                    }
                    if !typed.is_empty() {
                        block = block.child(div().text_xs().text_color(p.muted).child("一覧に無い名前は、そのまま答えとして送ります"));
                    }
                }
            }
        }
        // 推し・理由・根拠は、会話の文より一回り小さくするが、地の文と同じ濃さで読めるようにする
        let note_size = px(base * 0.93);
        let recommended = forms::answer_text(&q.recommended);
        if !recommended.is_empty() {
            let label = format!("推し：{recommended}");
            let head = "推し：".len();
            block = block.child(div().w_full().min_w_0().text_size(note_size).child(sel_text(sel, label, &[0..head])));
        }
        if !q.reason.trim().is_empty() {
            block = block.child(div().w_full().min_w_0().text_size(note_size).flex().flex_col().gap_1().children(sel_markdown(sel, q.reason.trim())));
        }
        for (ei, e) in q.evidence.iter().enumerate() {
            let url = e.clone();
            let link = url.starts_with("http://") || url.starts_with("https://");
            block = block.child(
                div()
                    .id(SharedString::from(format!("form-ev-{qi}-{ei}")))
                    .w_full()
                    .min_w_0()
                    .text_size(note_size)
                    .text_color(if link { p.accent } else { p.text })
                    .when(link, |d| d.hover(|s| s.underline()).on_click(move |_, _, cx| cx.open_url(&url)))
                    .child(sel_text(sel, format!("根拠：{e}"), &[0.."根拠：".len()])),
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

/// 札の中の選べる文を描くときの道具。描いた順に文をつなぎ、⌘C で写す元にする
struct SelCtx {
    task: String,
    app: WeakEntity<TerpApp>,
    acc: std::cell::RefCell<String>,
    sel: Option<std::ops::Range<usize>>,
    color: gpui::Hsla,
    bold: gpui::Hsla,
}

/// 選べる文の1かたまり。押して引くと選び、2回で語、3回でこのかたまりを選ぶ。
/// 押しても伝わりを止めない（選択肢の行を押して選ぶ動きを残すため）
fn sel_text(c: &SelCtx, text: String, bold: &[std::ops::Range<usize>]) -> AnyElement {
    use gpui::{HighlightStyle, StyledText};
    let start = {
        let mut acc = c.acc.borrow_mut();
        let start = acc.len();
        acc.push_str(&text);
        acc.push('\n');
        start
    };
    let len = text.len();
    // 選んでいる所は塗り、その所に重なる太字は外す（with_highlights は重なりを受けないため）
    let picked = c.sel.as_ref().filter(|sel| sel.start < start + len && sel.end > start).map(|sel| sel.start.max(start) - start..sel.end.min(start + len) - start);
    let mut merged: Vec<(std::ops::Range<usize>, HighlightStyle)> = bold
        .iter()
        .filter(|r| r.end <= len && picked.as_ref().is_none_or(|p| r.end <= p.start || r.start >= p.end))
        .map(|r| (r.clone(), HighlightStyle { font_weight: Some(FontWeight::BOLD), color: Some(c.bold), ..Default::default() }))
        .collect();
    if let Some(p) = picked {
        merged.push((p, HighlightStyle { background_color: Some(c.color), ..Default::default() }));
    }
    merged.sort_by_key(|(r, _)| r.start);
    let styled = StyledText::new(text.clone()).with_highlights(merged);
    let layout = styled.layout().clone();
    let move_layout = layout.clone();
    let index_of = move |layout: &gpui::TextLayout, position: gpui::Point<gpui::Pixels>| match layout.index_for_position(position) {
        Ok(i) | Err(i) => start + i.min(len),
    };
    let (down_app, move_app) = (c.app.clone(), c.app.clone());
    let (down_task, move_task) = (c.task.clone(), c.task.clone());
    div()
        .min_w_0()
        .cursor(gpui::CursorStyle::IBeam)
        .on_mouse_down(gpui::MouseButton::Left, move |event: &gpui::MouseDownEvent, _, cx| {
            let at = index_of(&layout, event.position);
            let sel = match event.click_count {
                2 => {
                    let w = crate::textbuf::word_span(&text, at - start);
                    (start + w.start, start + w.end)
                }
                n if n >= 3 => (start, start + len),
                _ => (at, at),
            };
            let _ = down_app.update(cx, |a, cx| a.set_card_selection(&down_task, Some(sel), event.click_count < 2, cx));
        })
        .on_mouse_move(move |event: &gpui::MouseMoveEvent, _, cx| {
            if event.pressed_button != Some(gpui::MouseButton::Left) {
                return;
            }
            let at = index_of(&move_layout, event.position);
            let _ = move_app.update(cx, |a, cx| {
                let Some(d) = a.forms.drafts.get(&move_task) else { return };
                if d.selecting
                    && let Some((anchor, head)) = d.sel
                    && head != at
                {
                    a.set_card_selection(&move_task, Some((anchor, at)), true, cx);
                }
            });
        })
        .child(styled)
        .into_any_element()
}

/// 要約と理由を、会話の文と同じく段落・箇条書き・太字で描く。
fn sel_markdown(c: &SelCtx, source: &str) -> Vec<AnyElement> {
    use crate::markdown::{Block, Mark};
    fn bold(inline: &crate::markdown::Inline) -> Vec<std::ops::Range<usize>> {
        inline.spans.iter().filter(|(_, m)| matches!(m, Mark::Bold)).map(|(r, _)| r.clone()).collect()
    }
    fn walk(c: &SelCtx, blocks: &[Block], out: &mut Vec<AnyElement>) {
        for b in blocks {
            match b {
                Block::Para(i) => out.push(sel_text(c, i.text.clone(), &bold(i))),
                Block::Heading(_, i) => out.push(div().font_weight(FontWeight::BOLD).child(sel_text(c, i.text.clone(), &[])).into_any_element()),
                Block::List { start, items } => {
                    for (n, item) in items.iter().enumerate() {
                        let mark = start.map(|s| format!("{}.", s + n as u64)).unwrap_or_else(|| "・".into());
                        let mut inner = Vec::new();
                        walk(c, item, &mut inner);
                        out.push(div().flex().flex_row().gap_1().w_full().min_w_0().child(div().flex_none().child(mark)).child(div().flex_1().min_w_0().flex().flex_col().gap_1().children(inner)).into_any_element());
                    }
                }
                Block::Quote(inner) => walk(c, inner, out),
                Block::Code(code) => out.push(sel_text(c, code.trim_end().to_string(), &[])),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(c, &crate::markdown::parse(source), &mut out);
    out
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
    fn 札の行は選択肢と自分の答えと提出するの順に並び_文の問いは飛ばす() {
        let f: Form = serde_json::from_value(json!({"title": "t", "kind": "decide", "summary": "s", "questions": [
            {"id": "a", "type": "single", "label": "q", "options": ["A", "B"], "recommended": "A", "reason": "r"},
            {"id": "t", "type": "longtext", "label": "q", "recommended": "", "reason": "r"},
            {"id": "y", "type": "yesno", "label": "q", "recommended": "はい", "reason": "r", "strict": true}
        ]})).unwrap();
        assert_eq!(nav_items(&f), vec![
            Nav::Choice(0, "A".into()),
            Nav::Choice(0, "B".into()),
            Nav::Other(0),
            Nav::Choice(2, "はい".into()),
            Nav::Choice(2, "いいえ".into()),
            Nav::Submit,
        ]);
        let items = nav_items(&f);
        assert_eq!(next_question(&items, 1), 3);
        assert_eq!(next_question(&items, 3), 5);
        assert_eq!(next_question(&items, 5), 0);
        assert_eq!(previous_question(&items, 4), 3);
        assert_eq!(previous_question(&items, 3), 0);
        assert_eq!(previous_question(&items, 5), 3);
        assert_eq!(previous_question(&items, 0), 0);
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
