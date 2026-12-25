//! Turning what people type into settings and back.

use std::collections::BTreeMap;

use tb_core::{LaunchSpec, Os};

/// Splits a line of arguments the way Windows programs do: spaces separate, double quotes group,
/// and `\"` is a literal quote.
pub fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current: Option<String> = None;
    let (mut quoted, mut slashes) = (false, 0);
    for c in text.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        if slashes > 0 {
            let keep = if c == '"' { slashes / 2 } else { slashes };
            current
                .get_or_insert_default()
                .extend(std::iter::repeat_n('\\', keep));
        }
        let literal_quote = c == '"' && slashes % 2 == 1;
        slashes = 0;
        if c == '"' && !literal_quote {
            quoted = !quoted;
            current.get_or_insert_default();
        } else if c.is_whitespace() && !quoted {
            args.extend(current.take());
        } else {
            current.get_or_insert_default().push(c);
        }
    }
    if slashes > 0 {
        current
            .get_or_insert_default()
            .extend(std::iter::repeat_n('\\', slashes));
    }
    args.extend(current);
    args
}

/// The reverse of [`split_args`].
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            let quote = arg.is_empty() || arg.contains(char::is_whitespace);
            let mut out = String::new();
            let mut slashes = 0;
            for c in arg.chars() {
                if c == '"' {
                    out.extend(std::iter::repeat_n('\\', slashes + 1));
                }
                slashes = if c == '\\' { slashes + 1 } else { 0 };
                out.push(c);
            }
            if quote {
                out.extend(std::iter::repeat_n('\\', slashes));
                format!("\"{out}\"")
            } else {
                out
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// "0-3, 8" to a bit mask. Empty means all cores.
pub fn parse_cores(text: &str) -> Result<Option<u64>, String> {
    let mut mask = 0_u64;
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (from, to) = part.split_once('-').unwrap_or((part, part));
        let number = |s: &str| {
            s.trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n < 64)
                .ok_or(format!(
                    "\"{part}\" is not a core number. Use numbers from 0 to 63, such as 0-7, 12"
                ))
        };
        let (from, to) = (number(from)?, number(to)?);
        if from > to {
            return Err(format!("\"{part}\" goes backwards"));
        }
        for core in from..=to {
            mask |= 1 << core;
        }
    }
    Ok((mask != 0).then_some(mask))
}

pub fn format_cores(mask: Option<u64>) -> String {
    let mask = mask.unwrap_or(0);
    let mut parts = Vec::new();
    let mut core = 0;
    while core < 64 {
        if mask >> core & 1 == 1 {
            let from = core;
            while core < 63 && mask >> (core + 1) & 1 == 1 {
                core += 1;
            }
            parts.push(if from == core {
                from.to_string()
            } else {
                format!("{from}-{core}")
            });
        }
        core += 1;
    }
    parts.join(", ")
}

/// Rows of an environment table to a map. An empty row is ignored.
pub fn env_map(rows: &[(String, String)]) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (name, value) in rows {
        let name = name.trim();
        if name.is_empty() {
            if value.trim().is_empty() {
                continue;
            }
            return Err(format!("The value \"{value}\" has no variable name"));
        }
        if name.contains('=') {
            return Err(format!("\"{name}\": a name cannot contain ="));
        }
        if map.insert(name.into(), value.clone()).is_some() {
            return Err(format!("{name} is listed twice"));
        }
    }
    Ok(map)
}

/// Which system a variant was written for, as far as its launch settings tell.
pub fn runs_on(launch: &LaunchSpec) -> &'static str {
    let path_of = |path: &str| {
        let drive = path.as_bytes().get(1) == Some(&b':');
        if drive || path.to_lowercase().ends_with(".exe") {
            "Win"
        } else if path.starts_with('/') {
            "Linux"
        } else {
            "Both"
        }
    };
    match launch {
        LaunchSpec::Exe { path, .. } => path_of(path),
        _ if !launch.runs_on(Os::Windows) => "Linux",
        _ => "Both",
    }
}

pub fn runs_here(launch: &LaunchSpec) -> bool {
    match runs_on(launch) {
        "Win" => cfg!(windows),
        "Linux" => cfg!(target_os = "linux"),
        _ => true,
    }
}

/// "02:41", or "1:02:41" from an hour up.
pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// "38 min", for estimates.
pub fn about(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s < 90.0 {
        format!("{:.0} s", s.max(1.0))
    } else if s < 5400.0 {
        format!("{:.0} min", s / 60.0)
    } else {
        format!("{:.1} h", s / 3600.0)
    }
}

pub use tb_report::version_key;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_survive_a_round_trip() {
        let cases: [&[&str]; 5] = [
            &["--bench", "scene one", ""],
            &[r"C:\my dir\", r"C:\dir\", r"\\server\share"],
            &[r#"say "hi" now"#, r#"a\"b"#],
            &["ünï", "x=1"],
            &[],
        ];
        for case in cases {
            let args: Vec<String> = case.iter().map(|s| s.to_string()).collect();
            assert_eq!(split_args(&join_args(&args)), args, "{}", join_args(&args));
        }
        assert_eq!(split_args(r#"  a  "b c"d "#), ["a", "b cd"]);
        assert_eq!(
            split_args(r"C:\x\y.txt --out D:\"),
            [r"C:\x\y.txt", "--out", r"D:\"]
        );
    }

    #[test]
    fn cores_survive_a_round_trip() {
        assert_eq!(parse_cores("0-3, 8"), Ok(Some(0b1_0000_1111)));
        assert_eq!(parse_cores("  "), Ok(None));
        assert_eq!(format_cores(Some(0b1_0000_1111)), "0-3, 8");
        assert_eq!(
            parse_cores(&format_cores(Some(u64::MAX))),
            Ok(Some(u64::MAX))
        );
        assert!(parse_cores("64").is_err() && parse_cores("5-2").is_err());
    }

    #[test]
    fn environment_rows_are_checked() {
        let row = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(env_map(&[row(" A ", "1"), row("", "")]).unwrap()["A"], "1");
        assert!(env_map(&[row("", "1")]).is_err());
        assert!(env_map(&[row("A", "1"), row("A", "2")]).is_err());
    }

    #[test]
    fn versions_sort_by_number() {
        let mut v = ["4.10", "4.9", "4.9.1", "v5", "4.3.2"];
        v.sort_by_key(|v| version_key(v.trim_start_matches('v')));
        assert_eq!(v, ["4.3.2", "4.9", "4.9.1", "4.10", "v5"]);
    }

    #[test]
    fn times_read_naturally() {
        assert_eq!(clock(161.9), "02:41");
        assert_eq!(clock(3761.0), "1:02:41");
        assert_eq!(about(2280.0), "38 min");
        assert_eq!(about(45.0), "45 s");
    }
}
