//! xrpld-style UTC, partition and severity. Only locally selected fields
//! belong in log messages. Never forward arbitrary error or request text.
use crate::*;
use jiff::Timestamp;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Fatal,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}
impl Level {
    pub fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "fatal" | "fatals" => Ok(Self::Fatal),
            "error" | "errors" => Ok(Self::Error),
            "warn" | "warning" | "warnings" => Ok(Self::Warn),
            "info" | "information" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            _ => Err("invalid log level".into()),
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Fatal => "FTL",
            Self::Error => "ERR",
            Self::Warn => "WRN",
            Self::Info => "NFO",
            Self::Debug => "DBG",
            Self::Trace => "TRC",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Log {
    pub level: Level,
}
impl Log {
    pub fn event(self, level: Level, partition: &'static str, message: fmt::Arguments<'_>) {
        if level <= self.level {
            let line = line(SystemTime::now(), level, partition, message);
            // A closed diagnostic sink cannot invalidate a durable commit.
            let _ = io::stderr().lock().write_all(line.as_bytes());
        }
    }
}
fn line(now: SystemTime, level: Level, partition: &str, message: fmt::Arguments<'_>) -> String {
    let timestamp = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_micros()).ok())
        .and_then(|us| Timestamp::from_microsecond(us).ok())
        .map(|d| d.strftime("%Y-%b-%d %H:%M:%S%.6f UTC").to_string())
        .unwrap_or_else(|| "unknown-time UTC".to_owned());
    let mut text = format!("{timestamp} {partition}:{} {message}", level.label());
    text.retain(|c| !c.is_control());
    if text.len() > 1023 {
        text.truncate(text.floor_char_boundary(1020));
        text.push_str("...");
    }
    text.push('\n');
    text
}

pub fn startup_reason(e: &(dyn std::error::Error + 'static)) -> String {
    if let Some(seed) = e.downcast_ref::<config::SeedError>() {
        return seed.to_string();
    }
    if e.is::<std::num::ParseIntError>() {
        return "check numeric settings for invalid or out-of-range integers".into();
    }
    if e.is::<std::str::ParseBoolError>() {
        return "boolean settings must use true or false".into();
    }
    if e.is::<std::net::AddrParseError>() {
        return "check the listener and peer IP address formats".into();
    }
    reason(e).to_owned()
}
pub fn reason(e: &(dyn std::error::Error + 'static)) -> &'static str {
    if let Some(err) = e.downcast_ref::<io::Error>() {
        return match err.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "timeout",
            io::ErrorKind::PermissionDenied => "permission denied",
            io::ErrorKind::AddrInUse => "address in use",
            io::ErrorKind::ConnectionRefused => "connection refused",
            io::ErrorKind::NotFound => "file not found",
            io::ErrorKind::UnexpectedEof => "stream ended before the expected data arrived",
            io::ErrorKind::ConnectionReset => "remote host reset the connection",
            io::ErrorKind::BrokenPipe => "connection closed while sending",
            io::ErrorKind::StorageFull => "disk full",
            _ => "io error",
        };
    }
    if e.is::<wire::Timeout>() {
        return "peer timeout";
    }
    if e.is::<xrplite::HashMismatch>() {
        return "hash mismatch";
    }
    if e.is::<xrplite::TransactionError>() {
        return "transaction check";
    }
    if let Some(err) = e.downcast_ref::<xrplite::body::Error>() {
        use xrplite::body::Error;
        return match err {
            Error::Limit => "store limit",
            Error::Format => "store format",
            Error::Transactions(_) => "transaction check",
        };
    }
    if let Some(xrplite::quorum::Error::Rules) = e.downcast_ref::<xrplite::quorum::Error>() {
        return "unrecognized or invalid parent amendments. Check protocol support";
    }
    if e.is::<xrplite::quorum::Error>() {
        return "quorum check";
    }
    if e.is::<serde_json::Error>() {
        return "invalid json";
    }
    match e.to_string().as_str() {
        "[ips] requires 1 to 16 entries" => "[ips] requires 1 to 16 entries",
        "report_seconds must be 5..3600" => "report_seconds must be 5..3600",
        "amendment rollback" => "an enabled amendment disappeared from parent state",
        "insufficient votes" => "enabled validator quorum unavailable",
        "trusted guard mismatch" | "independent guard required" => {
            "independent trusted guard does not match. Preserve both stores"
        }
        "snapshot changed" => "backup integrity check failed",
        "unsafe snapshot destination" => "choose a fresh, separate destination",
        "not ready" => "no fresh validated coverage",
        "no local HTTP listener" => "need a loopback or wildcard HTTP listener",
        "disk reserve" => "insufficient free disk space",
        "index full" | "duplicate or full store" => "ledger or transaction index limit reached",
        "missing guard or mismatched store" => "database and guard do not match",
        "ambiguous journal" => "both journal versions exist. Preserve both and investigate",
        "unknown segment version" | "unexpected segment version" => {
            "incompatible body storage format"
        }
        "invalid body slot" | "invalid body location" | "invalid body frame" => {
            "invalid body segment"
        }
        "foreign policy" => "stored policy differs from configuration",
        "guard lock" => {
            "cannot lock the guard directory. Check for another writer and filesystem lock support"
        }
        "journal lock" => {
            "cannot lock journal file. Check for another writer and filesystem lock support"
        }
        "guard checksum"
        | "journal integrity"
        | "changed journal"
        | "guard changed"
        | "journal changed during replay"
        | "missing replay data"
        | "short journal"
        | "journal length"
        | "unknown event"
        | "replay time"
        | "truncated decision"
        | "short frame"
        | "frame size"
        | "short body" => "journal integrity check failed",
        "durable trust halt" | "replay halted" => "stored trust conflict requires investigation",
        "peer cooldown" => "waiting to retry peers",
        "resolver busy" => "resolver busy",
        "invalid log level" => "invalid log level",
        "trust gap" => "trust gap",
        "trust halted" => "trust halted",
        "missing sealed event" | "evidence order" => "evidence order",
        "missing evidence directory" => "missing evidence directory",
        "no public peer candidates" => "no candidates",
        "session limit" | "session byte limit" => "session limit",
        "wrong network" => "wrong network",
        "peer clock" => "peer clock",
        "invalid or exposed identity file" | "need private identity directory" => {
            "identity permissions"
        }
        "peer TLS handshake" => "peer TLS handshake failed",
        "upgrade rejected HTTP 503" => "peer unavailable (HTTP 503)",
        s if s.starts_with("upgrade rejected HTTP ") => "peer declined overlay connection",
        "invalid upgrade" | "upgrade limit" | "missing upgrade header" | "duplicate header" => {
            "invalid peer upgrade response"
        }
        "unexpected upgrade options" | "unsupported protocol" => "incompatible peer protocol",
        "node length" | "bad peer key" | "bad node identity" | "wrong peer address" => {
            "peer identity check failed"
        }
        "session signature" => "peer signature",
        "missing transaction branch" => "incomplete body",
        "header mismatch" | "missing or wrong ledger" => "peer did not supply the requested ledger",
        "no matching complete body" => "no complete body matched the verified transaction root",
        "missing state path" => "peer did not supply a complete state proof",
        "missing journal body digest" => {
            "unsupported journal format. Use fresh database and guard paths to resync"
        }
        "missing existing journal" => "offline maintenance needs an existing database",
        "body repair required" => {
            "retained bodies require verified repair. Restart the node with the same database and guard"
        }
        "journal file" | "private directory required" | "unsafe segment" | "unsafe repair" => {
            "check database and guard permissions and file ownership"
        }
        "packed length" | "packed checksum" | "packed payload" => {
            "damaged compressed journal block"
        }
        "provide complete publisher settings in exactly one location"
        | "duplicate validator setting" => {
            "set both publisher keys and sites either inline or in the validators file"
        }
        "unexpected Mainnet publisher keys" => {
            "validator list keys differ from the pinned Mainnet keys"
        }
        "unsupported membership threshold" => "[validator_list_threshold] must be 0 or 1",
        "unsupported validators directive" => "unknown validators file section",
        "no reviewed network profile" => "[network_id] must be main or mainnet",
        "unsafe node policy" => {
            "check ledger_history, retain_days, list_max_age, quorum_floor and bootstrap_rounds"
        }
        "refresh exceeds freshness" => "refresh_seconds must not exceed list_max_age",
        "duplicate peers" => "set the peer count once using [peers_max] or outbound",
        "outbound must be 1..50" | "need distinct outbound peers" => {
            "use 2 to 50 outbound peers, at least 3 with account proofs"
        }
        "obsolete node option" => "obsolete [node] setting. Compare with deploy/xrplite.cfg",
        "legacy settings: choose a fresh [database_path] without [storage] or [history]" => {
            "legacy store settings. Use [database_path] with a new directory"
        }
        "expected one setting" => "expected one value in this configuration section",
        "expected key=value" | "duplicate or empty option" => {
            "use one nonempty key=value per option"
        }
        "unknown section" => "unknown configuration section. Compare with deploy/xrplite.cfg",
        "duplicate section" => "configuration section specified more than once",
        "missing section" => "missing configuration section header",
        "invalid node path"
        | "unsafe config directory"
        | "unsafe node directory"
        | "path encoding" => {
            "check database, guard and configuration directory paths and permissions"
        }
        "overlapping guard" => "use a separate guard directory or the default database guard",
        "port section" | "unknown port section" => {
            "check [server] port names and their matching [port_*] sections"
        }
        "expected http or ws" => "set the port protocol to http or ws",
        "invalid listener" => "check the listener address, port and access settings",
        "prometheus needs HTTP listener" => "enable an HTTP listener for Prometheus metrics",
        "fallback limit" => "configure at most two fallback endpoints",
        "missing XRPLA publisher key" | "invalid archive URL" => {
            "[xrpla] mode=archive requires an HTTPS archive base URL and a pinned publisher_key (64 hex digits). For WSS use mode=rpc"
        }
        "invalid XRPLA publisher key" => {
            "[xrpla] publisher_key must be the archive publisher's nonzero Ed25519 public key (64 hex digits)"
        }
        "unexpected XRPLA publisher key" => "[xrpla] remove publisher_key for mode=rpc",
        "invalid XRPLA mode" => "[xrpla] mode must be rpc or archive",
        "invalid XRPLA RPC URL" => "[xrpla] mode=rpc requires an HTTPS or WSS root URL",
        "invalid XRPLA URL" | "XRPLA host" | "public XRPLA only" => {
            "[xrpla] use a public URL without credentials, query or fragment"
        }
        "duplicate history provider" => "[xrpla] cannot share a host with [fallback]",
        "automatic XRPLA pacing" => {
            "[xrpla] pacing is automatic. Keep only mode, url and (for archive) publisher_key"
        }
        "unknown XRPLA option" => "unknown [xrpla] option. See docs/configuration.md",
        "missing sites"
        | "missing publishers"
        | "publisher options"
        | "list cache configuration" => "check validator list sites, keys and refresh interval",
        "list site requires HTTPS" => "validator list sites must use HTTPS",
        "truncated cache" | "list cache limit" | "list cache full" => {
            "validator list cache is damaged or full"
        }
        "publisher time" | "clock behind journal" | "clock regression" => {
            "system clock disagrees with stored observation times"
        }
        "unexpected arguments" => "expected one configuration file",
        "conflicting low_latency options" => {
            "remove conflicting legacy latency options from [node]"
        }
        "early_body requires early_header" => "early_body requires early_header",
        "invalid node settings" => "check [node] options and limits in the configuration",
        "invalid location" | "truncated segment" => "ledger segment is incomplete or damaged",
        "changed segment" | "unsafe prune" => {
            "unexpected ledger segment. Preserve the database and guard for inspection"
        }
        "history budget" => "history fetch budget exhausted",
        "wrong chain" => "ledger ancestry does not match Mainnet",
        "divergent chain" => "parent hash or close time does not match",
        "stale decision" => "ledger is too old or out of order",
        _ => "unclassified failure",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xrpld_format() {
        let t = UNIX_EPOCH + Duration::from_secs(946684800) + Duration::from_micros(1234);
        assert_eq!(
            line(
                t,
                Level::Info,
                "LedgerMaster",
                format_args!("Stored ledger 42")
            ),
            "2000-Jan-01 00:00:00.001234 UTC LedgerMaster:NFO Stored ledger 42\n"
        );
        for (name, label) in [
            ("Fatal", "FTL"),
            ("error", "ERR"),
            ("Warning", "WRN"),
            ("information", "NFO"),
            ("debug", "DBG"),
            ("trace", "TRC"),
        ] {
            assert_eq!(Level::parse(name).unwrap().label(), label)
        }
        assert!(Level::parse("unknown").is_err());
    }
    #[test]
    fn bounded_and_redacted() {
        assert_eq!(reason(&wire::Timeout), "peer timeout");
        let refused: Box<dyn std::error::Error> = "upgrade rejected HTTP 503".into();
        assert_eq!(reason(refused.as_ref()), "peer unavailable (HTTP 503)");
        let unknown: Box<dyn std::error::Error> = "upgrade rejected HTTP secret".into();
        assert_eq!(reason(unknown.as_ref()), "peer declined overlay connection");
        let err = io::Error::other("https://private/secret\nforged");
        let text = line(
            UNIX_EPOCH,
            Level::Warn,
            "Peer",
            format_args!("{}\n{}", reason(&err), "界".repeat(500)),
        );
        assert!(text.len() <= 1024 && text.ends_with("...\n"));
        assert!(text.contains("Peer:WRN io error"));
        assert!(!text.contains("secret"));
        assert_eq!(text.lines().count(), 1);
    }
}
