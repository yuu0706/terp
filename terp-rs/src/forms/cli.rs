// フォームの命令（terp form …）。会話の AI はこの命令だけでフォームを書き出し、回答を読む。JSON を手で置かない。
use super::*;
use std::io::Read;

const HELP: &str = "AI が利用者に判断を求めるフォームを書き出し、回答を読みます。

使い方: form <命令> …

  new [--task <タスク番号>] [--file <JSON>]
      フォームの JSON を検査して置きます。--file を省くと標準入力から読みます。
      回答を待っているフォームがあるときは置きません。置いたら手番を終え、回答の知らせを待ってください。
  show [<連番>] [--task <タスク番号>] [--json]
      フォームと回答を表示します。連番を省くと最新のものを表示します。
  list [--task <タスク番号>]
      フォームの一覧と、回答の有無を表示します。
  withdraw [--task <タスク番号>]
      回答を待っているフォームを取り下げます。方針の訂正で問いが要らなくなったときに使います。
  answer <連番> [--task <タスク番号>] [--file <JSON>]
      回答の JSON を書きます（画面を使えないときの代わり）。
  title <件名> [--task <タスク番号>]
      Jarvis が会話から作ったタスクに、依頼の内容を表す件名を付けます。
  done [--task <タスク番号>]
      タスクを完了の候補にします。調べて答えるだけの依頼に答え終えたときに使います。

<タスク番号> を省くと、環境変数 JARVIS_TASK を使います。
置き場所は ~/.local/state/jarvis/forms/<タスク番号>/ です（JARVIS_STATE_HOME で差し替えられます）。

フォームの JSON:
  {\"title\": \"題\", \"kind\": \"start|decide|review\", \"summary\": \"調べたことの要約\",
   \"questions\": [{\"id\": \"way\", \"type\": \"single|multi|yesno|text|longtext|repo\", \"label\": \"問い\",
                    \"options\": [\"A\", \"B\"], \"recommended\": \"A\", \"reason\": \"推しの理由\", \"evidence\": [\"根拠のリンクかパスと行\"]}]}
  - single・multi は options が要ります。multi の recommended は並びにします。yesno の recommended は「はい」か「いいえ」です。
  - yesno には画面が「たぶんそう」「たぶん違う」「分からない」を足します。本番への書き込み・push・削除・外部への投稿の確認は
    \"strict\": true を付け、「はい」「いいえ」だけにします。
  - 選ぶ問いには、利用者が自分の答えを書く欄を画面が足します。訂正・補足の欄も画面が足します。
  - review のフォームには「完了・差し戻し・続きがある」の問い（id: result）を命令が足します。";

struct Args {
    positional: Vec<String>,
    task: Option<String>,
    file: Option<String>,
    json: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args { positional: Vec::new(), task: None, file: None, json: false };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--json" => a.json = true,
            "--task" => a.task = Some(it.next().ok_or("--task の値がありません")?.clone()),
            "--file" => a.file = Some(it.next().ok_or("--file の値がありません")?.clone()),
            s if s.starts_with("--") => return Err(format!("知らない指定です: {s}（form help で使い方を表示します）")),
            _ => a.positional.push(arg.clone()),
        }
    }
    Ok(a)
}

impl Args {
    /// タスクの番号。数字だけなら Jarvis の番号の形（t42）に直す。会話の JARVIS_TASK と違う番号は、別のタスクへの書き込みになるため止める。
    fn task(&self, env: Option<String>) -> Result<String, String> {
        let norm = |t: &str| if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) { format!("t{t}") } else { t.to_string() };
        let env = env.filter(|t| !t.is_empty()).map(|t| norm(&t));
        let given = self.task.as_deref().map(norm);
        if let (Some(e), Some(g)) = (&env, &given)
            && e != g
        {
            return Err(format!("この会話のタスクは {e} です。--task {g} は指定しないでください（--task を省くと {e} を使います）"));
        }
        let task = given.or(env).ok_or("タスクの番号がありません。--task で指定するか、Jarvis から始めた会話で使ってください")?;
        check_task(&task)?;
        Ok(task)
    }

    fn body(&self, stdin: &mut dyn Read) -> Result<String, String> {
        match &self.file {
            Some(path) => std::fs::read_to_string(path).map_err(|e| format!("{path} を読めません: {e}")),
            None => {
                let mut s = String::new();
                stdin.read_to_string(&mut s).map_err(|e| format!("標準入力を読めません: {e}"))?;
                Ok(s)
            }
        }
    }

    fn seq(&self) -> Result<Option<u32>, String> {
        self.positional.first().map(|s| s.parse().map_err(|_| format!("連番ではありません: {s}"))).transpose()
    }
}

/// 命令を実行し、終了コードを返す。出力は標準出力、誤りは標準エラーへ書く。
pub fn run(args: &[String]) -> i32 {
    let mut out = String::new();
    let env = std::env::var("JARVIS_TASK").ok();
    let result = run_in(&root(), args, env, &mut std::io::stdin(), &crate::handoff::now_stamp(), &mut out);
    print!("{out}");
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

pub fn run_in(root: &Path, args: &[String], env: Option<String>, stdin: &mut dyn Read, now: &str, out: &mut String) -> Result<(), String> {
    let Some(command) = args.first() else {
        out.push_str(HELP);
        out.push('\n');
        return Ok(());
    };
    let a = parse(&args[1..])?;
    match command.as_str() {
        "new" => {
            let task = a.task(env)?;
            let form: Form = serde_json::from_str(&a.body(stdin)?).map_err(|e| format!("フォームの JSON が読めません: {e}"))?;
            let seq = put_form(root, &task, form, now)?;
            out.push_str(&format!("フォーム {seq:03} を置きました（タスク {task}）。手番を終えて、回答の知らせを待ってください。\n"));
            Ok(())
        }
        "title" => {
            let task = a.task(env)?;
            let title = a.positional.join(" ");
            put_task_request(root, &task, Some(title.clone()), false)?;
            out.push_str(&format!("タスク {task} の件名を「{}」にするよう Jarvis に頼みました。\n", title.trim()));
            Ok(())
        }
        "done" => {
            let task = a.task(env)?;
            put_task_request(root, &task, None, true)?;
            out.push_str(&format!("タスク {task} を完了の候補にするよう Jarvis に頼みました。\n"));
            Ok(())
        }
        "show" => {
            let task = a.task(env)?;
            let list = entries(root, &task);
            let entry = match a.seq()? {
                Some(seq) => list.into_iter().find(|e| e.seq == seq).ok_or(format!("フォーム {seq:03} がありません"))?,
                None => list.into_iter().last().ok_or(format!("タスク {task} のフォームはまだありません"))?,
            };
            if a.json {
                let value = serde_json::json!({ "seq": entry.seq, "form": entry.form, "answer": entry.answer });
                out.push_str(&serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?);
                out.push('\n');
            } else {
                out.push_str(&render(&entry));
            }
            Ok(())
        }
        "list" => {
            let task = a.task(env)?;
            let list = entries(root, &task);
            if list.is_empty() {
                out.push_str(&format!("タスク {task} のフォームはまだありません\n"));
            }
            for e in list {
                let state = match &e.answer {
                    Some(a) if a.withdrawn => format!("取り下げ {}", a.submitted_at),
                    Some(a) => format!("回答 {}", a.submitted_at),
                    None => "回答待ち".into(),
                };
                out.push_str(&format!("{:03}  {}  {}  {}\n", e.seq, e.form.kind, state, e.form.title));
            }
            Ok(())
        }
        "withdraw" => {
            let task = a.task(env)?;
            let seq = withdraw(root, &task, now)?;
            out.push_str(&format!("フォーム {seq:03} を取り下げました。\n"));
            Ok(())
        }
        "answer" => {
            let task = a.task(env)?;
            let seq = a.seq()?.ok_or("連番を指定してください")?;
            let answer: Answer = serde_json::from_str(&a.body(stdin)?).map_err(|e| format!("回答の JSON が読めません: {e}"))?;
            let path = put_answer(root, &task, seq, answer, now)?;
            out.push_str(&format!("回答を書きました: {}\n", path.display()));
            Ok(())
        }
        "help" | "--help" | "-h" => {
            out.push_str(HELP);
            out.push('\n');
            Ok(())
        }
        other => Err(format!("知らない命令です: {other}（form help で使い方を表示します）")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(root: &Path, args: &[&str], env: Option<&str>, stdin: &str) -> Result<String, String> {
        let mut out = String::new();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run_in(root, &args, env.map(String::from), &mut stdin.as_bytes(), "2026-01-01 10:00", &mut out).map(|_| out)
    }

    const FORM: &str = r#"{"title":"方針","kind":"decide","summary":"読んだ","questions":[{"id":"ok","type":"yesno","label":"進めてよいか","recommended":"はい","reason":"小さい"}]}"#;

    #[test]
    fn 環境変数のタスクにフォームを置き_回答を書くと表示に出る() {
        let root = crate::tasks::inbox::tests::temp_dir("forms-cli");
        assert!(call(&root, &["new"], None, FORM).unwrap_err().contains("タスクの番号がありません"));
        assert!(call(&root, &["new"], Some("t7"), FORM).unwrap().contains("フォーム 001"));
        assert!(call(&root, &["list", "--task", "7"], None, "").unwrap().contains("回答待ち"), "数字だけの番号は t を付けて読む");
        assert!(call(&root, &["list", "--task", "8"], Some("t7"), "").unwrap_err().contains("この会話のタスクは t7"));
        assert!(call(&root, &["new"], Some("t7"), FORM).unwrap_err().contains("回答を待っている"));
        assert!(call(&root, &["list"], Some("t7"), "").unwrap().contains("回答待ち"));
        call(&root, &["answer", "1", "--task", "t7"], None, r#"{"answers":{"ok":"いいえ"},"correction":"先に調べて"}"#).unwrap();
        let shown = call(&root, &["show"], Some("t7"), "").unwrap();
        assert!(shown.contains("回答: いいえ") && shown.contains("先に調べて"), "{shown}");
        assert!(call(&root, &["show", "--json"], Some("t7"), "").unwrap().contains("\"delivered\": false"));
    }

    #[test]
    fn 壊れたjsonと知らない指定は理由を返す() {
        let root = crate::tasks::inbox::tests::temp_dir("forms-cli-bad");
        assert!(call(&root, &["new"], Some("t1"), "{").unwrap_err().contains("JSON が読めません"));
        assert!(call(&root, &["show", "--all"], Some("t1"), "").unwrap_err().contains("知らない指定"));
    }

    #[test]
    fn 件名と完了の候補の頼みを置き_jarvis_が読むと消える() {
        let root = crate::tasks::inbox::tests::temp_dir("forms-cli-request");
        assert!(call(&root, &["title", "画面の", "色を直す"], Some("t5"), "").unwrap().contains("「画面の 色を直す」"));
        call(&root, &["done"], Some("t5"), "").unwrap();
        assert_eq!(take_task_request(&root, "t5"), Some(TaskRequest { title: Some("画面の 色を直す".into()), done: true }));
        assert_eq!(take_task_request(&root, "t5"), None);
        assert!(call(&root, &["title"], Some("t5"), "").unwrap_err().contains("件名が空"));
    }
}
