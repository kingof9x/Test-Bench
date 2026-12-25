//! Linux CPU power from the energy counters in `/sys/class/powercap` (RAPL, on Intel and AMD).

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

use tracing::debug;

use super::{PowerGate, Whole, WholeSource};

/// The energy counters of all CPU packages.
pub(super) struct Rapl {
    packages: Vec<Package>,
    power: PowerGate,
}

struct Package {
    counter: PathBuf,
    max_uj: u64,
    previous: Option<(Instant, u64)>,
}

#[derive(Debug)]
pub(super) enum Unavailable {
    /// The counters are there, but only root may read them.
    NotAllowed,
    NotFound,
}

impl Rapl {
    /// `root` is `/sys/class/powercap`.
    pub fn open(root: &Path) -> Result<Self, Unavailable> {
        // A package can be listed twice: through the CPU's registers and through "mmio".
        let mut found: BTreeMap<String, (bool, PathBuf)> = BTreeMap::new();
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            let folder = entry.path();
            let Ok(name) = fs::read_to_string(folder.join("name")) else {
                continue;
            };
            // Parts of a package (core, uncore, dram) and "psys" are not added on top.
            if !name.starts_with("package-") {
                continue;
            }
            let mmio = entry.file_name().to_string_lossy().contains("mmio");
            let candidate = (mmio, folder);
            found
                .entry(name.trim().to_owned())
                .and_modify(|known| *known = known.clone().min(candidate.clone()))
                .or_insert(candidate);
        }

        let mut denied = false;
        let mut packages = Vec::new();
        for (name, (_, folder)) in found {
            let counter = folder.join("energy_uj");
            match read_number(&counter) {
                Ok(_) => packages.push(Package {
                    counter,
                    max_uj: read_number(&folder.join("max_energy_range_uj")).unwrap_or(0),
                    previous: None,
                }),
                Err(error) => {
                    debug!(name, %error, "CPU energy counter not readable");
                    denied |= error.kind() == io::ErrorKind::PermissionDenied;
                }
            }
        }
        if !packages.is_empty() {
            Ok(Self {
                packages,
                power: PowerGate::default(),
            })
        } else if denied {
            Err(Unavailable::NotAllowed)
        } else {
            Err(Unavailable::NotFound)
        }
    }
}

impl WholeSource for Rapl {
    fn poll(&mut self, whole: &mut Whole) {
        let mut total = Some(0.0);
        for package in &mut self.packages {
            let reading = read_number(&package.counter)
                .ok()
                .map(|energy| (Instant::now(), energy));
            let watts = package.previous.zip(reading).and_then(|(old, new)| {
                let seconds = new.0.saturating_duration_since(old.0).as_secs_f64();
                watts(old.1, new.1, package.max_uj, seconds)
            });
            package.previous = reading;
            total = total.zip(watts).map(|(total, watts)| total + watts);
        }
        whole.cpu_watts = total.and_then(|watts| self.power.check(watts));
    }
}

/// The counter starts again from 0 after `max_uj`.
fn watts(old_uj: u64, new_uj: u64, max_uj: u64, seconds: f64) -> Option<f64> {
    let used = if new_uj >= old_uj {
        new_uj - old_uj
    } else {
        max_uj.checked_sub(old_uj)? + new_uj
    };
    (seconds > 0.0).then_some(used as f64 / 1e6 / seconds)
}

fn read_number(path: &Path) -> io::Result<u64> {
    fs::read_to_string(path)?
        .trim()
        .parse()
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_is_energy_over_time_even_when_the_counter_wraps() {
        assert_eq!(watts(1_000_000, 21_000_000, 100_000_000, 0.5), Some(40.0));
        assert_eq!(watts(95_000_000, 5_000_000, 100_000_000, 1.0), Some(10.0));
        // Went backwards without a known range, or no time passed.
        assert_eq!(watts(95_000_000, 5_000_000, 0, 1.0), None);
        assert_eq!(watts(1, 2, 100, 0.0), None);
    }

    fn domain(root: &Path, folder: &str, name: &str, energy: Option<&str>) -> PathBuf {
        let folder = root.join(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("name"), name).unwrap();
        fs::write(folder.join("max_energy_range_uj"), "262143328850\n").unwrap();
        if let Some(energy) = energy {
            fs::write(folder.join("energy_uj"), energy).unwrap();
        }
        folder.join("energy_uj")
    }

    #[test]
    fn each_package_counts_once_and_parts_do_not() {
        let root = tempfile::tempdir().unwrap();
        // Real folders are "intel-rapl:0" and so on, which Windows can't create.
        domain(root.path(), "intel-rapl-mmio.0", "package-0\n", Some("5\n"));
        let first = domain(root.path(), "intel-rapl.0", "package-0\n", Some("5\n"));
        domain(root.path(), "intel-rapl.0.0", "core\n", Some("5\n"));
        let second = domain(root.path(), "intel-rapl.1", "package-1\n", Some("5\n"));
        domain(root.path(), "intel-rapl.2", "psys\n", Some("5\n"));
        let rapl = Rapl::open(root.path()).ok().unwrap();
        let counters: Vec<&PathBuf> = rapl.packages.iter().map(|p| &p.counter).collect();
        assert_eq!(counters, [&first, &second]);
    }

    #[test]
    fn missing_counters_are_reported() {
        let root = tempfile::tempdir().unwrap();
        assert!(matches!(
            Rapl::open(root.path()),
            Err(Unavailable::NotFound)
        ));
        domain(root.path(), "intel-rapl.0", "package-0\n", None);
        assert!(matches!(
            Rapl::open(&root.path().join("missing")),
            Err(Unavailable::NotFound)
        ));
    }

    #[test]
    fn polling_gives_watts_from_the_second_look() {
        let root = tempfile::tempdir().unwrap();
        let counter = domain(root.path(), "intel-rapl.0", "package-0\n", Some("1000\n"));
        let mut rapl = Rapl::open(root.path()).ok().unwrap();
        let mut whole = Whole::default();
        rapl.poll(&mut whole);
        assert_eq!(whole.cpu_watts, None);
        fs::write(counter, "2000\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        rapl.poll(&mut whole);
        assert!(whole.cpu_watts.is_some_and(|watts| watts > 0.0));
    }
}
