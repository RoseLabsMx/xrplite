//! Best-effort process measurements, collected only by the status thread.
use std::fmt::Write;

#[derive(Default)]
pub struct Usage {
    pub(super) rss: Option<u64>,
    cpu_millicores: Option<u64>,
    read: Option<u64>,
    written: Option<u64>,
    memory_limit: Option<u64>,
    current: Option<u64>,
    peak: Option<u64>,
    inactive_file: Option<u64>,
    high: Option<u64>,
    oom_kill: Option<u64>,
    throttled: Option<u64>,
    cpu_limit: Option<u64>,
}
impl Usage {
    // Exclude reclaimable file pages. A large on-disk history can otherwise
    // make the container look full even when its working set is small.
    pub(super) fn pressure(&self) -> Option<&'static str> {
        let limit = self.memory_limit.unwrap_or(6 << 30).min(6 << 30);
        let used = self.rss.unwrap_or(0).max(
            self.current
                .unwrap_or(0)
                .saturating_sub(self.inactive_file.unwrap_or(0)),
        );
        if used > 0 && (used >= limit * 4 / 5 || limit.saturating_sub(used) < 768 << 20) {
            return Some("memory pressure");
        }
        let cores = self.cpu_limit.unwrap_or(2000).min(2000);
        if self
            .cpu_millicores
            .is_some_and(|cpu| cpu >= cores.max(1) * 85 / 100 && cpu > 0)
        {
            return Some("CPU pressure");
        }
        None
    }
    pub fn render(&self, out: &mut String) {
        for (name, value) in [
            ("process_resident_bytes", self.rss),
            ("process_cpu_millicores", self.cpu_millicores),
            ("process_read_bytes_total", self.read),
            ("process_write_bytes_total", self.written),
            ("cgroup_memory_limit_bytes", self.memory_limit),
            ("cgroup_memory_current_bytes", self.current),
            ("cgroup_memory_peak_bytes", self.peak),
            ("cgroup_inactive_file_bytes", self.inactive_file),
            ("cgroup_memory_high_total", self.high),
            ("cgroup_oom_kill_total", self.oom_kill),
            ("cgroup_cpu_throttled_us_total", self.throttled),
            ("cgroup_cpu_limit_millicores", self.cpu_limit),
        ] {
            if let Some(n) = value {
                let _ = writeln!(out, "xrplite_{name} {n}");
            }
        }
    }
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(n) = self.rss {
            parts.push(format!("{:.1} MiB resident", n as f64 / 1048576.));
        }
        if let Some(n) = self.cpu_millicores {
            parts.push(format!("{:.1}% CPU", n as f64 / 10.));
        }
        if let Some(n) = self.read {
            parts.push(format!("{n} bytes read"));
        }
        if let Some(n) = self.written {
            parts.push(format!("{n} bytes written"));
        }
        if let Some(n) = self.memory_limit {
            parts.push(format!("memory limit {n} bytes"));
        }
        if let Some(n) = self.cpu_limit {
            parts.push(format!("CPU limit {n} millicores"));
        }
        if parts.is_empty() {
            return "Process sample unavailable".into();
        }
        parts.join(", ")
    }
}

#[derive(Default)]
pub struct Sampler {
    #[cfg(target_os = "linux")]
    previous: Option<(std::time::Instant, u64)>,
}
#[cfg(not(target_os = "linux"))]
impl Sampler {
    pub fn sample(&mut self) -> Usage {
        let mut usage = Usage::default();
        if let Ok(output) = std::process::Command::new("/bin/ps")
            .env("LC_ALL", "C")
            .args([
                "-p",
                &std::process::id().to_string(),
                "-o",
                "rss=",
                "-o",
                "pcpu=",
            ])
            .output()
            && output.status.success()
            && let Ok(line) = std::str::from_utf8(&output.stdout)
        {
            let mut fields = line.split_whitespace();
            usage.rss = fields
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|n| n.checked_mul(1024));
            usage.cpu_millicores = fields
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v * 10.).round() as u64);
        }
        usage
    }
}

#[cfg(any(test, target_os = "linux"))]
mod linux {
    use super::Usage;
    use std::{io::Read, path::Path, time::Instant};

    fn read(path: impl AsRef<Path>) -> Option<String> {
        let mut s = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(16385)
            .read_to_string(&mut s)
            .ok()?;
        (s.len() <= 16384).then_some(s)
    }
    fn field(raw: &str, key: &str) -> Option<u64> {
        raw.lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }
    // comm can contain spaces and parentheses. Fields 14 and 15 are utime and stime.
    fn ticks(stat: &str) -> Option<u64> {
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
        fields
            .nth(11)?
            .parse::<u64>()
            .ok()?
            .checked_add(fields.next()?.parse().ok()?)
    }
    fn cpu(previous: (Instant, u64), current: (Instant, u64), hz: u64) -> Option<u64> {
        let ns = current.0.checked_duration_since(previous.0)?.as_nanos();
        let time = u128::from(current.1.checked_sub(previous.1)?) * 1_000_000_000_000;
        time.checked_div(ns.checked_mul(hz.into())?)?
            .try_into()
            .ok()
    }
    fn limits(usage: &mut Usage, root: &Path, groups: &str) {
        let Some(path) = groups.lines().find_map(|l| l.strip_prefix("0::/")) else {
            return;
        };
        if path.split('/').any(|c| matches!(c, "." | "..")) || path.starts_with('/') {
            return;
        }
        let dir = root.join(path);
        // Charge and pressure belong to this group, not to all siblings
        // under a possibly more restrictive ancestor.
        usage.current = read(dir.join("memory.current")).and_then(|s| s.trim().parse().ok());
        usage.peak = read(dir.join("memory.peak")).and_then(|s| s.trim().parse().ok());
        usage.inactive_file =
            read(dir.join("memory.stat")).and_then(|s| field(&s, "inactive_file "));
        if let Some(s) = read(dir.join("memory.events")) {
            usage.high = field(&s, "high ");
            usage.oom_kill = field(&s, "oom_kill ");
        }
        usage.throttled = read(dir.join("cpu.stat")).and_then(|s| field(&s, "throttled_usec "));
        // Include stricter ancestor limits in the visible cgroup v2 hierarchy.
        for base in dir.ancestors().take(16) {
            if let Some(n) =
                read(base.join("memory.max")).and_then(|s| s.trim().parse::<u64>().ok())
            {
                usage.memory_limit = Some(n.min(usage.memory_limit.unwrap_or(n)));
            }
            if let Some(s) = read(base.join("cpu.max")) {
                let mut it = s.split_whitespace();
                if let (Some(q), Some(p)) = (
                    it.next().and_then(|v| v.parse::<u64>().ok()),
                    it.next().and_then(|v| v.parse::<u64>().ok()),
                ) && let Some(n) = q.checked_mul(1000).and_then(|v| v.checked_div(p))
                {
                    usage.cpu_limit = Some(n.min(usage.cpu_limit.unwrap_or(n)));
                }
            }
            if base == root {
                break;
            }
        }
    }
    fn sample(proc: &Path, groups: &Path, previous: &mut Option<(Instant, u64)>, hz: u64) -> Usage {
        let mut usage = Usage::default();
        if let Some(s) = read(proc.join("status")) {
            usage.rss = field(&s, "VmRSS:").and_then(|n| n.checked_mul(1024));
        }
        if let Some(s) = read(proc.join("io")) {
            usage.read = field(&s, "read_bytes:");
            usage.written = field(&s, "write_bytes:");
        }
        if let Some(n) = read(proc.join("stat")).and_then(|s| ticks(&s)) {
            let current = (Instant::now(), n);
            if let Some(old) = previous.replace(current) {
                usage.cpu_millicores = cpu(old, current, hz);
            }
        }
        if let Some(s) = read(proc.join("cgroup")) {
            limits(&mut usage, groups, &s);
        }
        usage
    }
    #[cfg(target_os = "linux")]
    impl super::Sampler {
        pub fn sample(&mut self) -> Usage {
            sample(
                Path::new("/proc/self"),
                Path::new("/sys/fs/cgroup"),
                &mut self.previous,
                rustix::param::clock_ticks_per_second(),
            )
        }
    }

    #[test]
    fn proc_and_nested_cgroups() {
        use std::{fs, time::Duration};
        let paths = crate::support::Paths::new();
        let (proc, root) = (&paths.0, &paths.1);
        fs::create_dir_all(proc).unwrap();
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(
            proc.join("stat"),
            "7 (a ) b) R 1 2 3 4 5 6 7 8 9 10 150 25 0",
        )
        .unwrap();
        fs::write(proc.join("status"), "VmRSS:\t123 kB\n").unwrap();
        fs::write(
            proc.join("io"),
            "rchar: 80\nread_bytes: 17\nwrite_bytes: 32\n",
        )
        .unwrap();
        fs::write(proc.join("cgroup"), "0::/a\n").unwrap();
        fs::write(root.join("memory.max"), "1000").unwrap();
        fs::write(root.join("a/memory.max"), "max").unwrap();
        fs::write(root.join("cpu.max"), "200000 100000").unwrap();
        fs::write(root.join("a/cpu.max"), "50000 100000").unwrap();
        fs::write(root.join("memory.current"), "999").unwrap();
        fs::write(root.join("a/memory.current"), "750\n").unwrap();
        fs::write(root.join("a/memory.peak"), "888").unwrap();
        fs::write(root.join("a/memory.stat"), "anon 43\ninactive_file 312\n").unwrap();
        fs::write(root.join("a/memory.events"), "oom 6\nhigh 3\noom_kill 1\n").unwrap();
        fs::write(
            root.join("a/cpu.stat"),
            "nr_throttled 4\nthrottled_usec 55\n",
        )
        .unwrap();
        let mut previous = None;
        let u = sample(proc, root, &mut previous, 100);
        assert_eq!(
            (u.rss, u.read, u.written),
            (Some(125952), Some(17), Some(32))
        );
        assert_eq!((u.memory_limit, u.cpu_limit), (Some(1000), Some(500)));
        assert_eq!(
            (u.current, u.peak, u.inactive_file),
            (Some(750), Some(888), Some(312))
        );
        assert_eq!(
            (u.high, u.oom_kill, u.throttled),
            (Some(3), Some(1), Some(55))
        );
        let mut out = String::new();
        u.render(&mut out);
        assert!(out.contains("xrplite_cgroup_cpu_throttled_us_total 55\n"));
        assert!(u.cpu_millicores.is_none());
        let (at, n) = previous.unwrap();
        assert_eq!(n, 175);
        assert_eq!(
            cpu((at, n), (at + Duration::from_secs(2), 475), 100),
            Some(1500)
        );
        assert_eq!(cpu((at, n), (at, 175), 100), None);
        fs::write(proc.join("io"), "bad").unwrap();
        fs::write(proc.join("cgroup"), "0::/../a").unwrap();
        let u = sample(proc, root, &mut previous, 100);
        assert_eq!((u.read, u.memory_limit, u.cpu_limit), (None, None, None));
        assert!(u.rss.is_some());
        assert_eq!(
            (u.current, u.peak, u.high, u.oom_kill, u.throttled),
            (None, None, None, None, None)
        );
    }
}

#[test]
fn provider_pressure_keeps_workspace_headroom() {
    let mut usage = Usage::default();
    assert_eq!(usage.pressure(), None);
    usage.memory_limit = Some(5 << 30);
    usage.current = Some(5 << 30);
    usage.inactive_file = Some(4 << 30);
    assert_eq!(usage.pressure(), None);
    usage.rss = Some(4 << 30);
    assert_eq!(usage.pressure(), Some("memory pressure"));
    usage.rss = None;
    usage.cpu_limit = Some(1000);
    usage.cpu_millicores = Some(900);
    assert_eq!(usage.pressure(), Some("CPU pressure"));
    usage.cpu_millicores = Some(100);
    assert_eq!(usage.pressure(), None);
}
