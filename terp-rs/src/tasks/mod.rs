// 残タスクの管理。課題とプルリクエストは規則で動かし、会話は候補を承認して動かす。
// 以前は別の常駐（Python の Jarvis）が担っていた仕分けを、アプリの中で行う。
// 状態ファイルの形は以前の常駐と同じにし、以前のタスクをそのまま引き継ぐ。

pub mod engine;
pub mod glossary;
pub mod handoff_link;
pub mod host;
pub mod inbox;
pub mod judge;
pub mod linked;
pub mod links;
pub mod rules;
pub mod service;
pub mod store;

use serde_json::{Map, Value};

/// work-inbox の項目。欄は情報源ごとに違うため、型を決めずに持つ。
pub type Item = Map<String, Value>;

/// 文字列の欄を読む。無い・文字列でないときは空。
pub fn text<'a>(item: &'a Item, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or("")
}

/// 欄を文字列にする。数値で入っている ts も文字列として比べるため。
pub fn text_of(item: &Item, key: &str) -> String {
    match item.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// 欄が「ある」とみなせるか（null・偽・空の文字列・0 は無い扱い）。
pub fn truthy(item: &Item, key: &str) -> bool {
    match item.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 日付。期限の比較と、月日だけの期限の年を決めるのに使う。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Date {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Date {
    pub fn new(year: i32, month: u32, day: u32) -> Option<Date> {
        if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Date { year, month, day })
    }

    pub fn parse_iso(s: &str) -> Option<Date> {
        let mut parts = s.split('-');
        let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
            return None;
        }
        Date::new(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?)
    }

    pub fn iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// 1970-01-01 からの日数。
    pub fn days(&self) -> i64 {
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let mp = (i64::from(self.month) + 9) % 12;
        let doy = (153 * mp + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146097 + doe - 719468
    }

    pub fn today() -> Date {
        let tm = local_tm(now_ts() as libc::time_t);
        Date { year: tm.tm_year + 1900, month: (tm.tm_mon + 1) as u32, day: tm.tm_mday as u32 }
    }
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(year) => 29,
        _ => 28,
    }
}

fn local_tm(t: libc::time_t) -> libc::tm {
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    }
}

pub fn now_ts() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// 今の時刻を、時差つきの ISO 8601 で返す（例 2026-12-03T10:00:00+09:00）。
pub fn now_iso() -> String {
    let tm = local_tm(now_ts() as libc::time_t);
    let off = tm.tm_gmtoff;
    let (sign, abs) = if off < 0 { ('-', -off) } else { ('+', off) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec, sign, abs / 3600, abs % 3600 / 60
    )
}

/// 時差つきの ISO 8601 を、1970 年からの秒にする。読めなければ None。
pub fn iso_to_ts(s: &str) -> Option<f64> {
    let (date, rest) = s.split_once('T')?;
    let date = Date::parse_iso(date)?;
    let (clock, offset) = match rest.rfind(['+', '-']) {
        Some(i) => {
            let (h, m) = rest[i + 1..].split_once(':')?;
            let secs = h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60;
            (&rest[..i], if rest.as_bytes()[i] == b'-' { -secs } else { secs })
        }
        None => (rest.trim_end_matches('Z'), 0),
    };
    let mut hms = clock.split(':');
    let (h, m, sec) = (hms.next()?.parse::<i64>().ok()?, hms.next()?.parse::<i64>().ok()?, hms.next().unwrap_or("0").parse::<f64>().ok()?);
    Some((date.days() * 86400 + h * 3600 + m * 60 - offset) as f64 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_validates_and_counts_days() {
        assert_eq!(Date::new(2026, 2, 29), None);
        assert!(Date::new(2028, 2, 29).is_some());
        assert_eq!(Date::new(1970, 1, 1).unwrap().days(), 0);
        assert_eq!(Date::new(2026, 12, 3).unwrap().days() - Date::new(2026, 11, 28).unwrap().days(), 5);
        assert_eq!(Date::parse_iso("2026-12-03").unwrap().iso(), "2026-12-03");
        assert_eq!(Date::parse_iso("2026-1-3"), None);
    }

    #[test]
    fn iso_time_with_offset_becomes_epoch_seconds() {
        assert_eq!(iso_to_ts("1970-01-01T09:00:00+09:00"), Some(0.0));
        assert_eq!(iso_to_ts("2026-12-03T10:00:00+09:00"), Some(1796259600.0));
        assert_eq!(iso_to_ts("壊れた値"), None);
        assert!(iso_to_ts(&now_iso()).is_some_and(|t| (t - now_ts()).abs() < 2.0));
    }
}
