//! Operator-provisioned optional source. Never authorizes a ledger.
use crate::*;
use ureq::http::Uri;
pub(crate) struct Config {
    pub url: Uri,
    pub publisher: Option<[u8; 32]>,
}
impl Config {
    pub fn parse(mode: &str, url: &str, key: Option<&str>, fallbacks: &[String]) -> Result<Self> {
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
        })
    }
}

mod diagnostics;
mod pacing;
use pacing::Budget;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_limits() {
        let url = "https://example.org/";
        let config = |url: &str| Config::parse("rpc", url, None, &[]);
        for bad in [
            "http://example.org/",
            "https://x@y/",
            "https://127.0.0.1/",
            "https://x/?a",
            "https://x/path",
        ] {
            assert!(config(bad).is_err())
        }
        assert!(Config::parse("rpc", url, None, &["wss://EXAMPLE.org/".into()]).is_err());
        let cfg = config(url).unwrap();
        let t = Instant::now();
        let mut b = Budget::new(t);
        assert!(b.reserve(t));
        assert!(!b.reserve(t));
        b.charge(t, 2 << 20);
        assert!(!b.reserve(t + Duration::from_secs(1)));
        b.failed(t, Some(30), false);
        assert!(!b.reserve(t + Duration::from_secs(29)));
        assert!(b.reserve(t + Duration::from_secs(30)));
        b.failed(t, None, true);
        assert!(!b.reserve(t + Duration::from_secs(600)));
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
    #[cfg(test)]
    mock: Option<download::Mock>,
    download: download::Download,
    pending: download::Pending,
    pub(crate) prefetch_floor: u32,
    budget: Budget,
    diag: diagnostics::Diagnostics,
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
    pub fn new((config, root): (Config, std::path::PathBuf), log: log::Log) -> Self {
        let mut download = download::Download::default();
        download.root = root;
        Self {
            diag: diagnostics::Diagnostics::new(log, config.publisher.is_some()),
            download,
            pending: Default::default(),
            prefetch_floor: u32::MAX,
            config,
            #[cfg(test)]
            mock: None,
            budget: Budget::new(Instant::now()),
            agent: None,
            socket: None,
        }
    }
    pub fn report(&mut self, stats: &Acquisition) {
        self.diag.report(stats, &self.budget);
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
                self.diag.status = Some(code);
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
        self.diag.status = None;
        self.diag.target = None;
        self.diag.reason = None;
        let was_disabled = self.budget.disabled;
        let failures = stats.source_failures.load(Relaxed);
        let step = self.advance(n, hash, stats, &mut active);
        if self.archive() {
            stats.archive_work(
                n,
                if self.budget.disabled || matches!(step, Step::Fallback) {
                    0.
                } else {
                    self.download.work(n)
                },
            );
        }
        if !was_disabled
            && (self.budget.disabled || stats.source_failures.load(Relaxed) != failures)
        {
            let reason = self.diag.reason.unwrap_or(match self.diag.status {
                Some(429 | 503) => "provider busy",
                Some(401 | 403) => "access denied",
                Some(404 | 416) => "range unavailable, refreshing catalog",
                Some(_) => "request refused",
                None if self.budget.disabled => "verification or format check failed",
                None => "transport failure or timeout",
            });
            self.diag
                .issue(self.diag.target.unwrap_or(n), reason, &self.budget);
        } else if self.budget.failures == 0 && matches!(step, Step::Ready(_)) {
            self.diag.recovered(n);
        }
        step
    }
    fn advance(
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
                Err(e) => {
                    if self.diag.reason.is_none() {
                        self.diag.reason = match e.to_string().as_str() {
                            "catalog rollback" => {
                                Some("catalog rollback or conflicting generation")
                            }
                            "catalog digest" | "catalog mismatch" => {
                                Some("catalog digest mismatch")
                            }
                            "unsupported catalog" => {
                                Some("unsupported catalog format, network or codec")
                            }
                            "segment workspace limit" => {
                                Some("compressed segment exceeds memory limit")
                            }
                            "directory digest" => Some("directory digest mismatch"),
                            "atom table limit" => Some("dictionary exceeds 4 million atoms"),
                            "atom table truncated" => Some("truncated dictionary atom table"),
                            "canonical segment size" => Some("canonical stream exceeds 512 MiB"),
                            "retained segment size" => {
                                Some("transaction and metadata payloads exceed 384 MiB")
                            }
                            "section bound" => Some("invalid compressed or expanded section size"),
                            "segment digest" | "segment trailer" | "section digest" => {
                                Some("segment or section digest mismatch")
                            }
                            "canonical archive checksum" => {
                                Some("reconstructed canonical checksum mismatch")
                            }
                            "invalid parent link" => Some("invalid parent link inside segment"),
                            "invalid predecessor body" => {
                                Some("transaction verification failed inside segment")
                            }
                            "archive count" => {
                                Some("archive count or reference exceeds decoder bound")
                            }
                            "dictionary index" => Some("invalid dictionary reference"),
                            _ if e.is::<ed25519_dalek::SignatureError>() => {
                                Some("signature rejected, check publisher key")
                            }
                            _ if e.is::<xrplite::HashMismatch>() => Some("ledger hash mismatch"),
                            _ if e.is::<io::Error>() => {
                                Some("local worker or checkpoint I/O error")
                            }
                            _ => None,
                        };
                    }
                    self.quarantine();
                    stats.source_failures.fetch_add(1, Relaxed);
                    Step::Fallback
                }
            };
        }
        if !self.budget.reserve(now) {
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
        self.diag
            .transfer(n, result.as_ref().map_or(0, Vec::len), now.elapsed());
        self.budget
            .charge(now, result.as_ref().map_or(MAX_RESPONSE_BYTES, Vec::len));
        if let Ok(raw) = result {
            stats.rpc_bytes.fetch_add(raw.len() as u64, Relaxed);
            if let Ok(body) = checked(&raw, n, hash) {
                self.budget.success();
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
            } else {
                self.diag.reason = Some("RPC error or missing ledger");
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
        let start = Instant::now();
        let mut b = Budget::new(start);
        // Historical offline comparison only. Never applied to a network source.
        b.mock_capacity();
        for _ in 0..20 {
            std::thread::sleep(b.next.saturating_duration_since(Instant::now()));
            let t = Instant::now();
            assert!(b.reserve(t));
            std::thread::sleep(Duration::from_millis(latency));
            b.charge(t, raw.len());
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
