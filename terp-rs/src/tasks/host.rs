// 受け口（work-inbox）の常駐を、このアプリの子として起動し、止まっていれば起動し直す。
// 設定にコマンドが無ければ何もしない。launchd などが先に動かしていれば、それを使い、重ねて起動しない。
use super::inbox;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LOG_FILE: &str = "server.log";
// 起動に失敗し続ける常駐を、取得のたびに起動し直さないための間隔
const RESTART_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub enum HostState {
    /// 設定にコマンドが無い
    Off,
    /// このアプリの外で動いている常駐を使っている
    External,
    /// このアプリが起動した常駐が動いている
    Running,
    /// 今、起動した
    Started,
    /// 起動し直すまで待っている
    Waiting,
    Failed(String),
}

pub struct Host {
    state_dir: PathBuf,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    child: Option<Child>,
    started_at: Option<Instant>,
}

impl Host {
    pub fn new(state_dir: PathBuf) -> Host {
        Host { state_dir, inner: Mutex::new(Inner::default()) }
    }

    /// 常駐が動いている状態にする。`env` は子に渡す環境変数で、WORK_INBOX_STATE は置き場所に合わせて上書きする。
    pub fn ensure(&self, command: &[String], env: &HashMap<String, String>) -> HostState {
        self.ensure_at(command, env, Instant::now())
    }

    fn ensure_at(&self, command: &[String], env: &HashMap<String, String>, now: Instant) -> HostState {
        let Some((program, args)) = command.split_first() else { return HostState::Off };
        let mut inner = self.inner.lock().unwrap();
        if let Some(child) = inner.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return HostState::Running,
                _ => inner.child = None,
            }
        }
        if inbox::read_server(&self.state_dir).is_some() {
            return HostState::External;
        }
        if inner.started_at.is_some_and(|at| now.duration_since(at) < RESTART_WAIT) {
            return HostState::Waiting;
        }
        inner.started_at = Some(now);
        match spawn(program, args, env, &self.state_dir) {
            Ok(child) => {
                inner.child = Some(child);
                HostState::Started
            }
            Err(e) => HostState::Failed(format!("受け口（work-inbox）を起動できません: {e}")),
        }
    }

    /// このアプリが起動した常駐を止める。外で動いている常駐には触らない。
    pub fn stop(&self) {
        let Some(mut child) = self.inner.lock().unwrap().child.take() else { return };
        // 接続先のファイルを片付ける間を与えるため、先に SIGTERM を送り、終わらなければ強制で止める
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn(program: &str, args: &[String], env: &HashMap<String, String>, state_dir: &Path) -> std::io::Result<Child> {
    std::fs::create_dir_all(state_dir)?;
    let log = OpenOptions::new().create(true).append(true).open(state_dir.join(LOG_FILE))?;
    Command::new(program)
        .args(args)
        .env_clear()
        .envs(env)
        .env("WORK_INBOX_STATE", state_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::inbox::tests::temp_dir;

    fn sh(script: &str) -> Vec<String> {
        vec!["/bin/sh".into(), "-c".into(), script.into()]
    }

    #[test]
    fn empty_command_is_off() {
        let host = Host::new(temp_dir("host-off"));
        assert_eq!(host.ensure(&[], &HashMap::new()), HostState::Off);
    }

    #[test]
    fn starts_once_and_stops_its_own_child() {
        let dir = temp_dir("host-start");
        let host = Host::new(dir.clone());
        let command = sh("echo \"$WORK_INBOX_STATE\"; exec sleep 30");
        assert_eq!(host.ensure(&command, &HashMap::new()), HostState::Started);
        assert_eq!(host.ensure(&command, &HashMap::new()), HostState::Running);
        let pid = host.inner.lock().unwrap().child.as_ref().unwrap().id() as i32;
        // 子が書き終えるのを待ってから止める
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read_to_string(dir.join(LOG_FILE)).unwrap_or_default().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        host.stop();
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
        // 置き場所は子に渡り、出力は記録のファイルに残る
        assert_eq!(std::fs::read_to_string(dir.join(LOG_FILE)).unwrap().trim(), dir.to_str().unwrap());
    }

    #[test]
    fn exited_child_is_restarted_only_after_the_wait() {
        let host = Host::new(temp_dir("host-restart"));
        let command = sh("exit 1");
        let t0 = Instant::now();
        assert_eq!(host.ensure_at(&command, &HashMap::new(), t0), HostState::Started);
        host.inner.lock().unwrap().child.as_mut().unwrap().wait().unwrap();
        assert_eq!(host.ensure_at(&command, &HashMap::new(), t0 + Duration::from_secs(5)), HostState::Waiting);
        assert_eq!(host.ensure_at(&command, &HashMap::new(), t0 + RESTART_WAIT), HostState::Started);
    }

    #[test]
    fn running_server_outside_is_used_as_is() {
        let dir = temp_dir("host-external");
        std::fs::write(dir.join("server.json"), format!(r#"{{"port": 1, "pid": {}, "token": ""}}"#, std::process::id())).unwrap();
        let host = Host::new(dir);
        assert_eq!(host.ensure(&sh("exit 0"), &HashMap::new()), HostState::External);
        assert!(host.inner.lock().unwrap().child.is_none());
    }

    #[test]
    fn missing_program_is_reported() {
        let host = Host::new(temp_dir("host-missing"));
        let state = host.ensure(&["/nonexistent/work-inbox".into()], &HashMap::new());
        assert!(matches!(state, HostState::Failed(ref e) if e.contains("起動できません")));
    }
}
