//! Taking personal names out of text that may end up in a public issue.

use std::{env, path::Path};

use regex::{Captures, Regex};

/// Too general to give anyone away, and replacing them would garble ordinary text.
const COMMON: [&str; 16] = [
    "admin",
    "administrator",
    "arch",
    "bazzite",
    "cachyos",
    "debian",
    "deck",
    "fedora",
    "linux",
    "localhost",
    "root",
    "steam",
    "steamdeck",
    "ubuntu",
    "user",
    "windows",
];

pub struct Redactor {
    rules: Vec<Rule>,
}

struct Rule {
    find: Regex,
    replacement: &'static str,
    /// Only where it is not part of a longer word.
    whole_word: bool,
}

impl Redactor {
    pub fn for_this_computer() -> Self {
        let home = env::home_dir();
        let var = |name| env::var(name).ok();
        let mut users: Vec<_> = ["USERNAME", "USER", "LOGNAME"].map(var).into();
        // The folder can have an older or shortened name.
        users.push(
            home.as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into()),
        );
        let mut hosts: Vec<_> = ["COMPUTERNAME", "USERDOMAIN", "HOSTNAME"].map(var).into();
        for file in ["/etc/hostname", "/proc/sys/kernel/hostname"] {
            hosts.push(std::fs::read_to_string(file).ok());
        }
        let users: Vec<String> = users.into_iter().flatten().collect();
        let hosts: Vec<String> = hosts.into_iter().flatten().collect();
        Self::new(home.as_deref(), &users, &hosts)
    }

    pub fn new(home: Option<&Path>, users: &[String], hosts: &[String]) -> Self {
        let mut rules = Vec::new();
        let mut add = |pattern: &str, replacement, whole_word| match Regex::new(pattern) {
            Ok(find) => rules.push(Rule {
                find,
                replacement,
                whole_word,
            }),
            Err(error) => tracing::warn!(%error, "cannot redact a name"),
        };

        // Written with either slash, one or two of them (JSON), and with or without a drive, which
        // Git Bash writes as /c and Wine as Z:.
        const DRIVE: &str = r"(?i)(?:\b[a-z]:|/[a-z]\b)?";
        const SLASH: &str = r"[\\/]{1,4}";
        if let Some(home) = home {
            let home = home.to_string_lossy();
            let parts: Vec<String> = home
                .split(['\\', '/'])
                .filter(|part| !part.is_empty() && !part.ends_with(':'))
                .map(regex::escape)
                .collect();
            if !parts.is_empty() {
                let path = parts.join(SLASH);
                add(&format!("{DRIVE}{SLASH}{path}"), "<home>", true);
            }
        }
        // Homes on the other system of a dual-boot, or of whoever made an imported session.
        add(
            &format!(r#"{DRIVE}{SLASH}(?:users|home){SLASH}[^\\/\s"'<>:|?*,;]+"#),
            "<home>",
            false,
        );

        let mut names: Vec<(String, &str)> = Vec::new();
        for (list, replacement) in [(users, "<user>"), (hosts, "<host>")] {
            for name in list {
                let name = name.trim();
                if name.chars().count() < 2 || COMMON.contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                names.push((name.into(), replacement));
                // Windows also has a short form of long names, common in temporary paths.
                let short: String = name
                    .chars()
                    .filter(|c| !" .".contains(*c))
                    .take(6)
                    .collect();
                if name.chars().count() > 8 || name.contains([' ', '.']) {
                    names.push((format!("{short}~1"), replacement));
                }
            }
        }
        // Longest first, in case one name contains another.
        names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        for (name, replacement) in &names {
            let whole_word = name.chars().count() < 5;
            add(
                &format!("(?i){}", regex::escape(name)),
                replacement,
                whole_word,
            );
        }
        Self { rules }
    }

    pub fn clean(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for rule in &self.rules {
            let cleaned = rule.find.replace_all(&text, |found: &Captures| {
                let found = found.get_match();
                let letter = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
                let inside_word = letter(text[found.end()..].chars().next())
                    || (letter(found.as_str().chars().next())
                        && letter(text[..found.start()].chars().next_back()));
                if rule.whole_word && inside_word {
                    found.as_str().to_owned()
                } else {
                    rule.replacement.to_owned()
                }
            });
            text = cleaned.into_owned();
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_names_are_replaced_in_every_spelling() {
        let redactor = Redactor::new(
            Some(Path::new(r"C:\Users\Sam Example")),
            &["Sam Example".into(), "samex".into()],
            &["SAM-TOWER".into(), "localhost".into()],
        );
        for (text, clean) in [
            (r"at C:\Users\Sam Example\x.exe", r"at <home>\x.exe"),
            (r#""C:\\Users\\sam example\\x""#, r#""<home>\\x""#),
            ("c:/users/sam example/x", "<home>/x"),
            ("/c/Users/Sam Example/x", "<home>/x"),
            (r"C:\Users\SAMEXA~1\Temp", r"<home>\Temp"),
            (r"D:\SAMEXA~1\Temp", r"D:\<user>\Temp"),
            ("PATH=/usr/bin:/home/other/bin", "PATH=/usr/bin:<home>/bin"),
            (r"Z:\home\other\game.exe", r"<home>\game.exe"),
            ("sam-tower: SAMEX logged in", "<host>: <user> logged in"),
            ("backup_samex2", "backup_<user>2"),
            ("localhost, sample", "localhost, sample"),
        ] {
            assert_eq!(redactor.clean(text), clean, "{text}");
        }
    }

    #[test]
    fn this_computer_is_recognised() {
        let Some(home) = env::home_dir() else { return };
        let text = format!("{}", home.join("file").display()).replace('\\', "/");
        let clean = Redactor::for_this_computer().clean(&text);
        assert!(clean == "<home>/file", "not replaced");
    }

    #[test]
    fn short_and_common_names_do_not_garble_the_rest() {
        let redactor = Redactor::new(
            Some(Path::new("/home/al")),
            &["al".into(), "steam".into()],
            &[],
        );
        assert_eq!(
            redactor.clean("al ran /home/al/normal.sh and /home/alice/x via Steam"),
            "<user> ran <home>/normal.sh and <home>/x via Steam"
        );
        // A home folder outside the usual place.
        let redactor = Redactor::new(Some(Path::new("/var/data/pat")), &[], &[]);
        assert_eq!(
            redactor.clean("/var/data/pat/x /var/data/patch"),
            "<home>/x /var/data/patch"
        );
    }
}
