//! Diagnostic only. No downloaded content can affect dispatch or admission.
use crate::*;
use log::{Level, Log};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

const URL: &str = "https://api.github.com/repos/XRPLF/xrpld/releases/latest";
const PERIOD: Duration = Duration::from_secs(6 * 3600);
/// Planning estimate, independent of voting and the actual flag ledger.
pub fn review_time_left(since: u32, at: u32) -> u64 {
    (u64::from(since) + 14 * 86400).saturating_sub(u64::from(at))
}

#[test]
fn countdown_is_from_the_majority_not_local_detection() {
    assert_eq!(review_time_left(42, 42 + 11 * 86400), 72 * 3600);
    assert_eq!(review_time_left(42, 42 + 15 * 86400), 0);
    assert_eq!(review_time_left(u32::MAX, u32::MAX), 14 * 86400);
}

const REVIEWED: Version = Version([3, 5, 0]);

#[derive(Clone, Copy, PartialOrd, Ord, PartialEq, Eq, Debug)]
struct Version([u16; 3]);
impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}
fn parse(raw: &[u8]) -> Result<Version> {
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: String,
        draft: bool,
        prerelease: bool,
    }
    let r: Release = serde_json::from_slice(raw)?;
    require(!r.draft && !r.prerelease, "unstable release")?;
    let mut parts = r
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&r.tag_name)
        .split('.');
    let mut numbers = [0; 3];
    for n in &mut numbers {
        let part = parts.next().ok_or("short version")?;
        *n = part.parse()?;
        require(part == n.to_string(), "noncanonical version")?;
    }
    require(parts.next().is_none(), "unexpected suffix")?;
    Ok(Version(numbers))
}
fn fetch() -> Result<Version> {
    let uri = URL.parse()?;
    let mut response = fallback::https(&uri)?
        .get(uri)
        .header("User-Agent", "XRPLite-release-monitor")
        .header("Accept", "application/vnd.github+json")
        .header("Accept-Encoding", "identity")
        .call()?;
    require(response.status() == 200, "release HTTP status")?;
    parse(
        &response
            .body_mut()
            .with_config()
            .limit(256 << 10)
            .read_to_vec()?,
    )
}

pub fn check() -> Result<()> {
    let version = fetch().map_err(|_| "xrpld release check unavailable")?;
    println!("Reviewed xrpld {REVIEWED}, latest stable {version}");
    require(
        version <= REVIEWED,
        "new xrpld release requires amendment review",
    )
}

#[derive(Default)]
pub struct Status {
    pub enabled: bool,
    latest: Option<Version>,
    checked: Option<Instant>,
    failed: bool,
    warned: Option<Instant>,
}
impl Status {
    fn update(&mut self, value: Option<Version>, at: Instant, log: Log) {
        if let Some(v) = value {
            let reminder = v > REVIEWED
                && self
                    .warned
                    .is_none_or(|t| at.saturating_duration_since(t) >= Duration::from_secs(86400));
            if self.latest != value || self.failed || reminder {
                if v > REVIEWED {
                    self.warned = Some(at);
                    log.event(Level::Warn, "Protocol", format_args!(
                        "New xrpld {v} exceeds reviewed {REVIEWED}. Review amendments and compatibility now (docs/amendments.md)"
                    ));
                } else {
                    log.event(
                        Level::Info,
                        "Protocol",
                        format_args!("Latest stable xrpld {v}, reviewed {REVIEWED}"),
                    );
                }
            }
            self.latest = value;
            self.checked = Some(at);
        } else if !self.failed {
            log.event(Level::Warn, "Protocol", format_args!(
                "xrpld release check unavailable. Check releases manually. Retrying in six hours"
            ));
        }
        self.failed = value.is_none();
    }
    pub fn render(&self, out: &mut String) -> Result<()> {
        use std::fmt::Write;
        writeln!(
            out,
            "xrplite_xrpld_check_enabled {}",
            u8::from(self.enabled)
        )?;
        writeln!(out, "xrplite_xrpld_check_failed {}", u8::from(self.failed))?;
        writeln!(
            out,
            "xrplite_xrpld_newer {}",
            u8::from(self.latest.is_some_and(|v| v > REVIEWED))
        )?;
        if let Some(at) = self.checked {
            writeln!(
                out,
                "xrplite_xrpld_check_age_seconds {}",
                at.elapsed().as_secs()
            )?;
        }
        Ok(())
    }
    pub fn info(&self) -> serde_json::Value {
        serde_json::json!({"enabled":self.enabled,"reviewed":REVIEWED.to_string(),
            "latest":self.latest.map(|v| v.to_string()),"failed":self.failed,
            "newer":self.latest.map(|v| v>REVIEWED),"age_seconds":self.checked.map(|t|t.elapsed().as_secs())})
    }
}
pub fn watch(status: Arc<Mutex<Status>>, stop: Arc<AtomicBool>, log: Log) {
    while !stop.load(Ordering::Acquire) {
        let result = fetch().ok();
        let at = Instant::now();
        if let Ok(mut state) = status.lock() {
            state.update(result, at, log);
        }
        while at.elapsed() < PERIOD && !stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}
#[test]
fn only_stable_tags_and_preserve_last_on_failure() {
    let tag = |s: &str| {
        parse(format!(r#"{{"tag_name":"{s}","draft":false,"prerelease":false}}"#).as_bytes())
    };
    assert_eq!(tag("3.5.0").unwrap(), REVIEWED);
    assert!(tag("v3.10.0").unwrap() > REVIEWED);
    for bad in [
        "+3.6.0",
        "3.06.0",
        "3.6.0-rc.1",
        "65536.1.0",
        "3.1",
        "3.5.0.0",
        "3.6.0\n",
    ] {
        assert!(tag(bad).is_err());
    }
    for raw in [
        r#"{"tag_name":"3.6.0","draft":true,"prerelease":false}"#,
        r#"{"tag_name":"3.6.0","draft":false,"prerelease":true}"#,
        r#"{"tag_name":"3.6.0","tag_name":"3.5.0","draft":false,"prerelease":false}"#,
    ] {
        assert!(parse(raw.as_bytes()).is_err());
    }
    let mut s = Status::default();
    let log = Log {
        level: Level::Fatal,
    };
    let at = Instant::now();
    s.update(tag("3.5.1").ok(), at, log);
    s.update(tag("3.5.1").ok(), at + PERIOD, log);
    assert_eq!(s.warned, Some(at));
    s.update(tag("3.5.1").ok(), at + PERIOD * 4, log);
    assert_eq!(s.warned, Some(at + PERIOD * 4));
    s.update(None, at + PERIOD * 5, log);
    assert!(s.failed && s.info()["newer"] == true && s.checked == Some(at + PERIOD * 4));
    s.update(Some(REVIEWED), at, log);
    assert!(!s.failed && s.info()["newer"] == false);
}
