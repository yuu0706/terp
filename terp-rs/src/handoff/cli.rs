// 引き継ぎ資料の命令（terp handoff …）。会話の AI はこの命令だけで資料を読み書きし、JSON を手で書き換えない。
// 書き込みは命令ごとに資料を読み直してから行うため、同時に動く別の会話の書き込みを古い内容で上書きしない。
use super::*;
use std::io::Read;

const HOOK_LIMIT: usize = 5;

const HELP: &str = "引き継ぎ資料の一覧・作成・読み書き・保管を行います。

使い方: handoff <命令> …

  list [語 …] [--archived] [--json] [--cwd <フォルダー>]
      保管済みを除く資料の一覧を表示します。語を指定すると、名前・題名・課題キー・タスク番号・リポジトリ・ブランチ・案件の呼び名に、すべての語を含む資料に絞ります。
  show <名前> [--json]
      資料の中身を表示します。
  new --project <案件> --task <作業> --title <題名> [--group <まとまり>] [--key <課題キー>]… [--repo <リポジトリ>]… [--branch <ブランチ>]… [--jarvis <タスク番号>]… [--new-project] [--new-group]
      資料を作成します。ファイル名には開始日が付きます。--repo を省くと、今いるリポジトリを入れます。
  set <名前> <項目> <値>
      1つの値を書き換えます。項目: title・goal・status（作業中・待ち・完了）・mode（form・prompt）・keys・repos・branches・tasks（並びはカンマ区切り）
  add <名前> <項目> <文> [--title <見出し>]
      並びに1件足します。項目: sources（正本）・decisions（決定事項と理由）・rejected（退けた案と理由）・remaining（残りの作業）・waiting（止めている条件）・touched（触った場所）・notes（この作業に限る指摘）・related（関連の資料）・log（経緯。--title で見出し）
  done <名前> <番号> …
      残りの作業を済みにします。番号は show の「残りの作業」の番号です。
  edit <名前> <項目> <番号> <文>
      並びの1件を書き換えます。remaining は残りの作業の番号、そのほかは show の並びの番号です。
  drop <名前> <項目> <番号>
      並びの1件を消します。番号の付け方は edit と同じです。
  archive <名前>
      終わった作業の資料を archive フォルダーへ移します。削除はしません。
  hook
      会話の開始時の知らせを JSON で出力します。資料が無ければ何も出力しません。

<名前> は <案件>/<作業> か <案件>/<まとまり>/<作業> です。開始日は省けます。
<文>・<値> に - を渡すと、標準入力から読みます（長い文・改行を含む文）。
置き場所は ~/.local/state/handoff です（HANDOFF_ROOT で差し替えられます）。";

struct Args {
    positional: Vec<String>,
    flags: Vec<(String, String)>,
    switches: Vec<String>,
}

const SWITCHES: [&str; 4] = ["--json", "--archived", "--new-project", "--new-group"];

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args { positional: Vec::new(), flags: Vec::new(), switches: Vec::new() };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if SWITCHES.contains(&arg.as_str()) {
            a.switches.push(arg.clone());
        } else if arg.starts_with("--") && arg.len() > 2 {
            let value = it.next().ok_or_else(|| format!("{arg} の値がありません"))?;
            a.flags.push((arg.clone(), value.clone()));
        } else {
            a.positional.push(arg.clone());
        }
    }
    Ok(a)
}

impl Args {
    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn all(&self, name: &str) -> Vec<String> {
        self.flags.iter().filter(|(k, _)| k == name).map(|(_, v)| v.clone()).collect()
    }
    fn on(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }
    fn pos(&self, i: usize, label: &str) -> Result<&str, String> {
        self.positional.get(i).map(String::as_str).ok_or_else(|| format!("{label}を指定してください（handoff help で使い方を表示します）"))
    }
    fn cwd(&self) -> PathBuf {
        self.flag("--cwd").map(PathBuf::from).or_else(|| std::env::current_dir().ok()).unwrap_or_default()
    }
}

fn text_arg(value: &str) -> Result<String, String> {
    if value != "-" {
        return Ok(value.to_string());
    }
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).map_err(|e| format!("標準入力を読めません: {e}"))?;
    Ok(s.trim_end().to_string())
}

fn split_list(value: &str) -> Vec<String> {
    value.split([',', '、']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// 命令を実行し、終了コードを返す。出力は標準出力、誤りは標準エラーへ書く。
pub fn run(args: &[String]) -> i32 {
    let root = root();
    let mut out = String::new();
    let result = run_in(&root, args, &mut out);
    print!("{out}");
    match result {
        Ok(()) => 0,
        // hook は会話の開始を止めない
        Err(_) if args.first().map(String::as_str) == Some("hook") => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

pub fn run_in(root: &Path, args: &[String], out: &mut String) -> Result<(), String> {
    let Some(command) = args.first() else {
        out.push_str(HELP);
        out.push('\n');
        return Ok(());
    };
    let a = parse(&args[1..])?;
    match command.as_str() {
        "list" => list(root, &a, out),
        "show" => show(root, &a, out),
        "new" => new(root, &a, out),
        "set" => set(root, &a, out),
        "add" => add(root, &a, out),
        "done" => done(root, &a, out),
        "edit" => edit(root, &a, out, false),
        "drop" => edit(root, &a, out, true),
        "archive" => archive(root, &a, out),
        "hook" => hook(root, out),
        "help" | "--help" | "-h" => {
            out.push_str(HELP);
            out.push('\n');
            Ok(())
        }
        other => Err(format!("知らない命令です: {other}（handoff help で使い方を表示します）")),
    }
}

fn haystack(f: &Found, labels: &[Project]) -> String {
    let mut parts = vec![f.name.clone(), f.title().to_string()];
    let project = f.name.split('/').next().unwrap_or_default();
    if let Some(p) = labels.iter().find(|p| p.name == project) {
        parts.push(p.label.clone());
    }
    if let Some(d) = &f.doc {
        parts.extend(d.keys.iter().cloned());
        parts.extend(d.repos.iter().cloned());
        parts.extend(d.branches.iter().cloned());
        parts.extend(d.tasks.iter().map(|n| format!("#{n}")));
    }
    parts.join(" ").to_lowercase()
}

fn list(root: &Path, a: &Args, out: &mut String) -> Result<(), String> {
    let registry = load_registry(root);
    let cwd = a.cwd();
    let repo = repo_of(&cwd);
    let project = project_of(repo.as_deref(), &registry);
    let words: Vec<String> = a.positional.iter().map(|w| w.to_lowercase()).collect();
    let docs: Vec<(Found, u8)> = ranked(scan(root, a.on("--archived")), repo.as_deref(), project.as_deref())
        .into_iter()
        .filter(|(f, _)| words.iter().all(|w| haystack(f, &registry).contains(w)))
        .collect();
    if a.on("--json") {
        let items: Vec<serde_json::Value> = docs
            .iter()
            .map(|(f, _)| serde_json::json!({ "name": f.name, "path": f.path, "archived": f.archived, "doc": f.doc }))
            .collect();
        out.push_str(&serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?);
        out.push('\n');
        return Ok(());
    }
    if !words.is_empty() {
        out.push_str(&format!("絞り込みの語: {}\n", a.positional.join(" ")));
    }
    out.push_str(&format!("引き継ぎ資料{}: {} 件\n", if a.on("--archived") { "（保管済み）" } else { "" }, docs.len()));
    out.push_str(&format!("置き場所: {}\n", root.display()));
    let named: Vec<String> = registry.iter().filter(|p| !p.label.is_empty()).map(|p| format!("{}（{}）", p.name, p.label)).collect();
    if !named.is_empty() {
        out.push_str(&format!("案件の呼び名: {}\n", named.join("、")));
    }
    match &repo {
        Some(r) => out.push_str(&format!("現在のリポジトリ: {r}（案件: {}）\n", project.as_deref().unwrap_or("台帳に未登録"))),
        None => out.push_str("現在のリポジトリ: なし\n"),
    }
    for (i, (f, rel)) in docs.iter().enumerate() {
        let mut cols = vec![format!("{}. {}", i + 1, f.name), f.status().to_string(), local_stamp(f.mtime, "%Y-%m-%d %H:%M"), f.title().to_string()];
        if let Some(d) = &f.doc {
            let open = d.open_remaining().count();
            if open > 0 {
                cols.push(format!("残り {open} 件"));
            }
        }
        match rel {
            2 => cols.push("このリポジトリ".into()),
            1 => cols.push("同じ案件".into()),
            _ => {}
        }
        if f.doc.is_none() {
            cols.push("資料を読めません".into());
        }
        out.push_str(&cols.join("  "));
        out.push('\n');
    }
    Ok(())
}

fn numbered(out: &mut String, items: &[String]) {
    for (i, item) in items.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", i + 1, item.replace('\n', "\n   ")));
    }
}

/// 資料を読みやすい形で書き出す。番号は edit・drop・done で使う。
pub fn render(name: &str, d: &Doc) -> String {
    let mut out = format!("# {}\n\n", d.title);
    out.push_str(&format!("- 名前: {name}\n- 状態: {}\n- 作成: {}　更新: {}\n", d.status, d.created, d.updated));
    if !d.mode.is_empty() {
        out.push_str(&format!("- 進め方: {}\n", if d.mode == "prompt" { "プロンプト" } else { "フォーム" }));
    }
    let line = |label: &str, v: &[String]| if v.is_empty() { String::new() } else { format!("- {label}: {}\n", v.join("、")) };
    out.push_str(&line("課題キー", &d.keys));
    out.push_str(&line("Jarvis のタスク", &d.tasks.iter().map(|n| format!("#{n}")).collect::<Vec<_>>()));
    out.push_str(&line("リポジトリ", &d.repos));
    out.push_str(&line("ブランチ", &d.branches));
    out.push_str("\n## 目標（goal）\n\n");
    out.push_str(if d.goal.is_empty() { "（未記入）" } else { &d.goal });
    out.push('\n');
    let sections: [(&str, &str, &Vec<String>); 7] = [
        ("正本", "sources", &d.sources),
        ("決定事項と理由", "decisions", &d.decisions),
        ("退けた案と理由", "rejected", &d.rejected),
        ("止めている条件", "waiting", &d.waiting),
        ("触った場所", "touched", &d.touched),
        ("この作業に限る指摘", "notes", &d.notes),
        ("関連の資料", "related", &d.related),
    ];
    for (i, (label, field, items)) in sections.iter().enumerate() {
        if i == 3 {
            out.push_str("\n## 残りの作業（remaining）\n\n");
            if d.remaining.is_empty() {
                out.push_str("（なし）\n");
            }
            for item in d.remaining.iter().filter(|i| !i.done).chain(d.remaining.iter().filter(|i| i.done)) {
                let mark = if item.done { "x" } else { " " };
                let when = item.done_at.as_deref().map(|t| format!("（済み {t}）")).unwrap_or_default();
                out.push_str(&format!("- [{mark}] {}. {}{when}\n", item.id, item.text.replace('\n', "\n      ")));
            }
        }
        out.push_str(&format!("\n## {label}（{field}）\n\n"));
        if items.is_empty() {
            out.push_str("（なし）\n");
        }
        numbered(&mut out, items);
    }
    out.push_str("\n## 経緯（log）\n\n");
    if d.log.is_empty() {
        out.push_str("（なし）\n");
    }
    for (i, e) in d.log.iter().enumerate() {
        out.push_str(&format!("### {}. {} {}\n\n{}\n\n", i + 1, e.at, e.title, e.body));
    }
    out
}

fn show(root: &Path, a: &Args, out: &mut String) -> Result<(), String> {
    let name = a.pos(0, "資料の名前")?;
    let path = resolve(root, name)?;
    let doc = load(&path)?;
    if a.on("--json") {
        out.push_str(&serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?);
        out.push('\n');
    } else {
        out.push_str(&render(&name_of(root, &path), &doc));
        out.push_str(&format!("\n資料: {}\n", path.display()));
    }
    Ok(())
}

fn name_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).map(|p| p.with_extension("").to_string_lossy().to_string()).unwrap_or_else(|_| path.display().to_string())
}

fn existing_dirs(dir: &Path) -> String {
    let names: Vec<String> = sorted_entries(dir)
        .into_iter()
        .filter(|p| p.is_dir() && !hidden(p) && p.file_name().is_some_and(|n| n != ARCHIVE))
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    if names.is_empty() { "なし".into() } else { names.join("、") }
}

const REGISTRY_TEMPLATE: &str = "# 案件の台帳

案件名・呼び名と、その案件に属するリポジトリ名の型の対応である。型はカンマで区切り、`*` を使える。

| 案件 | 呼び名 | リポジトリ |
| --- | --- | --- |
";

fn new(root: &Path, a: &Args, out: &mut String) -> Result<(), String> {
    let project = a.flag("--project").ok_or("--project を指定してください")?;
    let task = a.flag("--task").ok_or("--task を指定してください")?;
    let title = a.flag("--title").ok_or("--title を指定してください")?;
    let group = a.flag("--group").unwrap_or("");
    for (label, v) in [("--project", project), ("--task", task)].into_iter().chain((!group.is_empty()).then_some(("--group", group))) {
        if !is_slug(v) {
            return Err(format!("{label} は半角の英小文字・数字・ハイフンで指定してください: {v}"));
        }
        if v == ARCHIVE {
            return Err("archive は保管用の名前のため、案件・まとまり・作業の名前に使えません。".into());
        }
    }
    let project_dir = root.join(project);
    if !project_dir.is_dir() && !a.on("--new-project") {
        return Err(format!(
            "案件 {project} のフォルダーがありません。既存の案件: {}\n新しい案件として作る場合は --new-project を付けてください。",
            existing_dirs(root)
        ));
    }
    let mut dir = project_dir.clone();
    if !group.is_empty() {
        dir = project_dir.join(group);
        if !dir.is_dir() && !a.on("--new-group") {
            return Err(format!(
                "まとまり {group} のフォルダーがありません。案件 {project} の既存のまとまり: {}\n新しいまとまりとして作る場合は --new-group を付けてください。",
                existing_dirs(&project_dir)
            ));
        }
    }
    let name = if group.is_empty() { format!("{project}/{task}") } else { format!("{project}/{group}/{task}") };
    if let Ok(path) = resolve(root, &name) {
        return Err(format!("同じ作業の資料がすでにあります: {}", path.display()));
    }
    let tasks = a.all("--jarvis").iter().map(|n| n.trim_start_matches('#').parse::<u64>().map_err(|_| format!("--jarvis はタスクの番号で指定してください: {n}"))).collect::<Result<Vec<_>, _>>()?;
    let mut repos = a.all("--repo");
    if repos.is_empty() {
        repos.extend(repo_of(&a.cwd()));
    }
    let now = now_stamp();
    let doc = Doc {
        project: project.into(),
        group: group.into(),
        task: task.into(),
        title: title.replace('\n', " "),
        keys: a.all("--key"),
        repos,
        branches: a.all("--branch"),
        tasks,
        created: now.clone(),
        updated: now,
        ..Doc::default()
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("フォルダーを作れません: {e}"))?;
    if !root.join("projects.md").exists() {
        let _ = std::fs::write(root.join("projects.md"), REGISTRY_TEMPLATE);
    }
    let path = dir.join(format!("{}-{task}.json", &doc.created[..10]));
    save(&path, &doc)?;
    out.push_str(&format!("引き継ぎ資料を作成しました。\n名前: {}\n資料: {}\n", name_of(root, &path), path.display()));
    Ok(())
}

/// 資料を読み、書き換え、更新の時刻を付けて書き戻す。
fn update(root: &Path, name: &str, change: impl FnOnce(&mut Doc) -> Result<String, String>) -> Result<String, String> {
    let path = resolve(root, name)?;
    let mut doc = load(&path)?;
    let message = change(&mut doc)?;
    doc.updated = now_stamp();
    save(&path, &doc)?;
    Ok(format!("{message}\n資料: {}\n", name_of(root, &path)))
}

fn list_field<'a>(doc: &'a mut Doc, field: &str) -> Result<&'a mut Vec<String>, String> {
    Ok(match field {
        "sources" => &mut doc.sources,
        "decisions" => &mut doc.decisions,
        "rejected" => &mut doc.rejected,
        "waiting" => &mut doc.waiting,
        "touched" => &mut doc.touched,
        "notes" => &mut doc.notes,
        "related" => &mut doc.related,
        "keys" => &mut doc.keys,
        "repos" => &mut doc.repos,
        "branches" => &mut doc.branches,
        _ => return Err(format!("並びの項目ではありません: {field}（handoff help で項目を表示します）")),
    })
}

fn set(root: &Path, a: &Args, out: &mut String) -> Result<(), String> {
    let name = a.pos(0, "資料の名前")?;
    let field = a.pos(1, "項目")?.to_string();
    let value = text_arg(a.pos(2, "値")?)?;
    let message = update(root, name, |d| {
        match field.as_str() {
            "title" => d.title = value.replace('\n', " "),
            "goal" => d.goal = value,
            "status" => {
                if !STATUSES.contains(&value.as_str()) {
                    return Err(format!("状態は {} のどれかで指定してください: {value}", STATUSES.join("・")));
                }
                d.status = value;
            }
            "mode" => {
                if !MODES.contains(&value.as_str()) {
                    return Err(format!("進め方は {} のどちらかで指定してください: {value}", MODES.join("・")));
                }
                d.mode = value;
            }
            "tasks" => {
                d.tasks = split_list(&value)
                    .iter()
                    .map(|n| n.trim_start_matches('#').parse().map_err(|_| format!("タスクの番号ではありません: {n}")))
                    .collect::<Result<_, _>>()?
            }
            "keys" | "repos" | "branches" => *list_field(d, &field)? = split_list(&value),
            _ => return Err(format!("set で書き換えられない項目です: {field}（並びは add・edit・drop を使います）")),
        }
        Ok(format!("{field} を書き換えました。"))
    })?;
    out.push_str(&message);
    Ok(())
}

fn add(root: &Path, a: &Args, out: &mut String) -> Result<(), String> {
    let name = a.pos(0, "資料の名前")?;
    let field = a.pos(1, "項目")?.to_string();
    let text = text_arg(a.pos(2, "足す文")?)?;
    if text.trim().is_empty() {
        return Err("足す文が空です".into());
    }
    let title = a.flag("--title").unwrap_or("").to_string();
    let message = update(root, name, |d| match field.as_str() {
        "remaining" => Ok(format!("残りの作業 {} を足しました。", d.add_remaining(text))),
        "log" => {
            d.log.push(Entry { at: now_stamp(), title, body: text });
            Ok(format!("経緯 {} を足しました。", d.log.len()))
        }
        "keys" | "repos" | "branches" => Err(format!("{field} は set で書き換えます")),
        _ => {
            let list = list_field(d, &field)?;
            list.push(text);
            Ok(format!("{field} の {} を足しました。", list.len()))
        }
    })?;
    out.push_str(&message);
    Ok(())
}

fn done(root: &Path, a: &Args, out: &mut String) -> Result<(), String> {
    let name = a.pos(0, "資料の名前")?;
    let ids: Vec<u32> = a.positional[1..].iter().map(|n| n.parse().map_err(|_| format!("番号ではありません: {n}"))).collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Err("済みにする残りの作業の番号を指定してください".into());
    }
    let message = update(root, name, |d| {
        let now = now_stamp();
        for id in &ids {
            let item = d.remaining.iter_mut().find(|i| i.id == *id).ok_or_else(|| format!("残りの作業 {id} がありません"))?;
            item.done = true;
            item.done_at = Some(now.clone());
        }
        let left = d.open_remaining().count();
        Ok(format!("残りの作業 {} を済みにしました。残りは {left} 件です。", ids.iter().map(u32::to_string).collect::<Vec<_>>().join("・")))
    })?;
    out.push_str(&message);
    Ok(())
}

fn edit(root: &Path, a: &Args, out: &mut String, drop: bool) -> Result<(), String> {
    let name = a.pos(0, "資料の名前")?;
    let field = a.pos(1, "項目")?.to_string();
    let n: usize = a.pos(2, "番号")?.parse().map_err(|_| "番号は数で指定してください".to_string())?;
    let text = if drop { String::new() } else { text_arg(a.pos(3, "新しい文")?)? };
    let verb = if drop { "消しました" } else { "書き換えました" };
    let message = update(root, name, |d| {
        if field == "remaining" {
            let at = d.remaining.iter().position(|i| i.id as usize == n).ok_or_else(|| format!("残りの作業 {n} がありません"))?;
            if drop {
                d.remaining.remove(at);
            } else {
                d.remaining[at].text = text;
            }
            return Ok(format!("残りの作業 {n} を{verb}。"));
        }
        if field == "log" {
            let entry = d.log.get_mut(n.wrapping_sub(1)).ok_or_else(|| format!("経緯 {n} がありません"))?;
            if drop {
                d.log.remove(n - 1);
            } else {
                entry.body = text;
            }
            return Ok(format!("経緯 {n} を{verb}。"));
        }
        let list = list_field(d, &field)?;
        if n == 0 || n > list.len() {
            return Err(format!("{field} の {n} がありません（{} 件）", list.len()));
        }
        if drop {
            list.remove(n - 1);
        } else {
            list[n - 1] = text;
        }
        Ok(format!("{field} の {n} を{verb}。"))
    })?;
    out.push_str(&message);
    Ok(())
}

fn archive(root: &Path, a: &Args, out: &mut String) -> Result<(), String> {
    let src = resolve(root, a.pos(0, "資料の名前")?)?;
    let rel = src.strip_prefix(root).map_err(|e| e.to_string())?.to_path_buf();
    let mut parts = rel.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>();
    let file = parts.pop().unwrap_or_default();
    let mut dest_dir = root.join(&parts[0]).join(ARCHIVE);
    for p in &parts[1..] {
        dest_dir = dest_dir.join(p);
    }
    let mut dest = dest_dir.join(&file);
    if dest.exists() {
        let stem = file.trim_end_matches(".json");
        dest = dest_dir.join(format!("{stem}-{}.json", local_stamp(crate::selfedit::now_secs(), "%Y%m%d-%H%M")));
    }
    std::fs::create_dir_all(&dest_dir).and_then(|_| std::fs::rename(&src, &dest)).map_err(|e| format!("保管できません: {e}"))?;
    out.push_str(&format!(
        "引き継ぎ資料を保管しました。\n保管先: {}\n元に戻すときは、次のコマンドを実行してください。\nmv '{}' '{}'\n",
        dest.display(),
        dest.display(),
        src.display()
    ));
    Ok(())
}

fn hook(root: &Path, out: &mut String) -> Result<(), String> {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let cwd = serde_json::from_str::<serde_json::Value>(&input)
        .ok()
        .and_then(|v| v.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    out.push_str(&hook_message(root, &cwd).unwrap_or_default());
    Ok(())
}

pub fn hook_message(root: &Path, cwd: &Path) -> Option<String> {
    let registry = load_registry(root);
    let repo = repo_of(cwd);
    let docs = ranked(scan(root, false), repo.as_deref(), project_of(repo.as_deref(), &registry).as_deref());
    if docs.is_empty() {
        return None;
    }
    let items: Vec<String> = docs.iter().take(HOOK_LIMIT).map(|(f, _)| format!("{}（{} {}）", f.name, local_stamp(f.mtime, "%m-%d %H:%M"), f.status())).collect();
    let mut message = format!("引き継ぎ資料 {}件: {}", docs.len(), items.join("、"));
    if docs.len() > HOOK_LIMIT {
        message.push_str(&format!("、ほか {}件", docs.len() - HOOK_LIMIT));
    }
    message.push_str(&format!(
        "。置き場所は {}。利用者が続ける作業を名指ししたら、その資料だけを `handoff show <名前>` で読む。",
        root.display()
    ));
    let json = serde_json::json!({
        "systemMessage": message,
        "hookSpecificOutput": { "hookEventName": "SessionStart", "additionalContext": message },
    });
    Some(json.to_string() + "\n")
}

#[cfg(test)]
mod tests {
    use super::super::tests::temp_root;
    use super::*;

    fn call(root: &Path, args: &[&str]) -> Result<String, String> {
        let mut out = String::new();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run_in(root, &args, &mut out).map(|_| out)
    }

    fn only_doc(root: &Path) -> Doc {
        let found = scan(root, false);
        assert_eq!(found.len(), 1);
        found[0].doc.clone().unwrap()
    }

    #[test]
    fn new_needs_an_existing_project_unless_told() {
        let root = temp_root("cli-new");
        let err = call(&root, &["new", "--project", "proj-a", "--task", "no12", "--title", "題名"]).unwrap_err();
        assert!(err.contains("--new-project"));
        let out = call(&root, &["new", "--project", "proj-a", "--task", "no12", "--title", "題名", "--key", "PROJ-12", "--repo", "app", "--jarvis", "#42", "--new-project"]).unwrap();
        assert!(out.contains("作成しました"));
        let doc = only_doc(&root);
        assert_eq!((doc.keys, doc.repos, doc.tasks, doc.status), (vec!["PROJ-12".to_string()], vec!["app".to_string()], vec![42], "作業中".to_string()));
        assert!(root.join("projects.md").exists());
        assert!(call(&root, &["new", "--project", "proj-a", "--task", "no12", "--title", "二つ目"]).unwrap_err().contains("すでにあります"));
        assert!(call(&root, &["new", "--project", "Bad", "--task", "x", "--title", "t", "--new-project"]).unwrap_err().contains("英小文字"));
    }

    #[test]
    fn writes_go_through_commands_and_keep_numbers() {
        let root = temp_root("cli-write");
        call(&root, &["new", "--project", "proj-a", "--task", "t", "--title", "題名", "--repo", "app", "--new-project"]).unwrap();
        call(&root, &["set", "proj-a/t", "goal", "目標の文"]).unwrap();
        assert!(call(&root, &["set", "proj-a/t", "status", "終わり"]).unwrap_err().contains("作業中・待ち・完了"));
        call(&root, &["set", "proj-a/t", "status", "待ち"]).unwrap();
        assert!(call(&root, &["set", "proj-a/t", "mode", "chat"]).unwrap_err().contains("form・prompt"));
        call(&root, &["set", "proj-a/t", "mode", "prompt"]).unwrap();
        assert_eq!(only_doc(&root).mode, "prompt");
        call(&root, &["add", "proj-a/t", "remaining", "一つ目"]).unwrap();
        call(&root, &["add", "proj-a/t", "remaining", "二つ目"]).unwrap();
        call(&root, &["add", "proj-a/t", "decisions", "決めたこと"]).unwrap();
        call(&root, &["add", "proj-a/t", "log", "本文", "--title", "見出し"]).unwrap();
        let out = call(&root, &["done", "proj-a/t", "1"]).unwrap();
        assert!(out.contains("残りは 1 件"));
        call(&root, &["drop", "proj-a/t", "remaining", "1"]).unwrap();
        let out = call(&root, &["add", "proj-a/t", "remaining", "三つ目"]).unwrap();
        assert!(out.contains("残りの作業 3"), "消した番号を詰めない: {out}");
        call(&root, &["edit", "proj-a/t", "decisions", "1", "決め直した"]).unwrap();
        assert!(call(&root, &["edit", "proj-a/t", "decisions", "2", "x"]).unwrap_err().contains("ありません"));
        assert!(call(&root, &["done", "proj-a/t", "9"]).unwrap_err().contains("9 がありません"));
        let doc = only_doc(&root);
        assert_eq!(doc.goal, "目標の文");
        assert_eq!(doc.status, "待ち");
        assert_eq!(doc.remaining.iter().map(|i| (i.id, i.text.as_str())).collect::<Vec<_>>(), vec![(2, "二つ目"), (3, "三つ目")]);
        assert_eq!(doc.decisions, vec!["決め直した"]);
        assert_eq!(doc.log[0].title, "見出し");
        let shown = call(&root, &["show", "proj-a/t"]).unwrap();
        assert!(shown.contains("- [ ] 2. 二つ目") && shown.contains("1. 決め直した"));
        let json: Doc = serde_json::from_str(&call(&root, &["show", "proj-a/t", "--json"]).unwrap()).unwrap();
        assert_eq!(json, doc);
    }

    #[test]
    fn list_filters_by_words_and_archive_moves_the_file() {
        let root = temp_root("cli-list");
        call(&root, &["new", "--project", "proj-a", "--task", "one", "--title", "認証の直し", "--key", "PROJ-12", "--repo", "app", "--new-project"]).unwrap();
        call(&root, &["new", "--project", "proj-a", "--task", "two", "--title", "画面", "--repo", "app"]).unwrap();
        let out = call(&root, &["list", "proj-12"]).unwrap();
        assert!(out.contains("1 件") && out.contains("proj-a/") && out.contains("認証の直し"));
        let out = call(&root, &["archive", "proj-a/one"]).unwrap();
        assert!(out.contains("保管しました") && out.contains("mv '"));
        assert!(call(&root, &["list"]).unwrap().contains("1 件"));
        let archived: Vec<serde_json::Value> = serde_json::from_str(&call(&root, &["list", "--archived", "--json"]).unwrap()).unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0]["doc"]["keys"][0], "PROJ-12");
    }

    #[test]
    fn hook_is_silent_without_documents() {
        let root = temp_root("cli-hook");
        assert_eq!(hook_message(&root, &root), None);
        call(&root, &["new", "--project", "proj-a", "--task", "one", "--title", "題名", "--repo", "app", "--new-project"]).unwrap();
        let msg: serde_json::Value = serde_json::from_str(&hook_message(&root, &root).unwrap()).unwrap();
        let text = msg["systemMessage"].as_str().unwrap();
        assert!(text.starts_with("引き継ぎ資料 1件: proj-a/") && text.contains("作業中") && text.contains("handoff show"));
    }
}
