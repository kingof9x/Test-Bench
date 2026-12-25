//! Valve's text format for Steam's settings: `"key" "value"` and `"key" { ... }`.

use std::{iter::Peekable, str::Chars};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Vdf(Vec<(String, Value)>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    Text(String),
    Map(Vdf),
}

enum Token {
    Text(String),
    Open,
    Close,
}

impl Vdf {
    /// Never fails: a damaged file gives whatever could be read before the damage.
    pub fn parse(text: &str) -> Self {
        Self::entries(&mut text.chars().peekable(), 0)
    }

    fn entries(chars: &mut Peekable<Chars>, depth: usize) -> Self {
        let mut entries = Vec::new();
        while let Some(Token::Text(key)) = token(chars) {
            let value = match token(chars) {
                Some(Token::Text(text)) => Value::Text(text),
                Some(Token::Open) if depth < 64 => Value::Map(Self::entries(chars, depth + 1)),
                _ => break,
            };
            entries.push((key, value));
        }
        Self(entries)
    }

    /// Steam does not care about upper and lower case in keys.
    fn get(&self, key: &str) -> Option<&Value> {
        let entry = self.0.iter().find(|(k, _)| k.eq_ignore_ascii_case(key));
        entry.map(|(_, value)| value)
    }

    pub fn map(&self, key: &str) -> Option<&Vdf> {
        match self.get(key)? {
            Value::Map(map) => Some(map),
            Value::Text(_) => None,
        }
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::Text(text) => Some(text),
            Value::Map(_) => None,
        }
    }

    pub fn number(&self, key: &str) -> Option<u64> {
        self.text(key)?.parse().ok()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.0.iter().map(|(key, value)| (key.as_str(), value))
    }
}

fn token(chars: &mut Peekable<Chars>) -> Option<Token> {
    loop {
        match chars.next()? {
            c if c.is_whitespace() => {}
            '/' if chars.peek() == Some(&'/') => {
                chars.find(|&c| c == '\n');
            }
            '{' => return Some(Token::Open),
            '}' => return Some(Token::Close),
            '"' => {
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        '"' => return Some(Token::Text(text)),
                        '\\' => match chars.next()? {
                            'n' => text.push('\n'),
                            't' => text.push('\t'),
                            c => text.push(c),
                        },
                        c => text.push(c),
                    }
                }
            }
            c => {
                let mut text = String::from(c);
                while let Some(c) =
                    chars.next_if(|c| !c.is_whitespace() && !matches!(c, '{' | '}' | '"'))
                {
                    text.push(c);
                }
                return Some(Token::Text(text));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_values_escapes_and_comments() {
        let vdf = Vdf::parse(
            "// comment\n\"Root\"\n{\n\t\"Path\"\t\t\"D:\\\\Games\\\\Steam\"\n\tplain 42\n\
             \t\"Inner\" { \"a\" \"say \\\"hi\\\"\" }\n}\n",
        );
        let root = vdf.map("root").unwrap();
        assert_eq!(root.text("path"), Some(r"D:\Games\Steam"));
        assert_eq!(root.number("plain"), Some(42));
        assert_eq!(root.map("Inner").unwrap().text("a"), Some("say \"hi\""));
        assert_eq!(root.text("Inner"), None);
    }

    #[test]
    fn damaged_files_do_no_harm() {
        let vdf = Vdf::parse("\"a\" \"1\" \"b\" { \"c\" \"2\" \"d");
        assert_eq!(vdf.text("a"), Some("1"));
        assert_eq!(vdf.map("b").unwrap().text("c"), Some("2"));
        assert_eq!(Vdf::parse(&"\"x\"{".repeat(100_000)).iter().count(), 1);
        assert_eq!(Vdf::parse("}"), Vdf::default());
    }
}
