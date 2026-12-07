// 新しい版への入れ替え（気づかれない再起動）。入れた版を見張り、利用者が席を外している間に、画面の状態を残して開き直す。
// シェルは常駐のプロセスが持つため、開き直しても端末の中身と動いている処理は消えない。
// 採らなかった案: 動いたまま Rust のコードを差し替える（動的ライブラリの読み直し）。型の配置が版ごとに変わりうるため壊れやすく、
// gpui の部品が持つ状態も引き継げない。
use crate::app::*;
use gpui::{Context, Window};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 入れ替えの直後に引き継ぐ控えを、読んでよい古さの上限。これより古い控えは、前回の失敗の残りとみなして捨てる。
const HANDOFF_MAX_AGE_SECS: u64 = 120;
/// 入れた版を見に行く間隔（秒。見回りは1秒ごと）。
pub(crate) const CHECK_EVERY: u64 = 30;
/// 入れ替えの最中の版を読まないよう、版が変わったのを見てから、この時間は待つ。
const SETTLE: Duration = Duration::from_secs(20);

/// 開き直したときに、前の状態へ戻すための控え。開き直した側が1回だけ読み、読んだら消す。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Handoff {
    pub at: u64,
    /// Jarvis が前面にあったか。前面に無かったなら、前に出さずに開き直す
    pub active: bool,
    pub fullscreen: bool,
    pub board: bool,
    pub quick: bool,
    /// 読んでいない印（常駐のプロセスでのシェルの番号, 出力の印, 通知の印）
    pub marks: Vec<(u64, bool, bool)>,
}

// 開き直した直後の窓を、前に出さずに開くか。最初の窓とタスクの窓を開き終えたら下ろす
static BACKGROUND: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Option<Handoff>> = Mutex::new(None);

pub fn handoff_path() -> PathBuf {
    let state = std::env::var_os("JARVIS_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| crate::config::home_dir().join(".local/state"));
    state.join("jarvis/relaunch.json")
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// 起動の初めに1回呼ぶ。新しすぎず古すぎない控えがあれば預かり、ファイルは消す。
pub fn take_handoff_at(path: &Path, now: u64) -> Option<Handoff> {
    let text = std::fs::read_to_string(path).ok()?;
    let _ = std::fs::remove_file(path);
    let handoff: Handoff = serde_json::from_str(&text).ok()?;
    (now.saturating_sub(handoff.at) <= HANDOFF_MAX_AGE_SECS).then_some(handoff)
}

pub fn begin_startup() {
    let handoff = take_handoff_at(&handoff_path(), now_secs());
    BACKGROUND.store(handoff.as_ref().is_some_and(|h| !h.active), Ordering::Relaxed);
    *PENDING.lock().unwrap() = handoff;
}

/// 開き直した直後で、窓を前に出さずに開くとき true。
pub fn background() -> bool {
    BACKGROUND.load(Ordering::Relaxed)
}

pub fn take_pending() -> Option<Handoff> {
    BACKGROUND.store(false, Ordering::Relaxed);
    PENDING.lock().unwrap().take()
}

fn save_handoff(path: &Path, handoff: &Handoff) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(handoff).map_err(std::io::Error::other)?)?;
    std::fs::rename(tmp, path)
}

/// 開き直した直後に、前に出さずに開いた窓を、ほかのアプリの窓の後ろへ回す。
/// gpui は窓を作るときに必ず前へ並べる（前に出す指定を外しても、入力の先にしないだけ）ため、作った直後に後ろへ回す。
/// 採らなかった案: アプリごと隠す。前に見えていた窓まで消えて見えるため。
pub fn send_to_back(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return };
    let view = appkit.ns_view.as_ptr() as *mut objc2::runtime::AnyObject;
    unsafe {
        let ns_window: *mut objc2::runtime::AnyObject = objc2::msg_send![view, window];
        if !ns_window.is_null() {
            let _: () = objc2::msg_send![ns_window, orderBack: std::ptr::null_mut::<objc2::runtime::AnyObject>()];
        }
    }
}

/// 動いている実行ファイルの印。入れ替えると、同じ場所に別のファイルが置かれ、印が変わる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    ino: u64,
    mtime: i64,
}

impl Stamp {
    pub fn of(path: &Path) -> Option<Stamp> {
        std::fs::metadata(path).ok().map(|m| Stamp { ino: m.ino(), mtime: m.mtime() })
    }
}

/// 実行ファイルから .app を探す。cargo run などで .app の外から動かしたときは None（入れ替えない）。
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let app = exe.parent()?.parent()?.parent()?;
    (app.extension()? == "app").then(|| app.to_path_buf())
}

/// HID の最後の入力からの経過（ioreg の HIDIdleTime はナノ秒）。キー・マウスの見張りの許可は要らない。
pub fn parse_hid_idle(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.contains("\"HIDIdleTime\""))?;
    let value: u64 = line.split('=').nth(1)?.trim().parse().ok()?;
    Some(value / 1_000_000_000)
}

fn system_idle_secs() -> Option<u64> {
    let out = std::process::Command::new("/usr/sbin/ioreg").args(["-c", "IOHIDSystem", "-d", "4"]).output().ok()?;
    parse_hid_idle(&String::from_utf8_lossy(&out.stdout))
}

/// 入れ替えてよいか。待つ理由があれば、それを返す。
pub fn hold_reason(idle_secs: Option<u64>, idle_limit_secs: u64, busy: Option<&'static str>) -> Option<&'static str> {
    if idle_limit_secs == 0 {
        return Some("自動の入れ替えを切っている");
    }
    if let Some(busy) = busy {
        return Some(busy);
    }
    match idle_secs {
        None => Some("操作のない時間を読めない"),
        Some(s) if s < idle_limit_secs => Some("操作している"),
        Some(_) => None,
    }
}

pub(crate) struct Relaunch {
    exe: Option<PathBuf>,
    bundle: Option<PathBuf>,
    started: Option<Stamp>,
    // 版が変わったのを最初に見た時刻
    changed_at: Option<Instant>,
    checking: bool,
}

impl Default for Relaunch {
    fn default() -> Self {
        let exe = std::env::current_exe().ok();
        let bundle = exe.as_deref().and_then(bundle_of);
        let started = exe.as_deref().and_then(Stamp::of);
        Relaunch { exe, bundle, started, changed_at: None, checking: false }
    }
}

impl Relaunch {
    /// 新しい版が入っていて、入れ替えを待っているか。
    pub fn ready(&self) -> bool {
        self.changed_at.is_some_and(|t| t.elapsed() >= SETTLE)
    }

    fn installed_changed(&self) -> bool {
        let (Some(exe), Some(started)) = (&self.exe, self.started) else { return false };
        Stamp::of(exe).is_some_and(|now| now != started)
    }
}

impl TerpApp {
    // 開き直すと消えるもの（書きかけの入力・保存していないファイル・裏の改修）があれば、その名前を返す
    fn relaunch_busy(&self, cx: &gpui::App) -> Option<&'static str> {
        if crate::filetabs::UNSAVED.load(Ordering::Relaxed) > 0 {
            return Some("保存していないファイルがある");
        }
        if self.selfedit_busy() {
            return Some("改修を進めている");
        }
        if self.replacing {
            return Some("常駐のプロセスを入れ替えている");
        }
        if self.dialog.is_some() || self.rename.is_some() || self.settings.is_some() || self.theme_ai.is_some() || self.menu.is_some() || self.selfedit_panel_open() {
            return Some("画面に開いている入力がある");
        }
        if self.board.editing(cx) {
            return Some("タスクの画面で入力している");
        }
        None
    }

    /// 見回りから呼ぶ。新しい版が入っていて、利用者が席を外していれば開き直す。
    pub(crate) fn check_relaunch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.relaunch.bundle.is_none() || self.relaunch.checking {
            return;
        }
        if self.relaunch.changed_at.is_none() {
            if self.relaunch.installed_changed() {
                self.relaunch.changed_at = Some(Instant::now());
            }
            return;
        }
        if !self.relaunch.ready() {
            return;
        }
        let limit = cx.global::<crate::appearance::Appearance>().config.quiet_restart_idle_minutes as u64 * 60;
        let busy = self.relaunch_busy(cx).or_else(|| {
            // 裏にある全画面の窓を抜けたり戻したりすると、macOS がその画面へ切り替えて見せてしまうため、前面にある間だけ入れ替える
            (window.is_fullscreen() && !window.is_window_active()).then_some("全画面のまま裏にある")
        });
        if hold_reason(Some(u64::MAX), limit, busy).is_some() {
            return;
        }
        self.relaunch.checking = true;
        cx.spawn_in(window, async move |this, cx| {
            let idle = cx.background_executor().spawn(async move { system_idle_secs() }).await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.relaunch.checking = false;
                // 待っている間に入力を始めたかもしれないため、もう一度確かめる
                let behind = window.is_fullscreen() && !window.is_window_active();
                if !behind && hold_reason(idle, limit, app.relaunch_busy(cx)).is_none() {
                    app.relaunch_now(window, cx);
                }
            });
        })
        .detach();
    }

    /// 状態を書き残してから終わり、終わり切ったら同じ .app を開き直す。
    pub(crate) fn relaunch_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bundle) = self.relaunch.bundle.clone() else {
            return self.show_toast(".app から起動していないため、開き直せません".into(), cx);
        };
        // 終了の確認でやめられると、開き直す側だけが待ち続け、後で普通に終えたときに勝手に開くため、先に断る
        if crate::filetabs::UNSAVED.load(Ordering::Relaxed) > 0 {
            return self.show_toast("保存していないファイルがあるため、開き直せません".into(), cx);
        }
        let board_active = self.board.window.as_ref().is_some_and(|w| w.update(cx, |_, w, _| w.is_window_active()).unwrap_or(false));
        let marks = self
            .sessions
            .iter()
            .filter_map(|s| {
                let v = s.view.read(cx);
                let host = v.terminal.remote_id()?;
                (v.unread || v.unseen_bell).then_some((host, v.unread, v.unseen_bell))
            })
            .collect();
        let handoff = Handoff {
            at: now_secs(),
            active: window.is_window_active() || board_active,
            fullscreen: window.is_fullscreen(),
            board: self.board.window.is_some(),
            quick: self.quick.visible(),
            marks,
        };
        self.remember_window(window, cx);
        self.persist(cx);
        self.write_snapshot(cx);
        if let Err(err) = save_handoff(&handoff_path(), &handoff) {
            return self.show_toast(format!("開き直すための控えを書けません: {err}"), cx);
        }
        // 終わるのを待ってから開く。先に開くと、1つだけ動かす決まりで新しい側がすぐ終わるため
        let open = if handoff.active { "open -a" } else { "open -g -a" };
        let script = format!("while kill -0 {} 2>/dev/null; do sleep 0.3; done; {open} \"$0\"", std::process::id());
        if std::process::Command::new("/bin/sh").args(["-c", &script]).arg(&bundle).spawn().is_err() {
            let _ = std::fs::remove_file(handoff_path());
            return self.show_toast("開き直しを始められませんでした".into(), cx);
        }
        window.dispatch_action(Box::new(crate::Quit), cx);
    }

    /// 起動の終わりに呼ぶ。開き直した直後なら、タスクの窓・小さいターミナル・読んでいない印・全画面を前の状態に戻す。
    pub(crate) fn finish_relaunch(&mut self, handoff: Option<Handoff>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = handoff else {
            // 普通に開いたとき。タスクの窓は、起動のたびに出す
            self.show_board(window, cx);
            return;
        };
        if h.board {
            self.show_board(window, cx);
        }
        if h.quick && !self.quick.visible() {
            self.toggle_quick(window, cx);
        }
        for s in &self.sessions {
            let host = s.view.read(cx).terminal.remote_id();
            if let Some((_, unread, bell)) = h.marks.iter().find(|m| Some(m.0) == host) {
                s.view.update(cx, |v, _| {
                    v.unread |= unread;
                    v.unseen_bell |= bell;
                });
            }
        }
        // 前面に無かったときは全画面の入れ替えを待つため、ここで全画面に戻すのは前面にあったときだけになる
        if h.fullscreen && h.active && !window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        self.show_toast("Jarvis を新しい版に入れ替えました".into(), cx);
    }

    /// 端末の窓の位置と大きさを控えに写す。全画面の間は、全画面に入る前の位置を残す。
    pub(crate) fn remember_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let display = window.display(cx).map(|d| u64::from(d.id()));
        // 全画面の間は、全画面に入る前の位置を残す。ただし残した位置が別の画面のもの（全画面のまま使い続けて、前の位置を知らない）なら、
        // 開き直すと別の画面で全画面に戻ってしまうため、この画面いっぱいの位置を残す
        if window.is_fullscreen() && self.ui.window.as_ref().is_some_and(|w| w.display == display) {
            return;
        }
        let b = window.bounds();
        self.ui.window = Some(crate::state::SavedQuick {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            width: f32::from(b.size.width),
            height: f32::from(b.size.height),
            display,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("terp-relaunch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("relaunch.json")
    }

    #[test]
    fn handoff_is_read_once_and_only_while_fresh() {
        let path = temp("fresh");
        let h = Handoff { at: 1000, active: false, board: true, marks: vec![(7, true, false)], ..Handoff::default() };
        save_handoff(&path, &h).unwrap();
        assert_eq!(take_handoff_at(&path, 1000 + HANDOFF_MAX_AGE_SECS), Some(h.clone()));
        assert!(!path.exists());
        assert_eq!(take_handoff_at(&path, 1000), None);
        save_handoff(&path, &h).unwrap();
        assert_eq!(take_handoff_at(&path, 1001 + HANDOFF_MAX_AGE_SECS), None);
        assert!(!path.exists(), "古い控えも消す");
    }

    #[test]
    fn broken_handoff_is_ignored_and_removed() {
        let path = temp("broken");
        std::fs::write(&path, "{").unwrap();
        assert_eq!(take_handoff_at(&path, 0), None);
        assert!(!path.exists());
    }

    #[test]
    fn bundle_is_found_only_inside_an_app() {
        assert_eq!(bundle_of(Path::new("/Applications/Jarvis.app/Contents/MacOS/terp")), Some(PathBuf::from("/Applications/Jarvis.app")));
        assert_eq!(bundle_of(Path::new("/work/terp-rs/target/release/terp")), None);
    }

    #[test]
    fn idle_time_is_read_from_ioreg_in_seconds() {
        let text = "    | |   \"HIDIdleTime\" = 63340751708\n    | |   \"Other\" = 1\n";
        assert_eq!(parse_hid_idle(text), Some(63));
        assert_eq!(parse_hid_idle("nothing"), None);
    }

    #[test]
    fn relaunch_waits_for_idle_and_for_nothing_in_progress() {
        assert_eq!(hold_reason(Some(400), 300, None), None);
        assert_eq!(hold_reason(Some(299), 300, None), Some("操作している"));
        assert_eq!(hold_reason(None, 300, None), Some("操作のない時間を読めない"));
        assert_eq!(hold_reason(Some(400), 300, Some("改修を進めている")), Some("改修を進めている"));
        assert_eq!(hold_reason(Some(u64::MAX), 0, None), Some("自動の入れ替えを切っている"));
    }

    #[test]
    fn stamp_changes_when_the_file_is_replaced() {
        let dir = temp("stamp").parent().unwrap().to_path_buf();
        let exe = dir.join("terp");
        std::fs::write(&exe, "old").unwrap();
        let before = Stamp::of(&exe).unwrap();
        // bundle.sh と同じく、別のファイルを作ってから名前で置き換える
        let new = dir.join("terp.new");
        std::fs::write(&new, "new").unwrap();
        std::fs::rename(&new, &exe).unwrap();
        assert_ne!(Stamp::of(&exe), Some(before));
    }
}
