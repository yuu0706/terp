// タスクから作業を始める。カンバン（状態ごとの列に並べたタスク）と、リポジトリの選択と、会話の起動を持つ。
// 列の決め方と起動の1行の組み立ては画面を知らない関数に分け、試験で確かめる。
use crate::app::*;
use crate::input::{InputEvent, TextInput};
use crate::tasks::engine;
use crate::tasks::store::Task;
use crate::workrepos::{Candidate, Repo};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable, FontWeight, MouseButton, SharedString, Subscription, Window, deferred, div,
    prelude::*, px,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// カンバンの列。並びは画面の左からの順。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Proposed,
    NotStarted,
    Working,
    Waiting,
}

impl Column {
    pub const ALL: [Column; 4] = [Column::Proposed, Column::NotStarted, Column::Working, Column::Waiting];

    pub fn label(self) -> &'static str {
        match self {
            Column::Proposed => "承認を待つもの",
            Column::NotStarted => "未着手",
            Column::Working => "作業中",
            Column::Waiting => "待ち",
        }
    }
}

/// タスクを並べる列。今動かすタスクは、つながる引き継ぎ資料が無ければ未着手、あれば資料の状態で分ける。
pub fn column_of(task: &Task, docs: &[crate::handoff::Found]) -> Option<Column> {
    match task.state.as_str() {
        engine::PROPOSED => Some(Column::Proposed),
        engine::ACTIVE => Some(match crate::tasks::handoff_link::doc_for(task, docs).map(|f| f.status()) {
            None => Column::NotStarted,
            Some("待ち") => Column::Waiting,
            Some(_) => Column::Working,
        }),
        _ => None,
    }
}

/// シェルの1語として渡すための引用。
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub const START_FORM_PROMPT: &str = "Jarvis のタスク {task}「{title}」の作業を始めてください。Skill jarvis-form を読み、フォームで進めます。
元のリンク: {links}
引き継ぎ資料: {handoff}
作業の場所: {place}（{reasons}）
追加のリポジトリ: {extras}";

pub const LINK_FORM_PROMPT: &str = "この会話を Jarvis のタスク {task}「{title}」に結び付け、ここからフォームで進めます。Skill jarvis-form を読んでください。
この会話には環境変数 JARVIS_TASK が無いため、form の命令には必ず --task {task} を付けてください。
元のリンク: {links}
引き継ぎ資料: {handoff}
これまでの会話を踏まえ、次に判断が要ることをフォームで出してください。判断が要らなければ、作業を進めてください。";

pub const START_PROMPT_PROMPT: &str = "Jarvis のタスク {task}「{title}」の作業を始めてください。進め方はプロンプトです。会話の文で進めます。
元のリンク: {links}
引き継ぎ資料: {handoff}
作業の場所: {place}（{reasons}）
追加のリポジトリ: {extras}
引き継ぎ資料を読み、目標と次の一手を示してから作業に入ってください。";

/// 会話を始める指示文。差し替えの文（prompts の work-start-form・work-start-prompt）があればそれを使う。
/// 端末へ1行で打つため、改行は空白に直す。
pub struct StartInfo<'a> {
    pub task: &'a Task,
    pub handoff: Option<String>,
    pub place: PathBuf,
    pub reasons: Vec<String>,
    pub extras: Vec<PathBuf>,
    pub form: bool,
}

pub fn start_prompt(info: &StartInfo, template: &str) -> String {
    let t = info.task;
    let mut links: Vec<String> = t.sources.iter().filter_map(|s| s.url.clone()).collect();
    links.extend(t.links.iter().map(|l| l.url.clone()));
    links.dedup();
    let number = crate::tasks::handoff_link::number(t).map(|n| n.to_string()).unwrap_or_else(|| t.id.clone());
    let mode = if info.form { "form" } else { "prompt" };
    let handoff = match &info.handoff {
        Some(name) => name.clone(),
        None => format!("まだありません。方針が決まったら handoff new で --jarvis {number} を付けて作り、handoff set <名前> mode {mode} を書いてください"),
    };
    let join = |v: &[String]| if v.is_empty() { "なし".to_string() } else { v.join("、") };
    template
        .replace("{task}", &t.id)
        .replace("{title}", &t.title)
        .replace("{links}", &join(&links))
        .replace("{handoff}", &handoff)
        .replace("{place}", &info.place.display().to_string())
        .replace("{reasons}", &join(&info.reasons))
        .replace("{extras}", &join(&info.extras.iter().map(|p| p.display().to_string()).collect::<Vec<_>>()))
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 起動の1行。エージェントの1行（環境変数と確認の飛ばし方を含む）の後に、追加のリポジトリと指示文を付ける。
pub fn launch_line(agent_line: &str, extras: &[PathBuf], prompt: &str) -> String {
    let mut line = agent_line.to_string();
    for dir in extras {
        line.push_str(" --add-dir ");
        line.push_str(&shell_quote(&dir.display().to_string()));
    }
    line.push(' ');
    line.push_str(&shell_quote(prompt));
    line
}

pub struct Kanban {
    pub form_mode: bool,
    /// 既にある会話をタスクに結び付けるために開いたときの、その会話の端末の番号
    assign: Option<u64>,
    title: Entity<TextInput>,
    tasks: Vec<Task>,
    docs: Vec<crate::handoff::Found>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

pub struct Picker {
    task: Task,
    form_mode: bool,
    handoff: Option<String>,
    candidates: Vec<Candidate>,
    base: Option<usize>,
    extra: HashSet<usize>,
    guessing: bool,
    guess_error: Option<String>,
    add: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

#[derive(Default)]
pub struct WorkStart {
    pub kanban: Option<Kanban>,
    pub picker: Option<Picker>,
    catalog: Option<(Instant, Vec<Repo>)>,
}

const CATALOG_TTL: Duration = Duration::from_secs(60);

impl WorkStart {
    /// 読んであるリポジトリの一覧の名前。フォームのプルダウンに使う。
    pub fn catalog_names(&self) -> Vec<String> {
        self.catalog.as_ref().map(|(_, l)| l.iter().map(|r| r.name.clone()).collect()).unwrap_or_default()
    }
}

impl TerpApp {
    /// リポジトリの一覧。1分の間は読み直さない。
    pub(crate) fn repo_catalog(&mut self, cx: &mut Context<Self>) -> Vec<Repo> {
        if let Some((at, list)) = &self.work.catalog
            && at.elapsed() < CATALOG_TTL
        {
            return list.clone();
        }
        let roots: Vec<PathBuf> = cx.global::<crate::appearance::Appearance>().config.repo_roots.iter().map(|r| crate::workrepos::expand(r)).collect();
        let list = crate::workrepos::catalog(&roots);
        self.work.catalog = Some((Instant::now(), list.clone()));
        list
    }

    fn kanban_tasks(&self) -> (Vec<Task>, Vec<crate::handoff::Found>) {
        let tasks = self.board.service.tasks_in(&[engine::PROPOSED, engine::ACTIVE]);
        (tasks, crate::handoff::scan(&crate::handoff::root(), false))
    }

    pub(crate) fn open_kanban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_kanban_for(None, window, cx);
    }

    /// assign があれば、押したタスクにその会話を結び付ける（新しい会話は始めない）。
    pub(crate) fn open_kanban_for(&mut self, assign: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.global::<crate::appearance::Appearance>().config.form_workflow {
            self.show_toast("タスクから始める作業は、設定の formWorkflow で切っています".into(), cx);
            return;
        }
        self.menu = None;
        let title = cx.new(|cx| TextInput::new("例）見積もりの返事を送る", cx));
        let subs = vec![cx.subscribe_in(&title, window, |app, _, event, window, cx| match event {
            InputEvent::Submit { .. } => app.add_kanban_task(window, cx),
            InputEvent::Cancel => app.close_kanban(cx),
            InputEvent::Changed => {
                if let Some(k) = app.work.kanban.as_mut() {
                    k.error = None;
                }
                cx.notify();
            }
            _ => {}
        })];
        let (tasks, docs) = self.kanban_tasks();
        let form_mode = self.work.kanban.as_ref().map(|k| k.form_mode).unwrap_or(true);
        if let Some(name) = assign.and_then(|id| self.session(id)).map(|s| s.view.read(cx).display_name()) {
            title.update(cx, |i, cx| i.set_text(&name, cx));
        }
        self.work.kanban = Some(Kanban { form_mode, assign, title, tasks, docs, error: None, _subs: subs });
        cx.notify();
    }

    pub(crate) fn close_kanban(&mut self, cx: &mut Context<Self>) {
        self.work.kanban = None;
        cx.notify();
    }

    fn add_kanban_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(k) = self.work.kanban.as_ref() else { return };
        let title = k.title.read(cx).text().trim().to_string();
        if title.is_empty() {
            if let Some(k) = self.work.kanban.as_mut() {
                k.error = Some("件名を入力してください".into());
            }
            cx.notify();
            return;
        }
        match self.board.service.add_manual(&title) {
            Ok(_) => {
                let (tasks, docs) = self.kanban_tasks();
                if let Some(k) = self.work.kanban.as_mut() {
                    k.tasks = tasks;
                    k.docs = docs;
                    k.title.update(cx, |i, cx| i.set_text("", cx));
                }
                self.show_toast(format!("「{title}」を未着手に足しました"), cx);
            }
            Err(e) => {
                if let Some(k) = self.work.kanban.as_mut() {
                    k.error = Some(service_error(&e));
                }
            }
        }
        let _ = window;
        cx.notify();
    }

    /// カンバンのタスクを押した。承認を待つものは承認してから始める。会話が開いていればそこへ移る。
    fn start_task(&mut self, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        let form_mode = self.work.kanban.as_ref().map(|k| k.form_mode).unwrap_or(true);
        let Some(task) = self.approve_if_proposed(task, cx) else { return };
        self.work.kanban = None;
        if let Some(id) = self.sessions.iter().find(|s| s.view.read(cx).jarvis_task.as_deref() == Some(task.id.as_str())).map(|s| s.id) {
            self.select(id, window, cx);
            self.show_toast("このタスクの会話へ移りました".into(), cx);
            return;
        }
        let docs = crate::handoff::scan(&crate::handoff::root(), false);
        let found = crate::tasks::handoff_link::doc_for(&task, &docs);
        let handoff = found.map(|f| f.name.clone());
        let doc = found.and_then(|f| f.doc.clone());
        let catalog = self.repo_catalog(cx);
        let registry = crate::handoff::load_registry(&crate::handoff::root());
        let candidates = crate::workrepos::candidates(&task, doc.as_ref(), &catalog, &registry);
        if candidates.len() == 1 {
            let c = &candidates[0];
            let reasons = c.reasons.clone();
            self.launch_task(&task, Some(c.repo.path.clone()), Vec::new(), reasons, form_mode, handoff, window, cx);
            return;
        }
        self.open_picker(task, form_mode, handoff, candidates, catalog, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_picker(
        &mut self,
        task: Task,
        form_mode: bool,
        handoff: Option<String>,
        candidates: Vec<Candidate>,
        catalog: Vec<Repo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let add = cx.new(|cx| TextInput::new("リポジトリ名で絞り込む", cx));
        let subs = vec![cx.subscribe_in(&add, window, |app, _, event, _, cx| match event {
            InputEvent::Cancel => {
                app.work.picker = None;
                cx.notify();
            }
            InputEvent::Changed => cx.notify(),
            _ => {}
        })];
        let base = (!candidates.is_empty()).then_some(0);
        let extra: HashSet<usize> = (1..candidates.len()).collect();
        let guess_input = crate::workrepos::guess_input(&task, &catalog);
        let known = candidates.clone();
        self.work.picker = Some(Picker { task, form_mode, handoff, candidates, base, extra, guessing: true, guess_error: None, add, _subs: subs });
        cx.notify();
        let model = cx.global::<crate::appearance::Appearance>().config.ai_model.clone();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_executor()
                .spawn(async move {
                    let system = crate::prompts::system("work-repos", crate::workrepos::GUESS_PROMPT);
                    crate::assist::ask_uncounted(&model, &system, &guess_input, Duration::from_secs(60))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(p) = app.work.picker.as_mut() else { return };
                p.guessing = false;
                match answer {
                    Ok(body) => {
                        let guessed = crate::workrepos::parse_guess(&body, &catalog, &known);
                        p.candidates.extend(guessed);
                        if p.base.is_none() && !p.candidates.is_empty() {
                            p.base = Some(0);
                        }
                    }
                    Err(e) => p.guess_error = Some(format!("AI の推測を使えませんでした: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn picker_confirm(&mut self, without_repo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.work.picker.take() else { return };
        let (base, reasons) = match p.base.filter(|_| !without_repo).and_then(|i| p.candidates.get(i)) {
            Some(c) => (Some(c.repo.path.clone()), c.reasons.clone()),
            None => (None, vec!["リポジトリに属さない作業".to_string()]),
        };
        let extras: Vec<PathBuf> = if without_repo {
            Vec::new()
        } else {
            p.extra.iter().filter(|i| Some(**i) != p.base).filter_map(|i| p.candidates.get(*i)).map(|c| c.repo.path.clone()).collect()
        };
        self.launch_task(&p.task, base, extras, reasons, p.form_mode, p.handoff.clone(), window, cx);
    }

    /// 一覧から候補を足す（理由は「手で選んだ」）。
    fn picker_add(&mut self, repo: Repo, cx: &mut Context<Self>) {
        let Some(p) = self.work.picker.as_mut() else { return };
        if let Some(i) = p.candidates.iter().position(|c| c.repo.name == repo.name) {
            p.base = Some(i);
        } else {
            p.candidates.push(Candidate { repo, reasons: vec!["一覧から選んだ".into()], guessed: false });
            p.base = Some(p.candidates.len() - 1);
        }
        p.add.update(cx, |i, cx| i.set_text("", cx));
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_task(
        &mut self,
        task: &Task,
        base: Option<PathBuf>,
        extras: Vec<PathBuf>,
        reasons: Vec<String>,
        form_mode: bool,
        handoff: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.found_agents().into_iter().find(|a| a.command == "claude") else {
            self.show_toast("claude が見つからないため、作業を始められません".into(), cx);
            return;
        };
        let place = match base {
            Some(p) => p,
            None => {
                let dir = crate::config::home_dir().join("claude-work").join(&task.id);
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    self.show_toast(format!("作業の場所を作れません（{}）: {e}", dir.display()), cx);
                    return;
                }
                dir
            }
        };
        if let Some(name) = &handoff {
            set_handoff_mode(name, form_mode);
        }
        let info = StartInfo { task, handoff, place: place.clone(), reasons, extras: extras.clone(), form: form_mode };
        let (name, builtin) = if form_mode { ("work-start-form", START_FORM_PROMPT) } else { ("work-start-prompt", START_PROMPT_PROMPT) };
        let prompt = start_prompt(&info, &crate::prompts::system(name, builtin));
        let mut with_env = agent.clone();
        with_env.env.insert("JARVIS_TASK".into(), task.id.clone());
        let bypass = self.skip_approvals(cx) && !agent.bypass_args.is_empty();
        let line = launch_line(&crate::agents::command_line(&with_env, bypass), &extras, &prompt);
        let Some(id) = self.spawn_session(place, window, cx) else { return };
        self.layout_mut().add_tab(id);
        self.select(id, window, cx);
        if let Some(session) = self.session(id) {
            let workspace = session.workspace.clone();
            session.view.update(cx, |view, cx| {
                view.bypass = bypass;
                view.jarvis_task = Some(task.id.clone());
                view.custom_name = Some(task.title.clone());
                view.save_meta(&workspace);
                view.terminal.write(format!("{line}\r").as_bytes());
                cx.notify();
            });
        }
        cx.notify();
    }

    pub(crate) fn render_kanban(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let k = self.work.kanban.as_ref()?;
        let mode = k.form_mode;
        let assigning = k.assign.is_some();
        let head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(if assigning { "フォームで進めるタスクを選ぶ" } else { "タスクから始める" }))
            .child(div().flex_1())
            .when(!assigning, |d| d.child(
                div()
                    .id("kanban-mode")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(p.border)
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                        if let Some(k) = app.work.kanban.as_mut() {
                            k.form_mode = !k.form_mode;
                        }
                        cx.notify();
                    }))
                    .child(if mode { "☑" } else { "☐" })
                    .child("フォームで進める"),
            ))
            .child(crate::ui::icon_button("kanban-close", "close", "閉じる", p.muted, p.hover, p.text).on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.close_kanban(cx))));
        let add = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().child("タスクを足す"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(div().flex_1().px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).child(k.title.clone()))
                    .child(
                        div()
                            .id("kanban-add")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .hover(|s| s.bg(p.hover))
                            .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.add_kanban_task(window, cx)))
                            .child("足す"),
                    ),
            )
            .child(div().text_xs().text_color(p.muted).child("件名に課題キーやリポジトリ名を書くと、始めるときのリポジトリの候補に使います"))
            .children(k.error.clone().map(|e| div().text_color(p.warning).child(e)));
        let mut columns = div().flex().flex_row().gap_3().flex_1().min_h_0();
        for column in Column::ALL {
            let tasks: Vec<&Task> = k.tasks.iter().filter(|t| column_of(t, &k.docs) == Some(column)).collect();
            if column == Column::Proposed && tasks.is_empty() {
                continue;
            }
            let mut list = div().id(SharedString::from(format!("kanban-col-{column:?}"))).flex().flex_col().gap_2().flex_1().min_h_0().overflow_y_scroll();
            if tasks.is_empty() {
                list = list.child(div().text_color(p.muted).child(match column {
                    Column::NotStarted => "未着手のタスクはありません。上の欄から足すことができます",
                    _ => "ありません",
                }));
            }
            for task in tasks {
                list = list.child(self.render_kanban_card(task, &k.docs, p, cx));
            }
            columns = columns.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .p_2()
                    .rounded_lg()
                    .bg(p.bg)
                    .border_1()
                    .border_color(p.border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{}　{}", column.label(), k.tasks.iter().filter(|t| column_of(t, &k.docs) == Some(column)).count())))
                    .child(list),
            );
        }
        let card = div()
            .id("kanban")
            .occlude()
            .w(gpui::relative(0.92))
            .h(gpui::relative(0.88))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_xl()
            .border_1()
            .border_color(p.border)
            .bg(p.solid_bg)
            .shadow_lg()
            .text_sm()
            .text_color(p.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(head)
            .child(add)
            .child(columns);
        Some(
            deferred(
                div()
                    .id("kanban-backdrop")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::black().opacity(0.35))
                    .on_mouse_down(MouseButton::Left, cx.listener(|app, _, _, cx| app.close_kanban(cx)))
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn render_kanban_card(&self, task: &Task, docs: &[crate::handoff::Found], p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let doc = crate::tasks::handoff_link::doc_for(task, docs);
        let remaining = doc.and_then(|f| f.doc.as_ref()).map(|d| d.open_remaining().count());
        let open = self.sessions.iter().any(|s| s.view.read(cx).jarvis_task.as_deref() == Some(task.id.as_str()));
        let kind = task.key.split(':').next().unwrap_or_default();
        let source = match kind {
            "backlog" => "Backlog",
            "github" => "GitHub",
            "manual" => "手動",
            _ => "会話",
        };
        let key = task.key.strip_prefix("backlog:").or_else(|| task.key.strip_prefix("github:")).filter(|_| kind != "manual");
        let mut meta: Vec<String> = vec![source.into()];
        if let Some(key) = key {
            meta.push(key.to_string());
        }
        if let Some(due) = &task.due {
            meta.push(format!("期限 {due}"));
        }
        if let Some(n) = remaining {
            meta.push(format!("残り {n} 件"));
        }
        if open {
            meta.push("会話あり".into());
        }
        let t = task.clone();
        div()
            .id(SharedString::from(format!("kanban-task-{}", task.id)))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(p.card)
            .hover(|s| s.border_color(p.accent))
            .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| match app.work.kanban.as_ref().and_then(|k| k.assign) {
                Some(session) => app.link_session(session, t.clone(), window, cx),
                None => app.start_task(t.clone(), window, cx),
            }))
            .child(div().child(task.title.clone()))
            .child(div().text_xs().text_color(p.muted).child(meta.join("・")))
            .into_any_element()
    }

    pub(crate) fn render_picker(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pk = self.work.picker.as_ref()?;
        let mut list = div().flex().flex_col().gap_1();
        for (i, c) in pk.candidates.iter().enumerate() {
            let is_base = pk.base == Some(i);
            let is_extra = pk.extra.contains(&i) && !is_base;
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if is_base { p.accent } else { p.border })
                    .child(
                        div()
                            .id(("picker-base", i))
                            .w(px(16.0))
                            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                                if let Some(p) = app.work.picker.as_mut() {
                                    p.base = Some(i);
                                }
                                cx.notify();
                            }))
                            .child(if is_base { "●" } else { "○" }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(c.repo.name.clone()))
                                    .when(c.guessed, |d| d.child(div().text_xs().px_1().rounded_sm().bg(p.accent_fill_dim).child("推測"))),
                            )
                            .children(c.reasons.iter().map(|r| div().text_xs().text_color(p.muted).child(r.clone()))),
                    )
                    .child(
                        div()
                            .id(("picker-extra", i))
                            .flex_none()
                            .px_2()
                            .rounded_md()
                            .when(!is_base, |d| d.hover(|s| s.bg(p.hover)))
                            .text_color(if is_base { p.muted } else { p.text })
                            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                                if let Some(p) = app.work.picker.as_mut()
                                    && p.base != Some(i)
                                    && !p.extra.remove(&i)
                                {
                                    p.extra.insert(i);
                                }
                                cx.notify();
                            }))
                            .child(if is_base { "基点".to_string() } else if is_extra { "☑ 追加".to_string() } else { "☐ 追加".to_string() }),
                    ),
            );
        }
        if pk.candidates.is_empty() && !pk.guessing {
            list = list.child(div().text_color(p.muted).child("候補は見つかりませんでした。下の欄で選ぶか、リポジトリなしで始めてください"));
        }
        // 一覧から選ぶ欄（入力した文字で絞り込む）
        let query = pk.add.read(cx).text().trim().to_lowercase();
        let catalog = self.work.catalog.as_ref().map(|(_, l)| l.clone()).unwrap_or_default();
        let matches: Vec<Repo> = if query.is_empty() { Vec::new() } else { catalog.into_iter().filter(|r| r.name.to_lowercase().contains(&query)).take(6).collect() };
        let mut pick = div().flex().flex_col().gap_1().child(div().child("一覧から選ぶ")).child(
            div().px_2().py_1().rounded_md().border_1().border_color(p.border).bg(p.term_bg).child(pk.add.clone()),
        );
        for (i, repo) in matches.into_iter().enumerate() {
            let name = repo.name.clone();
            pick = pick.child(
                div()
                    .id(("picker-match", i))
                    .px_2()
                    .py(px(2.0))
                    .rounded_md()
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.picker_add(repo.clone(), cx)))
                    .child(name),
            );
        }
        let status = if pk.guessing {
            Some("AI が候補を推しています。規則で見つけた候補はそのまま選べます".to_string())
        } else {
            pk.guess_error.clone()
        };
        let can_start = pk.base.is_some();
        let card = div()
            .id("picker")
            .occlude()
            .w(px(560.0))
            .max_h(gpui::relative(0.85))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_xl()
            .border_1()
            .border_color(p.border)
            .bg(p.solid_bg)
            .shadow_lg()
            .text_sm()
            .text_color(p.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_base().font_weight(FontWeight::SEMIBOLD).child("作業するリポジトリを選ぶ"))
                    .child(
                        div()
                            .id("picker-start")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(p.accent)
                            .text_color(p.on_accent)
                            .when(!can_start, |d| d.opacity(0.5))
                            .when(can_start, |d| d.hover(|s| s.opacity(0.9)))
                            .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| {
                                if can_start {
                                    app.picker_confirm(false, window, cx);
                                }
                            }))
                            .child("始める"),
                    ),
            )
            .child(div().text_color(p.muted).child(format!("{}　基点を1つ選び、会話で一緒に使うリポジトリに「追加」の印を付けます", pk.task.title)))
            .children(status.map(|s| div().text_xs().text_color(p.muted).child(s)))
            .child(list)
            .child(pick)
            .child(
                div().flex().flex_row().justify_between().items_center().child(
                    div()
                        .id("picker-norepo")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border)
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.picker_confirm(true, window, cx)))
                        .child("リポジトリなしで始める"),
                ),
            );
        Some(
            deferred(
                div()
                    .id("picker-backdrop")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::black().opacity(0.35))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, _, _, cx| {
                            app.work.picker = None;
                            cx.notify();
                        }),
                    )
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    pub(crate) fn focus_kanban(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(k) = &self.work.kanban {
            window.focus(&k.title.focus_handle(cx), cx);
        }
    }
}

/// 引き継ぎ資料の進め方を書き換える。読めない・書けないときは何もしない（会話の指示文で進め方を伝えるため）。
pub fn set_handoff_mode(name: &str, form: bool) {
    let root = crate::handoff::root();
    let Ok(path) = crate::handoff::resolve(&root, name) else { return };
    let Ok(mut doc) = crate::handoff::load(&path) else { return };
    let mode = if form { "form" } else { "prompt" };
    if doc.mode != mode {
        doc.mode = mode.into();
        doc.updated = crate::handoff::now_stamp();
        let _ = crate::handoff::save(&path, &doc);
    }
}

impl TerpApp {
    /// 承認を待つタスクは承認してから使う。承認できなければ知らせて None。
    pub(crate) fn approve_if_proposed(&mut self, task: Task, cx: &mut Context<Self>) -> Option<Task> {
        if task.state != engine::PROPOSED {
            return Some(task);
        }
        match self.board.service.decide(&task.id, "approve", Some(engine::PROPOSED)) {
            Ok(t) => Some(t),
            Err(e) => {
                self.show_toast(format!("承認できませんでした: {}", service_error(&e)), cx);
                None
            }
        }
    }
}

fn service_error(e: &crate::tasks::service::ServiceError) -> String {
    use crate::tasks::service::ServiceError;
    match e {
        ServiceError::ReadOnly => "別の Jarvis が状態を書いているため、変えられません".into(),
        ServiceError::Store(s) => s.clone(),
        ServiceError::Decide(d) => format!("{d:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::{Doc, Found};

    fn task(id: &str, state: &str, key: &str) -> Task {
        serde_json::from_value(serde_json::json!({"id": id, "key": key, "state": state, "title": "画面を直す"})).unwrap()
    }

    fn found(status: &str, keys: &[&str]) -> Found {
        let doc = Doc { status: status.into(), keys: keys.iter().map(|k| k.to_string()).collect(), ..Default::default() };
        Found { name: "proj/x".into(), path: PathBuf::from("/x"), doc: Some(doc), mtime: 0, archived: false }
    }

    #[test]
    fn 列は資料の有無と状態で決まる() {
        let docs = vec![found("待ち", &["PROJ-1"]), found("作業中", &["PROJ-2"])];
        assert_eq!(column_of(&task("t1", "proposed", "backlog:PROJ-9"), &docs), Some(Column::Proposed));
        assert_eq!(column_of(&task("t2", "active", "backlog:PROJ-9"), &docs), Some(Column::NotStarted));
        assert_eq!(column_of(&task("t3", "active", "backlog:PROJ-1"), &docs), Some(Column::Waiting));
        assert_eq!(column_of(&task("t4", "active", "backlog:PROJ-2"), &docs), Some(Column::Working));
        assert_eq!(column_of(&task("t5", "done_suggested", "backlog:PROJ-2"), &docs), None);
    }

    #[test]
    fn 指示文は1行になり_資料が無ければ作り方を添える() {
        let t = task("t42", "active", "manual:1");
        let info = StartInfo { task: &t, handoff: None, place: PathBuf::from("/w/app"), reasons: vec!["理由A".into()], extras: vec![PathBuf::from("/w/lib")], form: true };
        let s = start_prompt(&info, START_FORM_PROMPT);
        assert!(!s.contains('\n'));
        assert!(s.contains("t42「画面を直す」") && s.contains("--jarvis 42") && s.contains("mode form") && s.contains("/w/app（理由A）") && s.contains("/w/lib"));
        let link = start_prompt(&info, LINK_FORM_PROMPT);
        assert!(!link.contains('\n') && link.contains("--task t42"), "既にある会話には環境変数が無いため、番号を指示に書く");
        let line = launch_line("env JARVIS_TASK=t42 claude", &[PathBuf::from("/w/it's")], "a'b");
        assert_eq!(line, "env JARVIS_TASK=t42 claude --add-dir '/w/it'\\''s' 'a'\\''b'");
    }
}
