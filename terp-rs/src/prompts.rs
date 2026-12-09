// AI への指示文（system prompt）の差し替え。~/.config/terp/prompts/<名前>.md があれば組み込みの文の代わりに使う。
// 呼ぶたびに読むため、ファイルを保存すれば再起動せずに次の呼び出しから効く。監視の仕組みを持たないのは、呼び出しが数分に1回と少ないため。
use std::path::{Path, PathBuf};

/// 差し替えられる指示文の名前と、組み込みの文
pub fn builtins() -> Vec<(&'static str, &'static str)> {
    vec![
        ("task-judge", crate::tasks::judge::SYSTEM_PROMPT),
        ("tab-name", crate::assist::TAB_NAME_PROMPT),
        ("commit-message", crate::assist::COMMIT_MESSAGE_PROMPT),
        ("theme", crate::themegen::THEME_PROMPT),
        ("self-edit", crate::selfedit::SELF_EDIT_PROMPT),
        ("work-start-form", crate::workstart::START_FORM_PROMPT),
        ("work-start-prompt", crate::workstart::START_PROMPT_PROMPT),
        ("work-link-form", crate::workstart::LINK_FORM_PROMPT),
        ("work-repos", crate::workrepos::GUESS_PROMPT),
    ]
}

pub fn dir() -> PathBuf {
    crate::config::config_dir().join("prompts")
}

/// 指示文を返す。差し替えのファイルが無い・空・読めないときは、組み込みの文を使う。
pub fn system(name: &str, builtin: &str) -> String {
    system_in(&dir(), name, builtin)
}

pub fn system_in(dir: &Path, name: &str, builtin: &str) -> String {
    match std::fs::read_to_string(dir.join(format!("{name}.md"))) {
        Ok(text) if !text.trim().is_empty() => text.trim().to_string(),
        _ => builtin.to_string(),
    }
}

/// 組み込みの文を <名前>.builtin.md に書き出す。差し替えを書くときの元にする。起動のたびに今の版で書き直す。
pub fn write_builtins() {
    write_builtins_in(&dir());
}

fn write_builtins_in(dir: &Path) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    for (name, text) in builtins() {
        let path = dir.join(format!("{name}.builtin.md"));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            let _ = std::fs::write(path, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_file_replaces_the_builtin_and_empty_file_falls_back() {
        let dir = crate::tasks::inbox::tests::temp_dir("prompts");
        assert_eq!(system_in(&dir, "task-judge", "組み込み"), "組み込み");
        std::fs::write(dir.join("task-judge.md"), "\n差し替えた指示\n").unwrap();
        assert_eq!(system_in(&dir, "task-judge", "組み込み"), "差し替えた指示");
        std::fs::write(dir.join("task-judge.md"), "  \n").unwrap();
        assert_eq!(system_in(&dir, "task-judge", "組み込み"), "組み込み");
        write_builtins_in(&dir);
        let names: Vec<&str> = builtins().iter().map(|(n, _)| *n).collect();
        for name in &names {
            assert!(dir.join(format!("{name}.builtin.md")).exists());
        }
        // 書き出した元の文は、差し替えとしては読まない
        assert_eq!(system_in(&dir, "theme", "組み込み"), "組み込み");
    }
}
