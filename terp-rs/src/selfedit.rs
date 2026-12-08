// Jarvis 自身の改修。依頼を受けて、作業用の worktree で claude に直させ、試験とビルドを通して /Applications へ写す。
// 画面を知らない。進み具合は呼び出し側から渡された関数で知らせる。
//
// 起点は統合用のブランチ jarvis/live。無ければ、いま動いている版のコミットから作る。依頼ごとに jarvis/req-<id> を切り、
// 試験が通ればコミットして jarvis/live を進める。push はしない。動いている Jarvis は止めず、次に開いたときから新しい版になる。
// 改修は1件ずつ行う。並べて行うと jarvis/live が枝分かれし、取り込みに手が要るため。
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const LIVE: &str = "jarvis/live";
const HISTORY_MAX: usize = 100;
const EDIT_TIMEOUT: Duration = Duration::from_secs(40 * 60);
const BUILD_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const KEEP_WORKTREES: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Preparing,
    Editing,
    Testing,
    Building,
}

impl Step {
    pub fn label(&self) -> &'static str {
        match self {
            Step::Preparing => "作業場所を用意しています",
            Step::Editing => "claude が直しています",
            Step::Testing => "試験を回しています",
            Step::Building => "アプリを作り直しています",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub request: String,
    // claude の会話の ID。後から「会話を開く」で再開する
    pub session: String,
    pub worktree: PathBuf,
}

/// 終わった改修の記録。失敗も残す。新しいものが後ろ
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub id: String,
    pub request: String,
    pub session: String,
    pub worktree: PathBuf,
    // 終わった時刻（UNIX 秒）
    pub finished_at: u64,
    pub ok: bool,
    // 成功ならコミットの件名、失敗なら理由
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

impl Record {
    pub fn new(job: &Job, result: &Result<(String, String), String>, finished_at: u64) -> Record {
        let (ok, summary, commit) = match result {
            Ok((subject, commit)) => (true, subject.clone(), Some(commit.clone())),
            Err(e) => (false, e.clone(), None),
        };
        Record { id: job.id.clone(), request: job.request.clone(), session: job.session.clone(), worktree: job.worktree.clone(), finished_at, ok, summary, commit }
    }
}

fn state_dir() -> PathBuf {
    std::env::var_os("JARVIS_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| crate::config::home_dir().join(".local/state"))
}

pub fn history_path() -> PathBuf {
    state_dir().join("jarvis/selfedit-history.json")
}

/// 送らずに閉じた依頼の書きかけ。
/// 窓の状態に持つだけだと、席を外している間の開き直しや異常終了で消えるため、ファイルに置く。
pub fn draft_path() -> PathBuf {
    state_dir().join("jarvis/selfedit-draft.txt")
}

/// 書きかけを読む。無い・読めないときは空にする。
pub fn load_draft(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// 書きかけを残す。空白だけのときは、次に開いたとき空の欄から始まるようにファイルを消す。
pub fn save_draft(path: &Path, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("依頼の書きかけを消せません: {}", e.kind())),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("依頼の書きかけを書けません: {}", e.kind()))?;
    }
    let tmp = path.with_extension("txt.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("依頼の書きかけを書けません: {}", e.kind()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("依頼の書きかけを書けません: {}", e.kind()))
}

/// 記録を読む。無い・壊れているときは空にする。表示だけに使うため、壊れていても改修は止めない。
pub fn load_history(path: &Path) -> Vec<Record> {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// 記録の末尾に1件足す。古いものから HISTORY_MAX 件を超えた分を捨てる。
pub fn append_history(path: &Path, record: Record) -> Result<(), String> {
    let mut list = load_history(path);
    list.push(record);
    let extra = list.len().saturating_sub(HISTORY_MAX);
    list.drain(..extra);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("改修の記録を書けません: {}", e.kind()))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&list).unwrap_or_default()).map_err(|e| format!("改修の記録を書けません: {}", e.kind()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("改修の記録を書けません: {}", e.kind()))
}

/// 一覧に出す時刻（月/日 時:分）
pub fn local_time(secs: u64) -> String {
    let t = secs as libc::time_t;
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{}/{} {:02}:{:02}", tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// このアプリのリポジトリ。作ったときのソースの場所から決める。
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().map(Path::to_path_buf).unwrap_or_default()
}

fn work_root() -> PathBuf {
    crate::config::home_dir().join("claude-work").join("jarvis-self")
}

pub fn new_job(request: &str) -> Job {
    let id = format!("{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
    Job { worktree: work_root().join(&id), id, request: request.trim().to_string(), session: uuid_v4() }
}

fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut f, &mut b);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// 改修を頼むときの指示の組み込みの文。prompts の "self-edit" で差し替えられる。
pub const SELF_EDIT_PROMPT: &str = "あなたは、このリポジトリのアプリ Jarvis を、利用者の依頼どおりに改修する。\n\
     最初にリポジトリ直下の CLAUDE.md を読み、その決まりに従う。\n\
     守ること: この作業場所の外のファイルを書き換えない。git の commit・push はしない（Jarvis が行う）。アプリを起動しない。\n\
     直したら terp-rs で cargo test を通し、警告を残さない。\n\
     終えたら、最後の行に「件名: 」に続けて、変更を表すコミットの件名を日本語30字以内で書く。\n\
     件名には、依頼に出てくる案件・顧客・社内の作業の名前を書かず、Jarvis の機能の言葉で書く（このリポジトリは公開している）。";

/// claude に渡す依頼の文。依頼の本文は差し替えの文の中に埋め込まず、末尾に足す。
/// 埋め込みの印（{request} など）を差し替えの文に求めると、書き忘れたときに依頼が渡らなくなるため。
pub fn prompt(request: &str) -> String {
    prompt_with(&crate::prompts::system("self-edit", SELF_EDIT_PROMPT), request)
}

fn prompt_with(instructions: &str, request: &str) -> String {
    format!("{instructions}\n\n依頼:\n{request}")
}

/// claude の返答の最後の「件名:」の行を読む。無ければ依頼の番号だけの件名にする。
/// 依頼の文を件名や本文に使う案は、依頼に業務の話がそのまま入りやすく、公開のリポジトリの履歴に載るため採らない。
/// どの依頼のコミットかは、手元の改修の記録（history_path）に依頼の文と一緒に残る
pub fn subject_of(reply: &str, id: &str) -> String {
    let found = reply.lines().rev().map(str::trim).find_map(|l| l.strip_prefix("件名:").or_else(|| l.strip_prefix("件名：")).map(str::trim)).filter(|s| !s.is_empty());
    let text = found.map(str::to_string).unwrap_or_else(|| format!("Jarvis の改修（依頼 {id}）"));
    let text = text.trim_matches(|c| "`「」\"".contains(c)).trim();
    text.chars().take(50).collect()
}

fn env() -> std::collections::HashMap<String, String> {
    let mut env = crate::git::login_env().clone();
    // 依頼ごとに作り直さないよう、ビルドの出力先を共有する
    env.insert("CARGO_TARGET_DIR".into(), work_root().join("target").to_string_lossy().into_owned());
    let path = env.get("PATH").cloned().unwrap_or_default();
    env.insert("PATH".into(), format!("{}:{path}", crate::config::home_dir().join(".cargo/bin").to_string_lossy()));
    env
}

fn run(dir: &Path, program: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir).env_clear().envs(env());
    let out = crate::git::run_with_timeout(&mut cmd, None, timeout).map_err(|e| format!("{program} を実行できません: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status == Some(0) {
        Ok(text)
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = err.lines().chain(text.lines()).filter(|l| !l.trim().is_empty()).collect();
        Err(format!("{program} {} が失敗しました: {}", args.first().unwrap_or(&""), tail.iter().rev().take(3).rev().cloned().collect::<Vec<_>>().join(" / ")))
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    run(dir, "/usr/bin/git", args, Duration::from_secs(120))
}

/// 依頼を1件こなす。成功したらコミットの件名と番号を返す。失敗しても作業場所は残し、会話を開いて続きを頼めるようにする。
pub fn execute(job: &Job, progress: &dyn Fn(Step)) -> Result<(String, String), String> {
    let repo = repo();
    progress(Step::Preparing);
    if git(&repo, &["rev-parse", "--verify", "--quiet", LIVE]).is_err() {
        let base = Some(env!("TERP_COMMIT")).filter(|c| !c.is_empty()).unwrap_or("HEAD");
        git(&repo, &["branch", LIVE, base])?;
    }
    prune_worktrees(&repo);
    std::fs::create_dir_all(work_root()).map_err(|e| format!("作業場所を作れません: {e}"))?;
    let branch = format!("jarvis/req-{}", job.id);
    let path = job.worktree.to_string_lossy().into_owned();
    git(&repo, &["worktree", "add", "-b", &branch, &path, LIVE])?;

    progress(Step::Editing);
    let claude = env().get("PATH").and_then(|p| p.split(':').map(|d| Path::new(d).join("claude")).find(|p| p.is_file())).ok_or("claude が見つかりません")?;
    let prompt = prompt(&job.request);
    let reply = run(
        &job.worktree,
        &claude.to_string_lossy(),
        &[
            "-p", &prompt, "--output-format", "json", "--session-id", &job.session, "--permission-mode", "acceptEdits",
            "--allowedTools", "Read", "Edit", "Write", "Glob", "Grep", "Bash(cargo check:*)", "Bash(cargo test:*)", "Bash(cargo build:*)",
            "Bash(git diff:*)", "Bash(git status:*)", "Bash(git log:*)",
            "--disallowedTools", "Bash(git push:*)", "Bash(git commit:*)",
        ],
        EDIT_TIMEOUT,
    )?;
    let reply: serde_json::Value = serde_json::from_str(&reply).map_err(|_| "claude の出力を読めません".to_string())?;
    if reply.get("is_error").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("claude が改修を終えられませんでした".into());
    }
    let text = reply.get("result").and_then(serde_json::Value::as_str).unwrap_or("");
    if git(&job.worktree, &["status", "--porcelain"])?.trim().is_empty() {
        return Err(format!("変更がありませんでした。{}", text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(80).collect::<String>()));
    }

    // claude の報告を鵜呑みにせず、自分で試験を回す
    progress(Step::Testing);
    run(&job.worktree.join("terp-rs"), "cargo", &["test", "--quiet"], BUILD_TIMEOUT)?;

    let subject = subject_of(text, &job.id);
    git(&job.worktree, &["add", "-A"])?;
    git(&job.worktree, &["commit", "-q", "-m", &subject])?;
    // 1件ずつ行うため、jarvis/live はこの依頼の起点のまま。早送りで進める
    git(&repo, &["merge-base", "--is-ancestor", LIVE, &branch]).map_err(|_| format!("{LIVE} が改修の間に動いたため、取り込みませんでした"))?;
    git(&repo, &["branch", "-f", LIVE, &branch])?;
    let commit = git(&job.worktree, &["rev-parse", "HEAD"])?.trim().to_string();

    progress(Step::Building);
    run(&job.worktree.join("terp-rs"), "/bin/sh", &["scripts/bundle.sh"], BUILD_TIMEOUT)?;
    Ok((subject, commit))
}

/// 古い作業場所を片付ける。新しいものから KEEP_WORKTREES 件は、会話を開き直せるよう残す。消すのはこの仕組みが作った場所だけ。
fn prune_worktrees(repo: &Path) {
    let Ok(entries) = std::fs::read_dir(work_root()) else { return };
    let mut ids: Vec<String> = entries.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.chars().all(|c| c.is_ascii_digit())).collect();
    ids.sort();
    let extra = ids.len().saturating_sub(KEEP_WORKTREES - 1);
    for id in &ids[..extra] {
        let path = work_root().join(id);
        let _ = git(repo, &["worktree", "remove", "--force", &path.to_string_lossy()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_comes_from_the_last_subject_line_or_the_request_number() {
        assert_eq!(subject_of("直しました。\n件名: タスクの文字を大きくする\n", "1796612068"), "タスクの文字を大きくする");
        assert_eq!(subject_of("件名：「ボタンを足す」", "1796612068"), "ボタンを足す");
        // 件名が無くても、依頼の文は件名に使わない
        assert_eq!(subject_of("報告だけ", "1796612068"), "Jarvis の改修（依頼 1796612068）");
        let text = prompt_with(SELF_EDIT_PROMPT, "文字を大きく");
        assert!(text.contains("CLAUDE.md") && text.ends_with("依頼:\n文字を大きく"));
        assert!(prompt_with("差し替えた指示", "文字を大きく").starts_with("差し替えた指示\n\n依頼:"));
    }

    // 本物の claude を呼び、jarvis/live を進めて /Applications へ写す。手で通すときだけ回す:
    // TERP_SELFEDIT_REQUEST="依頼" cargo test end_to_end_with_real_claude -- --ignored --nocapture
    #[test]
    #[ignore]
    fn end_to_end_with_real_claude() {
        let request = std::env::var("TERP_SELFEDIT_REQUEST").expect("TERP_SELFEDIT_REQUEST に依頼を書く");
        let job = new_job(&request);
        let result = execute(&job, &|s| eprintln!("段階: {}", s.label()));
        eprintln!("結果: {result:?}\n会話: {}\n作業場所: {}", job.session, job.worktree.display());
        assert!(result.is_ok());
    }

    #[test]
    fn history_keeps_failures_and_drops_the_oldest_over_the_limit() {
        let dir = crate::tasks::inbox::tests::temp_dir("selfedit-history");
        let path = dir.join("jarvis/selfedit-history.json");
        assert!(load_history(&path).is_empty());
        let job = Job { id: "1".into(), request: "文字を大きく".into(), session: "s".into(), worktree: dir.join("w") };
        append_history(&path, Record::new(&job, &Ok(("文字を大きくする".into(), "abc".into())), 10)).unwrap();
        append_history(&path, Record::new(&job, &Err("変更がありませんでした".into()), 20)).unwrap();
        let list = load_history(&path);
        assert_eq!(list.iter().map(|r| (r.ok, r.summary.as_str(), r.commit.as_deref())).collect::<Vec<_>>(), vec![(true, "文字を大きくする", Some("abc")), (false, "変更がありませんでした", None)]);
        for i in 0..HISTORY_MAX {
            append_history(&path, Record::new(&job, &Err(format!("{i}")), 30)).unwrap();
        }
        let list = load_history(&path);
        assert_eq!(list.len(), HISTORY_MAX);
        assert_eq!(list[0].summary, "0");
        std::fs::write(&path, "壊れた記録").unwrap();
        assert!(load_history(&path).is_empty());
    }

    #[test]
    fn draft_is_kept_until_it_becomes_blank() {
        let dir = crate::tasks::inbox::tests::temp_dir("selfedit-draft");
        let path = dir.join("jarvis/selfedit-draft.txt");
        assert_eq!(load_draft(&path), "");
        save_draft(&path, "  ").unwrap();
        assert!(!path.exists());
        save_draft(&path, "タスクの画面の文字を大きく").unwrap();
        assert_eq!(load_draft(&path), "タスクの画面の文字を大きく");
        save_draft(&path, "").unwrap();
        assert!(!path.exists());
        assert_eq!(load_draft(&path), "");
    }

    #[test]
    fn job_ids_and_sessions_are_well_formed() {
        let job = new_job("  依頼  ");
        assert_eq!(job.request, "依頼");
        assert!(job.id.chars().all(|c| c.is_ascii_digit()));
        let parts: Vec<usize> = job.session.split('-').map(str::len).collect();
        assert_eq!(parts, vec![8, 4, 4, 4, 12]);
        assert_eq!(job.session.chars().nth(14), Some('4'));
        assert!(job.worktree.ends_with(&job.id));
    }
}
