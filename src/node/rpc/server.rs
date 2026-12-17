//! Local, non-browser clients only. One POST per connection. Bounded WS sessions.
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
fn local(host: &str, port: u16) -> bool {
    [
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
        format!("localhost:{port}"),
    ]
    .contains(&host.to_lowercase())
}
fn metrics(state: &Shared) -> Result<String> {
    use std::fmt::Write;
    let s = worker::lock(state)?;
    require(s.metrics, "disabled")?;
    let mut out = String::new();
    writeln!(out, "xrplite_network_id {}", s.network)?;
    if let Some(h) = s.hint {
        writeln!(out, "xrplite_unanchored_hint {h}")?;
    }
    let mut traffic = None;
    if let Some(live) = &s.authority {
        let c = live.lock().map_err(|_| "live evidence lock")?;
        traffic = Some(c.traffic.clone());
        use std::sync::atomic::Ordering::Relaxed;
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
        t.acquisition.render(&mut out)?;
        if let Ok(periodic) = t.periodic.lock() {
            out.push_str(&periodic);
        }
    }
    Ok(out)
}
fn http(mut stream: Timed, state: &Shared, port: u16, log: Log) -> Result<()> {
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
                    !host && local(std::str::from_utf8(field.value)?, port),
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
fn ws(
    stream: Timed,
    state: &Shared,
    port: u16,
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
        stream,
        |r: &Request, response: Response| {
            let headers = r.headers();
            if r.uri() != "/"
                || headers.contains_key("origin")
                || headers.get_all("host").iter().count() != 1
                || !headers
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|h| local(h, port))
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
    let until = Instant::now() + Duration::from_secs(3600);
    let mut sub = rpc::Subscription::default();
    let mut count = 0;
    while Instant::now() < until && count < 4096 && !stop.load(Ordering::Relaxed) {
        socket.get_mut().1 = Instant::now() + Duration::from_millis(300);
        let msg = socket.read();
        socket.get_mut().1 = Instant::now() + Duration::from_secs(5);
        match msg {
            Ok(Message::Text(s)) => {
                require(budget.lock().map_err(|_| "RPC budget")?.take(), "RPC rate")?;
                count += 1;
                let reply =
                    String::from_utf8(rpc::response(state, s.as_bytes(), Some(&mut sub), log))?;
                socket.get_mut().1 = Instant::now() + Duration::from_secs(5);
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
        for event in rpc::notifications(state, &mut sub)? {
            socket.send(Message::text(serde_json::to_string(&event)?))?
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
            (bind, None) => bind.is_loopback(),
            _ => false,
        },
        "use loopback or private IPv4 with a trusted proxy",
    )
}
fn allowed(remote: IpAddr, proxy: Option<Ipv4Addr>) -> bool {
    proxy.map_or_else(|| remote.is_loopback(), |ip| remote == IpAddr::V4(ip))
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
            if !allowed(remote.ip(), *proxy)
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
            let port = l.local_addr()?.port();
            let is_ws = *is_ws;
            let (s, flag, a) = (state.clone(), stop.clone(), active.clone());
            let failed = failed.clone();
            let budget = budget.clone();
            a.fetch_add(1, Ordering::Relaxed);
            thread::Builder::new()
                .name("local-rpc".into())
                .spawn(move || {
                    let stream = Timed(tcp, Instant::now() + Duration::from_secs(5));
                    let result = if is_ws {
                        ws(stream, &s, port, &flag, log, &budget)
                    } else {
                        http(stream, &s, port, log)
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
        assert!(allowed("192.168.1.9".parse().unwrap(), proxy));
        assert!(!allowed("192.168.1.10".parse().unwrap(), proxy));
        let mut b = Budget(Instant::now(), 0);
        for _ in 0..64 {
            assert!(b.take());
        }
        assert!(!b.take());
    }
    #[test]
    fn transports() {
        assert!(bind("0.0.0.0:0".parse().unwrap(), None).is_err());
        let bind_local = || bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let (http, ws) = (bind_local(), bind_local());
        let (a, b) = (http.local_addr().unwrap(), ws.local_addr().unwrap());
        let state = Arc::new(Mutex::new(worker::State {
            metrics: false,
            accounts: None,
            native: None,
            authority: None,
            network: 1,
            hint: Some(100),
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
            "POST / HTTP/1.1\r\nHost: {a}\r\nContent-Length: {}\r\n\r\n{req}",
            req.len()
        )
        .unwrap();
        let mut body = String::new();
        s.read_to_string(&mut body).unwrap();
        assert!(body.contains("disconnected"));
        assert!(!body.contains("validated_ledger"));
        let mut m = TcpStream::connect(a).unwrap();
        m.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write!(m, "GET /metrics HTTP/1.1\r\nHost: {a}\r\n\r\n").unwrap();
        let mut reply = String::new();
        m.read_to_string(&mut reply).unwrap();
        assert!(reply.contains("xrplite_unanchored_hint 100"));
        assert!(!reply.contains("xrplite_bodies_through"));
        let (mut ws, _) =
            tungstenite::client(format!("ws://{b}/"), TcpStream::connect(b).unwrap()).unwrap();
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
    let (st, c) = chain::rpc_fixture(&dir);
    let a = &c.traffic.acquisition;
    let history = a.get(Work::History);
    let _ = history.attempt::<()>(|| Err("arbitrary remote text".into()));
    history.finish(Duration::from_millis(123), true);
    history.request(false);
    a.get(Work::Join).request(true);
    let state = Arc::new(std::sync::Mutex::new(worker::State {
        metrics: true,
        accounts: None,
        native: Some(st),
        authority: Some(Arc::new(std::sync::Mutex::new(c))),
        network: 0,
        hint: None,
        max_age: 30,
    }));
    let scrape = metrics(&state).unwrap();
    assert!(!scrape.contains("arbitrary"));
    assert!(scrape.contains("xrplite_history_errors_total{reason=\"other\"} 1\n"));
    assert!(scrape.contains("xrplite_history_failed_batches_total 1\n"));
    assert!(scrape.contains("xrplite_history_batch_ms_total 123\n"));
    assert!(scrape.contains("xrplite_history_peer_failure_total 1\n"));
    assert!(scrape.contains("xrplite_join_peer_success_total 1\n"));
    assert!(scrape.contains("xrplite_history_active 0\n"));
    assert!(scrape.contains("xrplite_repair_committed_total 0\n"));
    assert!(scrape.contains("xrplite_live_attempts_total 0\n"));
    assert!(scrape.len() + 20 * scrape.lines().count() + 1024 < 12288);
}
