// 窓の中身の状態と組み立て。TerpApp の項目、作り始め、描画の入口を持つ。
// 機能ごとの処理は、sessions・tab_names・attention・agent_launch・host_link・navigation・drag・chrome の各ファイルにある。
use crate::agent::AgentState;
use crate::appearance::{Appearance, hsla};
use crate::config::{Config, config_path, home_dir};
use crate::panes::{Axis, Direction, Layout, Node, Side};
use crate::projects::Projects;
use crate::input::TextInput;
use crate::state::UiState;
use crate::terminal::HostClient;
use crate::terminal_view::TerminalView;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla, MouseButton, Pixels, Point, Render, Subscription, SystemNotification,
    Task, Window, WindowBackgroundAppearance, actions, div, prelude::*, px,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

actions!(
    terp,
    [
        NewTerminal,
        SplitRight,
        CloseTab,
        NextTab,
        PrevTab,
        RecentTab,
        NextAttention,
        PaneLeft,
        PaneRight,
        PaneUp,
        PaneDown,
        SelectTab1,
        SelectTab2,
        SelectTab3,
        SelectTab4,
        SelectTab5,
        SelectTab6,
        SelectTab7,
        SelectTab8,
        SelectTab9,
        Workspace1,
        Workspace2,
        Workspace3,
        Workspace4,
        Workspace5,
        Workspace6,
        Workspace7,
        Workspace8,
        Workspace9,
        WorkspaceNext,
        WorkspacePrev,
        ToggleSidebar,
        ReopenClosed,
        RenameTab,
        ToggleOverview,
        ToggleQuick,
        ImproveJarvis,
        ToggleTasks,
        RecentTabBack,
        NewWork,
        AddRepository,
        FontBigger,
        FontSmaller,
        FontReset,
        OpenConfig,
        OpenSettings,
        ToggleFiles,
        ToggleChanges,
        ToggleHistory,
        RedrawTerminal,
        ToggleLock,
        ReplaceHost,
        ToggleConversation,
    ]
);

pub(crate) const TOPBAR_HEIGHT: f32 = 40.0;
pub(crate) const PANE_TITLE_HEIGHT: f32 = 32.0;
pub(crate) const DIVIDER: f32 = 6.0;
// 信号機のボタン（閉じる・しまう・広げる）を避ける幅
pub(crate) const TRAFFIC_LIGHT_SPACE: f32 = 78.0;
pub(crate) const NOTIFY_INTERVAL: Duration = Duration::from_secs(3);

pub(crate) struct Session {
    pub(crate) id: u64,
    pub(crate) view: Entity<TerminalView>,
    pub(crate) workspace: String,
    pub(crate) last_notify: Option<Instant>,
    pub(crate) _subscriptions: [Subscription; 2],
}

// ドラッグしているタブ。落とした枠の端なら分割し、真ん中ならその枠のタブにする
#[derive(Clone)]
pub struct DraggedTab {
    pub(crate) id: u64,
    pub(crate) label: String,
}

impl DraggedTab {
    pub(crate) fn new(id: u64, label: String) -> Self {
        DraggedTab { id, label }
    }
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(p.accent)
            .bg(p.accent_fill)
            .text_sm()
            .text_color(p.text)
            .font_family(cx.global::<Appearance>().font.family.clone())
            .child(self.label.clone())
    }
}

pub(crate) struct Rename {
    pub(crate) id: u64,
    pub(crate) input: Entity<TextInput>,
    pub(crate) _subscription: Subscription,
}

pub(crate) struct DividerDrag {
    pub(crate) workspace: String,
    pub(crate) path: Vec<usize>,
    pub(crate) index: usize,
    pub(crate) axis: Axis,
    pub(crate) last: Point<Pixels>,
}

pub struct TerpApp {
    pub(crate) focus: FocusHandle,
    pub(crate) sessions: Vec<Session>,
    pub(crate) files: Vec<crate::filetabs::FileTab>,
    // 小さいターミナル（左の一覧に出さない端末）
    pub(crate) quick: crate::quick::Quick,
    pub(crate) board: crate::taskboard::Board,
    pub(crate) next_id: u64,
    pub(crate) layouts: HashMap<String, Layout>,
    pub(crate) recent: Vec<u64>,
    pub(crate) projects: Projects,
    pub(crate) sidebar: bool,
    pub(crate) sidebar_width: f32,
    pub(crate) sidebar_drag: Option<(f32, f32)>,
    pub(crate) font_delta: f32,
    pub(crate) ui: UiState,
    pub(crate) saved_ui: Option<UiState>,
    pub(crate) rename: Option<Rename>,
    pub(crate) config_mtime: Option<SystemTime>,
    pub(crate) notice: Option<String>,
    pub(crate) dock_count: usize,
    pub(crate) drag: Option<DividerDrag>,
    pub(crate) split_bounds: Rc<RefCell<HashMap<Vec<usize>, Bounds<Pixels>>>>,
    pub(crate) pane_bounds: HashMap<u64, Bounds<Pixels>>,
    pub(crate) drop_hint: Option<(u64, Side)>,
    pub(crate) host: Option<Arc<HostClient>>,
    pub(crate) menu: Option<crate::overlay::Menu>,
    pub(crate) repos: HashMap<String, Vec<crate::git::Worktree>>,
    pub(crate) repos_loading: bool,
    pub(crate) agents: Vec<crate::agents::Agent>,
    pub(crate) overview: Option<crate::overview::Overview>,
    pub(crate) overview_tab_memory: Option<String>,
    pub(crate) settings: Option<crate::settings::Settings>,
    pub(crate) theme_ai: Option<crate::themeai::ThemeAi>,
    pub(crate) swipe: crate::sidebar::Swipe,
    pub(crate) sidebar_state: crate::sidebar::SidebarState,
    pub(crate) backdrop: Backdrop,
    // 題名の自動の予測。次に見る時刻と、断られたときに休む期限
    pub(crate) auto_title_next: Instant,
    pub(crate) auto_title_paused_until: Option<Instant>,
    pub(crate) panel: Option<crate::rightpanel::RightPanel>,
    pub(crate) pets: crate::pets::Pets,
    // よく戻るタブ。タブごとの訪れた時刻（3秒以上とどまったものだけ）と、今いるタブ
    pub(crate) visits: HashMap<u64, Vec<Instant>>,
    pub(crate) current_visit: Option<(u64, Instant)>,
    pub(crate) offers: crate::offers::Offers,
    // 常駐のプロセスが古い版のまま動いている（入れ替えの案内を出す）
    pub(crate) host_outdated: bool,
    pub(crate) selfedit: crate::selfedit_view::SelfEdit,
    pub(crate) relaunch: crate::relaunch::Relaunch,
    // 常駐のプロセスを入れ替えている間は、控えを書かない
    pub(crate) replacing: bool,
    // 右下に数秒出す知らせ
    pub(crate) toast: Option<(String, Instant)>,
    // 閉じた許可のカード（同じ画面の間は出し直さない）
    pub(crate) dismissed_prompts: HashMap<u64, String>,
    pub(crate) poll_count: u64,
    pub(crate) intel_running: bool,
    pub(crate) expanded_subagents: std::collections::HashSet<u64>,
    // シェルの pid ごとの claude の会話（15秒使い回す）
    pub(crate) claude_cache: Option<(Instant, HashMap<i32, (String, Option<PathBuf>)>)>,
    pub(crate) dialog: Option<crate::overlay::Dialog>,
    // 端末ごとの会話の画面と、その出し分け（conversation.rs）
    pub(crate) conversations: HashMap<u64, (Entity<crate::conversation::ConversationView>, Vec<Subscription>)>,
    pub(crate) conversation_state: crate::conversation::ConversationState,
    // タスクから始める作業（workstart.rs）と、フォーム（formpanel.rs）
    pub(crate) work: crate::workstart::WorkStart,
    pub(crate) forms: crate::formpanel::FormState,
    pub(crate) _poll: Task<()>,
}

pub fn load_appearance(font_delta: f32, cx: &mut App) {
    let (config, error) = Config::load(&config_path());
    let appearance = Appearance::build(config, error, font_delta, cx);
    cx.set_global(appearance);
}

pub fn background_appearance(cx: &App) -> WindowBackgroundAppearance {
    let config = &cx.global::<Appearance>().config;
    // ぼかしは dock::set_blur_radius で半径を指定して掛ける
    if config.background_opacity >= 1.0 { WindowBackgroundAppearance::Opaque } else { WindowBackgroundAppearance::Transparent }
}

// Dock のアイコンをテーマの色で描く。上下の背景が同じなら下を少し暗くする
pub fn apply_dock_icon(cx: &App) {
    let a = cx.global::<Appearance>();
    if !a.config.themed_icon {
        crate::dock::set_dock_icon(None);
        crate::dock::set_bundle_icon(None);
        return;
    }
    let c = &a.chrome;
    let hex = |r: crate::config::Rgb| format!("#{:02x}{:02x}{:02x}", r.0, r.1, r.2);
    let top = c.term_bg;
    let mut bottom = c.bg;
    if bottom == top {
        let dim = |v: u8| v.saturating_sub(((v as f32 * 0.1).round() as u8).max(1));
        bottom = crate::config::Rgb(dim(top.0), dim(top.1), dim(top.2));
    }
    let svg = crate::dock::icon_svg(&hex(top), &hex(bottom), &hex(c.accent), &hex(c.text_muted), &hex(c.text));
    crate::dock::set_dock_icon(Some(&svg));
    crate::dock::set_bundle_icon(Some(svg));
}

// 全画面のときに窓の後ろへ敷く壁紙。全画面に入るたびに読み直す。
// 全画面になりうる窓（端末の窓・タスクの窓）が1つずつ持つ
#[derive(Default)]
pub(crate) struct Backdrop {
    path: Option<std::path::PathBuf>,
    requested: bool,
    task: Option<Task<()>>,
}

// 全画面で、背景を透かしているときだけ壁紙を敷く。全画面に入ったら読み直し、抜けたら次に備えて忘れる。
// 返した絵は窓の根の最初の子に置き、色の付いた面をその上に重ねる
pub(crate) fn render_backdrop<T: 'static>(slot: fn(&mut T) -> &mut Backdrop, view: &mut T, window: &mut Window, cx: &mut Context<T>) -> Option<AnyElement> {
    if !window.is_fullscreen() {
        slot(view).requested = false;
        return None;
    }
    let config = &cx.global::<Appearance>().config;
    if config.background_opacity >= 1.0 {
        return None;
    }
    if !slot(view).requested {
        slot(view).requested = true;
        let blur = config.background_blur.radius();
        if let Some((source, width)) = crate::wallpaper::current() {
            let task = cx.background_executor().spawn(async move { crate::wallpaper::prepare(&source, blur, width) });
            slot(view).task = Some(cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |view, cx| {
                    slot(view).path = result.ok();
                    cx.notify();
                });
            }));
        }
    }
    let path = slot(view).path.clone()?;
    // ぼかした縁が見えないよう、窓より少し大きく敷く
    Some(
        div()
            .absolute()
            .top(px(-24.0))
            .bottom(px(-24.0))
            .left(px(-24.0))
            .right(px(-24.0))
            .child(gpui::img(path).size_full().object_fit(gpui::ObjectFit::Cover))
            .into_any_element(),
    )
}

pub fn apply_blur(cx: &App) {
    let config = &cx.global::<Appearance>().config;
    let radius = if config.background_opacity < 1.0 { config.background_blur.radius() } else { 0 };
    crate::dock::set_blur_radius(radius);
    crate::dock::set_shadow(config.background_opacity >= 1.0);
    apply_dock_icon(cx);
}

pub(crate) fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

// 作業場所をホームからの書き方に縮める
pub fn short_path(path: &Path) -> String {
    let home = home_dir();
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

// 控えの中で、ファイルのタブを指す番号の始まり（シェルの番号はこれより小さい）
pub(crate) const FILE_TAB_KEY: u64 = 1 << 60;

#[derive(Clone)]
pub(crate) struct Palette {
    pub(crate) bg: Hsla,
    pub(crate) term_bg: Hsla,
    pub(crate) hover: Hsla,
    pub(crate) active: Hsla,
    pub(crate) border: Hsla,
    pub(crate) text: Hsla,
    pub(crate) muted: Hsla,
    pub(crate) accent: Hsla,
    pub(crate) accent_fill: Hsla,
    pub(crate) accent_fill_dim: Hsla,
    pub(crate) accent_fill_work: Hsla,
    pub(crate) card: Hsla,
    pub(crate) warning: Hsla,
    pub(crate) success: Hsla,
    pub(crate) info: Hsla,
    pub(crate) danger: Hsla,
    pub(crate) solid_bg: Hsla,
    pub(crate) on_accent: Hsla,
}

pub(crate) fn text_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

pub(crate) fn show_notification(id: u64, title: String, body: String, cx: &mut App) {
    cx.show_system_notification(SystemNotification { tag: format!("terp-{id}").into(), title: title.into(), body: body.into(), actions: Vec::new() });
    // GPUI の通知は音を付けずに出す。音を鳴らす設定のときは、macOS の警告音を鳴らす
    if cx.global::<Appearance>().config.notify_sound {
        objc2_app_kit::NSBeep();
    }
}

pub(crate) fn palette(cx: &App) -> Palette {
    let a = cx.global::<Appearance>();
    let c = &a.chrome;
    let opacity = a.opacity();
    Palette {
        bg: hsla(c.bg, opacity),
        term_bg: hsla(c.term_bg, opacity),
        hover: hsla(c.bg_hover, 1.0),
        active: hsla(c.bg_active, 1.0),
        border: hsla(c.border, 1.0),
        text: hsla(c.text, 1.0),
        muted: hsla(c.text_muted, 1.0),
        accent: hsla(c.accent, 1.0),
        accent_fill: hsla(c.bg.mix(c.accent, c.accent_fill), 1.0),
        accent_fill_dim: hsla(c.bg.mix(c.accent, c.accent_fill * 12.0 / 22.0), 1.0),
        accent_fill_work: hsla(c.bg.mix(c.accent, c.accent_fill * 12.0 / 22.0), 1.0),
        card: hsla(c.bg_hover, 0.45),
        warning: hsla(a.theme.palette[3], 1.0),
        success: hsla(a.theme.palette[2], 1.0),
        info: hsla(a.theme.palette[4], 1.0),
        danger: hsla(a.theme.palette[1], 1.0),
        solid_bg: hsla(c.bg, 1.0),
        on_accent: hsla(crate::config::readable_on(c.accent, &[crate::config::BLACK, crate::config::WHITE]), 1.0),
    }
}

// 端末の印。エージェントは 考え中（強調色の輪）・許可待ち（黄の「!」）・終わった（緑）、
// シェルは 出力中（緑）・裏で出力があった（青）・通知あり（黄）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mark {
    Agent(AgentState),
    Output,
    Unread,
    Bell,
    None,
}

pub(crate) fn mark_of(view: &TerminalView) -> Mark {
    if view.is_agent() {
        return match view.agent_state() {
            AgentState::Idle if view.unseen_bell => Mark::Bell,
            state => Mark::Agent(state),
        };
    }
    if view.unseen_bell {
        Mark::Bell
    } else if view.outputting() {
        Mark::Output
    } else if view.unread {
        Mark::Unread
    } else {
        Mark::None
    }
}

pub(crate) fn mark_dot(mark: Mark, p: &Palette) -> Option<AnyElement> {
    let (color, text) = match mark {
        Mark::Agent(AgentState::Working) => {
            return Some(div().flex_none().size(px(9.0)).rounded_full().border_2().border_color(p.accent).into_any_element());
        }
        Mark::Agent(AgentState::Waiting) => (p.warning, "!"),
        Mark::Agent(AgentState::Done) => (p.success, ""),
        Mark::Agent(AgentState::Idle) => {
            return Some(div().flex_none().size(px(7.0)).rounded_full().border_1().border_color(p.muted).into_any_element());
        }
        Mark::Output => (p.success, ""),
        Mark::Unread => (p.info, ""),
        Mark::Bell => (p.warning, ""),
        Mark::None => return None,
    };
    let mark = text;
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(if mark.is_empty() { 7.0 } else { 13.0 }))
            .rounded_full()
            .bg(color)
            .text_color(p.bg)
            .text_size(px(10.0))
            .font_weight(FontWeight::BOLD)
            .child(mark)
            .into_any_element(),
    )
}

impl TerpApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let poll = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update_in(cx, |app, window, cx| app.poll(window, cx)).is_err() {
                    break;
                }
            }
        });
        // 通知を押したら、その端末へ移る
        let handle = window.window_handle();
        let weak = cx.entity().downgrade();
        cx.on_system_notification_response(move |response, cx| {
            let Some(id) = response.tag.strip_prefix("terp-").and_then(|s| s.parse::<u64>().ok()) else { return };
            let weak = weak.clone();
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                let _ = weak.update(cx, |app, cx| app.select(id, window, cx));
            });
            cx.activate(true);
        });
        let ui = UiState::load();
        load_appearance(ui.font_delta as f32, cx);
        let mut app = TerpApp {
            focus: cx.focus_handle(),
            sessions: Vec::new(),
            files: Vec::new(),
            quick: crate::quick::Quick::restored(ui.quick.as_ref()),
            board: crate::taskboard::Board::restored(ui.board.as_ref()),
            next_id: 1,
            layouts: HashMap::new(),
            recent: Vec::new(),
            projects: Projects::load(),
            sidebar: !ui.sidebar_hidden,
            sidebar_width: ui.sidebar_width,
            sidebar_drag: None,
            font_delta: ui.font_delta as f32,
            saved_ui: Some(ui.clone()),
            ui,
            rename: None,
            config_mtime: mtime(&config_path()),
            notice: None,
            dock_count: 0,
            drag: None,
            split_bounds: Rc::default(),
            pane_bounds: HashMap::new(),
            drop_hint: None,
            host: None,
            menu: None,
            dialog: None,
            conversations: HashMap::new(),
            conversation_state: Default::default(),
            work: Default::default(),
            forms: Default::default(),
            repos: HashMap::new(),
            repos_loading: false,
            agents: Vec::new(),
            overview: None,
            overview_tab_memory: None,
            settings: None,
            theme_ai: None,
            swipe: crate::sidebar::Swipe::default(),
            sidebar_state: crate::sidebar::SidebarState::new(cx),
            backdrop: Backdrop::default(),
            auto_title_next: Instant::now() + Duration::from_secs(60),
            auto_title_paused_until: None,
            panel: None,
            pets: Default::default(),
            visits: HashMap::new(),
            current_visit: None,
            offers: Default::default(),
            host_outdated: false,
            selfedit: Default::default(),
            relaunch: Default::default(),
            replacing: false,
            toast: None,
            dismissed_prompts: HashMap::new(),
            poll_count: 0,
            intel_running: false,
            expanded_subagents: Default::default(),
            claude_cache: None,
            _poll: poll,
        };
        match HostClient::connect() {
            Ok((host, sessions)) => {
                app.host_outdated = host.outdated() && !sessions.is_empty();
                app.host = Some(host);
                if sessions.is_empty() {
                    app.restore_from_snapshot(window, cx);
                } else {
                    app.restore_sessions(sessions, window, cx);
                }
            }
            Err(err) => {
                app.notice = Some(format!("終了後もシェルを残す常駐のプロセスを使えない（{err}）。この窓を閉じるとシェルも終わる"));
            }
        }
        // 枠にタブが無くても、左の一覧に端末があれば新しく開かない（タブから外していたもの）
        match app.active_id() {
            Some(id) => app.select(id, window, cx),
            None if app.workspace_ids(&app.workspace()).is_empty() => app.open_terminal(home_dir(), window, cx),
            None => {}
        }
        app.refresh_repos(cx);
        app.refresh_agents(cx);
        // 窓に戻ったら、リポジトリとエージェントを探し直す
        cx.observe_window_activation(window, |app, window, cx| {
            if window.is_window_active() {
                app.refresh_repos(cx);
                app.refresh_agents(cx);
                // 見えている端末の大きさを送り直す（別の terp の窓が違う大きさにしていたときのため）
                let visible: Vec<u64> = app.layout().map(|l| l.visible()).unwrap_or_default();
                for s in app.sessions.iter().filter(|s| visible.contains(&s.id) || app.is_quick(s.id)) {
                    s.view.read(cx).terminal.resend_size();
                }
            }
        })
        .detach();
        // 残タスクの取得。タスクの窓を閉じていても裏で続け、1回済むたびに出している窓を新しくする
        let service = app.board.service.clone();
        let host = app.board.host.clone();
        // 終了するときは、このアプリが起動した受け口の常駐も止める
        let stopper = host.clone();
        cx.on_app_quit(move |_, _| {
            let stopper = stopper.clone();
            async move { stopper.stop() }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                let worker = service.clone();
                let host = host.clone();
                let command = cx.update(|cx| cx.global::<crate::appearance::Appearance>().config.work_inbox_command.clone());
                cx.background_executor()
                    .spawn(async move {
                        use crate::tasks::host::HostState;
                        // 表示のみのとき（以前の常駐か別のこのアプリが担当）は、受け口の常駐も起動しない
                        if worker.snapshot().status.read_only.is_none() {
                            let state = host.ensure(&command, crate::git::login_env());
                            worker.set_host_state(&state);
                            if state == HostState::Started {
                                // 起動した直後は接続先がまだ書かれていないため、少し待ってから読む
                                std::thread::sleep(Duration::from_secs(3));
                            }
                        }
                        let cfg = worker.config();
                        worker.poll_once(&crate::tasks::service::ask_claude(&cfg.judge_model, cfg.judge_timeout_sec));
                    })
                    .await;
                if this.update(cx, |app, cx| app.refresh_board(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(service.config().poll_interval_sec)).await;
            }
        })
        .detach();
        // タスクの窓は、起動のたびに出す。前に閉じていても出し、位置と大きさは前のものを使う。
        // 新しい版へ入れ替えた直後だけは、入れ替える前に出していたかに従う
        app.finish_relaunch(crate::relaunch::take_pending(), window, cx);
        app
    }

    pub(crate) fn workspace(&self) -> String {
        self.projects.active_workspace.clone()
    }

    pub(crate) fn layout(&self) -> Option<&Layout> {
        self.layouts.get(&self.workspace())
    }

    pub(crate) fn layout_mut(&mut self) -> &mut Layout {
        let ws = self.workspace();
        self.layouts.entry(ws).or_default()
    }

    pub(crate) fn session(&self, id: u64) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub(crate) fn active_id(&self) -> Option<u64> {
        self.layout().and_then(|l| l.active_tab()).filter(|id| self.session(*id).is_some() || self.file_tab(*id).is_some())
    }

    pub(crate) fn workspace_ids(&self, workspace: &str) -> Vec<u64> {
        self.sessions.iter().filter(|s| s.workspace == workspace && !self.is_quick(s.id)).map(|s| s.id).collect()
    }

    pub(crate) fn is_visible(&self, id: u64) -> bool {
        if self.is_quick(id) {
            return self.quick.visible();
        }
        self.session(id).is_some_and(|s| s.workspace == self.workspace())
            && self.layout().is_some_and(|l| l.visible().contains(&id))
    }

    pub(crate) fn reload_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        load_appearance(self.font_delta, cx);
        crate::bind_keys(cx);
        window.set_background_appearance(background_appearance(cx));
        apply_blur(cx);
        cx.refresh_windows();
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_screen(window, cx);
    }

    pub(crate) fn set_font_delta(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        let base = cx.global::<Appearance>().config.font_size;
        self.font_delta = delta.clamp(6.0 - base, 40.0 - base).round();
        self.reload_appearance(window, cx);
    }

    pub(crate) fn open_config(&mut self, _: &OpenConfig, _window: &mut Window, cx: &mut Context<Self>) {
        let path = config_path();
        if !path.exists() {
            let _ = std::fs::create_dir_all(crate::config::config_dir());
            let _ = std::fs::write(&path, "{}\n");
        }
        cx.open_with_system(&path);
    }

}

impl Focusable for TerpApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerpApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::terminal_view::next_frame();
        let p = palette(cx);
        let font = cx.global::<Appearance>().font.clone();
        let error = cx.global::<Appearance>().error.clone().or_else(|| self.notice.clone());
        let root = self.layout().map(|l| l.root.clone()).unwrap_or(Node::Leaf(1));
        if !self.layouts.contains_key(&self.workspace()) {
            self.layout_mut();
        }
        let panes = self.render_node(&root, Vec::new(), &p, window, cx);
        let wallpaper = render_backdrop(|app: &mut TerpApp| &mut app.backdrop, self, window, cx);

        div()
            .key_context("Terp")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_row()
            .font_family(font.family.clone())
            .text_color(p.text)
            .relative()
            .children(wallpaper)
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_drag_end))
            .on_action(cx.listener(Self::new_terminal))
            .on_action(cx.listener(|app, _: &ToggleQuick, window, cx| app.toggle_quick(window, cx)))
            .on_action(cx.listener(|app, _: &ImproveJarvis, window, cx| app.open_selfedit_dialog(window, cx)))
            .on_action(cx.listener(|app, _: &ToggleTasks, window, cx| app.toggle_board(window, cx)))
            .on_action(cx.listener(|app, _: &ToggleConversation, window, cx| app.toggle_active_conversation(window, cx)))
            .on_action(cx.listener(Self::split_right))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::recent_tab))
            .on_action(cx.listener(Self::next_attention))
            .on_action(cx.listener(Self::open_config))
            .on_action(cx.listener(Self::reopen_closed))
            .on_action(cx.listener(|app, _: &OpenSettings, w, cx| app.open_settings(w, cx)))
            .on_action(cx.listener(|app, _: &ReplaceHost, w, cx| app.replace_host_dialog(w, cx)))
            .on_action(cx.listener(|app, _: &ToggleLock, _, cx| {
                let pane = app.layout().map(|l| l.active_pane);
                if let Some(pane) = pane {
                    app.layout_mut().toggle_lock(pane);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|app, _: &RedrawTerminal, _, cx| {
                if let Some(s) = app.active_id().and_then(|id| app.session(id)) {
                    s.view.update(cx, |v, cx| {
                        v.terminal.redraw();
                        cx.notify();
                    });
                }
            }))
            .on_action(cx.listener(|app, _: &ToggleFiles, w, cx| app.toggle_panel(crate::rightpanel::PanelKind::Files, w, cx)))
            .on_action(cx.listener(|app, _: &ToggleChanges, w, cx| app.toggle_panel(crate::rightpanel::PanelKind::Changes, w, cx)))
            .on_action(cx.listener(|app, _: &ToggleHistory, w, cx| app.toggle_panel(crate::rightpanel::PanelKind::History, w, cx)))
            .on_action(cx.listener(|app, _: &ToggleOverview, w, cx| app.toggle_overview(w, cx)))
            .on_action(cx.listener(|app, _: &RecentTabBack, _, cx| app.cycle_overview_tab(-1, cx)))
            .on_action(cx.listener(|app, _: &NewWork, w, cx| app.new_work_dialog(None, w, cx)))
            .on_action(cx.listener(|app, _: &AddRepository, w, cx| app.prompt_add_repo(w, cx)))
            .on_action(cx.listener(Self::rename_active))
            .on_action(cx.listener(|app, _: &NextTab, w, cx| app.cycle_tab(1, w, cx)))
            .on_action(cx.listener(|app, _: &PrevTab, w, cx| app.cycle_tab(-1, w, cx)))
            .on_action(cx.listener(|app, _: &PaneLeft, w, cx| app.focus_neighbor(Direction::Left, w, cx)))
            .on_action(cx.listener(|app, _: &PaneRight, w, cx| app.focus_neighbor(Direction::Right, w, cx)))
            .on_action(cx.listener(|app, _: &PaneUp, w, cx| app.focus_neighbor(Direction::Up, w, cx)))
            .on_action(cx.listener(|app, _: &PaneDown, w, cx| app.focus_neighbor(Direction::Down, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab1, w, cx| app.select_index(0, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab2, w, cx| app.select_index(1, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab3, w, cx| app.select_index(2, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab4, w, cx| app.select_index(3, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab5, w, cx| app.select_index(4, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab6, w, cx| app.select_index(5, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab7, w, cx| app.select_index(6, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab8, w, cx| app.select_index(7, w, cx)))
            .on_action(cx.listener(|app, _: &SelectTab9, w, cx| app.select_index(8, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace1, w, cx| app.workspace_index(0, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace2, w, cx| app.workspace_index(1, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace3, w, cx| app.workspace_index(2, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace4, w, cx| app.workspace_index(3, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace5, w, cx| app.workspace_index(4, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace6, w, cx| app.workspace_index(5, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace7, w, cx| app.workspace_index(6, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace8, w, cx| app.workspace_index(7, w, cx)))
            .on_action(cx.listener(|app, _: &Workspace9, w, cx| app.workspace_index(8, w, cx)))
            .on_action(cx.listener(|app, _: &WorkspaceNext, w, cx| app.cycle_workspace(1, w, cx)))
            .on_action(cx.listener(|app, _: &WorkspacePrev, w, cx| app.cycle_workspace(-1, w, cx)))
            .on_action(cx.listener(|app, _: &ToggleSidebar, _, cx| {
                app.sidebar = !app.sidebar;
                cx.notify();
            }))
            .on_action(cx.listener(|app, _: &FontBigger, w, cx| app.set_font_delta(app.font_delta + 1.0, w, cx)))
            .on_action(cx.listener(|app, _: &FontSmaller, w, cx| app.set_font_delta(app.font_delta - 1.0, w, cx)))
            .on_action(cx.listener(|app, _: &FontReset, w, cx| app.set_font_delta(0.0, w, cx)))
            .when(self.sidebar, |d| d.child(self.render_sidebar_frame(&p, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(p.term_bg)
                    .child(self.render_topbar(&p, cx))
                    .child(div().flex_1().min_h_0().flex().px_2().pb_2().relative().child(panes).child(self.render_quick_button(&p, cx)))
                    .when_some(error, |d, error| {
                        d.child(div().flex_none().px_3().py_1().text_xs().bg(p.active).text_color(p.warning).child(error))
                    }),
            )
            .children(self.render_form_panel(&p, cx))
            .children(self.render_right_panel(&p, cx))
            .children(self.render_overview(&p, window, cx))
            .children(self.render_settings(&p, cx))
            .children(self.render_theme_ai(&p, cx))
            .children(self.render_permission_cards(&p, cx))
            .children(self.render_offer(&p, cx))
            .children(self.render_host_offer(&p, cx))
            .children(self.render_selfedit(&p, cx))
            .children(self.render_selfedit_panel(&p, cx))
            .children(self.render_toast(&p))
            .children(self.render_menu(&p, cx))
            .children(self.render_dialog(&p, cx))
            .children(self.render_kanban(&p, cx))
            .children(self.render_picker(&p, cx))
    }
}
