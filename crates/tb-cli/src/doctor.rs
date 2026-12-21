use tb_collect::platform::PlatformInfo;

const NOT_DETECTED: &str = "not detected";

pub fn render(version: &str, info: &PlatformInfo) -> String {
    let or_missing = |value: &Option<String>| value.clone().unwrap_or(NOT_DETECTED.to_owned());

    let mut cpu = or_missing(&info.cpu);
    if let Some(count) = info.logical_cpus {
        cpu += &format!(" ({count} logical CPUs)");
    }

    let mut rows = vec![
        ("OS", or_missing(&info.os)),
        ("Kernel", or_missing(&info.kernel)),
        ("CPU", cpu),
    ];
    if info.gpus.is_empty() {
        rows.push(("GPU", NOT_DETECTED.to_owned()));
    }
    rows.extend(info.gpus.iter().map(|gpu| ("GPU", gpu.clone())));

    let mut out = format!("TestIng-bench {version}\n\n");
    for (label, value) in rows {
        out += &format!("{label:<8}{value}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_gpu() {
        let info = PlatformInfo {
            os: Some("CachyOS".into()),
            kernel: Some("6.12.4-2-cachyos".into()),
            cpu: Some("AMD Ryzen 9 7950X".into()),
            logical_cpus: Some(32),
            gpus: vec!["GPU one".into(), "GPU two".into()],
        };
        assert_eq!(
            render("1.2.3", &info),
            "TestIng-bench 1.2.3\n\n\
             OS      CachyOS\n\
             Kernel  6.12.4-2-cachyos\n\
             CPU     AMD Ryzen 9 7950X (32 logical CPUs)\n\
             GPU     GPU one\n\
             GPU     GPU two\n"
        );
    }

    #[test]
    fn says_so_when_something_is_missing() {
        let info = PlatformInfo {
            os: None,
            kernel: None,
            cpu: None,
            logical_cpus: None,
            gpus: vec![],
        };
        assert_eq!(render("1.2.3", &info).matches(NOT_DETECTED).count(), 4);
    }
}
