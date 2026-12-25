//! What every report page shares: escaping, the page shell and small text helpers.

use tb_core::{Metric, Unit};

/// Appends formatted text to a String (which cannot fail).
macro_rules! put {
    ($out:expr, $($arg:tt)*) => {{
        use std::fmt::Write as _;
        let _ = write!($out, $($arg)*);
    }};
}
pub(crate) use put;

/// Makes any text safe inside HTML text and attributes.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Shortens from the middle: version numbers differ at the end, so both ends matter.
pub fn shorten(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let max = max.max(3);
    if chars.len() <= max {
        return s.to_string();
    }
    let tail = (max - 1) / 2;
    let head = max - 1 - tail;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{}…{}", start.trim_end(), end.trim_start())
}

pub fn runs_text(n: usize) -> String {
    format!("{n} run{}", if n == 1 { "" } else { "s" })
}

/// A spread in milliseconds is usually below 0.1, so it gets one more digit than the value.
pub fn sd_text(m: Metric, sd: f64) -> String {
    if m.unit() == Unit::Ms {
        format!("{sd:.2} ms")
    } else {
        m.format(sd)
    }
}

/// Wraps a page body. The policy line makes the browser refuse any network request.
pub fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\">\n\
         <title>{}</title>\n<style>\n{}</style>\n</head>\n<body>\n{body}\
         <footer>Made by TestIng-bench {} on {}.</footer>\n</body>\n</html>\n",
        esc(title),
        include_str!("page.css"),
        env!("CARGO_PKG_VERSION"),
        today(),
    )
}

pub fn today() -> String {
    chrono::Local::now().format("%-d %B %Y").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_escaped() {
        assert_eq!(esc(r#"<b a="1">&'"#), "&lt;b a=&quot;1&quot;&gt;&amp;&#39;");
    }

    #[test]
    fn long_names_keep_both_ends() {
        assert_eq!(shorten("GE-Proton9-20", 20), "GE-Proton9-20");
        let s = shorten("GE-Proton-experimental-2026-12-20", 12);
        assert!(s.starts_with("GE-Pro") && s.ends_with("12-20"), "{s}");
        assert_eq!(s.chars().count(), 12);
        assert_eq!(shorten("ééééééé", 4).chars().count(), 4);
    }
}
