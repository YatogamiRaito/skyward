//! The CPUs, run as the phone's own system runs them once it has started.
//! A recovery's init leaves them as the kernel starts them: every core at
//! its top frequency, and on Qualcomm phones none powered down while idle.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Where the kernel keeps the CPUs' frequency policies, one per cluster.
const CPUFREQ: &str = "/sys/devices/system/cpu/cpufreq";

/// The governors that set a cluster's frequency by its load, the one to
/// take first: Qualcomm's, which the phones' own boot scripts set, then the
/// kernel's own.
const GOVERNORS: [&str; 2] = ["walt", "schedutil"];

/// Qualcomm's CPU idle driver keeps idle cores from powering down until it
/// is told to let them, as the phones' own boot scripts tell it.
const SLEEP_DISABLED: &str = "/sys/devices/system/cpu/qcom_lpm/parameters/sleep_disabled";

/// Have each cluster's frequency follow its load, and let idle cores power
/// down where Qualcomm's idle driver keeps them up: what was done, for the
/// log.
pub fn run_as_system() -> Result<Vec<String>> {
    let policies = policies(Path::new(CPUFREQ))?;
    let mut done = Vec::new();
    for policy in &policies {
        let name = policy.file_name().expect("a policy has a name").to_string_lossy().into_owned();
        let available = fs::read_to_string(policy.join("scaling_available_governors")).with_context(|| format!("read {name}'s governors"))?;
        match governor(&available) {
            Some(g) => {
                fs::write(policy.join("scaling_governor"), g).with_context(|| format!("set {name}'s governor to {g}"))?;
                done.push(format!("{name} {g}"));
            }
            None => done.push(format!("{name} offers none of {GOVERNORS:?}, only {}", available.trim())),
        }
    }
    if Path::new(SLEEP_DISABLED).exists() {
        fs::write(SLEEP_DISABLED, "N").with_context(|| format!("write {SLEEP_DISABLED}"))?;
        done.push("idle cores power down".into());
    }
    Ok(done)
}

/// The governor to run a cluster with, of the ones `available` lists.
fn governor(available: &str) -> Option<&'static str> {
    GOVERNORS.into_iter().find(|g| available.split_whitespace().any(|a| a == *g))
}

/// The CPUs at full speed for heavy work, such as an install that waits on
/// the cable and the storage in turns: every cluster on the `performance`
/// governor, and no idle core powered down, as the recovery's init leaves
/// them. What each was before comes back when this is dropped, whatever
/// ends the work.
#[derive(Debug)]
pub struct Boost {
    /// Each cluster's governor file and the governor it had.
    governors: Vec<(PathBuf, String)>,
    /// Qualcomm's idle switch and what it said, where the phone has one.
    sleep: Option<(PathBuf, String)>,
    /// What was done, for the log.
    pub done: Vec<String>,
}

impl Boost {
    /// Boost the CPUs this phone has.
    pub fn start() -> Boost {
        Boost::start_in(Path::new(CPUFREQ), Path::new(SLEEP_DISABLED))
    }

    /// Boost the clusters under `cpufreq` and the idle switch at `sleep`.
    /// A cluster that cannot be boosted is left as it is and logged; the
    /// work goes on at whatever speed it gets.
    fn start_in(cpufreq: &Path, sleep: &Path) -> Boost {
        let mut boost = Boost { governors: Vec::new(), sleep: None, done: Vec::new() };
        let policies = match policies(cpufreq) {
            Ok(p) => p,
            Err(e) => {
                boost.done.push(format!("{e:#}"));
                Vec::new()
            }
        };
        for policy in policies {
            let name = policy.file_name().expect("a policy has a name").to_string_lossy().into_owned();
            let file = policy.join("scaling_governor");
            let was = match fs::read_to_string(&file) {
                Ok(was) => was.trim().to_string(),
                Err(e) => {
                    boost.done.push(format!("{name}: read its governor: {e}"));
                    continue;
                }
            };
            if was == "performance" {
                continue;
            }
            match fs::write(&file, "performance") {
                Ok(()) => {
                    boost.done.push(format!("{name} {was} -> performance"));
                    boost.governors.push((file, was));
                }
                Err(e) => boost.done.push(format!("{name}: set performance: {e}")),
            }
        }
        if let Ok(was) = fs::read_to_string(sleep) {
            let was = was.trim().to_string();
            if was != "Y" {
                match fs::write(sleep, "Y") {
                    Ok(()) => {
                        boost.done.push("idle cores kept up".into());
                        boost.sleep = Some((sleep.to_path_buf(), was));
                    }
                    Err(e) => boost.done.push(format!("keep idle cores up: {e}")),
                }
            }
        }
        boost
    }
}

impl Drop for Boost {
    fn drop(&mut self) {
        // Put back in the opposite order: idle first, then the clusters.
        if let Some((file, was)) = self.sleep.take() {
            let _ = fs::write(file, was);
        }
        for (file, was) in self.governors.drain(..).rev() {
            let _ = fs::write(file, was);
        }
    }
}

/// The frequency policies under `cpufreq`, one per cluster, in order.
fn policies(cpufreq: &Path) -> Result<Vec<PathBuf>> {
    let mut policies: Vec<_> = fs::read_dir(cpufreq)
        .with_context(|| format!("list {}", cpufreq.display()))?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()
        .with_context(|| format!("list {}", cpufreq.display()))?;
    policies.retain(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("policy")));
    policies.sort();
    Ok(policies)
}

/// The CPUs of every cluster but the slowest: where work that runs on one
/// core at a time is done soonest. Empty where there is only one cluster,
/// where they all run as fast, or where it cannot be told.
pub fn fast_cpus() -> Vec<usize> {
    fast_cpus_in(Path::new(CPUFREQ))
}

fn fast_cpus_in(cpufreq: &Path) -> Vec<usize> {
    let read = |p: &Path, file: &str| fs::read_to_string(p.join(file)).ok();
    let clusters: Option<Vec<(u64, Vec<usize>)>> = policies(cpufreq)
        .unwrap_or_default()
        .iter()
        .map(|p| {
            let top = read(p, "cpuinfo_max_freq")?.trim().parse().ok()?;
            let cpus = read(p, "related_cpus")?.split_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?;
            Some((top, cpus))
        })
        .collect();
    let Some(clusters) = clusters else { return Vec::new() };
    let Some(slowest) = clusters.iter().map(|&(top, _)| top).min() else { return Vec::new() };
    let mut fast: Vec<usize> = clusters.into_iter().filter(|&(top, _)| top > slowest).flat_map(|(_, cpus)| cpus).collect();
    fast.sort_unstable();
    fast
}

/// Each cluster's frequency now, in kHz, by its policy's name; a cluster
/// whose frequency cannot be read is left out.
pub fn frequencies() -> Vec<(String, u64)> {
    frequencies_in(Path::new(CPUFREQ))
}

fn frequencies_in(cpufreq: &Path) -> Vec<(String, u64)> {
    policies(cpufreq)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| {
            let khz = fs::read_to_string(p.join("scaling_cur_freq")).ok()?.trim().parse().ok()?;
            Some((p.file_name()?.to_string_lossy().into_owned(), khz))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cpufreq folder with `clusters`, each named and on a governor, and
    /// an idle switch saying `sleep`.
    fn phone(name: &str, clusters: &[(&str, &str)], sleep: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("skyward-cpu-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let cpufreq = root.join("cpufreq");
        for (policy, governor) in clusters {
            fs::create_dir_all(cpufreq.join(policy)).unwrap();
            fs::write(cpufreq.join(policy).join("scaling_governor"), format!("{governor}\n")).unwrap();
            fs::write(cpufreq.join(policy).join("scaling_cur_freq"), "1804800\n").unwrap();
        }
        fs::create_dir_all(cpufreq.join("ondemand")).unwrap();
        let sleep_file = root.join("sleep_disabled");
        fs::write(&sleep_file, format!("{sleep}\n")).unwrap();
        (cpufreq, sleep_file)
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap().trim().to_string()
    }

    #[test]
    fn the_fast_cpus_are_those_of_every_cluster_but_the_slowest() {
        let (cpufreq, _) = phone("fast", &[("policy0", "walt"), ("policy4", "walt"), ("policy7", "walt")], "N");
        for (policy, top, cpus) in [("policy0", "1804800", "0 1 2 3"), ("policy4", "2419200", "4 5 6"), ("policy7", "2841600", "7")] {
            fs::write(cpufreq.join(policy).join("cpuinfo_max_freq"), format!("{top}\n")).unwrap();
            fs::write(cpufreq.join(policy).join("related_cpus"), format!("{cpus}\n")).unwrap();
        }
        assert_eq!(fast_cpus_in(&cpufreq), vec![4, 5, 6, 7]);
        fs::write(cpufreq.join("policy4").join("cpuinfo_max_freq"), "1804800\n").unwrap();
        fs::write(cpufreq.join("policy7").join("cpuinfo_max_freq"), "1804800\n").unwrap();
        assert!(fast_cpus_in(&cpufreq).is_empty(), "all as fast: none to pick");
        fs::remove_file(cpufreq.join("policy7").join("related_cpus")).unwrap();
        assert!(fast_cpus_in(&cpufreq).is_empty(), "what cannot be read picks none");
        assert!(fast_cpus_in(&cpufreq.join("missing")).is_empty());
    }

    #[test]
    fn a_boost_runs_every_cluster_flat_out_and_puts_each_back_as_it_was() {
        let (cpufreq, sleep) = phone("boost", &[("policy0", "walt"), ("policy4", "schedutil"), ("policy7", "performance")], "N");
        let boost = Boost::start_in(&cpufreq, &sleep);
        for policy in ["policy0", "policy4", "policy7"] {
            assert_eq!(read(&cpufreq.join(policy).join("scaling_governor")), "performance", "{policy}");
        }
        assert_eq!(read(&sleep), "Y");
        assert_eq!(boost.done, vec!["policy0 walt -> performance", "policy4 schedutil -> performance", "idle cores kept up"]);
        drop(boost);
        assert_eq!(read(&cpufreq.join("policy0/scaling_governor")), "walt");
        assert_eq!(read(&cpufreq.join("policy4/scaling_governor")), "schedutil");
        assert_eq!(read(&cpufreq.join("policy7/scaling_governor")), "performance", "one already flat out is left so");
        assert_eq!(read(&sleep), "N");
        fs::remove_dir_all(cpufreq.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_phone_without_the_files_boosts_nothing_and_says_why() {
        let root = std::env::temp_dir().join(format!("skyward-cpu-none-{}", std::process::id()));
        let boost = Boost::start_in(&root.join("cpufreq"), &root.join("sleep_disabled"));
        assert!(boost.governors.is_empty() && boost.sleep.is_none());
        assert_eq!(boost.done.len(), 1);
        assert!(boost.done[0].starts_with("list "), "{:?}", boost.done);
    }

    #[test]
    fn frequencies_are_read_per_cluster() {
        let (cpufreq, _) = phone("freq", &[("policy0", "walt"), ("policy4", "walt")], "Y");
        assert_eq!(frequencies_in(&cpufreq), vec![("policy0".to_string(), 1_804_800), ("policy4".to_string(), 1_804_800)]);
        fs::remove_dir_all(cpufreq.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_cluster_runs_qualcomm_s_governor_where_it_has_it_and_the_kernel_s_otherwise() {
        assert_eq!(governor("walt conservative powersave performance schedutil \n"), Some("walt"));
        assert_eq!(governor("conservative ondemand userspace powersave performance schedutil"), Some("schedutil"));
        assert_eq!(governor("performance"), None);
        assert_eq!(governor("walty schedutilx"), None, "a name is matched whole");
    }
}
