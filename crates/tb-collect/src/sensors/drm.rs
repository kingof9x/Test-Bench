//! Linux GPU use per process, from what each graphics driver writes about an open GPU file in
//! `/proc/<pid>/fdinfo` (kernel documentation: "DRM client usage stats").

use std::{collections::HashMap, time::Instant};

use super::TreeUsage;

/// One program's connection to one GPU.
#[derive(Debug, Clone, Default, PartialEq)]
struct Client {
    driver: String,
    /// PCI address. Client numbers are only unique within a GPU driver.
    device: String,
    id: u64,
    engines: HashMap<String, Engine>,
    memory_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Engine {
    busy_ns: Option<u64>,
    cycles: Option<u64>,
    /// Runs all the time, for turning `cycles` into a share.
    total_cycles: Option<u64>,
    /// How many identical engines share these numbers; 0 means one.
    capacity: u32,
}

#[derive(Default)]
struct Region {
    resident: Option<u64>,
    /// The older name for `resident`.
    memory: Option<u64>,
    total: Option<u64>,
}

/// `None` if this isn't a GPU file or the driver doesn't report use.
fn parse_fdinfo(text: &str) -> Option<Client> {
    let mut client = Client::default();
    let mut id = None;
    let mut regions: HashMap<&str, Region> = HashMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let Some(key) = key.strip_prefix("drm-") else {
            continue;
        };
        if key == "driver" {
            client.driver = value.to_owned();
        } else if key == "pdev" {
            client.device = value.to_owned();
        } else if key == "client-id" {
            id = value.parse().ok();
        } else if let Some(name) = key.strip_prefix("engine-capacity-") {
            engine(&mut client, name).capacity = value.parse().unwrap_or(0);
        } else if let Some(name) = key.strip_prefix("engine-") {
            engine(&mut client, name).busy_ns = first_number(value);
        } else if let Some(name) = key.strip_prefix("total-cycles-") {
            engine(&mut client, name).total_cycles = first_number(value);
        } else if let Some(name) = key.strip_prefix("cycles-") {
            engine(&mut client, name).cycles = first_number(value);
        } else if let Some(name) = key.strip_prefix("resident-") {
            regions.entry(name).or_default().resident = bytes(value);
        } else if let Some(name) = key.strip_prefix("memory-") {
            regions.entry(name).or_default().memory = bytes(value);
        } else if let Some(name) = key.strip_prefix("total-") {
            regions.entry(name).or_default().total = bytes(value);
        }
    }
    client.id = id?;
    client.memory_bytes = regions
        .iter()
        .filter(|(name, _)| gpu_can_use(&client.driver, name))
        .filter_map(|(_, region)| region.resident.or(region.memory).or(region.total))
        .sum();
    Some(client)
}

fn engine<'a>(client: &'a mut Client, name: &str) -> &'a mut Engine {
    client.engines.entry(name.to_owned()).or_default()
}

fn first_number(value: &str) -> Option<u64> {
    value.split_whitespace().next()?.parse().ok()
}

fn bytes(value: &str) -> Option<u64> {
    let mut words = value.split_whitespace();
    let number: u64 = words.next()?.parse().ok()?;
    let unit = match words.next() {
        None => 1,
        Some("KiB") => 1 << 10,
        Some("MiB") => 1 << 20,
        Some(_) => return None,
    };
    number.checked_mul(unit)
}

/// Leaves out data that was moved away from the GPU ("cpu" on AMD, "system" on Intel's newer
/// driver) and tiny special areas such as doorbells.
fn gpu_can_use(driver: &str, region: &str) -> bool {
    ["vram", "gtt", "local", "stolen"]
        .iter()
        .any(|name| region.starts_with(name))
        || (driver == "i915" && region.starts_with("system"))
}

/// By GPU and client number.
type Clients = HashMap<(String, u64), Client>;

/// Compares each look with the one before.
#[derive(Default)]
struct Tracker {
    previous: Option<(Instant, Clients)>,
}

impl Tracker {
    /// `clients` may hold the same one several times: programs share and copy GPU files.
    fn update(&mut self, at: Instant, clients: impl Iterator<Item = Client>) -> TreeUsage {
        let now: Clients = clients
            .map(|client| ((client.device.clone(), client.id), client))
            .collect();
        let busy_pct = self.previous.as_ref().map(|(before, old)| {
            let elapsed_ns = at.saturating_duration_since(*before).as_nanos() as f64;
            let mut engines: HashMap<(&str, &str), f64> = HashMap::new();
            for (key, client) in &now {
                let Some(old) = old.get(key) else { continue };
                for (name, engine) in &client.engines {
                    if let Some(old) = old.engines.get(name) {
                        *engines.entry((&client.device, name)).or_default() +=
                            busy_share(old, engine, elapsed_ns);
                    }
                }
            }
            (engines.into_values().fold(0.0, f64::max) * 100.0).clamp(0.0, 100.0)
        });
        let memory = now.values().map(|client| client.memory_bytes).sum();
        self.previous = Some((at, now));
        TreeUsage {
            busy_pct,
            memory_bytes: Some(memory),
        }
    }
}

/// 0 to 1: how much of the time between two looks the engine worked for this client.
fn busy_share(old: &Engine, new: &Engine, elapsed_ns: f64) -> f64 {
    let (busy, span) = if let (Some(old), Some(new)) = (old.busy_ns, new.busy_ns) {
        (new.saturating_sub(old) as f64, elapsed_ns)
    } else if let (Some(old_cycles), Some(cycles), Some(old_total), Some(total)) =
        (old.cycles, new.cycles, old.total_cycles, new.total_cycles)
    {
        (
            cycles.saturating_sub(old_cycles) as f64,
            total.saturating_sub(old_total) as f64,
        )
    } else {
        return 0.0;
    };
    if span > 0.0 {
        busy / span / f64::from(new.capacity.max(1))
    } else {
        0.0
    }
}

#[cfg(target_os = "linux")]
pub(super) use os::DrmClients;

#[cfg(target_os = "linux")]
mod os {
    use std::{fs, path::PathBuf};

    use tracing::warn;

    use super::super::TreeSource;
    use super::*;

    /// Looks between two searches of a process for newly opened GPU files. Reading the few known
    /// ones is cheap, but a game can have hundreds of open files to go through.
    const RESCAN_EVERY: u32 = 4;

    /// The GPU files of a process tree.
    #[derive(Default)]
    pub struct DrmClients {
        tracker: Tracker,
        files: HashMap<u32, GpuFiles>,
        warned: bool,
    }

    struct GpuFiles {
        fdinfo: Vec<PathBuf>,
        looks: u32,
    }

    impl TreeSource for DrmClients {
        fn poll(&mut self, pids: &[u32]) -> TreeUsage {
            self.files.retain(|pid, _| pids.contains(pid));
            let mut any_file = false;
            let mut clients = Vec::new();
            for &pid in pids {
                let files = self.files.entry(pid).or_insert(GpuFiles {
                    fdinfo: Vec::new(),
                    looks: 0,
                });
                if files.looks.is_multiple_of(RESCAN_EVERY) {
                    files.fdinfo = gpu_files(pid);
                }
                files.looks += 1;
                for path in &files.fdinfo {
                    if let Ok(text) = fs::read_to_string(path) {
                        any_file = true;
                        clients.extend(parse_fdinfo(&text));
                    }
                }
            }
            if any_file && clients.is_empty() {
                if !self.warned {
                    warn!("GPU files are open but the kernel says nothing about their use");
                    self.warned = true;
                }
                return TreeUsage::default();
            }
            self.tracker.update(Instant::now(), clients.into_iter())
        }

        fn reset(&mut self) {
            self.tracker = Tracker::default();
            self.files.clear();
        }
    }

    fn gpu_files(pid: u32) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| {
                fs::read_link(entry.path()).is_ok_and(|target| target.starts_with("/dev/dri"))
            })
            .map(|entry| PathBuf::from(format!("/proc/{pid}/fdinfo")).join(entry.file_name()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const AMDGPU: &str = "pos:\t0\nflags:\t02100002\nmnt_id:\t27\nino:\t1032\n\
        drm-driver:\tamdgpu\ndrm-client-id:\t48\ndrm-pdev:\t0000:03:00.0\npasid:\t32771\n\
        drm-total-cpu:\t512 KiB\ndrm-shared-cpu:\t0\ndrm-resident-cpu:\t512 KiB\n\
        drm-total-gtt:\t4096 KiB\ndrm-shared-gtt:\t0\ndrm-resident-gtt:\t2048 KiB\n\
        drm-total-vram:\t300 MiB\ndrm-shared-vram:\t16 MiB\ndrm-resident-vram:\t256 MiB\n\
        drm-memory-vram:\t262144 KiB\ndrm-memory-gtt:\t2048 KiB\ndrm-memory-cpu:\t512 KiB\n\
        drm-total-doorbell:\t4 KiB\n\
        drm-engine-gfx:\t1000000000 ns\ndrm-engine-compute:\t50000000 ns\n";

    const AMDGPU_OLD: &str = "drm-driver:\tamdgpu\ndrm-pdev:\t0000:03:00.0\ndrm-client-id:\t7\n\
        drm-memory-vram:\t1024 KiB\ndrm-memory-gtt:\t512 KiB\ndrm-memory-cpu:\t64 KiB\n\
        drm-engine-gfx:\t5 ns\n";

    const I915: &str = "drm-driver:\ti915\ndrm-client-id:\t12\ndrm-pdev:\t0000:00:02.0\n\
        drm-total-system0:\t120 MiB\ndrm-shared-system0:\t0\ndrm-resident-system0:\t100 MiB\n\
        drm-total-stolen-system0:\t0\ndrm-resident-stolen-system0:\t0\n\
        drm-engine-render:\t2000000000 ns\ndrm-engine-video:\t800000000 ns\n\
        drm-engine-capacity-video:\t2\n";

    const XE: &str = "drm-driver:\txe\ndrm-client-id:\t3\ndrm-pdev:\t0000:00:02.0\n\
        drm-total-system:\t0\ndrm-resident-system:\t9 MiB\n\
        drm-total-gtt:\t200 MiB\ndrm-resident-gtt:\t192 MiB\n\
        drm-total-vram0:\t64 MiB\ndrm-resident-vram0:\t64 MiB\n\
        drm-cycles-rcs:\t28257900\ndrm-total-cycles-rcs:\t7655183225\n\
        drm-cycles-ccs:\t0\ndrm-total-cycles-ccs:\t7655183225\ndrm-engine-capacity-ccs:\t4\n";

    const MIB: u64 = 1 << 20;

    fn after(text: &str, change: &[(&str, &str)]) -> Client {
        let text = change.iter().fold(text.to_owned(), |text, (from, to)| {
            assert!(text.contains(from), "{from}");
            text.replace(from, to)
        });
        parse_fdinfo(&text).unwrap()
    }

    #[test]
    fn memory_counts_what_the_gpu_can_use_once() {
        assert_eq!(parse_fdinfo(AMDGPU).unwrap().memory_bytes, 258 * MIB);
        assert_eq!(parse_fdinfo(AMDGPU_OLD).unwrap().memory_bytes, 1536 << 10);
        assert_eq!(parse_fdinfo(I915).unwrap().memory_bytes, 100 * MIB);
        assert_eq!(parse_fdinfo(XE).unwrap().memory_bytes, 256 * MIB);
    }

    #[test]
    fn other_files_are_not_gpu_clients() {
        assert_eq!(parse_fdinfo("pos:\t0\nflags:\t02\nmnt_id:\t15\n"), None);
        assert_eq!(parse_fdinfo(""), None);
        // A driver that doesn't report use, such as NVIDIA's.
        assert_eq!(parse_fdinfo("drm-driver:\tnvidia-drm\n"), None);
    }

    #[test]
    fn busy_time_becomes_a_share_of_the_time_that_passed() {
        let start = Instant::now();
        let mut tracker = Tracker::default();
        let first = tracker.update(start, [parse_fdinfo(AMDGPU).unwrap()].into_iter());
        assert_eq!(first.busy_pct, None);

        // The same client seen through two files, and a second client on the same engine.
        let client = after(AMDGPU, &[("1000000000 ns", "1200000000 ns")]);
        let usage = tracker.update(
            start + Duration::from_millis(500),
            [client.clone(), client].into_iter(),
        );
        assert_eq!(usage.busy_pct, Some(40.0));
        assert_eq!(usage.memory_bytes, Some(258 * MIB));
    }

    #[test]
    fn clients_add_up_but_a_new_one_waits_for_its_second_look() {
        let start = Instant::now();
        let mut tracker = Tracker::default();
        let other = |ns: &str| {
            after(
                AMDGPU,
                &[("client-id:\t48", "client-id:\t49"), ("1000000000 ns", ns)],
            )
        };
        let main = |ns: &str| after(AMDGPU, &[("1000000000 ns", ns)]);
        let at = |half_seconds: u64| start + Duration::from_millis(500 * half_seconds);
        tracker.update(at(0), [main("0 ns")].into_iter());
        let usage = tracker.update(
            at(1),
            [main("100000000 ns"), other("900000000 ns")].into_iter(),
        );
        assert_eq!(usage.busy_pct, Some(20.0));
        let usage = tracker.update(
            at(2),
            [main("200000000 ns"), other("1000000000 ns")].into_iter(),
        );
        assert_eq!(usage.busy_pct, Some(40.0));
    }

    #[test]
    fn capacity_and_cycles_are_respected() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let mut tracker = Tracker::default();
        tracker.update(start, [parse_fdinfo(I915).unwrap()].into_iter());
        // Two video engines, busy 1.2 s in total during 1 s: 60%. Render: 50%.
        let client = after(
            I915,
            &[
                ("2000000000 ns", "2500000000 ns"),
                ("800000000 ns", "2000000000 ns"),
            ],
        );
        assert_eq!(
            tracker.update(later, [client].into_iter()).busy_pct,
            Some(60.0)
        );

        let mut tracker = Tracker::default();
        tracker.update(start, [parse_fdinfo(XE).unwrap()].into_iter());
        let client = after(
            XE,
            &[("\t28257900", "\t28258150"), ("7655183225", "7655184225")],
        );
        assert_eq!(
            tracker.update(later, [client].into_iter()).busy_pct,
            Some(25.0)
        );
    }

    #[test]
    fn a_tree_without_gpu_files_uses_nothing() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        tracker.update(start, std::iter::empty());
        let usage = tracker.update(start + Duration::from_secs(1), std::iter::empty());
        assert_eq!(usage.busy_pct, Some(0.0));
        assert_eq!(usage.memory_bytes, Some(0));
    }
}
