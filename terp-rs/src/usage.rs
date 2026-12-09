// 会話の画面の入力欄の下に出す使用量。文脈の使用量は会話の記録から、5 時間と 1 週間の利用の枠は
// claude なら端末の下の帯（ステータスライン）から、codex なら会話の記録から読む
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limit {
    pub percent: f32,
    // 枠が戻る時刻（表示する文）
    pub resets: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    // (使っている量, 文脈の大きさ)
    pub context: Option<(u64, u64)>,
    pub five_hour: Option<Limit>,
    pub week: Option<Limit>,
    // 最後の返答のモデルと推論の強さ（effort）
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// 会話の記録を読み足しながら、使用量の手がかりを拾う
#[derive(Clone, Debug, Default)]
pub struct Tracker {
    // 最後の返答の時点で文脈に載っていた量
    last: Option<u64>,
    // これまでの最大（claude の文脈の大きさの見当に使う）
    max: u64,
    // codex が記録に書く文脈の大きさと利用の枠
    window: Option<u64>,
    five_hour: Option<Limit>,
    week: Option<Limit>,
    model: Option<String>,
    effort: Option<String>,
}

impl Tracker {
    pub fn observe(&mut self, row: &Value) {
        match row.get("type").and_then(Value::as_str) {
            // claude: 返答ごとの使用量。読み込んだ量（キャッシュを含む）と書いた量の和が、次の文脈の量になる
            Some("assistant") if row.get("isSidechain").and_then(Value::as_bool) != Some(true) => {
                // CLI が自分で書く返答（エラーの知らせなど）は "<synthetic>" で、モデルではない
                if let Some(m) = row.pointer("/message/model").and_then(Value::as_str).filter(|m| !m.starts_with('<')) {
                    self.model = Some(m.to_string());
                }
                if let Some(e) = row.get("effort").and_then(Value::as_str) {
                    self.effort = Some(e.to_string());
                }
                let Some(u) = row.pointer("/message/usage") else { return };
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                let used = n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens") + n("output_tokens");
                if used > 0 {
                    self.last = Some(used);
                    self.max = self.max.max(used);
                }
            }
            // codex: 手番ごとの設定にモデルと推論の強さが入る
            Some("turn_context") => {
                let p = &row["payload"];
                if let Some(m) = p.get("model").and_then(Value::as_str) {
                    self.model = Some(m.to_string());
                }
                if let Some(e) = p.get("effort").and_then(Value::as_str) {
                    self.effort = Some(e.to_string());
                }
            }
            // codex: token_count に、直前の使用量・文脈の大きさ・利用の枠が入る
            Some("event_msg") if row.pointer("/payload/type").and_then(Value::as_str) == Some("token_count") => {
                let p = &row["payload"];
                if let Some(used) = p.pointer("/info/last_token_usage/total_tokens").and_then(Value::as_u64) {
                    self.last = Some(used);
                }
                if let Some(w) = p.pointer("/info/model_context_window").and_then(Value::as_u64) {
                    self.window = Some(w);
                }
                let limit = |k: &str| {
                    let l = p.pointer(&format!("/rate_limits/{k}"))?;
                    Some(Limit { percent: l.get("used_percent")?.as_f64()? as f32, resets: l.get("resets_at").and_then(Value::as_i64).map(reset_text) })
                };
                if let Some(l) = limit("primary") {
                    self.five_hour = Some(l);
                }
                if let Some(l) = limit("secondary") {
                    self.week = Some(l);
                }
            }
            _ => {}
        }
    }

    /// 文脈の使用量。claude は記録に文脈の大きさが無いため、200k を超えたことがあるか、設定のモデルに [1m] があれば 1M とみなす
    pub fn context(&self, one_million: bool) -> Option<(u64, u64)> {
        let used = self.last?;
        let window = self.window.unwrap_or(if one_million || self.max > 200_000 { 1_000_000 } else { 200_000 });
        Some((used, window))
    }

    /// 最後の返答のモデルと推論の強さ
    pub fn model(&self) -> (Option<String>, Option<String>) {
        (self.model.clone(), self.effort.clone())
    }

    pub fn limits(&self) -> (Option<Limit>, Option<Limit>) {
        (self.five_hour.clone(), self.week.clone())
    }
}

/// claude の下の帯の「5h ███░ 23%→14:30」「7d … 14%」を読む
pub fn limits_from_screen(screen: &str) -> (Option<Limit>, Option<Limit>) {
    use regex::Regex;
    use std::sync::LazyLock;
    static FIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b5h\s*[█░▓▒ ]*?(\d+(?:\.\d+)?)%(?:\s*→\s*(\S+))?").unwrap());
    static WEEK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b7d\s*[█░▓▒ ]*?(\d+(?:\.\d+)?)%(?:\s*→\s*(\S+))?").unwrap());
    let lines: Vec<&str> = screen.lines().collect();
    let tail = lines[lines.len().saturating_sub(8)..].join("\n");
    let read = |re: &Regex| {
        let c = re.captures_iter(&tail).last()?;
        Some(Limit { percent: c[1].parse().ok()?, resets: c.get(2).map(|m| m.as_str().to_string()) })
    };
    (read(&FIVE), read(&WEEK))
}

/// 下の帯に出ていないときの控え。~/.claude の usage-gate が書く rate_limits.json（その設定のフォルダの分だけ）。
/// 戻る時刻を過ぎた枠は、すでに空いていて割合が古いため使わない
pub fn limits_from_file(config_dir: &Path) -> (Option<Limit>, Option<Limit>) {
    let Ok(text) = std::fs::read_to_string(config_dir.join("usage-gate/rate_limits.json")) else { return (None, None) };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return (None, None) };
    limits_from_json(&v, now_secs())
}

fn limits_from_json(v: &Value, now: i64) -> (Option<Limit>, Option<Limit>) {
    let limit = |k: &str, r: &str| {
        let at = v.get(r).and_then(Value::as_i64).filter(|&at| at > now)?;
        Some(Limit { percent: v.get(k)?.as_f64()? as f32, resets: Some(reset_text(at)) })
    };
    (limit("five_hour", "five_hour_resets_at"), limit("seven_day", "seven_day_resets_at"))
}

/// 画面から読んだ枠に戻る時刻が無ければ、控えの時刻を足す。画面に枠が無ければ控えをそのまま使う。
/// 割合は画面のほうが新しいため、控えの割合では上書きしない
pub fn with_resets(shown: Option<Limit>, saved: Option<Limit>) -> Option<Limit> {
    match (shown, saved) {
        (Some(mut l), Some(s)) => {
            if l.resets.is_none() {
                l.resets = s.resets;
            }
            Some(l)
        }
        (shown, saved) => shown.or(saved),
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// 設定のモデルが 1M の文脈か（settings.json の model に [1m] がある）
pub fn one_million(config_dir: &Path) -> bool {
    std::fs::read_to_string(config_dir.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("model").and_then(Value::as_str).map(|m| m.to_lowercase().contains("[1m]")))
        .unwrap_or(false)
}

// 戻る時刻。今日なら時刻だけ、別の日なら日付も付ける
fn reset_text(epoch: i64) -> String {
    let tm = |t: i64| {
        let t = t as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe {
            libc::localtime_r(&t, &mut tm);
        }
        tm
    };
    let (a, b) = (tm(epoch), tm(now_secs()));
    if a.tm_yday == b.tm_yday && a.tm_year == b.tm_year {
        format!("{:02}:{:02}", a.tm_hour, a.tm_min)
    } else {
        format!("{}/{} {:02}:{:02}", a.tm_mon + 1, a.tm_mday, a.tm_hour, a.tm_min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 下の帯から利用の枠を読む() {
        let screen = "────\n❯ \n────\n【実装】 [abcd1234]  repo  Opus\n5h ██░░░░░░░░  23%→14:30  7d █░░░░░░░░░  14%→12/12 09:00\n";
        let (five, week) = limits_from_screen(screen);
        assert_eq!(five, Some(Limit { percent: 23.0, resets: Some("14:30".into()) }));
        assert_eq!(week.map(|w| w.percent), Some(14.0));
        let (five, week) = limits_from_screen("❯ \n5h 23% · 7d 14%\n");
        assert_eq!((five.map(|l| l.percent), week.map(|l| l.percent)), (Some(23.0), Some(14.0)));
        assert_eq!(limits_from_screen("❯ \n? for shortcuts\n"), (None, None));
    }

    #[test]
    fn 割合だけの帯には控えから戻る時刻を足す() {
        let saved = json!({"five_hour": 2, "seven_day": 15, "five_hour_resets_at": 2000, "seven_day_resets_at": 900});
        let (five, week) = limits_from_json(&saved, 1000);
        // 戻る時刻を過ぎた枠は使わない
        assert_eq!(week, None);
        let shown = Some(Limit { percent: 23.0, resets: None });
        let merged = with_resets(shown, five.clone()).unwrap();
        assert_eq!(merged.percent, 23.0);
        assert_eq!(merged.resets, five.and_then(|l| l.resets));
        // 画面に時刻があればそのまま
        let shown = Some(Limit { percent: 23.0, resets: Some("14:30".into()) });
        assert_eq!(with_resets(shown.clone(), Some(Limit { percent: 2.0, resets: Some("09:00".into()) })), shown);
    }

    #[test]
    fn 記録から文脈の使用量を読む() {
        let mut t = Tracker::default();
        t.observe(&json!({"type": "assistant", "message": {"usage": {"input_tokens": 2, "cache_read_input_tokens": 50000, "cache_creation_input_tokens": 1000, "output_tokens": 500}}}));
        assert_eq!(t.context(false), Some((51502, 200_000)));
        assert_eq!(t.context(true), Some((51502, 1_000_000)));
        // サブエージェントの返答は数えない
        t.observe(&json!({"type": "assistant", "isSidechain": true, "message": {"usage": {"input_tokens": 900000}}}));
        assert_eq!(t.context(false).map(|c| c.0), Some(51502));
        // codex は記録に文脈の大きさと利用の枠がある
        let mut c = Tracker::default();
        c.observe(&json!({"type": "event_msg", "payload": {"type": "token_count", "info": {"last_token_usage": {"total_tokens": 167782}, "model_context_window": 475000}, "rate_limits": {"primary": {"used_percent": 19.0, "resets_at": 1796384764}, "secondary": {"used_percent": 21.0}}}}));
        assert_eq!(c.context(false), Some((167782, 475000)));
        assert_eq!(c.limits().0.map(|l| l.percent), Some(19.0));
        assert_eq!(c.limits().1.map(|l| l.percent), Some(21.0));
    }

    #[test]
    fn 記録から最後の返答のモデルと推論の強さを読む() {
        let mut t = Tracker::default();
        t.observe(&json!({"type": "assistant", "effort": "high", "message": {"model": "claude-opus-5-5"}}));
        t.observe(&json!({"type": "assistant", "effort": "medium", "message": {"model": "<synthetic>"}}));
        t.observe(&json!({"type": "assistant", "isSidechain": true, "effort": "low", "message": {"model": "claude-haiku-5-5"}}));
        assert_eq!(t.model(), (Some("claude-opus-5-5".into()), Some("medium".into())));
        let mut c = Tracker::default();
        c.observe(&json!({"type": "turn_context", "payload": {"model": "gpt-6.1-sol", "effort": "high"}}));
        assert_eq!(c.model(), (Some("gpt-6.1-sol".into()), Some("high".into())));
    }
}
