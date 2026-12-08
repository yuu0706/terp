// 規則で決まらない会話と、片付いたかの判定を、数件ずつまとめて claude -p に任せる。
// ここは渡す文と返った文の読み取りだけを持ち、claude の起動は呼び出し側が行う。
use super::glossary::Entry;
use super::{Date, Item, take_chars, text, text_of};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub const SYSTEM_PROMPT: &str = concat!(
    "あなたは受信したメッセージを仕分ける係です。各メッセージが、受け取った本人に作業や返答を求める依頼かを判定します。",
    "あわせて、その依頼が後のやり取りで既に片付いたかを判定します。",
    "me は受け取った本人の名前の一覧です。本人が出した依頼、本人以外の特定の人に宛てた依頼、単なる共有や報告は is_task を false にします。",
    "latest の from が本人で、依頼への返事になっていれば done を true にします。",
    "出力は JSON の配列だけにし、説明の文を付けません。",
    "各要素は {\"id\": 入力の id, \"is_task\": true か false, \"title\": 依頼の要約（40字以内。依頼でなければ空）, ",
    "\"due\": 期限（YYYY-MM-DD。無ければ null）, \"reason\": 判定の理由（30字以内）, ",
    "\"done\": 依頼が既に片付いたと読めれば true, ",
    "\"terms\": 意味を推して読んだ業務用語の配列} とします。",
    "各メッセージの first は最初の投稿、latest はその後の最新の投稿です（無ければ first のみ）。",
    "done は、latest で依頼への答え・対応の報告・お礼・日程の決定などが済んでいると読めるときだけ true にし、",
    "片付いたか分からなければ false にします。",
    "my_reactions は、受け取った本人がその投稿に付けたリアクションの名前です。",
    "了解・確認済み・対応済みを表すもの（+1・ok・ok_hand・white_check_mark・pray・承知や了解を表す独自の絵文字など）があれば、",
    "本人がリアクションで返事を済ませたものとして done を true にします。",
    "確認中・後で見ることを表すもの（eyes など）だけなら、済んだとは扱いません。",
    "入力の glossary は利用者が答えた業務用語の意味です。scene の無い行は、場面を問わない意味です。",
    "scene のある行は、その場面（案件・相手・話題）で使われたときの意味です。同じ用語に複数の行があれば、文脈に合う行の意味で読みます。",
    "入力の pending は、意味を推しただけで利用者がまだ確かめていない用語です。",
    "glossary に無い業務用語（社内の略語・案件名・独自の呼び名など）の意味を推して判定に使ったら、",
    "terms に {\"term\": 用語, \"guess\": 推した意味（30字以内）} を入れます。一般の語は入れません。無ければ空の配列にします。",
    "glossary か pending にある用語が、文脈から、そこに書かれたどの意味とも別のものを指すと読めるときに限り、",
    "terms に {\"term\": 用語, \"guess\": 推した意味, \"scene\": 見分けるための場面の名前（15字以内。案件名・相手・話題など）} を入れます。",
    "同じ用語で当てはまる scene が glossary か pending に既にあれば、新しく作らずにその scene を使います。",
    "言い回しが違うだけで同じものを指すときは、別の意味として扱わず、scene を付けません。",
);
const TEXT_LIMIT: usize = 1200;
const MAX_TERMS: usize = 5;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Judgement {
    pub is_task: bool,
    pub title: String,
    pub due: Option<String>,
    pub reason: String,
    /// 後の返信で既に片付いたと読めた
    pub done: bool,
    /// 意味を推して読んだ業務用語
    pub terms: Vec<Guess>,
}

/// AI が意味を推した用語。scene は、用語集か確かめる前の一覧にある意味とは別のものと読んだときの場面
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guess {
    pub term: String,
    pub guess: String,
    pub scene: String,
}

impl Guess {
    #[cfg(test)]
    pub fn new(term: &str, guess: &str, scene: &str) -> Self {
        Guess { term: term.into(), guess: guess.into(), scene: scene.into() }
    }
}

/// 受け取った本人がその投稿に付けたリアクションの名前。
pub fn my_reactions(item: &Item) -> Vec<String> {
    let Some(list) = item.get("reactions").and_then(Value::as_array) else { return Vec::new() };
    list.iter().filter(|r| r.get("mine").and_then(Value::as_bool) == Some(true)).filter_map(|r| r.get("name").and_then(Value::as_str)).map(str::to_string).collect()
}

fn first_of<'a>(item: &'a Item, keys: [&str; 2]) -> &'a str {
    let a = text(item, keys[0]);
    if a.is_empty() { text(item, keys[1]) } else { a }
}

/// claude に渡す文。会話の最初の投稿と最新の投稿を分けて渡す。片付いたかは最新の投稿で決まるため。
pub fn build_input(items: &[&Item], today: Date, glossary: &[Entry], pending: &[Guess], me: &[String]) -> String {
    let rows: Vec<Value> = items
        .iter()
        .map(|it| {
            let first = first_of(it, ["text", "latest_text"]);
            let mut row = json!({
                "id": text_of(it, "id"),
                "where": first_of(it, ["group_name", "channel_name"]),
                "kind": it.get("kind").cloned().unwrap_or(Value::Null),
                "first": {"from": first_of(it, ["user_display", "latest_user_display"]), "text": take_chars(first, TEXT_LIMIT)},
            });
            let mine = my_reactions(it);
            if !mine.is_empty() {
                row["my_reactions"] = json!(mine);
            }
            let latest = text(it, "latest_text");
            if !latest.is_empty() && latest != first {
                row["latest"] = json!({"from": text(it, "latest_user_display"), "text": take_chars(latest, TEXT_LIMIT)});
            }
            row
        })
        .collect();
    let with_scene = |mut row: Value, scene: &str| {
        if !scene.is_empty() {
            row["scene"] = json!(scene);
        }
        row
    };
    let known: Vec<Value> = glossary.iter().map(|e| with_scene(json!({"term": e.term, "meaning": e.meaning}), &e.scene)).collect();
    let mut input = json!({"glossary": known, "messages": rows});
    if !pending.is_empty() {
        input["pending"] = pending.iter().map(|g| with_scene(json!({"term": g.term, "guess": g.guess}), &g.scene)).collect();
    }
    if !me.is_empty() {
        input["me"] = json!(me);
    }
    format!("今日は {} です。次のメッセージを判定してください。\n{}", today.iso(), input)
}

fn is_due(s: &str) -> bool {
    s.len() == 10 && s.starts_with("20") && s.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })
}

/// claude の返答の本文から、id ごとの判定を読む。判定の無い id は返さない（呼び出し側が再試行する）。
pub fn parse_result(body: &str, ids: &HashSet<String>) -> Result<HashMap<String, Judgement>, String> {
    let (start, end) = body.find('[').zip(body.rfind(']')).filter(|(s, e)| s < e).ok_or("判定の結果に JSON の配列がありません")?;
    let rows: Value = serde_json::from_str(&body[start..=end]).map_err(|e| format!("判定の結果を JSON として読めません: {e}"))?;
    let mut out = HashMap::new();
    for row in rows.as_array().map(Vec::as_slice).unwrap_or_default() {
        let (Some(id), Some(is_task)) = (row.get("id").and_then(Value::as_str), row.get("is_task").and_then(Value::as_bool)) else { continue };
        if !ids.contains(id) {
            continue;
        }
        let field = |k: &str, n: usize| take_chars(row.get(k).and_then(Value::as_str).unwrap_or(""), n);
        out.insert(id.to_string(), Judgement {
            is_task,
            title: field("title", 80),
            due: row.get("due").and_then(Value::as_str).filter(|d| is_due(d)).map(str::to_string),
            reason: field("reason", 60),
            done: row.get("done").and_then(Value::as_bool) == Some(true),
            terms: terms(row.get("terms")),
        });
    }
    Ok(out)
}

fn terms(raw: Option<&Value>) -> Vec<Guess> {
    raw.and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|t| {
            let term = t.get("term")?.as_str()?.trim();
            let field = |k: &str, n: usize| take_chars(t.get(k).and_then(Value::as_str).unwrap_or("").trim(), n);
            (!term.is_empty()).then(|| Guess { term: take_chars(term, 40), guess: field("guess", 60), scene: field("scene", 30) })
        })
        .take(MAX_TERMS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::rules::tests::item;

    fn ids(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn result(rows: Value) -> String {
        rows.to_string()
    }

    #[test]
    fn input_has_glossary_and_output_has_terms() {
        let it = item(json!({"id": "x", "text": "ZX-01 の件"}));
        let book = [Entry { term: "ZX-01".into(), meaning: "全社の定例".into(), scene: String::new() }, Entry { term: "ZX-01".into(), meaning: "A社との会議".into(), scene: "A社の案件".into() }];
        let sent = build_input(&[&it], Date::new(2026, 12, 3).unwrap(), &book, &[Guess::new("HK", "略語", ""), Guess::new("HK", "検証環境", "基盤の話")], &[]);
        assert!(sent.starts_with("今日は 2026-12-03 です。"));
        let sent: Value = serde_json::from_str(sent.split_once('\n').unwrap().1).unwrap();
        assert_eq!(sent["glossary"], json!([{"term": "ZX-01", "meaning": "全社の定例"}, {"term": "ZX-01", "meaning": "A社との会議", "scene": "A社の案件"}]));
        assert_eq!(sent["pending"], json!([{"term": "HK", "guess": "略語"}, {"term": "HK", "guess": "検証環境", "scene": "基盤の話"}]));
        let out = parse_result(
            &result(json!([{"id": "x", "is_task": true, "title": "t", "due": null, "reason": "r",
                "terms": [{"term": " HK ", "guess": "略語"}, {"term": ""}, "bad", {"term": "ZX-01", "guess": "B社の件", "scene": " B社の案件 "}]}])),
            &ids(&["x"]),
        )
        .unwrap();
        assert_eq!(out["x"].terms, vec![Guess::new("HK", "略語", ""), Guess::new("ZX-01", "B社の件", "B社の案件")]);
        let out = parse_result("判定です [{\"id\": \"x\", \"is_task\": false}] 以上", &ids(&["x"])).unwrap();
        assert!(out["x"].terms.is_empty() && !out["x"].done && !out["x"].is_task);
    }

    #[test]
    fn input_has_only_my_own_reactions() {
        let a = item(json!({"id": "x", "text": "確認をお願いします", "reactions": [
            {"name": "eyes", "count": 2, "mine": false}, {"name": "ok_hand", "count": 1, "mine": true}]}));
        let b = item(json!({"id": "y", "text": "共有です", "reactions": [{"name": "+1", "count": 3, "mine": false}]}));
        let sent = build_input(&[&a, &b], Date::new(2026, 12, 3).unwrap(), &[], &[], &[]);
        let rows = serde_json::from_str::<Value>(sent.split_once('\n').unwrap().1).unwrap()["messages"].clone();
        assert_eq!(rows[0]["my_reactions"], json!(["ok_hand"]));
        assert!(rows[1].get("my_reactions").is_none());
    }

    #[test]
    fn input_separates_first_and_latest_posts() {
        let a = item(json!({"id": "x", "text": "確認をお願いします", "user_display": "test_user_01",
            "latest_text": "確認しました", "latest_user_display": "test_user_02"}));
        let b = item(json!({"id": "y", "text": "同じ文", "latest_text": "同じ文"}));
        let sent = build_input(&[&a, &b], Date::new(2026, 12, 3).unwrap(), &[], &[], &[]);
        let rows = serde_json::from_str::<Value>(sent.split_once('\n').unwrap().1).unwrap()["messages"].clone();
        assert_eq!(rows[0]["first"], json!({"from": "test_user_01", "text": "確認をお願いします"}));
        assert_eq!(rows[0]["latest"], json!({"from": "test_user_02", "text": "確認しました"}));
        assert!(rows[1].get("latest").is_none());
        let out = parse_result(&result(json!([{"id": "x", "is_task": true, "done": true}, {"id": "y", "is_task": true, "done": "yes"}])), &ids(&["x", "y"])).unwrap();
        assert_eq!((out["x"].done, out["y"].done), (true, false));
    }

    #[test]
    fn 本人名は空でなければ最上位へ渡し本人の依頼と返答を区別する() {
        let it = item(json!({"id": "x", "text": "確認をお願いします", "user_display": "test_user_02",
            "latest_text": "確認しました", "latest_user_display": "test_user_01"}));
        for me in [vec![], vec!["test_user_01".to_string(), "test_user_03".to_string()]] {
            let sent = build_input(&[&it], Date::new(2026, 12, 3).unwrap(), &[], &[], &me);
            let input: Value = serde_json::from_str(sent.split_once('\n').unwrap().1).unwrap();
            if me.is_empty() {
                assert!(input.get("me").is_none());
            } else {
                assert_eq!(input["me"], json!(me));
                assert_eq!(input["messages"][0]["latest"]["from"], "test_user_01");
            }
        }
        assert!(SYSTEM_PROMPT.contains("本人が出した依頼、本人以外の特定の人に宛てた依頼、単なる共有や報告は is_task を false"));
        assert!(SYSTEM_PROMPT.contains("latest の from が本人で、依頼への返事になっていれば done を true"));
    }

    #[test]
    fn broken_output_is_an_error_and_unknown_rows_are_dropped() {
        assert!(parse_result("配列がありません", &ids(&["x"])).is_err());
        assert!(parse_result("[ 壊れた配列 ]", &ids(&["x"])).is_err());
        let out = parse_result(
            &result(json!([{"id": "z", "is_task": true}, {"id": "x", "is_task": "yes"}, {"id": "x", "is_task": true, "due": "12/10"}])),
            &ids(&["x"]),
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out["x"].due, None);
    }
}
