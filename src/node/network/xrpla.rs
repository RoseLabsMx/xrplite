//! Operator-provisioned optional source. Never authorizes a ledger.
use crate::*;
use std::hash::{BuildHasher, RandomState};
use ureq::http::Uri;
pub(crate) struct Config {
    pub url: Uri,
    pub publisher: Option<[u8; 32]>,
    interval: Duration,
    bytes: u64,
}
impl Config {
    pub fn parse(
        mode: &str,
        url: &str,
        rate: u32,
        bytes: u64,
        key: Option<&str>,
        fallbacks: &[String],
    ) -> Result<Self> {
        require(
            (1..=15).contains(&rate) && (1..=128 << 20).contains(&bytes),
            "XRPLA budget",
        )?;
        let uri: Uri = url.parse().map_err(|_| "invalid XRPLA URL")?;
        let host = uri.host().ok_or("XRPLA host")?;
        require(
            url.len() <= 512
                && !url.contains(['@', '#', '?'])
                && !host.is_empty()
                && !host.ends_with('.')
                && uri.port_u16() != Some(0),
            "invalid XRPLA URL",
        )?;
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            require(peer::public(SocketAddr::new(ip, 443)), "public XRPLA only")?;
        }
        for other in fallbacks {
            let endpoint = fallback::endpoint(other)?;
            require(
                !host.eq_ignore_ascii_case(endpoint.host().unwrap_or("").trim_end_matches('.')),
                "duplicate history provider",
            )?;
        }
        let publisher = match (mode, key) {
            ("rpc", None) => {
                fallback::endpoint(url).map_err(|_| "invalid XRPLA RPC URL")?;
                None
            }
            ("rpc", Some(_)) => return Err("unexpected XRPLA publisher key".into()),
            ("archive", None) => return Err("missing XRPLA publisher key".into()),
            ("archive", Some(k)) => {
                require(
                    uri.scheme_str() == Some("https")
                        && uri.path().split('/').all(|p| {
                            p != "."
                                && p != ".."
                                && p.bytes().all(|x| {
                                    x.is_ascii_alphanumeric() || matches!(x, b'-' | b'_' | b'.')
                                })
                        }),
                    "invalid archive URL",
                )?;
                let key: [u8; 32] = input::decode(k)
                    .map_err(|_| "invalid XRPLA publisher key")?
                    .try_into()
                    .map_err(|_| "invalid XRPLA publisher key")?;
                require(key != [0; 32], "invalid XRPLA publisher key")?;
                Some(key)
            }
            _ => return Err("invalid XRPLA mode".into()),
        };
        Ok(Self {
            url: uri,
            publisher,
            interval: Duration::from_nanos(1_000_000_000u64.div_ceil(rate as u64)),
            bytes,
        })
    }
}

pub(crate) struct Budget {
    next: Instant,
    failures: u32,
    disabled: bool,
    jitter: RandomState,
}
impl Budget {
    pub fn new(t: Instant) -> Self {
        Self {
            next: t,
            failures: 0,
            disabled: false,
            jitter: RandomState::new(),
        }
    }
    pub fn reserve(&mut self, c: &Config, t: Instant) -> bool {
        if self.disabled || t < self.next {
            return false;
        }
        self.next = t + c.interval;
        true
    }
    // One response in flight. Pay for all received bytes before another start.
    pub fn charge(&mut self, c: &Config, start: Instant, len: usize) {
        let ns = (len as u64).saturating_mul(1_000_000_000).div_ceil(c.bytes);
        if let Some(due) = start.checked_add(Duration::from_nanos(ns)) {
            self.next = self.next.max(due)
        } else {
            self.disabled = true
        }
    }
    pub fn failed(&mut self, t: Instant, retry: Option<u64>, permanent: bool) {
        self.failures = (self.failures + 1).min(8);
        let delay =
            Duration::from_millis((1000u64 << self.failures) + self.jitter.hash_one(t) % 1000);
        self.disabled |= permanent;
        if let Some(next) = t.checked_add(delay.max(Duration::from_secs(retry.unwrap_or(0)))) {
            self.next = self.next.max(next)
        } else {
            self.disabled = true
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_limits() {
        let url = "https://example.org/";
        let config = |url: &str, rate| Config::parse("rpc", url, rate, 1000, None, &[]);
        for bad in [
            "http://example.org/",
            "https://x@y/",
            "https://127.0.0.1/",
            "https://x/?a",
            "https://x/path",
        ] {
            assert!(config(bad, 1).is_err())
        }
        assert!(config(url, 16).is_err());
        assert!(Config::parse("rpc", url, 1, 1, None, &["wss://EXAMPLE.org/".into()]).is_err());
        let cfg = config(url, 10).unwrap();
        let t = Instant::now();
        let mut b = Budget::new(t);
        assert!(b.reserve(&cfg, t));
        assert!(!b.reserve(&cfg, t));
        b.charge(&cfg, t, 2000);
        assert!(!b.reserve(&cfg, t + Duration::from_secs(1)));
        b.failed(t, Some(30), false);
        assert!(!b.reserve(&cfg, t + Duration::from_secs(29)));
        assert!(b.reserve(&cfg, t + Duration::from_secs(30)));
        b.failed(t, None, true);
        assert!(!b.reserve(&cfg, t + Duration::from_secs(600)));
        assert!(cfg.publisher.is_none());
        assert_eq!(cfg.url.host(), Some("example.org"));
    }
}

use super::transport;
use std::sync::atomic::Ordering::Relaxed;
use telemetry::acquisition::Acquisition;
use xrplite::{
    LedgerHash,
    ingest::{MAX_RESPONSE_BYTES, compare_body_network},
};
pub(crate) enum Step {
    Ready(acquire::Ledger),
    Wait(u64),
    Fallback,
}
pub(crate) struct Provider {
    config: Config,
    download: download::Download,
    budget: Budget,
    agent: Option<ureq::Agent>,
    socket: Option<Box<fallback::Socket>>,
}
fn retry(value: &str) -> u64 {
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return seconds;
    }
    // Invalid Retry-After must never cause a premature retry.
    jiff::fmt::rfc2822::parse(value)
        .map(|date| {
            date.timestamp()
                .as_second()
                .saturating_sub(jiff::Timestamp::now().as_second())
                .max(0) as u64
                + 1
        })
        .unwrap_or(u64::MAX)
}
fn checked(raw: &[u8], n: u32, expected: LedgerHash) -> Result<acquire::Ledger> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        result: Claim,
    }
    #[derive(serde::Deserialize)]
    struct Claim {
        validated: bool,
    }
    require(
        serde_json::from_slice::<Envelope>(raw)?.result.validated,
        "unvalidated provider result",
    )?;
    let body = compare_body_network(raw, n, Some(0)).map_err(|_| "invalid XRPLA ledger")?;
    body.header.check_hash(expected)?;
    Ok(acquire::Ledger {
        header: body.header,
        rows: body.rows,
    })
}
impl Provider {
    pub fn new((config, root): (Config, std::path::PathBuf)) -> Self {
        let mut download = download::Download::default();
        download.root = root;
        Self {
            download,
            config,
            budget: Budget::new(Instant::now()),
            agent: None,
            socket: None,
        }
    }
    pub fn quarantine(&mut self) {
        self.budget.disabled = true;
        self.download = download::Download::default();
        self.agent = None;
        self.socket = None;
    }
    fn rpc(&mut self, n: u32) -> Result<Vec<u8>> {
        let uri = &self.config.url;
        if uri.scheme_str() == Some("wss") {
            if self.socket.is_none() {
                self.socket = Some(Box::new(fallback::connect(uri)?));
            }
            return fallback::exchange(self.socket.as_mut().ok_or("no socket")?, n, true);
        }
        if self.agent.is_none() {
            self.agent = Some(fallback::https(uri)?);
        }
        transport::send_ledger(
            self.agent.as_ref().ok_or("no agent")?,
            uri,
            n,
            |code, after| {
                self.budget.failed(
                    Instant::now(),
                    after.map(retry),
                    matches!(code, 301..=399 | 401 | 403),
                );
            },
        )
        .map_err(|_| "XRPLA request refused".into())
    }
    pub fn archive(&self) -> bool {
        self.config.publisher.is_some()
    }
    pub fn step(
        &mut self,
        n: u32,
        hash: LedgerHash,
        stats: &Acquisition,
        mut active: impl FnMut() -> bool,
    ) -> Step {
        let now = Instant::now();
        if self.budget.disabled {
            return Step::Fallback;
        }
        if !active() {
            return Step::Wait(50);
        }
        if let Some(key) = self.config.publisher {
            let mut cancelled = false;
            let result = self.archive_step(key, n, hash, stats, || {
                cancelled |= !active();
                !cancelled
            });
            return match result {
                Ok(step) => step,
                Err(_) if cancelled => Step::Wait(50),
                Err(_) => {
                    self.quarantine();
                    stats.source_failures.fetch_add(1, Relaxed);
                    Step::Fallback
                }
            };
        }
        if !self.budget.reserve(&self.config, now) {
            if self.budget.failures > 0 {
                return Step::Fallback;
            }
            return Step::Wait(
                self.budget.next.saturating_duration_since(now).as_millis() as u64 + 1,
            );
        }
        stats.rpc_starts.fetch_add(1, Relaxed);
        let failures = self.budget.failures;
        let result = self.rpc(n);
        self.budget.charge(
            &self.config,
            now,
            result.as_ref().map_or(MAX_RESPONSE_BYTES, Vec::len),
        );
        if let Ok(raw) = result {
            stats.rpc_bytes.fetch_add(raw.len() as u64, Relaxed);
            if let Ok(body) = checked(&raw, n, hash) {
                self.budget.failures = 0;
                return Step::Ready(body);
            }
            // Explicit RPC errors can report temporary load or missing ranges.
            // A success envelope failing verification disables this provider.
            #[derive(serde::Deserialize)]
            struct Reply {
                result: Status,
            }
            #[derive(serde::Deserialize)]
            struct Status {
                status: String,
            }
            if !serde_json::from_slice::<Reply>(&raw).is_ok_and(|r| r.result.status == "error") {
                self.quarantine();
            }
        }
        self.agent = None;
        self.socket = None;
        stats.source_failures.fetch_add(1, Relaxed);
        if failures == self.budget.failures {
            self.budget.failed(Instant::now(), None, false)
        }
        Step::Fallback
    }
}
#[test]
fn retry_policy() {
    assert_eq!(retry("120"), 120);
    assert_eq!(retry("Wed, 21 Oct 2015 07:28:00 GMT"), 1);
    assert_eq!(retry("nonsense"), u64::MAX);
}

#[cfg(test)]
fn fixture() -> (Vec<u8>, LedgerHash) {
    let mut lines = include_str!("../../../tests/fixtures/109037289.txt").lines();
    let mut top = lines.next().unwrap().split_whitespace();
    let header = top.next().unwrap();
    let hash = top.next().unwrap();
    let tx: Vec<_> = lines
        .map(|row| {
            let mut parts = row.split_whitespace();
            serde_json::json!({"tx_blob":parts.next(),"meta_blob":parts.next(),"hash":parts.next()})
        })
        .collect();
    let response = serde_json::json!({"result":{"status":"success","ledger_index":109037289,"ledger_hash":hash,"validated":true,
        "ledger":{"closed":true,"ledger_data":header,"transactions":tx}}});
    (
        serde_json::to_vec(&response).unwrap(),
        hash.parse().unwrap(),
    )
}
#[test]
fn correlated_transports() {
    let (raw, hash) = fixture();
    let n = 109037289;
    let a = checked(&raw, n, hash).unwrap();
    let mut obj: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    obj["result"].as_object_mut().unwrap().remove("status");
    obj["status"] = "success".into();
    obj["id"] = n.into();
    obj["type"] = "response".into();
    let ws = serde_json::to_vec(&obj).unwrap();
    assert!(fallback::normalize(&ws, n + 1).is_err());
    let b = checked(&fallback::normalize(&ws, n).unwrap(), n, hash).unwrap();
    assert_eq!(a.rows, b.rows);
    assert_eq!(a.rows.len(), 83);
    assert!(checked(&raw, n, a.header.parent_hash()).is_err());
    assert!(checked(&raw, n + 1, hash).is_err());
    obj["result"]["validated"] = false.into();
    assert!(
        checked(
            &fallback::normalize(&serde_json::to_vec(&obj).unwrap(), n).unwrap(),
            n,
            hash
        )
        .is_err()
    );
}

#[test]
#[ignore = "local serial RPC response and verification capacity"]
fn mock_rpc_capacity() {
    let (raw, hash) = fixture();
    for latency in [0, 50, 200] {
        let config = Config::parse("rpc", "https://example.org/", 15, 64 << 20, None, &[]).unwrap();
        let start = Instant::now();
        let mut b = Budget::new(start);
        for _ in 0..20 {
            std::thread::sleep(b.next.saturating_duration_since(Instant::now()));
            let t = Instant::now();
            assert!(b.reserve(&config, t));
            std::thread::sleep(Duration::from_millis(latency));
            b.charge(&config, t, raw.len());
            assert_eq!(checked(&raw, 109037289, hash).unwrap().rows.len(), 83);
        }
        std::thread::sleep(b.next.saturating_duration_since(Instant::now()));
        eprintln!(
            "RPC mock {} bytes, {latency} ms simulated response, {:.2} checked/s",
            raw.len(),
            20.0 / start.elapsed().as_secs_f64()
        );
    }
}

mod archive;
mod codec;
mod download;

#[cfg(test)]
pub(crate) fn sample_segment(raw: &[u8]) -> Result<Vec<acquire::Ledger>> {
    let s = archive::Segment {
        first: 256,
        count: 101,
        hash: archive::sha(raw),
        size: raw.len() as u64,
        offset: 0,
    };
    codec::unpack(raw, &s, || true)
}
