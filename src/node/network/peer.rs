//! Outbound only. TLS binds a node identity, never an authority.
mod observer;
use crate::*;
use base64::prelude::*;
use openssl::ssl::{SslConnector, SslMethod, SslOptions, SslStream, SslVerifyMode, SslVersion};
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey, ecdsa::Signature};
use sha2::Sha256;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};
pub struct Timed(pub TcpStream, pub Instant);
impl Timed {
    fn timeout(&self) -> io::Result<Option<Duration>> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(Some(left.min(Duration::from_secs(5))))
    }
}
impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.set_read_timeout(self.timeout()?)?;
        self.0.read(b)
    }
}
impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.set_write_timeout(self.timeout()?)?;
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
pub type Stream = SslStream<Timed>;

fn fresh() -> Result<SecretKey> {
    let mut raw = [0; 32];
    openssl::rand::rand_priv_bytes(&mut raw)?;
    let key = SecretKey::from_byte_array(raw);
    raw.fill(0);
    Ok(key.map_err(|_| "invalid node key")?)
}
pub fn identity(dir: Option<&Path>) -> Result<SecretKey> {
    let Some(dir) = dir else { return fresh() };
    if !dir.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    let d = fs::symlink_metadata(dir)?;
    require(
        d.is_dir() && d.mode() & 0o077 == 0,
        "need private identity directory",
    )?;
    let path = dir.join("overlay.key");
    if !path.try_exists()? {
        let key = fresh()?;
        let mut out = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        out.write_all(key.as_ref())?;
        out.sync_all()?;
        File::open(dir)?.sync_all()?;
    }
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    require(
        meta.is_file()
            && meta.uid() == d.uid()
            && meta.nlink() == 1
            && meta.mode() & 0o077 == 0
            && meta.len() == 32,
        "invalid or exposed identity file",
    )?;
    let mut raw = [0; 32];
    f.read_exact(&mut raw)?;
    let key = SecretKey::from_byte_array(raw);
    raw.fill(0);
    Ok(key.map_err(|_| "invalid node key")?)
}
fn cookie(a: &[u8], b: &[u8]) -> Result<[u8; 32]> {
    require(
        (12..=1024).contains(&a.len()) && (12..=1024).contains(&b.len()) && a != b,
        "invalid TLS binding",
    )?;
    let mut x = Sha512::digest(a);
    for (v, w) in x.iter_mut().zip(Sha512::digest(b)) {
        *v ^= w;
    }
    Ok(Sha512::digest(x)[..32].try_into()?)
}
fn token(pk: &PublicKey) -> String {
    let mut raw = [0; 38];
    raw[0] = 28;
    raw[1..34].copy_from_slice(&pk.serialize());
    let sum = Sha256::digest(Sha256::digest(&raw[..34]));
    raw[34..].copy_from_slice(&sum[..4]);
    bs58::encode(raw)
        .with_alphabet(bs58::Alphabet::RIPPLE)
        .into_string()
}
fn verify(
    data: &[u8],
    net: u32,
    time: u32,
    local: &PublicKey,
    binding: [u8; 32],
    addr: SocketAddr,
) -> Result<()> {
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut response = httparse::Response::new(&mut headers);
    require(
        response.parse(data)?.is_complete() && response.version == Some(1),
        "invalid upgrade",
    )?;
    if response.code != Some(101) {
        return Err(format!("upgrade rejected HTTP {}", response.code.unwrap_or(0)).into());
    }
    let mut fields = BTreeMap::new();
    for h in response.headers.iter() {
        require(
            fields
                .insert(
                    h.name.to_ascii_lowercase(),
                    std::str::from_utf8(h.value)?.trim(),
                )
                .is_none(),
            "duplicate header",
        )?;
    }
    let get = |k: &str| fields.get(k).copied().ok_or("missing upgrade header");
    require(
        get("connection")?.eq_ignore_ascii_case("upgrade")
            && get("connect-as")?.eq_ignore_ascii_case("peer")
            && matches!(get("upgrade")?, "XRPL/2.2" | "XRPL/2.3"),
        "unsupported protocol",
    )?;
    require(
        !fields.contains_key("transfer-encoding")
            && !fields.contains_key("content-length")
            && fields.get("x-protocol-ctl").is_none_or(|v| v.is_empty()),
        "unexpected upgrade options",
    )?;
    // xrpld may omit Network-ID for mainnet. This never authenticates a network.
    require(
        match fields.get("network-id") {
            Some(n) => n.parse::<u32>()? == net,
            None => net == 0,
        },
        "wrong network",
    )?;
    require(
        get("network-time")?.parse::<u32>()?.abs_diff(time) <= 20,
        "peer clock",
    )?;
    if let Some(ip) = fields.get("local-ip") {
        require(
            ip.parse::<std::net::IpAddr>()? == addr.ip(),
            "wrong peer address",
        )?;
    }
    let encoded = get("public-key")?;
    let mut raw = [0; 38];
    require(
        encoded.len() <= 54
            && bs58::decode(encoded)
                .with_alphabet(bs58::Alphabet::RIPPLE)
                .onto(&mut raw[..])?
                == 38,
        "node length",
    )?;
    let key = PublicKey::from_slice(&raw[1..34]).map_err(|_| "bad peer key")?;
    require(token(&key) == encoded && &key != local, "bad node identity")?;
    let mut sig = Signature::from_der(&BASE64_STANDARD.decode(get("session-signature")?)?)
        .map_err(|_| "signature format")?;
    sig.normalize_s();
    Secp256k1::verification_only()
        .verify_ecdsa(Message::from_digest(binding), &sig, &key)
        .map_err(|_| "session signature")?;
    Ok(())
}
// Allow concurrent seed, publisher and fallback lookups. A timed-out
// lookup keeps its permit until the operating system actually returns.
struct DnsSlot;
static RESOLVERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
impl DnsSlot {
    fn acquire() -> Result<Self> {
        use std::sync::atomic::Ordering::Relaxed;
        RESOLVERS
            .try_update(Relaxed, Relaxed, |n| (n < 3).then_some(n + 1))
            .map_err(|_| "resolver busy")?;
        Ok(Self)
    }
}
impl Drop for DnsSlot {
    fn drop(&mut self) {
        RESOLVERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}
#[test]
fn simultaneous_seed_and_list_lookups() {
    let permits = [
        DnsSlot::acquire().unwrap(),
        DnsSlot::acquire().unwrap(),
        DnsSlot::acquire().unwrap(),
    ];
    assert!(DnsSlot::acquire().is_err());
    drop(permits);
    assert!(DnsSlot::acquire().is_ok());
}
pub fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    use std::net::ToSocketAddrs;
    let slot = DnsSlot::acquire()?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let host = host.to_owned();
    std::thread::spawn(move || {
        let addresses = (host.as_str(), port)
            .to_socket_addrs()
            .map(|a| a.take(128).filter(|x| public(*x)).collect());
        drop(slot);
        let _ = tx.send(addresses);
    });
    Ok(rx.recv_timeout(Duration::from_secs(5))??)
}
pub fn public(addr: SocketAddr) -> bool {
    let std::net::IpAddr::V4(ip) = addr.ip() else {
        return false;
    };
    let [a, b, ..] = ip.octets();
    addr.port() > 0
        && a > 0
        && a < 224
        && !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !(a == 100 && (64..128).contains(&b))
        && !(a == 198 && (b == 18 || b == 19))
        && !(a == 192 && b == 0)
}
pub fn connect(addr: SocketAddr, net: u32, key: &SecretKey) -> Result<Stream> {
    require(public(addr), "public IPv4 peer required")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    let tcp = Timed(tcp, Instant::now() + Duration::from_secs(10));
    let mut ctx = SslConnector::builder(SslMethod::tls_client())?;
    ctx.set_min_proto_version(Some(SslVersion::TLS1_2))?;
    ctx.set_options(SslOptions::NO_RENEGOTIATION);
    // Overlay certificates are self-signed. Require signed TLS binding below.
    ctx.set_verify(SslVerifyMode::NONE);
    let mut tls = ctx
        .build()
        .configure()?
        .verify_hostname(false)
        .connect(&addr.ip().to_string(), tcp)
        .map_err(|_| "peer TLS handshake")?;
    let (mut a, mut b) = ([0; 1024], [0; 1024]);
    let n = tls.ssl().finished(&mut a);
    let m = tls.ssl().peer_finished(&mut b);
    let hash = cookie(a.get(..n).ok_or("finished")?, b.get(..m).ok_or("finished")?)?;
    let secp = Secp256k1::new();
    let pk = key.public_key(&secp);
    let sig = BASE64_STANDARD.encode(
        secp.sign_ecdsa(Message::from_digest(hash), key)
            .serialize_der(),
    );
    write!(
        tls,
        "GET / HTTP/1.1\r\nHost: {addr}\r\nUser-Agent: XRPLite/0.1.0\r\nUpgrade: XRPL/2.2, XRPL/2.3\r\nConnection: Upgrade\r\nConnect-As: Peer\r\nCrawl: private\r\nNetwork-ID: {net}\r\nNetwork-Time: {}\r\nPublic-Key: {}\r\nSession-Signature: {sig}\r\n\r\n",
        now()?,
        token(&pk)
    )?;
    let mut data = Vec::new();
    let start = Instant::now();
    while !data.ends_with(b"\r\n\r\n") {
        require(
            data.len() < 16384 && start.elapsed() < Duration::from_secs(6),
            "upgrade limit",
        )?;
        let mut c = [0];
        tls.read_exact(&mut c)?;
        data.push(c[0]);
    }
    verify(&data, net, now()?, &pk, hash, addr)?;
    Ok(tls)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binding() {
        let a: Vec<_> = (0..12).collect();
        assert_eq!(
            hex(&cookie(&a, b"peer-finished").unwrap()),
            "FFEB0118F506EC22CA4BC8A8CC7F6866E6479D5394ED7CAE7E97982E5D035222"
        );
        assert!(cookie(&a, &a).is_err());
    }
    #[test]
    fn private_key_file() {
        use std::os::unix::fs::PermissionsExt;
        let p =
            std::env::temp_dir().join(format!("xrl-id-{}-{}", std::process::id(), now().unwrap()));
        let a = identity(Some(&p)).unwrap();
        assert!(a == identity(Some(&p)).unwrap());
        assert!(a != identity(None).unwrap());
        let file = p.join("overlay.key");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(identity(Some(&p)).is_err());
        fs::remove_file(file).unwrap();
        fs::remove_dir(p).unwrap();
    }
    #[test]
    fn signed_upgrade() {
        let secp = Secp256k1::new();
        let remote = fresh().unwrap();
        let other = fresh().unwrap().public_key(&secp);
        let pk = remote.public_key(&secp);
        let sig = BASE64_STANDARD.encode(
            secp.sign_ecdsa(Message::from_digest([4; 32]), &remote)
                .serialize_der(),
        );
        let raw = format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: XRPL/2.3\r\nConnect-As: Peer\r\nNetwork-ID: 1\r\nNetwork-Time: 400\r\nPublic-Key: {}\r\nSession-Signature: {sig}\r\n\r\n",
            token(&pk)
        );
        let check = |net, t, k, h| {
            verify(
                raw.as_bytes(),
                net,
                t,
                k,
                [h; 32],
                "1.1.1.1:51235".parse().unwrap(),
            )
        };
        assert!(check(1, 420, &other, 4).is_ok());
        assert!(check(2, 400, &other, 4).is_err());
        assert!(check(1, 421, &other, 4).is_err());
        assert!(check(1, 400, &pk, 4).is_err());
        assert!(check(1, 400, &other, 5).is_err());
    }
}

// A live /24 is an isolation heuristic, never a vote or an operator identity.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Live,
    Observer,
    Body,
    Early,
    Idle,
    Other,
}

const SLOW_WINDOW: Duration = Duration::from_secs(30);
#[derive(Default)]
struct SlowReplies {
    count: u8,
    last: Option<Instant>,
}
impl SlowReplies {
    fn active(&self, at: Instant) -> bool {
        self.count >= 3
            && self
                .last
                .is_some_and(|t| at.saturating_duration_since(t) < SLOW_WINDOW)
    }
    fn record(&mut self, elapsed: Duration, at: Instant) {
        if elapsed < Duration::from_millis(500) {
            *self = Self::default();
            return;
        }
        if self
            .last
            .is_none_or(|t| at.saturating_duration_since(t) >= SLOW_WINDOW)
        {
            self.count = 0;
        }
        self.count = self.count.saturating_add(1);
        self.last = Some(at);
    }
}
struct Quality {
    live_cost: Option<(Instant, u64)>,
    slow: SlowReplies,
    live_timeout_until: Option<Instant>,
    idle_proof_after: Instant,
    busy_until: Instant,
    observer_busy: u8,
    retry: Instant,
    failures: u32,
    millis: u64,
}
#[derive(Default)]
pub struct Book {
    reserved: std::collections::BTreeSet<std::net::IpAddr>,
    ranges: BTreeMap<SocketAddr, (u32, u32, Instant)>,
    quality: BTreeMap<SocketAddr, Quality>,
    pub failures: u64,
    pub live_switches: u64,
    pub slow_switches: u64,
    slow_switch: Option<Instant>,
    by_role: [u64; 6],
    live_timeouts: u64,
    busy_responses: u64,
    observer: observer::Pace,
    seen: BTreeMap<SocketAddr, Instant>,
    sources: BTreeMap<SocketAddr, std::collections::BTreeSet<u32>>,
}
fn prefix(a: SocketAddr) -> u32 {
    match a.ip() {
        std::net::IpAddr::V4(ip) => u32::from(ip) >> 8,
        _ => 0,
    }
}
impl Book {
    pub fn range(&mut self, a: SocketAddr, first: u32, last: u32) {
        if first > 0 && first <= last {
            self.ranges.insert(a, (first, last, Instant::now()));
        } else {
            self.ranges.remove(&a);
        }
    }
    fn rank(&self, a: &SocketAddr, seq: Option<u32>, at: Instant) -> u8 {
        match (seq, self.ranges.get(a)) {
            (Some(n), Some((lo, hi, seen)))
                if at.saturating_duration_since(*seen) < Duration::from_secs(120) =>
            {
                if (*lo..=*hi).contains(&n) { 0 } else { 2 }
            }
            _ => 1,
        }
    }
    // Preserve route order on ties. A hint only ranks eligible routes.
    pub fn history_rank(&self, seeds: &[SocketAddr], seq: u32, at: Instant) -> u8 {
        self.select_except(seeds, 0, at, Some(seq), None)
            .map_or(3, |i| self.rank(&seeds[i], Some(seq), at))
    }
    pub fn recently_serves(&self, addr: SocketAddr, n: u32) -> bool {
        self.ranges.get(&addr).is_some_and(|&(lo, hi, t)| {
            t.elapsed() < Duration::from_secs(5) && (lo..=hi).contains(&n)
        }) && self
            .quality
            .get(&addr)
            .is_some_and(|q| q.failures == 0 && q.retry <= Instant::now())
    }
    // Status ranges can lag a signed successor by one close. This is only
    // a scheduling hint for a bounded header request on an existing route.
    pub fn early_route(&self, addr: SocketAddr, n: u32) -> bool {
        self.recently_serves(addr, n)
            || n.checked_sub(1)
                .is_some_and(|parent| self.recently_serves(addr, parent))
    }
    pub fn providers(&self, seq: u32) -> usize {
        let now = Instant::now();
        self.ranges
            .keys()
            .filter(|a| self.rank(a, Some(seq), now) == 0)
            .count()
    }
    #[cfg(test)]
    pub fn select(
        &self,
        seeds: &[SocketAddr],
        cursor: usize,
        at: Instant,
        seq: Option<u32>,
    ) -> Option<usize> {
        self.select_except(seeds, cursor, at, seq, None)
    }
    pub fn select_except(
        &self,
        seeds: &[SocketAddr],
        cursor: usize,
        at: Instant,
        seq: Option<u32>,
        excluded: Option<SocketAddr>,
    ) -> Option<usize> {
        (0..seeds.len())
            .map(|d| (cursor + d) % seeds.len())
            .filter(|i| excluded.is_none_or(|addr| addr.ip() != seeds[*i].ip()))
            .filter(|i| self.quality.get(&seeds[*i]).is_none_or(|q| q.retry <= at))
            .min_by_key(|i| {
                (
                    self.rank(&seeds[*i], seq, at),
                    self.quality
                        .get(&seeds[*i])
                        .map_or(0, |q| q.millis + u64::from(q.failures) * 2000),
                )
            })
    }
    pub fn live_sample(&mut self, addr: SocketAddr, cost: Option<u64>) {
        if let Some(q) = self.quality.get_mut(&addr) {
            q.live_cost = cost.map(|ms| (Instant::now(), ms));
        }
    }
    pub fn direct_reply(&mut self, addr: SocketAddr, elapsed: Duration, at: Instant) {
        if let Some(q) = self.quality.get_mut(&addr) {
            q.slow.record(elapsed, at);
        }
    }
    // Losing an idle reply retires the socket, not the signed parent. Suppress
    // speculation on this route even if ordinary work succeeds during recovery.
    pub fn idle_proof_failed(
        &mut self,
        addr: SocketAddr,
        error: &(dyn std::error::Error + 'static),
        elapsed: Duration,
    ) {
        self.result(addr, Role::Early, Some(error), elapsed);
        if let Some(q) = self.quality.get_mut(&addr) {
            q.idle_proof_after = Instant::now() + Duration::from_secs(30);
        }
    }
    pub fn idle_proof_ready(&self, addr: SocketAddr, at: Instant) -> bool {
        self.quality
            .get(&addr)
            .is_none_or(|q| q.idle_proof_after <= at)
    }
    pub fn live_route(
        &mut self,
        seeds: &[SocketAddr],
        cursor: usize,
        seq: u32,
        excluded: Option<SocketAddr>,
        warm: Option<SocketAddr>,
    ) -> Option<usize> {
        let at = Instant::now();
        let measured = |a| {
            let q = self.quality.get(&a)?;
            let (when, cost) = q.live_cost?;
            (q.failures == 0 && at.saturating_duration_since(when) < Duration::from_secs(120))
                .then_some(cost)
        };
        let current = warm.and_then(measured);
        let slow = |a| self.quality.get(&a).is_some_and(|q| q.slow.active(at));
        let replace_slow = warm.is_some_and(slow)
            && excluded.is_none()
            && self
                .slow_switch
                .is_none_or(|t| at.saturating_duration_since(t) >= SLOW_WINDOW);
        let (preferred, faster, replacement, _) = (0..seeds.len())
            .map(|i| (i + cursor) % seeds.len())
            .filter(|&i| excluded.is_none_or(|a| a.ip() != seeds[i].ip()))
            .filter(|&i| self.quality.get(&seeds[i]).is_none_or(|q| q.retry <= at))
            .map(|i| {
                let a = seeds[i];
                // Range advertisements often trail the newest close. Do not
                // churn a healthy session on the basis of small differences.
                let rank = match self.ranges.get(&a) {
                    Some(&(lo, hi, t))
                        if at.saturating_duration_since(t) < Duration::from_secs(30) =>
                    {
                        if lo > seq || seq.saturating_sub(hi) > 2 {
                            2
                        } else {
                            0
                        }
                    }
                    _ => 1,
                };
                let cost = self
                    .quality
                    .get(&a)
                    .map_or(1000, |q| q.millis + u64::from(q.failures) * 2000);
                let recent_timeout = self
                    .quality
                    .get(&a)
                    .and_then(|q| q.live_timeout_until)
                    .is_some_and(|until| until > at);
                let recovering = !self.idle_proof_ready(a, at);
                let sample = measured(a);
                let delayed = slow(a);
                // Healthy warm sessions still require a measured advantage.
                let faster = rank == 0
                    && !recent_timeout
                    && !recovering
                    && !delayed
                    && sample
                        .zip(current)
                        .is_some_and(|(ms, old)| ms.saturating_add(300) < old);
                // After repeated slow replies, allow an unmeasured reserved
                // route for the next normal operation. Never dial to sample.
                let replacement = replace_slow
                    && rank != 2
                    && !recent_timeout
                    && !recovering
                    && !delayed
                    && self.quality.get(&a).is_none_or(|q| q.failures == 0)
                    && sample.zip(current).is_none_or(|(ms, old)| ms < old);
                let score = (
                    rank == 2,
                    !faster,
                    !replacement,
                    Some(a) != warm,
                    recent_timeout,
                    recovering,
                    delayed,
                    rank,
                    sample.unwrap_or(cost),
                );
                (i, faster, replacement, score)
            })
            .min_by_key(|&(_, _, _, score)| score)?;
        if replacement {
            self.slow_switch = Some(at);
            self.slow_switches = self.slow_switches.saturating_add(1);
        }
        if faster || replacement {
            self.live_switches = self.live_switches.saturating_add(1);
        }
        Some(preferred)
    }
    pub fn failure_summary(&self) -> String {
        let [live, observer, body, early, idle, other] = self.by_role;
        format!(
            "live {live} ({} timeouts), observer {observer}, body {body}, early {early}, idle {idle}, other {other}, {} busy responses, {}",
            self.live_timeouts,
            self.busy_responses,
            self.observer.summary()
        )
    }

    pub fn result(
        &mut self,
        a: SocketAddr,
        role: Role,
        error: Option<&(dyn std::error::Error + 'static)>,
        elapsed: Duration,
    ) {
        use telemetry::acquisition::Failure;
        let failure = error.map(Failure::classify);
        let rate_limited = failure == Some(Failure::Busy)
            && error.is_some_and(|e| e.to_string() == "upgrade rejected HTTP 429");
        self.outcome_for(a, role, failure, rate_limited, elapsed)
    }
    pub fn outcome(&mut self, a: SocketAddr, ok: bool, elapsed: Duration) {
        self.outcome_for(
            a,
            Role::Body,
            (!ok).then_some(telemetry::acquisition::Failure::Other),
            false,
            elapsed,
        )
    }
    fn outcome_for(
        &mut self,
        a: SocketAddr,
        role: Role,
        failure: Option<telemetry::acquisition::Failure>,
        rate_limited: bool,
        elapsed: Duration,
    ) {
        use telemetry::acquisition::Failure;
        let now = Instant::now();
        let q = self.quality.entry(a).or_insert(Quality {
            live_cost: None,
            slow: SlowReplies::default(),
            live_timeout_until: None,
            idle_proof_after: now,
            busy_until: now,
            observer_busy: 0,
            retry: now,
            failures: 0,
            millis: 0,
        });
        if failure.is_none() {
            if role == Role::Observer {
                q.observer_busy = 0;
            }
            if role == Role::Live {
                q.live_timeout_until = None;
            }
            let ms = elapsed.as_millis().clamp(1, 60000) as u64;
            q.millis = if q.millis == 0 {
                ms
            } else {
                (3 * q.millis + ms) / 4
            };
            q.failures = 0;
            q.retry = now.max(q.busy_until);
        } else {
            self.seen.remove(&a);
            self.failures = self.failures.saturating_add(1);
            q.failures = (q.failures + 1).min(6);
            let counter = &mut self.by_role[role as usize];
            *counter = counter.saturating_add(1);
            q.retry = now + Duration::from_secs((1 << q.failures).min(60));
            if failure == Some(Failure::Busy) {
                self.busy_responses = self.busy_responses.saturating_add(1);
                let delay = if role == Role::Observer {
                    self.observer.busy(now, rate_limited, &mut q.observer_busy)
                } else {
                    Duration::from_secs(30)
                };
                q.busy_until = q.busy_until.max(now + delay);
            }
            q.retry = q.retry.max(q.busy_until);
            if role == Role::Live && failure == Some(Failure::Timeout) {
                self.live_timeouts = self.live_timeouts.saturating_add(1);
                // A soft preference after normal cooldown. A lone eligible
                // route remains usable even if it recently timed out.
                q.live_timeout_until = Some(now + Duration::from_secs(60));
            }
        }
    }
    pub fn seen(&mut self, a: SocketAddr) {
        self.seen
            .retain(|_, t| t.elapsed() < Duration::from_secs(20));
        if self.seen.len() < 128 {
            self.seen.insert(a, Instant::now());
        }
    }
    pub fn recent(&self) -> usize {
        self.seen
            .values()
            .filter(|t| t.elapsed() < Duration::from_secs(20))
            .count()
    }
    pub fn diversity(&self) -> usize {
        self.diversity_at(Instant::now())
    }
    fn diversity_at(&self, at: Instant) -> usize {
        self.seen
            .iter()
            .filter(|(_, t)| at.saturating_duration_since(**t) < Duration::from_secs(20))
            .map(|(a, _)| prefix(*a))
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }
    pub fn advertise(&mut self, from: SocketAddr, raw: &[u8]) -> Result<()> {
        require(raw.len() <= 16384, "peer advertisement size")?;
        let f = wire::Fields::parse(raw, &[1], &[], 3)?;
        require(f.num(1)? == Some(2) && f.many.len() <= 256, "peer version")?;
        for v in f.many {
            let e = wire::Fields::parse(v, &[2], &[1], 0)?;
            if let Some(1..=6) = e.num(2)?
                && let Ok(addr) = std::str::from_utf8(e.get(1)?)?.parse::<SocketAddr>()
                && public(addr)
                && matches!(addr.port(), 2459 | 51235)
                && prefix(addr) != prefix(from)
                && (self.sources.len() < 512 || self.sources.contains_key(&addr))
            {
                let votes = self.sources.entry(addr).or_default();
                if votes.len() < 2 {
                    votes.insert(prefix(from));
                }
            }
        }
        Ok(())
    }
    pub fn reserve(&mut self, addr: SocketAddr) {
        self.reserved.insert(addr.ip());
    }
    // All slots claim addresses under the collector lock. Only corroborated
    // public advertisements enter this bounded pool, at most once per IP.
    pub fn claim(&mut self, target: Option<u32>) -> Option<SocketAddr> {
        let now = Instant::now();
        let addr = self
            .candidates()
            .filter(|a| !self.reserved.contains(&a.ip()))
            .filter(|a| self.quality.get(a).is_none_or(|q| q.retry <= now))
            .filter(|a| self.rank(a, target, now) < 2)
            .min_by_key(|a| self.rank(a, target, now))?;
        self.reserve(addr);
        Some(addr)
    }
    pub fn candidates(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.sources
            .iter()
            .filter(|(_, s)| s.len() >= 2)
            .map(|(addr, _)| *addr)
    }
}
#[test]
fn early_header_requires_a_recent_healthy_route() {
    let mut b = Book::default();
    let addr = "1.1.1.1:1".parse().unwrap();
    b.range(addr, 10, 12);
    assert!(!b.early_route(addr, 13));
    b.result(addr, Role::Live, None, Duration::from_millis(10));
    assert!(b.early_route(addr, 12));
    assert!(b.early_route(addr, 13));
    assert!(!b.recently_serves(addr, 13));
    assert!(!b.early_route(addr, 14));
    b.result(addr, Role::Live, Some(&wire::Timeout), Duration::ZERO);
    assert!(!b.early_route(addr, 13));
}
#[test]
fn idle_proof_failure_suppresses_only_speculation_on_that_peer() {
    let mut b = Book::default();
    let seeds = ["1.1.1.1:1", "8.8.8.8:1"].map(|a| a.parse().unwrap());
    let a = seeds[0];
    b.idle_proof_failed(a, &wire::Timeout, Duration::from_millis(750));
    assert_eq!(b.live_route(&[a], 0, 30, None, None), None);
    assert_eq!(b.live_timeouts, 0);
    let after = b.quality[&a].idle_proof_after;
    assert!(b.idle_proof_ready(seeds[1], Instant::now()));
    assert!(!b.idle_proof_ready(a, after - Duration::from_millis(1)));
    assert!(b.idle_proof_ready(a, after));
    // Simulate ordinary success after the transport cooldown.
    b.result(a, Role::Live, None, Duration::from_millis(10));
    assert!(!b.idle_proof_ready(a, Instant::now()));
    assert_eq!(b.live_route(&seeds, 0, 30, None, None), Some(1));
    assert_eq!(b.live_route(&[a], 0, 30, None, None), Some(0));
    assert_eq!(b.live_route(&seeds, 0, 30, None, Some(a)), Some(0));
}
#[test]
fn slow_replies_require_recent_repetition_and_clear_on_recovery() {
    let mut replies = SlowReplies::default();
    let start = Instant::now();
    let slow = Duration::from_millis(500);
    for _ in 0..2 {
        replies.record(slow, start);
        assert!(!replies.active(start));
    }
    let at = start + SLOW_WINDOW;
    replies.record(slow, at);
    assert!(!replies.active(at));
    replies.record(slow, at);
    replies.record(slow, at);
    assert!(replies.active(at));
    assert!(!replies.active(at + SLOW_WINDOW));
    replies.record(Duration::from_millis(499), at);
    assert!(!replies.active(at));
}

#[test]
fn persistent_delay_can_move_normal_work_once_without_probing() {
    let mut b = Book::default();
    let seeds = ["1.1.1.1:1", "8.8.8.8:1", "9.9.9.9:1"].map(|a| a.parse().unwrap());
    let [a, other, _] = seeds;
    let warm = Some(a);
    let delay = Duration::from_millis(600);
    b.result(a, Role::Live, None, delay);
    for _ in 0..2 {
        b.direct_reply(a, delay, Instant::now());
        assert_eq!(b.live_route(&seeds, 0, 30, None, warm), Some(0));
    }
    b.direct_reply(a, delay, Instant::now());
    assert_eq!(b.live_route(&[a], 0, 30, None, warm), Some(0));
    assert_eq!(b.live_route(&seeds[..2], 0, 30, Some(other), warm), Some(0));
    b.range(other, 1, 27);
    assert_eq!(b.live_route(&seeds[..2], 0, 30, None, warm), Some(0));
    b.range(other, 1, 30);
    assert_eq!(b.live_switches, 0);
    assert_eq!(b.live_route(&seeds, 0, 30, None, warm), Some(1));
    assert_eq!((b.live_switches, b.slow_switches, b.failures), (1, 1, 0));
    b.result(other, Role::Live, None, delay);
    for _ in 0..3 {
        b.direct_reply(other, delay, Instant::now());
    }
    // The third endpoint remains available, but no immediate second change.
    assert_eq!(b.live_route(&seeds, 0, 30, None, Some(other)), Some(1));
    b.slow_switch = Some(Instant::now() - SLOW_WINDOW);
    assert_eq!(b.live_route(&seeds, 0, 30, None, Some(other)), Some(2));
}

#[test]
fn slow_peer_preference_respects_cooldown_and_measured_cost() {
    let mut b = Book::default();
    let seeds = ["1.1.1.1:1", "8.8.8.8:1"].map(|a| a.parse().unwrap());
    let [a, other] = seeds;
    for addr in seeds {
        b.result(addr, Role::Live, None, Duration::from_millis(50));
        b.range(addr, 1, 30);
    }
    for _ in 0..3 {
        b.direct_reply(a, Duration::from_millis(750), Instant::now());
    }
    b.live_sample(a, Some(650));
    b.live_sample(other, Some(900));
    assert_eq!(b.live_route(&seeds, 0, 30, None, Some(a)), Some(0));
    b.live_sample(other, Some(100));
    b.result(other, Role::Live, Some(&wire::Timeout), Duration::ZERO);
    assert_eq!(b.live_route(&seeds, 0, 30, None, Some(a)), Some(0));
    b.result(other, Role::Other, None, Duration::ZERO);
    assert_eq!(b.live_route(&seeds, 0, 30, None, Some(a)), Some(0));
    b.result(other, Role::Live, None, Duration::ZERO);
    b.idle_proof_failed(other, &wire::Timeout, Duration::ZERO);
    b.result(other, Role::Live, None, Duration::ZERO);
    assert_eq!(b.live_route(&seeds, 0, 30, None, Some(a)), Some(0));
    assert_eq!(b.live_switches, 0);
}
#[test]
fn warm_route_requires_a_measured_advantage_to_switch() {
    let mut b = Book::default();
    let seeds = ["1.1.1.1:1", "8.8.8.8:1"].map(|a| a.parse().unwrap());
    for a in seeds {
        b.result(a, Role::Live, None, Duration::from_millis(10));
        b.range(a, 1, 30);
    }
    let warm = Some(seeds[0]);
    b.live_sample(seeds[0], Some(900));
    assert_eq!(b.live_route(&seeds, 0, 30, None, warm), Some(0));
    b.live_sample(seeds[1], Some(600));
    assert_eq!(b.live_route(&seeds, 0, 30, None, warm), Some(0));
    b.live_sample(seeds[1], Some(400));
    assert_eq!(b.live_route(&seeds, 0, 30, None, warm), Some(1));
    assert_eq!(b.live_switches, 1);
    assert_eq!(b.live_route(&seeds, 0, 30, Some(seeds[1]), warm), Some(0));
    b.quality.get_mut(&seeds[1]).unwrap().live_cost =
        Some((Instant::now() - Duration::from_secs(121), 400));
    assert_eq!(b.live_route(&seeds, 0, 30, None, warm), Some(0));
}
#[test]
fn scoring_and_recovery() {
    let mut b = Book::default();
    let seeds = [
        "1.1.1.1:51235".parse().unwrap(),
        "8.8.8.8:51235".parse().unwrap(),
    ];
    b.outcome(seeds[0], true, Duration::from_millis(800));
    b.outcome(seeds[1], true, Duration::from_millis(80));
    assert_eq!(b.select(&seeds, 0, Instant::now(), None), Some(1));
    b.range(seeds[0], 1, 10);
    b.range(seeds[1], 11, 12);
    assert_eq!(b.providers(1), 1);
    assert_eq!(b.live_route(&seeds, 0, 12, None, Some(seeds[0])), Some(0));
    assert_eq!(b.live_route(&seeds, 0, 13, None, Some(seeds[0])), Some(1));
    assert_eq!(b.live_route(&seeds, 0, 13, Some(seeds[1]), None), Some(0));
    assert_eq!(b.select(&seeds, 0, Instant::now(), Some(10)), Some(0));
    assert_eq!(
        b.select(
            &seeds,
            0,
            Instant::now() + Duration::from_secs(121),
            Some(10)
        ),
        Some(1)
    );
    b.range(seeds[0], 20, 10);
    assert_eq!(b.providers(1), 0);
    b.seen(seeds[1]);
    b.outcome(seeds[1], false, Duration::ZERO);
    assert_eq!(b.diversity(), 0);
    assert_eq!(b.select(&seeds, 1, Instant::now(), None), Some(0));
    b.outcome(seeds[0], false, Duration::ZERO);
    assert_eq!(b.select(&seeds, 1, Instant::now(), None), None);
    assert_eq!(
        b.select(&seeds, 0, Instant::now() + Duration::from_secs(3), None),
        Some(1)
    );
}
#[test]
fn advertisements() {
    let mut book = Book::default();
    let mut data = vec![8, 2];
    for addr in [
        "127.0.0.1:51235",
        "10.1.1.1:2459",
        "8.8.8.8:80",
        "8.8.8.8:51235",
    ] {
        let mut e = Vec::new();
        wire::bytes(&mut e, 1, addr.as_bytes());
        wire::number(&mut e, 2, 1);
        wire::bytes(&mut data, 3, &e);
    }
    for a in ["1.1.1.1:1", "1.1.1.2:2"] {
        book.advertise(a.parse().unwrap(), &data).unwrap();
    }
    assert_eq!(book.candidates().count(), 0);
    assert!(book.claim(Some(10)).is_none());
    book.advertise("9.9.9.9:3".parse().unwrap(), &data).unwrap();
    assert_eq!(
        book.candidates().collect::<Vec<_>>(),
        vec!["8.8.8.8:51235".parse::<SocketAddr>().unwrap()]
    );
    let candidate = "8.8.8.8:51235".parse().unwrap();
    book.range(candidate, 20, 30);
    assert!(book.claim(Some(10)).is_none());
    assert_eq!(book.claim(Some(20)), Some(candidate));
    assert!(book.claim(None).is_none());
}

#[test]
fn live_timeout_is_soft_and_busy_has_a_minimum_cooldown() {
    let mut b = Book::default();
    let seeds = ["1.1.1.1:1", "8.8.8.8:1"].map(|a| a.parse().unwrap());
    b.result(seeds[0], Role::Live, Some(&wire::Timeout), Duration::ZERO);
    b.result(seeds[0], Role::Other, None, Duration::from_millis(1));
    assert_eq!(b.live_route(&seeds, 0, 30, None, None), Some(1));
    assert_eq!(b.live_route(&seeds[..1], 0, 30, None, None), Some(0));
    b.result(seeds[0], Role::Live, None, Duration::from_millis(1));
    assert_eq!(b.live_route(&seeds, 0, 30, None, None), Some(0));
    let at = Instant::now();
    let error: Box<dyn std::error::Error> = "upgrade rejected HTTP 429".into();
    b.result(
        seeds[0],
        Role::Observer,
        Some(error.as_ref()),
        Duration::ZERO,
    );
    b.result(seeds[0], Role::Other, None, Duration::ZERO);
    assert!(b.quality[&seeds[0]].retry >= at + Duration::from_secs(30));
    assert_eq!(b.failures, 2);
    assert!(
        b.failure_summary()
            .contains("live 1 (1 timeouts), observer 1")
    );
    assert!(b.failure_summary().contains("1 busy responses"));
}
