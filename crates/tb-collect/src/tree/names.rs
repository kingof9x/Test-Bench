//! Finding the process someone means by a name such as `game` or `Game.exe`.

/// Linux cuts `/proc/<pid>/comm` at this many bytes.
const COMM_BYTES: usize = 15;

/// The last part of a Unix or Windows path. Wine shows Windows paths on Linux.
pub fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn without_exe(name: &str) -> &str {
    match name
        .len()
        .checked_sub(4)
        .and_then(|at| name.split_at_checked(at))
    {
        Some((stem, end)) if !stem.is_empty() && end.eq_ignore_ascii_case(".exe") => stem,
        _ => name,
    }
}

/// Whether `file` is the program someone asked for. Upper and lower case, a folder in front and
/// `.exe` at the end make no difference.
pub fn matches(wanted: &str, file: &str) -> bool {
    let wanted = without_exe(base_name(wanted.trim())).to_lowercase();
    !wanted.is_empty() && wanted == without_exe(base_name(file)).to_lowercase()
}

/// Whether a Linux process is the program someone asked for. `comm` is its short name, which a
/// program may also change, and `argv0` the first word of its command line.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn matches_linux(wanted: &str, comm: &str, argv0: &str) -> bool {
    if matches(wanted, argv0) || matches(wanted, comm) {
        return true;
    }
    // The name was cut, unless the command line has all of it and it is a different one.
    if comm.len() < COMM_BYTES || starts_with(base_name(argv0), comm) {
        return false;
    }
    let stem = without_exe(base_name(wanted.trim()));
    !stem.is_empty()
        && [stem.to_string(), format!("{stem}.exe")]
            .iter()
            .any(|name| name.len() > COMM_BYTES && starts_with(name, comm))
}

/// The best name to show for a Linux process.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn display_name(comm: &str, argv0: &str) -> String {
    let full = base_name(argv0);
    let name = if comm.len() >= COMM_BYTES && starts_with(full, comm) {
        full
    } else {
        comm
    };
    name.to_string()
}

fn starts_with(text: &str, start: &str) -> bool {
    text.as_bytes()
        .get(..start.len())
        .is_some_and(|part| part.eq_ignore_ascii_case(start.as_bytes()))
}

/// A process with the right name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub pid: u32,
    pub parent: u32,
    /// When it started, in the unit of the OS. Together with the PID this identifies a process,
    /// because PIDs are used again. Zero if we were not allowed to read it.
    pub start: u64,
}

/// The one that started last. A program that runs several processes under one name counts as its
/// first process, because the others are part of its tree.
pub fn newest(candidates: &[Candidate]) -> Option<Candidate> {
    let is_parent = |c: &Candidate| {
        let mut others = candidates.iter();
        others.any(|p| p.pid == c.parent && p.pid != c.pid && p.start <= c.start)
    };
    let tops = candidates.iter().filter(|c| !is_parent(c));
    tops.max_by_key(|c| (c.start, c.pid)).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_ignore_case_folder_and_exe() {
        assert!(matches("game", "Game.exe"));
        assert!(matches("GAME.EXE", "game"));
        assert!(matches(r"C:\Games\game.exe", "game.exe"));
        assert!(matches("game", r"Z:\home\me\game.exe"));
        assert!(!matches("game", "game2.exe"));
        assert!(!matches("", ""));
        assert!(!matches(" ", ".exe"));
        // Cutting four bytes off must not split a character.
        assert!(!matches("aé日", "x日"));
    }

    #[test]
    fn linux_names_may_be_cut_or_changed() {
        // Cut in the middle of the name, or in ".exe".
        assert!(matches_linux("averyverylongname", "averyverylongna", ""));
        assert!(matches_linux("thirteenchars", "thirteenchars.e", ""));
        assert!(matches_linux("ThirteenChars.exe", "thirteenchars.e", ""));
        // The command line shows it is another program with the same start.
        let other = r"C:\averyverylongname2.exe";
        assert!(!matches_linux(
            "averyverylongname1",
            "averyverylongna",
            other
        ));
        // Unreal Engine games rename their main thread.
        assert!(matches_linux("game.exe", "GameThread", r"Z:\x\Game.exe"));
        assert!(!matches_linux("game", "python3", "python3"));
        assert!(!matches_linux("short", "shortish", ""));
    }

    #[test]
    fn shows_the_full_name_when_it_was_cut() {
        assert_eq!(
            display_name("averyverylongna", "/usr/bin/averyverylongname"),
            "averyverylongname"
        );
        assert_eq!(display_name("sh", "/bin/dash"), "sh");
        assert_eq!(display_name("kworker/0:1", ""), "kworker/0:1");
    }

    #[test]
    fn picks_the_newest_program_not_its_child() {
        let c = |pid, parent, start| Candidate { pid, parent, start };
        assert_eq!(newest(&[c(5, 1, 10), c(3, 1, 20)]).unwrap().pid, 3);
        assert_eq!(
            newest(&[c(5, 1, 10), c(9, 5, 20), c(10, 9, 30)])
                .unwrap()
                .pid,
            5
        );
        // The parent's PID belongs to a newer process now, so it is no parent.
        assert_eq!(newest(&[c(5, 1, 30), c(9, 5, 20)]).unwrap().pid, 5);
        assert_eq!(newest(&[]), None);
    }
}
