//! A small, strict subset inspired by xrpld.cfg. No interpretation of private
//! topology, arbitrary directives, environment variables or secret keys.
use super::*;
use log::{Level, Log};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use worker::{Routes, State};
struct Settings {
    xrpla: Option<network::xrpla::Config>,
    metrics: bool,
    xrpld_version_check: bool,
    tuning: live::Tuning,
    history_fetch_packs: bool,
    optional_history: bool,
    report_seconds: u64,
    account_proofs: bool,
    publishers: publisher::Sites,
    peers: Vec<String>,
    outbound: usize,
    fallback: Vec<String>,
    listeners: Vec<(SocketAddr, bool, Option<std::net::Ipv4Addr>)>,
    clients: usize,
    max_age: u32,
    log: Log,
}
type Options = BTreeMap<String, String>;
// Read older configurations without letting conflicting flags silently
// change the profile. The precedence must not depend on file order.
fn live_tuning(node: &mut Options) -> Result<live::Tuning> {
    let profile = node
        .remove("low_latency")
        .map(|v| v.parse::<bool>())
        .transpose()?;
    let defaults = if profile == Some(true) {
        live::Tuning::LOW_LATENCY
    } else {
        live::Tuning::default()
    };
    let mut read = |key: &str, expected: bool| -> Result<bool> {
        let Some(raw) = node.remove(key) else {
            return Ok(expected);
        };
        let value = raw.parse::<bool>()?;
        require(
            profile.is_none() || value == expected,
            "conflicting low_latency options",
        )?;
        Ok(value)
    };
    let tuning = live::Tuning {
        observer_batches: read("observer_batches", defaults.observer_batches)?,
        direct_wait: read("direct_wait", defaults.direct_wait)?,
        deep_live: read("deep_live", defaults.deep_live)?,
        idle_proofs: read("idle_proofs", defaults.idle_proofs)?,
        early_header: read("early_header", defaults.early_header)?,
        early_body: read("early_body", defaults.early_body)?,
        preclose_cache: read("preclose_cache", defaults.preclose_cache)?,
    };
    require(
        !tuning.early_body || tuning.early_header,
        "early_body requires early_header",
    )?;
    Ok(tuning)
}
fn options(lines: Vec<String>) -> Result<Options> {
    let mut map = Options::new();
    for line in lines {
        let (k, v) = line.split_once('=').ok_or("expected key=value")?;
        require(
            !k.trim().is_empty()
                && !v.trim().is_empty()
                && map
                    .insert(k.trim().to_owned(), v.trim().to_owned())
                    .is_none(),
            "duplicate or empty option",
        )?
    }
    Ok(map)
}
fn field(map: &mut Options, key: &str) -> Result<String> {
    map.remove(key)
        .ok_or_else(|| format!("missing {key}").into())
}
fn groups(text: &str) -> Result<BTreeMap<&str, Vec<String>>> {
    let mut groups = BTreeMap::new();
    let mut section = None;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(k) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            require(
                !k.is_empty() && groups.insert(k, Vec::<String>::new()).is_none(),
                "duplicate section",
            )?;
            section = Some(k);
        } else {
            groups
                .get_mut(section.ok_or("missing section")?)
                .ok_or("unknown section")?
                .push(line.to_owned())
        }
    }
    Ok(groups)
}
// Only the entry number and a fixed diagnostic may reach the startup log.
#[derive(Debug)]
pub(super) struct SeedError(usize, &'static str);
impl std::fmt::Display for SeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[ips] entry {} {}", self.0, self.1)
    }
}
impl std::error::Error for SeedError {}

fn parse(
    mut groups: BTreeMap<&str, Vec<String>>,
    mut node: Options,
    policy: &policy::Policy,
) -> Result<Settings> {
    let peers = groups.remove("ips").unwrap_or_default();
    require(
        (1..=16).contains(&peers.len()),
        "[ips] requires 1 to 16 entries",
    )?;
    for (index, seed) in peers.iter().enumerate() {
        if seed == "r.ripple.com:51235" {
            continue;
        }
        let invalid = |reason| SeedError(index + 1, reason);
        let addr = seed
            .parse::<SocketAddr>()
            .map_err(|_| invalid("must use IPv4:port"))?;
        if addr.port() == 0 {
            return Err(invalid("requires a nonzero port").into());
        }
        if matches!(addr, SocketAddr::V4(a) if a.ip().is_private()) {
            return Err(
                invalid("uses a private IPv4 address. Only public peers are allowed").into(),
            );
        }
        if !peer::public(addr) {
            return Err(invalid("requires a public IPv4 address").into());
        }
    }
    let fallback = groups.remove("fallback").unwrap_or_default();
    require(fallback.len() <= 2, "fallback limit")?;
    for endpoint in &fallback {
        fallback::endpoint(endpoint)?;
    }

    let xrpla = groups
        .remove("xrpla")
        .map(|lines| -> Result<_> {
            let mut values = options(lines)?;
            let mode = field(&mut values, "mode")?;
            let url = field(&mut values, "url")?;
            require(
                ![
                    "requests_per_second",
                    "bytes_per_second",
                    "in_flight",
                    "auto_tune",
                    "target_ledgers_per_second",
                ]
                .iter()
                .any(|key| values.contains_key(*key)),
                "automatic XRPLA pacing",
            )?;
            let key = values.remove("publisher_key");
            require(values.is_empty(), "unknown XRPLA option")?;
            network::xrpla::Config::parse(&mode, &url, key.as_deref(), &fallback)
        })
        .transpose()?;
    let keys = groups
        .remove("validator_list_keys")
        .ok_or("missing publisher keys")?;
    let sites = groups
        .remove("validator_list_sites")
        .ok_or("missing sites")?;
    let refresh = node
        .remove("refresh_seconds")
        .unwrap_or_else(|| "300".into())
        .parse()?;
    require(refresh <= policy.freshness, "refresh exceeds freshness")?;
    let publishers = publisher::Sites::new(0, keys, sites, policy.root.join("lists.bin"), refresh)?;
    let outbound = node
        .remove("outbound")
        .unwrap_or_else(|| "2".into())
        .parse()?;
    require((1..=50).contains(&outbound), "outbound must be 1..50")?;
    let clients = node
        .remove("clients")
        .unwrap_or_else(|| "4".into())
        .parse()?;
    let max_age = node
        .remove("max_age")
        .unwrap_or_else(|| "30".into())
        .parse()?;
    let report_seconds = node
        .remove("report_seconds")
        .unwrap_or_else(|| "30".into())
        .parse()?;
    require(
        (5..=3600).contains(&report_seconds),
        "report_seconds must be 5..3600",
    )?;
    let metrics = node
        .remove("prometheus")
        .unwrap_or_else(|| "false".into())
        .parse::<bool>()?;
    let xrpld_version_check = node
        .remove("xrpld_version_check")
        .map_or(Ok(true), |v| v.parse::<bool>())?;
    let tuning = live_tuning(&mut node)?;
    let history_fetch_packs = node
        .remove("history_fetch_packs")
        .map_or(Ok(false), |v| v.parse::<bool>())?;
    let optional_history = node
        .remove("optional_history")
        .map_or(Ok(true), |v| v.parse::<bool>())?;
    let account_proofs = node
        .remove("account_proofs")
        .unwrap_or_else(|| "false".into())
        .parse::<bool>()?;
    let log = Log {
        level: Level::parse(node.remove("log").as_deref().unwrap_or("warn"))?,
    };
    require(
        (1..=16).contains(&clients) && (1..=120).contains(&max_age) && node.is_empty(),
        "invalid node settings",
    )?;
    let mut listeners = Vec::new();
    let mut bound = BTreeSet::<SocketAddr>::new();
    for key in groups.remove("server").unwrap_or_default() {
        require(
            key.starts_with("port_") && listeners.len() < 4,
            "port section",
        )?;
        let mut opts = options(groups.remove(key.as_str()).ok_or("unknown port section")?)?;
        let ip = opts
            .remove("ip")
            .unwrap_or_else(|| "0.0.0.0".into())
            .parse()?;
        let addr = SocketAddr::new(ip, field(&mut opts, "port")?.parse()?);
        let ws = match field(&mut opts, "protocol")?.as_str() {
            "ws" => true,
            "http" => false,
            _ => return Err("expected http or ws".into()),
        };
        let proxy = opts
            .remove("trusted_proxy")
            .map(|v| v.parse())
            .transpose()?;
        server::validate(addr, proxy)?;
        let overlaps = bound.iter().any(|other| {
            other.port() == addr.port()
                && other.is_ipv4()
                && addr.is_ipv4()
                && (other.ip().is_unspecified() || addr.ip().is_unspecified())
        });
        require(
            opts.is_empty() && addr.port() != 0 && !overlaps && bound.insert(addr),
            "invalid listener",
        )?;
        listeners.push((addr, ws, proxy))
    }

    require(groups.is_empty(), "unknown section")?;
    require(
        outbound >= 2 + usize::from(account_proofs),
        "need distinct outbound peers",
    )?;
    require(
        !metrics || listeners.iter().any(|(_, ws, _)| !*ws),
        "prometheus needs HTTP listener",
    )?;
    Ok(Settings {
        xrpla,
        xrpld_version_check,
        report_seconds,
        metrics,
        tuning,
        history_fetch_packs,
        optional_history,
        account_proofs,
        publishers,
        outbound,
        peers,
        fallback,
        listeners,
        clients,
        max_age,
        log,
    })
}
fn resolve(seeds: &[String]) -> Result<Vec<SocketAddr>> {
    let mut peers = Vec::new();
    for p in seeds {
        if p == "r.ripple.com:51235" {
            if let Ok(addrs) = peer::resolve("r.ripple.com.", 51235) {
                peers.extend(addrs)
            }
        } else {
            peers.push(p.parse()?)
        }
    }
    require(!peers.is_empty(), "no public peer candidates")?;
    peers.truncate(128);
    Ok(peers)
}
fn one(groups: &mut BTreeMap<&str, Vec<String>>, key: &str, default: &str) -> Result<String> {
    let lines = groups.remove(key).unwrap_or_else(|| vec![default.into()]);
    require(lines.len() == 1, "expected one setting")?;
    Ok(lines[0].clone())
}
fn load(file: &Path) -> Result<(Settings, policy::Policy)> {
    let base = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let raw = input::read(file, 65536)?;
    let mut g = groups(std::str::from_utf8(&raw)?)?;
    require(
        !g.contains_key("history") && !g.contains_key("storage"),
        "legacy settings: choose a fresh [database_path] without [storage] or [history]",
    )?;
    let root = policy::resolve(&base, &one(&mut g, "database_path", "db")?)?;
    let guard = if g.contains_key("guard_path") {
        policy::resolve(&base, &one(&mut g, "guard_path", "")?)?
    } else {
        root.join("guard")
    };
    let net = one(&mut g, "network_id", "")?;
    require(
        matches!(net.as_str(), "main" | "mainnet"),
        "no reviewed network profile",
    )?;
    if g.contains_key("validators_file") {
        let txt = input::read(&base.join(one(&mut g, "validators_file", "")?), 65536)?;
        let mut fields = groups(std::str::from_utf8(&txt)?)?;
        require(
            fields.contains_key("validator_list_keys")
                && fields.contains_key("validator_list_sites")
                && ![
                    "validator_list_keys",
                    "validator_list_sites",
                    "validator_list_threshold",
                ]
                .iter()
                .any(|k| g.contains_key(k)),
            "provide complete publisher settings in exactly one location",
        )?;
        for name in [
            "validator_list_keys",
            "validator_list_sites",
            "validator_list_threshold",
        ] {
            if let Some(v) = fields.remove(name) {
                require(g.insert(name, v).is_none(), "duplicate validator setting")?;
            }
        }
        require(fields.is_empty(), "unsupported validators directive")?;
    }
    if !g.contains_key("validator_list_keys") && !g.contains_key("validator_list_sites") {
        g.insert(
            "validator_list_keys",
            policy::PINS.iter().map(|v| v.to_string()).collect(),
        );
        g.insert(
            "validator_list_sites",
            vec![
                "https://vl.ripple.com/".into(),
                "https://unl.xrplf.org/".into(),
            ],
        );
    }
    require(
        g.get("validator_list_keys")
            .is_some_and(|v| v.as_slice() == policy::PINS),
        "unexpected Mainnet publisher keys",
    )?;
    let threshold = one(&mut g, "validator_list_threshold", "0")?;
    require(
        matches!(threshold.as_str(), "0" | "1"),
        "unsupported membership threshold",
    )?;
    let mut opts = options(g.remove("node").unwrap_or_default())?;
    if let Some(v) = g.remove("peers_max") {
        require(
            v.len() == 1 && opts.insert("outbound".into(), v[0].clone()).is_none(),
            "duplicate peers",
        )?;
    }
    opts.entry("outbound".into()).or_insert("50".into());
    let settings = policy::Policy {
        root,
        guard,
        count: one(&mut g, "ledger_history", "360000")?.parse()?,
        days: opts.remove("retain_days").unwrap_or("15".into()).parse()?,
        floor: opts.remove("quorum_floor").unwrap_or("21".into()).parse()?,
        rounds: opts
            .remove("bootstrap_rounds")
            .unwrap_or("2".into())
            .parse()?,
        freshness: opts
            .remove("list_max_age")
            .unwrap_or("900".into())
            .parse()?,
    };
    settings.validate()?;
    for key in [
        "identity",
        "list_cache",
        "live_amendments",
        "list_threshold",
        "classic_expansion",
        "cache_mib",
    ] {
        require(!opts.contains_key(key), "obsolete node option")?;
    }

    let cfg = parse(g, opts, &settings)?;
    Ok((cfg, settings))
}
#[test]
fn default_rpc_listeners() {
    let dir = crate::support::Paths::new();
    let file = dir.0.with_file_name("node.cfg");
    let sample = include_str!("../../deploy/local.cfg").replace("optional_history=true", "");
    for (config, ip) in [
        (sample.clone(), "127.0.0.1"),
        (sample.replace("ip=127.0.0.1", ""), "0.0.0.0"),
    ] {
        std::fs::write(&file, config).unwrap();
        let (cfg, _) = load(&file).unwrap();
        assert!(cfg.optional_history);
        assert_eq!(cfg.tuning, live::Tuning::default());
        assert_eq!(
            cfg.listeners,
            [
                (format!("{ip}:5005").parse().unwrap(), false, None),
                (format!("{ip}:6006").parse().unwrap(), true, None),
            ]
        );
    }
}
#[test]
fn low_latency_and_legacy_configs() {
    let dir = crate::support::Paths::new();
    let file = dir.0.with_file_name("node.cfg");
    let sample = include_str!("../../deploy/local.cfg");
    let read = |settings: &str| {
        std::fs::write(&file, sample.replace("low_latency=false", settings)).unwrap();
        load(&file).map(|(cfg, _)| cfg.tuning)
    };
    assert_eq!(read("").unwrap(), live::Tuning::default());
    let fast = read("low_latency=true").unwrap();
    assert!(
        fast.idle_proofs
            && fast.direct_wait
            && fast.deep_live
            && fast.early_header
            && fast.early_body
    );
    assert!(!fast.observer_batches && !fast.preclose_cache);
    let legacy = "idle_proofs=true\ndirect_wait=true\ndeep_live=true\nearly_header=true\nearly_body=true\nobserver_batches=false\npreclose_cache=false";
    assert_eq!(read(legacy).unwrap(), fast);
    assert_eq!(read(&format!("{legacy}\nlow_latency=true")).unwrap(), fast);
    assert!(read("early_header=true").unwrap().early_header);
    assert!(read("observer_batches=true").unwrap().observer_batches);
    assert!(read("preclose_cache=true").unwrap().preclose_cache);
    for bad in [
        "early_body=true",
        "early_header=bad",
        "low_latency=bad",
        "low_latency=true\nlow_latency=true",
        "low_latency=true\nearly_header=false",
        "early_body=false\nlow_latency=true",
        "low_latency=false\ndeep_live=true",
        "low_latency=true\nobserver_batches=true",
        "preclose_cache=true\nlow_latency=true",
    ] {
        assert!(read(bad).is_err(), "{bad}");
    }
}
#[test]
fn optional_history_switch() {
    let dir = crate::support::Paths::new();
    let file = dir.0.with_file_name("node.cfg");
    for value in ["true", "false", "invalid"] {
        std::fs::write(
            &file,
            include_str!("../../deploy/local.cfg").replace(
                "optional_history=true",
                &format!("optional_history={value}"),
            ),
        )
        .unwrap();
        let result = load(&file);
        if value == "invalid" {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap().0.optional_history, value == "true");
        }
    }
}
pub fn node(op: &str, file: &Path) -> Result<()> {
    let start = Instant::now();
    let (cfg, p) = load(file)?;
    if op == "check" {
        return Ok(());
    }
    let log = cfg.log;

    if op == "verify-store" {
        writeln!(
            io::stdout().lock(),
            "{}",
            chain::Chain::verify_store(p, log)?
        )?;
        return Ok(());
    }
    if matches!(op, "migrate-bodies" | "rollback-bodies") {
        writeln!(
            io::stdout().lock(),
            "{}",
            chain::Chain::convert_bodies(p, log, op == "migrate-bodies")?
        )?;
        return Ok(());
    }
    if op == "compact" {
        writeln!(io::stdout().lock(), "{}", chain::Chain::compact(p, log)?)?;
        return Ok(());
    }
    require(op == "run", "unexpected arguments")?;
    let (chain, mut c) = chain::Chain::open(p.clone(), log)?;
    c.tuning = cfg.tuning;
    let traffic = c.traffic.clone();
    let upstream = traffic.upstream.clone();
    upstream.lock().map_err(|_| "release monitor")?.enabled = cfg.xrpld_version_check;
    let live = Arc::new(Mutex::new(c));
    let key = peer::identity(Some(&p.root.join("identity")))?;
    let sites = cfg.publishers;
    let cache = sites.open()?;
    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, stop.clone())?;
    }
    let mut listeners = Vec::new();
    for (a, ws, proxy) in cfg.listeners {
        listeners.push((server::bind(a, proxy)?, ws, proxy));
        if a.ip().is_unspecified() {
            let service = match (ws, cfg.metrics) {
                (true, _) => "WebSocket RPC",
                (false, true) => "HTTP RPC and /metrics",
                (false, false) => "HTTP RPC",
            };
            log.event(
                Level::Warn,
                "Server",
                format_args!(
                    "{service} listening on all IPv4 interfaces on port {} without authentication or TLS",
                    a.port()
                ),
            );
        }
    }
    let route = |peers, fallback| Routes {
        network: 0,
        peers,
        fallback,
        key,
        log,
        live: live.clone(),
        cursor: 0,
        session: None,
    };
    log.event(
        Level::Info,
        "Application",
        format_args!(
            "Starting autonomous Mainnet node, committed through {}, {} listeners",
            chain.through,
            listeners.len()
        ),
    );
    let state = Arc::new(Mutex::new(State {
        native: Some(chain),
        authority: Some(live.clone()),
        accounts: None,
        metrics: cfg.metrics,
        optional_history: cfg.optional_history,
        network: 0,
        max_age: cfg.max_age,
    }));
    traffic.runtime.start(start);
    std::thread::scope(|scope| -> Result<()> {
        if cfg.xrpld_version_check {
            let flag = stop.clone();
            scope.spawn(move || upstream::watch(upstream, flag, log));
        }
        let flag = stop.clone();
        let s = state.clone();
        let server = scope.spawn(move || {
            let r = server::serve(listeners, s, flag.clone(), cfg.clients, log);
            flag.store(true, Ordering::Release);
            r
        });
        let flag = stop.clone();
        let reporter = state.clone();
        let closing = stop.clone();
        let provider = cfg.xrpla.is_some();
        scope.spawn(move || status::watch(reporter, closing, log, cfg.report_seconds, provider));
        let authority = live.clone();
        let monitor = scope.spawn(move || {
            let r = sites.watch(&flag, log, cache, authority);
            flag.store(true, Ordering::Release);
            r
        });
        // Recovery and historical RPC must be possible during a DNS outage.
        let result = (|| -> Result<()> {
            while !stop.load(Ordering::Acquire) {
                if let Ok(mut peers) = resolve(&cfg.peers) {
                    let mut seen = BTreeSet::new();
                    peers.retain(|a| seen.insert(a.ip()));
                    if peers.len() >= 2 + usize::from(cfg.account_proofs) {
                        if cfg.account_proofs {
                            let a = peers.pop().ok_or("account route")?;
                            live.lock().map_err(|_| "collector")?.peers.reserve(a);
                            worker::lock(&state)?.accounts =
                                Some(account::Service::new(route(vec![a], vec![])));
                        }
                        return worker::autonomous(
                            state,
                            route(peers, cfg.fallback),
                            stop.clone(),
                            cfg.outbound - usize::from(cfg.account_proofs),
                            cfg.history_fetch_packs,
                            cfg.xrpla.map(|config| (config, p.root.clone())),
                        );
                    }
                }
                log.event(
                    Level::Warn,
                    "Overlay",
                    format_args!("Insufficient public seed addresses, retrying in 30 seconds"),
                );
                for _ in 0..300 {
                    if stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Ok(())
        })();
        stop.store(true, Ordering::Release);
        server.join().map_err(|_| "server thread")??;
        monitor.join().map_err(|_| "publisher thread")??;
        result
    })?;
    log.event(Level::Info, "Application", format_args!("Stopped XRPLite"));
    Ok(())
}

#[test]
fn history_source_selection() {
    let dir = crate::support::Paths::new();
    let path = dir.0.with_file_name("source.cfg");
    let defaults = include_str!("../../deploy/local.cfg");
    std::fs::write(&path, defaults).unwrap();
    let (original, _) = load(&path).unwrap();
    assert!(original.xrpla.is_none() && !original.history_fetch_packs);
    let enabled = defaults.replace("history_fetch_packs=false", "history_fetch_packs=true");
    let provider = format!("{enabled}\n[xrpla]\nmode=rpc\nurl=https://example.org/\n");
    std::fs::write(&path, &provider).unwrap();
    let (cfg, _) = load(&path).unwrap();
    assert!(cfg.history_fetch_packs && cfg.xrpla.is_some());
    for invalid in [
        provider.replace("mode=rpc", "mode=archive"),
        format!("{provider}requests_per_second=1"),
        format!("{provider}bytes_per_second=1048576"),
        format!("{provider}in_flight=1"),
        format!("{provider}auto_tune=true"),
        format!("{provider}target_ledgers_per_second=15"),
        format!("{provider}unknown=1"),
    ] {
        std::fs::write(&path, invalid).unwrap();
        assert!(load(&path).is_err());
    }
}

pub fn health(file: &Path, ready: bool) -> Result<()> {
    let (cfg, _) = load(file)?;
    let mut addr = cfg
        .listeners
        .into_iter()
        .find(|(addr, ws, proxy)| {
            !ws && proxy.is_none() && (addr.ip().is_loopback() || addr.ip().is_unspecified())
        })
        .ok_or("no local HTTP listener")?
        .0;
    if addr.ip().is_unspecified() {
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_response_header_size(8192)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .new_agent();
    let mut resp = agent
        .post(format!("http://{addr}/"))
        .header("Content-Type", "application/json")
        .send(r#"{"method":"server_info","params":[{}]}"#)?;
    require(resp.status() == 200, "probe status")?;
    let raw = resp.body_mut().with_config().limit(16384).read_to_vec()?;
    let body: serde_json::Value = serde_json::from_slice(&raw)?;
    check_health(&body["result"], ready)?;
    println!("{}", if ready { "ready" } else { "live" });
    Ok(())
}
fn check_health(result: &serde_json::Value, ready: bool) -> Result<()> {
    let info = &result["info"];
    require(
        result["status"] == "success"
            && info["network_id"] == 0
            && info["build_version"]
                .as_str()
                .is_some_and(|v| v.starts_with("XRPLite/")),
        "invalid service",
    )?;
    if ready {
        let (first, last) = info["complete_ledgers"]
            .as_str()
            .and_then(|r| r.split_once('-'))
            .ok_or("not ready")?;
        let low = first.parse::<u32>()?;
        let high = last.parse::<u32>()?;
        require(
            info["server_state"] == "tracking"
                && low > 0
                && low <= high
                && info["validated_ledger"]["seq"] == high,
            "not ready",
        )?;
    }
    Ok(())
}
#[test]
fn distinguish_service_and_trust() {
    let mut reply = serde_json::json!({"status":"success","info":{"network_id":0,"build_version":"XRPLite/test","complete_ledgers":"42-48","server_state":"tracking","deferred_ledgers":1,"validated_ledger":{"seq":48}}});
    assert!(check_health(&reply, true).is_ok());
    for state in ["waiting_for_lists", "halted", "syncing", "connecting"] {
        reply["info"]["server_state"] = state.into();
        assert!(check_health(&reply, false).is_ok());
        assert!(check_health(&reply, true).is_err());
    }
    reply["info"]["server_state"] = "tracking".into();
    reply["info"]["complete_ledgers"] = "42-47".into();
    assert!(check_health(&reply, true).is_err());
}

pub fn snapshot(file: &str, archive: &str, trusted: Option<&str>) -> Result<()> {
    let (cfg, p) = load(Path::new(file))?;
    let base = std::env::current_dir()?.canonicalize()?;
    let archive = policy::resolve(&base, archive)?;
    let trusted = trusted.map(|p| policy::resolve(&base, p)).transpose()?;
    let report = chain::Chain::snapshot(p, cfg.log, archive, trusted, cfg.publishers)?;
    writeln!(io::stdout().lock(), "{report}")?;
    Ok(())
}
