use tb_collect::{
    checks::{Check, Level},
    platform::PlatformInfo,
};

const NOT_DETECTED: &str = "not detected";

pub fn render(version: &str, info: &PlatformInfo, checks: &[Check]) -> String {
    let or_missing = |value: &Option<String>| value.clone().unwrap_or(NOT_DETECTED.to_owned());

    let mut cpu = or_missing(&info.cpu);
    if let Some(count) = info.logical_cpus {
        cpu += &format!(" ({count} logical CPUs)");
    }

    let ram = info
        .ram_bytes
        .map(|bytes| format!("{:.0} GB", bytes as f64 / f64::from(1 << 30)));
    let mut rows = vec![
        ("Host", or_missing(&info.hostname)),
        ("OS", or_missing(&info.os)),
        ("Kernel", or_missing(&info.kernel)),
        ("CPU", cpu),
        ("RAM", or_missing(&ram)),
        ("Board", or_missing(&info.board)),
    ];
    rows.extend(info.gpus.iter().map(|gpu| ("GPU", gpu.clone())));
    match &info.gpu_note {
        Some(note) if info.gpus.is_empty() => {
            rows.push(("GPU", format!("{NOT_DETECTED}: {note}")));
        }
        Some(note) => rows.push(("", format!("Some GPUs may be missing: {note}"))),
        None if info.gpus.is_empty() => rows.push(("GPU", NOT_DETECTED.to_owned())),
        None => {}
    }

    rows.push(("Driver", or_missing(&info.gpu_driver)));
    rows.push((
        "ID",
        format!(
            "{} (the same on Windows and Linux)",
            info.fingerprint.short()
        ),
    ));

    let mut out = format!("TestIng-bench {version}\n\n");
    for (label, value) in rows {
        out += &format!("{label:<8}{value}\n");
    }
    if !checks.is_empty() {
        out += "\nChecks\n";
    }
    let width = checks.iter().map(|c| c.name.chars().count()).max();
    let width = width.unwrap_or(0);
    for check in checks {
        let level = match check.level {
            Level::Ok => "OK",
            Level::Warn => "WARN",
            Level::Bad => "MISSING",
        };
        out += &format!("{level:<8}{:<width$}  {}\n", check.name, check.detail);
        if let Some(fix) = &check.fix {
            out += &format!("{:<8}Fix: {fix}\n", "");
        }
    }
    out
}

/// GPU, power and temperature: what is read here, and what can't be.
pub fn render_sensors(sources: &[String], notes: &[String]) -> String {
    let mut out = "\nSensors\n".to_owned();
    for source in sources {
        out += &format!("OK      {source}\n");
    }
    for note in notes {
        out += &format!("NOTE    {note}\n");
    }
    if sources.is_empty() && notes.is_empty() {
        out += "NOTE    no GPU, power or temperature readings on this machine\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensors_are_listed_with_their_notes() {
        let text = render_sensors(&["CPU power: RAPL".into()], &["No GPU power".into()]);
        assert_eq!(
            text,
            "\nSensors\nOK      CPU power: RAPL\nNOTE    No GPU power\n"
        );
        assert!(render_sensors(&[], &[]).contains("no GPU, power"));
    }

    #[test]
    fn lists_every_gpu_and_check() {
        let info = PlatformInfo {
            os: Some("CachyOS".into()),
            kernel: Some("6.12.4-2-cachyos".into()),
            cpu: Some("AMD Ryzen 9 7950X".into()),
            logical_cpus: Some(32),
            gpus: vec!["GPU one".into(), "GPU two".into()],
            gpu_driver: Some("radv Mesa 25.3.1".into()),
            hostname: Some("workstation".into()),
            ram_bytes: Some(64 << 30),
            board: Some("Example B650".into()),
            ..PlatformInfo::default()
        };
        let checks = [
            Check {
                name: "Power".into(),
                level: Level::Ok,
                detail: "mains power".into(),
                fix: None,
            },
            Check {
                name: "MangoHud".into(),
                level: Level::Bad,
                detail: "not found".into(),
                fix: Some("Install it.".into()),
            },
        ];
        assert_eq!(
            render("1.2.3", &info, &checks),
            "TestIng-bench 1.2.3\n\n\
             Host    workstation\n\
             OS      CachyOS\n\
             Kernel  6.12.4-2-cachyos\n\
             CPU     AMD Ryzen 9 7950X (32 logical CPUs)\n\
             RAM     64 GB\n\
             Board   Example B650\n\
             GPU     GPU one\n\
             GPU     GPU two\n\
             Driver  radv Mesa 25.3.1\n\
             ID      unknown (the same on Windows and Linux)\n\
             \n\
             Checks\n\
             OK      Power     mains power\n\
             MISSING MangoHud  not found\n        Fix: Install it.\n"
        );
    }

    #[test]
    fn says_so_when_something_is_missing() {
        let info = PlatformInfo {
            gpu_note: Some("the driver crashed".into()),
            ..PlatformInfo::default()
        };
        let text = render("1.2.3", &info, &[]);
        assert_eq!(text.matches(NOT_DETECTED).count(), 8);
        assert!(text.contains("the driver crashed"));
        assert!(!text.contains("Checks"));
    }
}
