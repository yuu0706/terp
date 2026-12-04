// 受け口の項目から関連リンクを作る。抽出は時刻・ファイル・ネットに依存しない。
use super::store::Link;
use super::{Item, take_chars, text, text_of};
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

pub const MAX_LINKS: usize = 30;
pub const TEMPLATE: &str = "# タスクの関連リンク\n\n見出しにタスクの鍵を書き、その下にリンクを追加してください。アプリはこのファイルを読むのみで、書き換えません。\n\n## backlog:PROJ-12\n- [要件定義書](https://example.com/doc/12)\n- https://example.com/board\n";

static URL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<(https?://[^\s<>|]+)(?:\|([^>]*))?>|(https?://[^\s<>|]+)"#).expect("リンクの正規表現"));
static ISSUE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Z][A-Z0-9_]*-[0-9]+").expect("課題キーの正規表現"));
static MARKDOWN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[([^\]]+)\]\((https?://[^\s]+)\)$").expect("追加するリンクの正規表現"));

fn clean_url(url: &str) -> &str {
    // Backlog の記法（[[表示>URL]]・**URL**）と引用符の閉じも、URL の一部にしない
    url.trim_end_matches(['。', '、', ')', '）', '」', '.', ',', ']', '*', '"', '\'', '`'])
}

pub fn url_label(url: &str) -> String {
    let host_and_path = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url).split(['?', '#']).next().unwrap_or("");
    take_chars(host_and_path, 60)
}

fn link(url: &str, label: &str, kind: &str) -> Link {
    Link { url: url.into(), label: label.into(), kind: kind.into() }
}

/// 同じ URL の表示と種類は更新する。上限でも既存の URL の更新は行う。
pub fn merge(into: &mut Vec<Link>, incoming: impl IntoIterator<Item = Link>, limit: usize) {
    for value in incoming {
        if let Some(old) = into.iter_mut().find(|old| old.url == value.url) {
            *old = value;
        } else if into.len() < limit {
            into.push(value);
        }
    }
}

fn text_links(body: &str) -> Vec<Link> {
    URL_RE
        .captures_iter(body)
        .map(|m| {
            let url = clean_url(m.get(1).or_else(|| m.get(3)).unwrap().as_str());
            let label = m.get(2).map(|s| s.as_str()).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| url_label(url));
            link(url, &label, "text")
        })
        .collect()
}

fn prefix(key: &str) -> Option<&str> {
    let found = ISSUE_RE.find(key)?;
    (found.as_str() == key).then(|| key.rsplit_once('-').unwrap().0)
}

fn issue_keys<'a>(body: &'a str, prefixes: &HashSet<&str>) -> Vec<&'a str> {
    ISSUE_RE
        .find_iter(body)
        .filter_map(|m| {
            let edge = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            (edge(body[..m.start()].chars().next_back()) && edge(body[m.end()..].chars().next()) && prefix(m.as_str()).is_some_and(|p| prefixes.contains(p))).then_some(m.as_str())
        })
        .collect()
}

fn issue_label(key: &str, title: &str) -> String {
    if title.is_empty() {
        key.into()
    } else if title.strip_prefix(key).is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ':', '：'])) {
        title.into()
    } else {
        format!("{key} {title}")
    }
}

/// 同じプロジェクトの、形を確かめた permalink のドメインを引き継ぐ。
fn issue_url(key: &str, backlog: &[&Item]) -> Option<String> {
    let project = prefix(key)?;
    backlog.iter().find_map(|it| {
        let original_key = text(it, "issue_key");
        if prefix(original_key) != Some(project) {
            return None;
        }
        let (domain, tail) = text(it, "permalink").strip_prefix("https://")?.split_once("/view/")?;
        if domain.is_empty() || domain.contains(['/', '?', '#']) || tail.split('#').next()? != original_key {
            return None;
        }
        Some(format!("https://{domain}/view/{key}"))
    })
}

/// このタスクに束ねた項目と、今回の一覧から統合前のリンクを作る。
/// 上限は保存済みのリンクとの統合時に適用し、上限に達していても既存 URL の更新は取りこぼさない。
pub fn extract(key: &str, grouped: &[&Item], items: &[Item]) -> Vec<Link> {
    let backlog: Vec<&Item> = items.iter().filter(|it| text(it, "source") == "backlog").collect();
    let prefixes: HashSet<&str> = backlog.iter().filter_map(|it| prefix(text(it, "issue_key"))).collect();
    let own = key.strip_prefix("backlog:");
    let mut out = Vec::new();
    for it in grouped {
        let url = text(it, "permalink");
        if !url.is_empty() {
            let label = match text(it, "source") {
                "backlog" => text_of(it, "issue_key"),
                "github" => format!("{}#{}", text(it, "repo"), text_of(it, "number")),
                _ => [text(it, "group_name"), text(it, "channel_name")].into_iter().find(|s| !s.is_empty()).unwrap_or("元の投稿").to_string(),
            };
            merge(&mut out, [link(url, &label, "source")], usize::MAX);
        }
        for field in ["text", "latest_text"] {
            merge(&mut out, text_links(text(it, field)), usize::MAX);
        }
        for field in ["title", "text", "latest_text"] {
            for issue in issue_keys(text(it, field), &prefixes).into_iter().filter(|k| Some(*k) != own) {
                if let Some(url) = issue_url(issue, &backlog) {
                    let title = backlog.iter().find(|it| text(it, "issue_key") == issue).map(|it| text(it, "title")).unwrap_or("");
                    merge(&mut out, [link(&url, &issue_label(issue, title), "issue")], usize::MAX);
                }
            }
        }
    }
    if let Some(own) = own {
        for pr in items.iter().filter(|it| text(it, "source") == "github") {
            if ["title", "text"].iter().any(|field| issue_keys(text(pr, field), &prefixes).contains(&own)) && !text(pr, "permalink").is_empty() {
                let label = format!("{}#{}", text(pr, "repo"), text_of(pr, "number"));
                merge(&mut out, [link(text(pr, "permalink"), &issue_label(&label, text(pr, "title")), "pr")], usize::MAX);
            }
        }
        if let Some(it) = grouped.iter().find(|it| text(it, "source") == "backlog") {
            let parent = text(it, "parent_issue_key");
            let mut add_issue = |issue: &str, title: &str, kind: &str| {
                if let Some(url) = issue_url(issue, &backlog) {
                    merge(&mut out, [link(&url, &issue_label(issue, title), kind)], usize::MAX);
                }
            };
            add_issue(parent, text(it, "parent_title"), "parent");
            for other in &backlog {
                let issue = text(other, "issue_key");
                if issue == own {
                    continue;
                }
                if text(other, "parent_issue_key") == own {
                    add_issue(issue, text(other, "title"), "child");
                } else if !parent.is_empty() && text(other, "parent_issue_key") == parent {
                    add_issue(issue, text(other, "title"), "sibling");
                }
            }
        }
    }
    out
}

fn is_family(kind: &str) -> bool {
    matches!(kind, "parent" | "child" | "sibling")
}

/// 親子の関係は、今回その課題があるときのみ作り直す。他のリンクは残す。
pub fn refresh(key: &str, current: &mut Vec<Link>, grouped: &[&Item], items: &[Item]) {
    if grouped.iter().any(|it| text(it, "source") == "backlog") {
        current.retain(|l| !is_family(&l.kind));
    }
    merge(current, extract(key, grouped, items), MAX_LINKS);
}

pub type ManualLinks = BTreeMap<String, Vec<Link>>;

/// 見出しのタスクの鍵と、その下のリンクの箇条書きのみを読む。
pub fn parse(body: &str) -> ManualLinks {
    let mut out = ManualLinks::new();
    let mut key = None;
    for line in body.lines().map(str::trim) {
        if let Some(heading) = line.strip_prefix("## ") {
            key = Some(heading.trim().to_string()).filter(|s| !s.is_empty());
            continue;
        }
        let Some(key) = &key else { continue };
        let Some(value) = line.strip_prefix("- ").map(str::trim) else {
            continue;
        };
        let parsed = if let Some(m) = MARKDOWN_RE.captures(value) {
            Some(link(clean_url(&m[2]), &m[1], "manual"))
        } else if (value.starts_with("https://") || value.starts_with("http://")) && !value.chars().any(char::is_whitespace) {
            let url = clean_url(value);
            Some(link(url, &url_label(url), "manual"))
        } else {
            None
        };
        if let Some(value) = parsed {
            merge(out.entry(key.clone()).or_default(), [value], usize::MAX);
        }
    }
    out
}

pub fn load(path: &Path) -> Result<ManualLinks, String> {
    match std::fs::read_to_string(path) {
        Ok(body) => Ok(parse(&body)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ManualLinks::new()),
        Err(e) => Err(format!("リンク用のファイルを読めません: {}", e.kind())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::rules::tests::{gh, item, with};
    use serde_json::json;

    fn issue(key: &str, parent: &str) -> Item {
        item(json!({"id": format!("backlog:x:{key}"), "source": "backlog", "kind": "assigned", "issue_key": key, "title": "設定",
            "permalink": format!("https://example.com/view/{key}#comment-1"), "parent_issue_key": parent, "parent_title": "親の設定"}))
    }

    fn extracted(key: &str, items: &[Item]) -> Vec<Link> {
        let grouped = items.iter().filter(|it| crate::tasks::rules::task_key(it) == key).collect::<Vec<_>>();
        let mut rows = Vec::new();
        refresh(key, &mut rows, &grouped, items);
        rows
    }

    #[test]
    fn slack_and_plain_urls_trim_trailing_punctuation_and_update_duplicates() {
        let body = "<https://example.com/doc|共有の資料> https://example.com/plain。 https://example.com/a、 https://example.com/b) https://example.com/c） https://example.com/d」 https://example.com/e. http://example.com/f, <https://example.com/other>";
        assert_eq!(url_label("https://example.com/doc?query=1#section"), "example.com/doc");
        assert_eq!(text_links("[[資料>https://example.com/wiki]] **https://example.com/bold** \"https://example.com/quoted\"").iter().map(|l| l.url.as_str()).collect::<Vec<_>>(), vec!["https://example.com/wiki", "https://example.com/bold", "https://example.com/quoted"]);
        let rows = text_links(body);
        assert_eq!(rows.len(), 9);
        assert_eq!((&*rows[0].url, &*rows[0].label), ("https://example.com/doc", "共有の資料"));
        for (row, suffix) in rows[1..8].iter().zip(["plain", "a", "b", "c", "d", "e", "f"]) {
            assert!(row.url.ends_with(suffix), "{}", row.url);
            assert_eq!(row.label, format!("example.com/{suffix}"));
        }
        assert_eq!(url_label(&format!("https://example.com/{}", "あ".repeat(80))).chars().count(), 60);
        let mut merged = Vec::new();
        merge(&mut merged, rows, MAX_LINKS);
        merge(&mut merged, text_links("<https://example.com/doc|新しい資料>"), MAX_LINKS);
        assert_eq!(merged.len(), 9);
        assert_eq!(merged[0].label, "新しい資料");
    }

    #[test]
    fn issue_keys_use_known_prefixes_exclude_self_and_replace_view_path() {
        let task = with(issue("PROJ-1", ""), "text", json!("PROJ-1 PROJ-2 PROJ-99 UTF-8 SHA-256 OTHER-1 XPROJ-3 PROJ-2suffix PROJ-2-3"));
        let rows = extracted("backlog:PROJ-1", &[task, issue("PROJ-2", "")]);
        let issues: Vec<&Link> = rows.iter().filter(|l| l.kind == "issue").collect();
        assert_eq!(issues.len(), 2);
        assert_eq!((&*issues[0].url, &*issues[0].label), ("https://example.com/view/PROJ-2", "PROJ-2 設定"));
        assert_eq!((&*issues[1].url, &*issues[1].label), ("https://example.com/view/PROJ-99", "PROJ-99"));
        assert_eq!(extracted("backlog:PROJ-1", &[with(issue("PROJ-1", ""), "permalink", json!("https://example.com/invalid/PROJ-1"))]).len(), 1);
        let invalid = with(with(issue("PROJ-1", ""), "permalink", json!("https://example.com/invalid/PROJ-1")), "text", json!("PROJ-2"));
        assert!(!extracted("backlog:PROJ-1", &[invalid]).iter().any(|l| l.kind == "issue"));
    }

    #[test]
    fn automatic_links_are_capped_but_existing_urls_are_updated_and_retained() {
        let body = (0..40).map(|i| format!("https://example.com/{i}")).collect::<Vec<_>>().join(" ");
        let it = item(json!({"id": "slack:example:C1:1", "source": "slack", "text": body}));
        let mut rows = extracted("inbox:slack:example:C1:1", &[it]);
        assert_eq!(rows.len(), MAX_LINKS);
        let updated = item(json!({"id": "slack:example:C1:1", "source": "slack", "text": "https://example.com/40 <https://example.com/0|資料>"}));
        refresh("inbox:slack:example:C1:1", &mut rows, &[&updated], &[updated.clone()]);
        assert_eq!(rows.len(), MAX_LINKS);
        assert_eq!(rows[0].label, "資料");
        let many = (40..80).map(|i| format!("https://example.com/{i}")).collect::<Vec<_>>().join(" ");
        let late_update = with(updated.clone(), "text", json!(format!("{many} <https://example.com/0|更新した資料>")));
        refresh("inbox:slack:example:C1:1", &mut rows, &[&late_update], &[late_update.clone()]);
        assert_eq!(rows[0].label, "更新した資料");
        assert!(!rows.iter().any(|l| l.url.ends_with("/40")));
        let before = rows.clone();
        refresh("inbox:slack:example:C1:1", &mut rows, &[], &[]);
        assert_eq!(rows, before);
    }

    #[test]
    fn parent_child_and_sibling_are_rebuilt_only_when_the_issue_is_present() {
        let task = issue("PROJ-1", "PROJ-10");
        let mut items = vec![task.clone(), issue("PROJ-2", "PROJ-1"), issue("PROJ-3", "PROJ-10")];
        let mut rows = extracted("backlog:PROJ-1", &items);
        assert_eq!(
            rows.iter().filter(|l| is_family(&l.kind)).map(|l| (&*l.kind, &*l.label)).collect::<Vec<_>>(),
            vec![("parent", "PROJ-10 親の設定"), ("child", "PROJ-2 設定"), ("sibling", "PROJ-3 設定")]
        );
        let before = rows.clone();
        refresh("backlog:PROJ-1", &mut rows, &[], &items[1..]);
        assert_eq!(rows, before);
        items[0] = issue("PROJ-1", "PROJ-20");
        items[1] = with(issue("PROJ-2", "PROJ-1"), "title", json!("新しい件名"));
        refresh("backlog:PROJ-1", &mut rows, &[&items[0]], &items);
        assert!(rows.iter().any(|l| l.kind == "parent" && l.url == "https://example.com/view/PROJ-20"));
        assert!(!rows.iter().any(|l| l.url == "https://example.com/view/PROJ-10" || l.kind == "sibling"));
        assert!(rows.iter().any(|l| l.kind == "child" && l.label == "PROJ-2 新しい件名"));
        items[0] = issue("PROJ-1", "");
        refresh("backlog:PROJ-1", &mut rows, &[&items[0]], &items);
        assert!(!rows.iter().any(|l| l.kind == "parent"));
    }

    #[test]
    fn issues_and_pull_requests_link_to_each_other_from_titles_and_bodies() {
        let pr = with(gh("own", 12, false, "1"), "title", json!("PROJ-1 設定を直す"));
        let pr_body = with(gh("assigned", 13, false, "1"), "text", json!("PROJ-1"));
        let items = [issue("PROJ-1", ""), pr, pr_body, with(gh("own", 14, false, "1"), "title", json!("PROJ-10"))];
        let rows = extracted("backlog:PROJ-1", &items);
        assert_eq!(rows.iter().filter(|l| l.kind == "pr").map(|l| l.label.as_str()).collect::<Vec<_>>(), vec!["owner/repo#12 PROJ-1 設定を直す", "owner/repo#13 検索の速度を直す"]);
        for number in [12, 13] {
            assert!(extracted(&format!("github:owner/repo#{number}"), &items).iter().any(|l| l.kind == "issue" && l.url == "https://example.com/view/PROJ-1"));
        }
    }

    #[test]
    fn sources_are_named_by_issue_pr_or_conversation_and_urls_are_unique() {
        let chat = item(
            json!({"id": "slack:example:C1:1", "source": "slack", "group_name": "general", "channel_name": "other", "permalink": "https://example.com/post/1", "text": "https://example.com/doc", "latest_text": "<https://example.com/doc|資料>"}),
        );
        let rows = extracted("inbox:slack:example:C1:1", &[chat.clone(), chat.clone()]);
        assert_eq!(rows.len(), 2);
        assert_eq!((&*rows[0].label, &*rows[0].kind, &*rows[1].label), ("general", "source", "資料"));
        for (group, channel, expected) in [("", "general", "general"), ("", "", "元の投稿")] {
            let it = with(with(chat.clone(), "group_name", json!(group)), "channel_name", json!(channel));
            assert_eq!(extracted("inbox:slack:example:C1:1", &[it])[0].label, expected);
        }
        assert_eq!(extracted("backlog:PROJ-1", &[issue("PROJ-1", "")])[0].label, "PROJ-1");
        assert_eq!(extracted("github:owner/repo#12", &[gh("own", 12, false, "1")])[0].label, "owner/repo#12");
    }

    #[test]
    fn manual_file_reads_only_link_bullets_under_task_headings() {
        let book = parse(
            "- https://example.com/ignored\n## backlog:PROJ-1\n本文\n- 無関係\n- [資料](https://example.com/doc)\n- https://example.com/board。\n- [更新した資料](https://example.com/doc)\n### 他の見出し\n- リンクではない\n## github:owner/repo#12\n- http://example.com/pr\n",
        );
        assert_eq!(book.len(), 2);
        assert_eq!(book["backlog:PROJ-1"], vec![link("https://example.com/doc", "更新した資料", "manual"), link("https://example.com/board", "example.com/board", "manual")]);
        assert_eq!(book["github:owner/repo#12"][0].label, "example.com/pr");
        let root = crate::tasks::inbox::tests::temp_dir("links-file");
        assert!(load(&root.join("missing.md")).unwrap().is_empty());
        std::fs::write(root.join("links.md"), TEMPLATE).unwrap();
        assert_eq!(load(&root.join("links.md")).unwrap(), parse(TEMPLATE));
        assert!(load(&root).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
