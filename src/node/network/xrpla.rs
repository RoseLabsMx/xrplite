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
                fallback::endpoint(url)?;
                None
            }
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
                let key: [u8; 32] = input::decode(k)?
                    .try_into()
                    .map_err(|_| "publisher key length")?;
                require(key != [0; 32], "empty publisher key")?;
                Some(key)
            }
            _ => return Err("XRPLA mode or publisher key".into()),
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
