//! Non-browser clients only. One POST per connection. Bounded WS sessions.
use crate::*;
use log::{Level, Log};
use peer::Timed;
use std::{
    net::{IpAddr, Ipv4Addr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};
use tungstenite::{
    Message,
    handshake::server::{Request, Response},
    protocol::WebSocketConfig,
};
use worker::Shared;
fn wildcard(bind: SocketAddr) -> bool {
    bind.ip() == IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}
fn valid_host(host: &str, bind: SocketAddr) -> bool {
    if wildcard(bind) {
        // Docker can translate both the name and the port. Host is never
        // used to authorize a client or to resolve an outbound destination.
        let name = match host.rsplit_once(':') {
            Some((name, port)) if !host.ends_with(']') => {
                if !port.bytes().all(|b| b.is_ascii_digit())
                    || !matches!(port.parse::<u16>(), Ok(1..))
                {
                    return false;
                }
                name
            }
            _ => host,
        };
        if let Some(ip) = name.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            return ip.parse::<std::net::Ipv6Addr>().is_ok();
        }
        return name.len() <= 254
            && name
                .strip_suffix('.')
                .unwrap_or(name)
                .split('.')
                .all(|label| {
                    (1..=63).contains(&label.len())
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                });
    }
    let port = bind.port();
    [
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
        format!("localhost:{port}"),
    ]
    .contains(&host.to_lowercase())
}
fn metrics(state: &Shared) -> Result<String> {
    use std::fmt::Write;
    let mut s = worker::lock(state)?;
    require(s.metrics, "disabled")?;
    let mut out = String::new();
    let ready = rpc::ready(&mut s);
    writeln!(out, "xrplite_ready {}", u8::from(ready))?;
    writeln!(out, "xrplite_network_id {}", s.network)?;
    writeln!(
        out,
        "xrplite_optional_history_enabled {}",
        u8::from(s.optional_history)
    )?;
    let mut traffic = None;
    if let Some(live) = &s.authority {
        let c = live.lock().map_err(|_| "live evidence lock")?;
        traffic = Some(c.traffic.clone());
        writeln!(
            out,
            "xrplite_low_latency_enabled {}",
            u8::from(c.tuning == live::Tuning::LOW_LATENCY)
        )?;
        writeln!(
            out,
            "xrplite_direct_wait_enabled {}",
            u8::from(c.tuning.direct_wait)
        )?;
        writeln!(
            out,
            "xrplite_deep_live_enabled {}",
            u8::from(c.tuning.deep_live)
        )?;
        writeln!(
            out,
            "xrplite_observer_batches_enabled {}",
            u8::from(c.tuning.observer_batches)
        )?;
        writeln!(
            out,
            "xrplite_idle_proofs_enabled {}",
            u8::from(c.tuning.idle_proofs)
        )?;
        writeln!(out, "xrplite_live_switch_total {}", c.peers.live_switches)?;
        if let Some(h) = c.hints.latest(Instant::now()) {
            writeln!(out, "xrplite_unanchored_hint {h}")?;
        }
        let (status, validation, resolved) = c.hints.below_fingerprint_counts();
        writeln!(out, "xrplite_below_fingerprint_status_total {status}")?;
        writeln!(
            out,
            "xrplite_below_fingerprint_resolved_validation_total {resolved}"
        )?;
        writeln!(
            out,
            "xrplite_below_fingerprint_validation_total {validation}"
        )?;
        writeln!(
            out,
            "xrplite_early_header_enabled {}",
            u8::from(c.tuning.early_header)
        )?;
        writeln!(
            out,
            "xrplite_early_header_attempts_total {}",
            c.traffic.early_attempts.load(Ordering::Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_early_header_reused_total {}",
            c.traffic.early_reused.load(Ordering::Relaxed)
        )?;
        use std::sync::atomic::Ordering::Relaxed;
        writeln!(
            out,
            "xrplite_preclose_cache_enabled {}",
            u8::from(c.tuning.preclose_cache)
        )?;
        for (name, counter) in [
            ("seen", &c.traffic.preclose_seen),
            ("hit", &c.traffic.preclose_hit),
            ("saved", &c.traffic.preclose_saved),
        ] {
            writeln!(
                out,
                "xrplite_preclose_{name}_total {}",
                counter.load(Relaxed)
            )?;
        }
        writeln!(
            out,
            "xrplite_early_body_enabled {}",
            u8::from(c.tuning.early_body)
        )?;
        writeln!(
            out,
            "xrplite_early_body_attempts_total {}",
            c.traffic.early_body_attempts.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_early_body_reused_total {}",
            c.traffic.early_body_reused.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_peer_sessions {}",
            c.traffic.sessions.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_overlay_received_bytes_total {}",
            c.traffic.received.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_overlay_sent_bytes_total {}",
            c.traffic.sent.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_ledger_requests_total {}",
            c.traffic.requests.load(Relaxed)
        )?;
        writeln!(out, "xrplite_peer_failures_total {}", c.peers.failures)?;
        writeln!(out, "xrplite_recent_peers {}", c.peers.recent())?;
        writeln!(out, "xrplite_peer_subnets {}", c.peers.diversity())?;
        writeln!(out, "xrplite_observer_quarantined {}", u8::from(c.blocked))?;
        let at = now()?;
        writeln!(out, "xrplite_clock_resets_total {}", c.clock_resets)?;
        writeln!(out, "xrplite_lists_ready {}", u8::from(c.healthy(at)))?;
        if let Some(age) = c.last_refresh.and_then(|t| at.checked_sub(t)) {
            writeln!(out, "xrplite_list_refresh_age_seconds {age}")?;
        }
    }
    if let Some(st) = &s.native {
        let risk = st.majority_risk().unwrap_or_default();
        if let Some((since, _)) = risk.earliest {
            writeln!(
                out,
                "xrplite_amendment_review_seconds {}",
                upstream::review_time_left(since, now()?)
            )?;
        }
        writeln!(out, "xrplite_unreviewed_majorities {}", risk.unreviewed)?;
        writeln!(
            out,
            "xrplite_majority_malformed {}",
            u8::from(risk.malformed)
        )?;
        writeln!(out, "xrplite_writer_failed {}", u8::from(st.failed))?;
        writeln!(out, "xrplite_backfilled_total {}", st.filled)?;
        writeln!(out, "xrplite_bodies_through {}", st.through)?;
        writeln!(out, "xrplite_pending_repairs {}", st.repair.len())?;
        writeln!(out, "xrplite_history_paused {}", u8::from(!st.can_fill()))?;

        writeln!(
            out,
            "xrplite_join_pending {}",
            u8::from(st.pending.is_some())
        )?;
        if let Ok(Some(range)) = st.coverage() {
            writeln!(out, "xrplite_first_retained {}", range.start())?;
        }
    }
    let paths = s
        .native
        .as_ref()
        .map(|st| (st.policy.root.clone(), st.policy.guard.clone()));
    drop(s);
    if let Some((root, guard)) = paths {
        writeln!(
            out,
            "xrplite_guard_available_bytes {}",
            journal::space(&guard)?
        )?;
        writeln!(out, "xrplite_available_bytes {}", journal::space(&root)?)?;
    }
    if let Some(t) = traffic {
        for (key, value) in [
            ("frames", &t.vote_frames),
            ("cache_hits", &t.vote_hits),
            ("verify_ns", &t.verify_ns),
            ("lock_ns", &t.lock_ns),
            ("collect_ns", &t.collect_ns),
        ] {
            writeln!(
                out,
                "xrplite_vote_{key}_total {}",
                value.load(Ordering::Relaxed)
            )?;
        }
        t.runtime.observe(ready);
        t.runtime.render(&mut out)?;
        if let Ok(check) = t.upstream.lock() {
            check.render(&mut out)?;
        }
        t.acquisition.render(&mut out)?;
        t.latency.render(&mut out)?;
        if let Ok(periodic) = t.periodic.lock() {
            out.push_str(&periodic);
        }
    }
    Ok(out)
}
fn http(mut stream: Timed, state: &Shared, bind: SocketAddr, log: Log) -> Result<()> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        require(head.len() < 8192, "header limit")?;
        let mut c = [0];
        stream.read_exact(&mut c)?;
        head.push(c[0])
    }
    let mut fields = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut fields);
    require(
        req.parse(&head)?.is_complete()
            && matches!(
                (req.method, req.path),
                (Some("POST"), Some("/")) | (Some("GET"), Some("/metrics"))
            )
            && req.version == Some(1),
        "POST / HTTP/1.1",
    )?;
    let mut len = None;
    let mut host = false;
    for field in req.headers.iter() {
        match field.name.to_ascii_lowercase().as_str() {
            "content-length" => {
                require(
                    len.is_none() && field.value.iter().all(u8::is_ascii_digit),
                    "bad length",
                )?;
                len = Some(std::str::from_utf8(field.value)?.parse::<usize>()?)
            }
            "host" => {
                require(
                    !host && valid_host(std::str::from_utf8(field.value)?, bind),
                    "invalid host",
                )?;
                host = true
            }
            "origin" | "upgrade" | "transfer-encoding" | "expect" | "content-encoding" => {
                return Err("unsupported HTTP".into());
            }
            _ => (),
        }
    }
    if req.method == Some("GET") {
        require(host && len.unwrap_or(0) == 0, "invalid scrape")?;
        let body = metrics(state)?;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/plain; version=0.0.4\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
        return Ok(());
    }
    let n = len.ok_or("need length")?;
    require(host && (1..=8192).contains(&n), "request size")?;
    let mut request = vec![0; n];
    stream.read_exact(&mut request)?;
    let body = rpc::response(state, &request, None, log);
    stream.1 = Instant::now() + Duration::from_secs(5);
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    Ok(())
}
use std::{
    os::unix::net::UnixDatagram,
    sync::{Mutex, Weak},
};

// One local wake socket per bounded WS client. No event payload or cursor
// crosses this boundary. Slow readers can always recover from the store.
#[derive(Default)]
pub struct Signals(Mutex<Vec<Weak<UnixDatagram>>>);
impl Signals {
    fn register(&self, tx: &Arc<UnixDatagram>) -> Result<()> {
        let mut clients = self.0.lock().map_err(|_| "WS registration")?;
        clients.retain(|w| w.strong_count() > 0);
        clients.push(Arc::downgrade(tx));
        Ok(())
    }
    pub fn publish(&self) {
        if let Ok(mut clients) = self.0.lock() {
            clients.retain(|w| {
                if let Some(tx) = w.upgrade() {
                    let _ = tx.send(&[1]);
                    true
                } else {
                    false
                }
            });
        }
    }
}

struct Client {
    stream: Timed,
    rx: UnixDatagram,
    tx: Arc<UnixDatagram>,
    registered: bool,
}
impl Client {
    fn new(stream: Timed) -> io::Result<Self> {
        let (rx, tx) = UnixDatagram::pair()?;
        rx.set_nonblocking(true)?;
        tx.set_nonblocking(true)?;
        Ok(Self {
            stream,
            rx,
            tx: Arc::new(tx),
            registered: false,
        })
    }
}
impl Read for Client {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.registered {
            use rustix::event::{PollFd, PollFlags, Timespec, poll};
            let mut fds = [
                PollFd::new(&self.stream.0, PollFlags::IN),
                PollFd::new(&self.rx, PollFlags::IN),
            ];
            let delay = self.stream.1.saturating_duration_since(Instant::now());
            let wait = Timespec {
                tv_sec: delay.as_secs() as _,
                tv_nsec: delay.subsec_nanos() as _,
            };
            if poll(&mut fds, Some(&wait))? == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if !fds[1].revents().is_empty() {
                let _ = self.rx.recv(&mut [0]);
                if fds[0].revents().is_empty() {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
            }
        }
        self.stream.read(buf)
    }
}
impl Write for Client {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.stream.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
// A guarded future close becomes eligible only on a whole-second boundary.
// This timer only wakes the loop. notifications() checks the full view again.
fn notification_wait(waiting_at: Option<u32>, utc: impl FnOnce() -> Option<Duration>) -> Duration {
    let maintenance = Duration::from_millis(300);
    let Some(at) = waiting_at else {
        return maintenance;
    };
    let Some(now) = utc() else { return maintenance };
    let boundary = Duration::from_secs(946684800 + u64::from(at) + 1);
    boundary
        .saturating_sub(now)
        .clamp(Duration::from_millis(1), maintenance)
}

#[test]
fn deferred_notification_wakes_at_next_second() {
    let wait =
        |ms: u64| notification_wait(Some(10), || Some(Duration::from_millis(946684810000 + ms)));
    assert_eq!(wait(10), Duration::from_millis(300));
    assert_eq!(wait(984), Duration::from_millis(16));
    assert_eq!(wait(1001), Duration::from_millis(1));
    assert_eq!(
        notification_wait(Some(10), || None),
        Duration::from_millis(300)
    );
    assert_eq!(
        notification_wait(None, || unreachable!()),
        Duration::from_millis(300)
    );
}

fn ws(
    stream: Timed,
    state: &Shared,
    bind: SocketAddr,
    stop: &AtomicBool,
    log: Log,
    budget: &std::sync::Mutex<Budget>,
) -> Result<()> {
    let cfg = WebSocketConfig::default()
        .max_message_size(Some(8192))
        .max_frame_size(Some(8192))
        .write_buffer_size(0)
        .max_write_buffer_size(18 << 20);
    let mut socket = tungstenite::accept_hdr_with_config(
        Client::new(stream)?,
        |r: &Request, response: Response| {
            let headers = r.headers();
            if r.uri() != "/"
                || headers.contains_key("origin")
                || headers.get_all("host").iter().count() != 1
                || !headers
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|h| valid_host(h, bind))
            {
                let mut deny = tungstenite::http::Response::new(None);
                *deny.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
                return Err(deny);
            }
            Ok(response)
        },
        Some(cfg),
    )
    .map_err(|_| "websocket upgrade")?;
    if let Some(authority) = worker::lock(state)?.authority.clone() {
        let traffic = authority.lock().map_err(|_| "collector")?.traffic.clone();
        traffic.notifications.register(&socket.get_ref().tx)?;
        socket.get_mut().registered = true;
    }
    let until = Instant::now() + Duration::from_secs(3600);
    let mut sub = rpc::Subscription::default();
    let mut count = 0;
    while Instant::now() < until && count < 4096 && !stop.load(Ordering::Relaxed) {
        let wait = notification_wait(sub.waiting_at, || {
            SystemTime::now().duration_since(UNIX_EPOCH).ok()
        });
        socket.get_mut().stream.1 = Instant::now() + wait;
        let msg = socket.read();
        socket.get_mut().stream.1 = Instant::now() + Duration::from_secs(5);
        match msg {
            Ok(Message::Text(s)) => {
                require(budget.lock().map_err(|_| "RPC budget")?.take(), "RPC rate")?;
                count += 1;
                let reply =
                    String::from_utf8(rpc::response(state, s.as_bytes(), Some(&mut sub), log))?;
                socket.get_mut().stream.1 = Instant::now() + Duration::from_secs(5);
                socket.send(Message::text(reply))?
            }
            Ok(Message::Ping(_) | Message::Pong(_)) => {
                require(budget.lock().map_err(|_| "RPC budget")?.take(), "RPC rate")?;
                count += 1;
                socket.flush()?
            }
            Ok(Message::Close(_)) => {
                let _ = socket.flush();
                return Ok(());
            }
            Err(tungstenite::Error::Io(ref e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            _ => return Err("websocket read".into()),
        }
        // Limit catch-up per iteration and recheck freshness for every ledger.
        for _ in 0..4 {
            let prior = sub.cursor;
            for event in rpc::notifications(state, &mut sub)? {
                socket.send(Message::text(serde_json::to_string(&event)?))?
            }
            if prior == sub.cursor {
                break;
            }
        }
    }
    let _ = socket.close(None);
    Ok(())
}
pub fn validate(addr: SocketAddr, proxy: Option<Ipv4Addr>) -> Result<()> {
    require(
        match (addr.ip(), proxy) {
            (IpAddr::V4(bind), Some(peer)) => {
                bind.is_private() && peer.is_private() && bind != peer
            }
            (ip, None) => ip.is_loopback() || wildcard(addr),
            _ => false,
        },
        "invalid listener",
    )
}
fn allowed(bind: SocketAddr, remote: IpAddr, proxy: Option<Ipv4Addr>) -> bool {
    match proxy {
        Some(ip) => remote == IpAddr::V4(ip),
        None if wildcard(bind) => remote.is_ipv4(),
        None => remote.is_loopback(),
    }
}
struct Budget(Instant, u32);
impl Budget {
    fn take(&mut self) -> bool {
        if self.0.elapsed() >= Duration::from_secs(1) {
            self.0 = Instant::now();
            self.1 = 0;
        }
        if self.1 >= 64 {
            return false;
        }
        self.1 += 1;
        true
    }
}
pub fn bind(addr: SocketAddr, proxy: Option<Ipv4Addr>) -> Result<TcpListener> {
    validate(addr, proxy)?;
    let l = TcpListener::bind(addr)?;
    l.set_nonblocking(true)?;
    Ok(l)
}
pub fn serve(
    listeners: Vec<(TcpListener, bool, Option<Ipv4Addr>)>,
    state: Shared,
    stop: Arc<AtomicBool>,
    max: usize,
    log: Log,
) -> Result<()> {
    let failed = Arc::new(AtomicUsize::new(0));
    let mut refused = 0usize;
    let budget = Arc::new(std::sync::Mutex::new(Budget(Instant::now(), 0)));
    let mut last_report = Instant::now();
    let active = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Relaxed) {
        if last_report.elapsed() >= Duration::from_secs(60) {
            let errors = failed.swap(0, Ordering::Relaxed);
            if refused > 0 || errors > 0 {
                log.event(
                    Level::Warn,
                    "Server",
                    format_args!(
                        "RPC connections in the last minute, {refused} refused and {errors} failed"
                    ),
                );
            }
            refused = 0;
            last_report = Instant::now();
        }
        let mut idle = true;
        for (l, is_ws, proxy) in &listeners {
            let (tcp, remote) = match l.accept() {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e.into()),
            };
            // Accepted sockets can have a concrete local IP even on a wildcard listener.
            let bind = l.local_addr()?;
            if !allowed(bind, remote.ip(), *proxy)
                || active.load(Ordering::Relaxed) >= max
                || !budget.lock().map_err(|_| "RPC budget")?.take()
            {
                refused = refused.saturating_add(1);
                continue;
            }
            // BSD sockets inherit O_NONBLOCK. The timed per-connection I/O
            // below requires blocking mode even on short writes.
            tcp.set_nonblocking(false)?;
            idle = false;
            let is_ws = *is_ws;
            let (s, flag, a) = (state.clone(), stop.clone(), active.clone());
            let failed = failed.clone();
            let budget = budget.clone();
            a.fetch_add(1, Ordering::Relaxed);
            thread::Builder::new()
                .name("rpc-client".into())
                .spawn(move || {
                    let stream = Timed(tcp, Instant::now() + Duration::from_secs(5));
                    let result = if is_ws {
                        ws(stream, &s, bind, &flag, log, &budget)
                    } else {
                        http(stream, &s, bind, log)
                    };
                    if result.is_err() {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                    a.fetch_sub(1, Ordering::Relaxed);
                })?;
        }
        if idle {
            thread::sleep(Duration::from_millis(20))
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::Mutex;
    #[test]
    fn access_policy() {
        let a = "192.168.1.8:5005".parse().unwrap();
        let proxy = Some("192.168.1.9".parse().unwrap());
        assert!(validate(a, proxy).is_ok());
        assert!(validate(a, None).is_err());
        assert!(validate("0.0.0.0:5005".parse().unwrap(), proxy).is_err());
        assert!(validate(a, Some("1.1.1.1".parse().unwrap())).is_err());
        assert!(allowed(a, "192.168.1.9".parse().unwrap(), proxy));
        assert!(!allowed(a, "192.168.1.10".parse().unwrap(), proxy));
        let any = "0.0.0.0:5005".parse().unwrap();
        let local = "127.0.0.1:5005".parse().unwrap();
        assert!(validate(any, None).is_ok());
        for remote in ["192.0.2.1", "172.18.0.2"] {
            let ip = remote.parse().unwrap();
            assert!(allowed(any, ip, None));
            assert!(!allowed(local, ip, None));
        }
        for host in [
            "xrplite:5005",
            "localhost:5105",
            "rpc.example.org",
            "192.0.2.1:5105",
            "[::1]:5105",
        ] {
            assert!(valid_host(host, any));
            assert!(!valid_host(host, local));
            assert!(!valid_host(host, a));
        }
        for host in [
            "",
            ":5105",
            "a..b",
            "a:b:80",
            "x:",
            "x:0",
            "x:+1",
            "x:65536",
            "x:80/path",
            "a@b",
            "a,b",
            "x y",
            "[bad]",
        ] {
            assert!(!valid_host(host, any), "{host}");
        }
        let mut b = Budget(Instant::now(), 0);
        for _ in 0..64 {
            assert!(b.take());
        }
        assert!(!b.take());
    }
    #[test]
    fn transports() {
        check_transports("127.0.0.1:0".parse().unwrap());
    }
    #[test]
    fn docker_transports() {
        check_transports("0.0.0.0:0".parse().unwrap());
    }
    fn check_transports(addr: SocketAddr) {
        let (http, ws) = (bind(addr, None).unwrap(), bind(addr, None).unwrap());
        let target =
            |l: &TcpListener| SocketAddr::from(([127, 0, 0, 1], l.local_addr().unwrap().port()));
        let (a, b) = (target(&http), target(&ws));
        let (http_host, ws_host) = if wildcard(addr) {
            (
                "rpc.example.org:5105".to_owned(),
                "localhost:6106".to_owned(),
            )
        } else {
            (a.to_string(), b.to_string())
        };
        let state = Arc::new(Mutex::new(worker::State {
            metrics: false,
            optional_history: true,
            accounts: None,
            native: None,
            authority: None,
            network: 1,
            max_age: 30,
        }));
        assert!(metrics(&state).is_err());
        worker::lock(&state).unwrap().metrics = true;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let h = thread::spawn(move || {
            serve(
                vec![(http, false, None), (ws, true, None)],
                state,
                flag,
                12,
                Log { level: Level::Warn },
            )
            .unwrap()
        });
        // Hold ten WebSockets across both HTTP and WebSocket requests.
        let mut clients: Vec<_> = (0..10)
            .map(|_| {
                let socket = TcpStream::connect(b).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                tungstenite::client(format!("ws://{b}/"), socket).unwrap().0
            })
            .collect();
        let mut s = TcpStream::connect(a).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req = r#"{"method":"server_info","params":null}"#;
        write!(
            s,
            "POST / HTTP/1.1\r\nHost: {http_host}\r\nContent-Length: {}\r\n\r\n{req}",
            req.len()
        )
        .unwrap();
        let mut body = String::new();
        s.read_to_string(&mut body).unwrap();
        assert!(body.contains("disconnected"));
        assert!(!body.contains("validated_ledger"));
        let mut m = TcpStream::connect(a).unwrap();
        m.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let scrape_host = if wildcard(addr) {
            "xrplite:5005"
        } else {
            &http_host
        };
        write!(m, "GET /metrics HTTP/1.1\r\nHost: {scrape_host}\r\n\r\n").unwrap();
        let mut reply = String::new();
        m.read_to_string(&mut reply).unwrap();
        assert!(reply.contains("xrplite_network_id 1"));
        assert!(!reply.contains("xrplite_unanchored_hint"));
        assert!(!reply.contains("xrplite_bodies_through"));
        for extra in ["Origin: https://example.org", "Host: other.example.org"] {
            let mut client = TcpStream::connect(a).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                client,
                "GET /metrics HTTP/1.1\r\nHost: {scrape_host}\r\n{extra}\r\n\r\n"
            )
            .unwrap();
            assert_eq!(client.read(&mut [0; 1]).unwrap(), 0);
        }
        let (mut ws, _) =
            tungstenite::client(format!("ws://{ws_host}/"), TcpStream::connect(b).unwrap())
                .unwrap();
        for (cmd, status) in [
            ("ping", "success"),
            ("submit", "error"),
            ("ledger", "error"),
        ] {
            ws.send(Message::text(json!({"command":cmd,"id":7}).to_string()))
                .unwrap();
            let reply: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(reply["id"], 7);
            assert_eq!(reply["status"], status);
        }
        ws.close(None).unwrap();
        for (i, c) in clients.iter_mut().enumerate() {
            c.send(Message::text(json!({"command":"ping","id":i}).to_string()))
                .unwrap();
        }
        for (i, c) in clients.iter_mut().enumerate() {
            let response: Value =
                serde_json::from_str(c.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(response["id"], i);
            assert_eq!(response["status"], "success");
            c.close(None).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        h.join().unwrap()
    }
}

#[test]
fn bounded_acquisition_scrape() {
    use telemetry::acquisition::Work;
    let dir = crate::support::Paths::new();
    let (st, mut c) = chain::rpc_fixture(&dir);
    let at = Instant::now();
    use telemetry::hints::{Hint, Source};
    for seq in [109_037_289, 583_130] {
        c.hints.record(
            Source::Status,
            Hint {
                seq,
                slot: 1,
                at,
                signer_resolved: None,
            },
        );
    }
    c.traffic.latency.record(telemetry::latency::Publication {
        seq: 1,
        support: Some(at),
        selection: at,
        network: [Duration::ZERO; 4],
        locks: Duration::ZERO,
        commit: Duration::ZERO,
        prune: Duration::ZERO,
        released: at,
    });
    c.traffic.runtime.start(at);
    c.traffic.runtime.observe(true);
    let a = &c.traffic.acquisition;
    let history = a.get(Work::History);
    let _ = history.attempt::<()>(|| Err("arbitrary remote text".into()));
    history.finish(Duration::from_millis(123), true);
    history.request(false);
    a.get(Work::Join).request(true);
    let state = Arc::new(std::sync::Mutex::new(worker::State {
        metrics: true,
        optional_history: true,
        accounts: None,
        native: Some(st),
        authority: Some(Arc::new(std::sync::Mutex::new(c))),
        network: 0,
        max_age: 30,
    }));
    let scrape = metrics(&state).unwrap();
    assert!(!scrape.contains("arbitrary"));
    assert!(scrape.contains("xrplite_unanchored_hint 109037289\n"));
    assert!(scrape.contains("xrplite_below_fingerprint_status_total 1\n"));
    assert!(scrape.contains("xrplite_below_fingerprint_validation_total 0\n"));
    assert!(scrape.contains("xrplite_below_fingerprint_resolved_validation_total 0\n"));
    assert!(scrape.contains("xrplite_direct_support_to_unlock_ms_p95 0\n"));
    assert!(scrape.contains("xrplite_history_errors_total{reason=\"other\"} 1\n"));
    assert!(scrape.contains("xrplite_history_failed_batches_total 1\n"));
    assert!(scrape.contains("xrplite_history_batch_ms_total 123\n"));
    assert!(scrape.contains("xrplite_history_peer_failure_total 1\n"));
    assert!(scrape.contains("xrplite_join_peer_success_total 1\n"));
    assert!(scrape.contains("xrplite_history_active 0\n"));
    assert!(scrape.contains("xrplite_repair_committed_total 0\n"));
    assert!(scrape.contains("xrplite_live_attempts_total 0\n"));
    assert!(scrape.contains("xrplite_first_retained "));
    assert!(scrape.contains("xrplite_list_refresh_age_seconds "));
    assert!(scrape.contains("xrplite_low_latency_enabled 0\n"));
    assert!(scrape.contains("xrplite_direct_wait_enabled 0\n"));
    assert!(scrape.contains("xrplite_direct_waits_total 0\n"));
    assert!(scrape.contains("xrplite_direct_announcements_total 0\n"));
    // Account for the maximum rendered decimal width, replacing the
    // fixture value. Durations can exceed u64 once scaled to ms or us.
    let mut worst = 0;
    for line in scrape.lines() {
        let (key, value) = line.split_once(' ').unwrap();
        let width = match key.strip_prefix("xrplite_").unwrap() {
            "observer_quarantined" | "lists_ready" | "history_paused" | "join_pending" => 1,
            k if k.ends_with("_enabled") => 1,
            "network_id"
            | "unanchored_hint"
            | "bodies_through"
            | "first_retained"
            | "list_refresh_age_seconds"
            | "direct_latest_sequence"
            | "direct_slowest_sequence" => 10,
            "direct_samples" | "direct_support_samples" => 3, // 256-slot window
            k if k.starts_with("direct_") && k.ends_with("_us") => {
                Duration::MAX.as_micros().to_string().len()
            }
            k if k.starts_with("direct_") && k.contains("_ms_p") || k == "history_stalled_ms" => {
                Duration::MAX.as_millis().to_string().len()
            }
            _ => 20,
        };
        assert!(
            value.len() <= width && value.bytes().all(|b| b.is_ascii_digit()),
            "{key}"
        );
        worst += key.len() + width + 2; // space and newline
    }
    // Reserve periodic resources, history progress and optional warning timestamps.
    eprintln!("Maximum metrics size with reserve {} bytes", worst + 2048);
    assert!(
        worst + 2048 < 14336,
        "maximum scrape with reserve {}",
        worst + 2048
    );
}

#[test]
fn publication_wakes_idle_client() {
    let signals = Signals::default();
    let (rx, tx) = UnixDatagram::pair().unwrap();
    tx.set_nonblocking(true).unwrap();
    let tx = Arc::new(tx);
    signals.register(&tx).unwrap();
    rx.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let start = Instant::now();
    signals.publish();
    assert_eq!(rx.recv(&mut [0]).unwrap(), 1);
    eprintln!("Local publication signal {:?}", start.elapsed());
    for _ in 0..1000 {
        signals.publish();
    }
    drop(tx);
    signals.publish();
    assert!(signals.0.lock().unwrap().is_empty());
}

#[test]
fn published_tip_reaches_idle_websocket() {
    // The signed fixture already contains both bodies. Model the instant
    // the durable writer releases the tip lock and signals the subscribers.
    let dir = support::Paths::new();
    let state = rpc::fixture_state(Some(&dir), u32::MAX);
    let listener = bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let server_state = state.clone();
    let signal = stop.clone();
    let authority = worker::lock(&state).unwrap().authority.clone().unwrap();
    let traffic = authority.lock().unwrap().traffic.clone();
    let server = thread::spawn(move || {
        serve(
            vec![(listener, true, None)],
            server_state,
            signal,
            8,
            Log { level: Level::Warn },
        )
    });
    let mut delays = Vec::new();
    for _ in 0..24 {
        worker::lock(&state).unwrap().chain().unwrap().through = 43;
        let client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut ws = tungstenite::client(format!("ws://{addr}/"), client)
            .unwrap()
            .0;
        ws.send(Message::text(
            r#"{"command":"subscribe","streams":["ledger"]}"#,
        ))
        .unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&ws.read().unwrap().into_data()).unwrap();
        assert_eq!(snapshot["result"]["ledger_index"], 43);
        thread::sleep(Duration::from_millis(10));
        worker::lock(&state).unwrap().chain().unwrap().through = 44;
        let released = Instant::now();
        traffic.notifications.publish();
        let msg = ws.read().unwrap();
        delays.push(released.elapsed());
        let event: serde_json::Value = serde_json::from_slice(&msg.into_data()).unwrap();
        assert_eq!(event["type"], "ledgerClosed");
        assert_eq!(event["ledger_index"], 44);
        ws.close(None).unwrap();
    }
    stop.store(true, Ordering::Release);
    server.join().unwrap().unwrap();
    delays.sort_unstable();
    eprintln!(
        "24 fixture release-to-receipt events, median {:?}, p95 {:?}",
        delays[11], delays[22]
    );
}

#[test]
fn bounded_client_budget_recovers_after_saturation() {
    let mut budget = Budget(Instant::now(), 0);
    for _ in 0..64 {
        assert!(budget.take());
    }
    assert!(!budget.take());
    budget.0 = Instant::now() - Duration::from_secs(1);
    assert!(budget.take());
}
