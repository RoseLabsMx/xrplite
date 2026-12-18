//! At most one bounded fetch per scheduler pass. No remote cursor grants coverage.
use super::{archive::*, *};
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};
const CHUNK: u64 = 4 << 20;

struct Request {
    path: String,
    range: Option<(u64, u64, u64)>,
    limit: usize,
}
impl Request {
    fn small(path: String, limit: usize) -> Self {
        Self {
            path,
            range: None,
            limit,
        }
    }
    fn slice(r: &Range, start: u64, len: u64) -> Result<Self> {
        let end = start.checked_add(len).ok_or("range overflow")?;
        require(
            len > 0 && end <= r.size && len <= CHUNK,
            "bad archive range",
        )?;
        Ok(Self {
            path: r.object.clone(),
            range: Some((start, end - 1, r.size)),
            limit: len as usize,
        })
    }
    fn validate(&self, status: u16, headers: &ureq::http::HeaderMap) -> Result<()> {
        for name in [
            "content-encoding",
            "content-range",
            "content-length",
            "transfer-encoding",
        ] {
            require(
                headers.get_all(name).iter().count() <= 1,
                "ambiguous archive headers",
            )?;
        }
        require(
            headers
                .get("content-encoding")
                .is_none_or(|v| v.as_bytes().eq_ignore_ascii_case(b"identity")),
            "encoded archive response",
        )?;
        if let Some((a, b, total)) = self.range {
            require(
                status == 206
                    && headers.get("content-range").is_some_and(|v| {
                        v.as_bytes() == format!("bytes {a}-{b}/{total}").as_bytes()
                    }),
                "incorrect HTTP range",
            )?;
        } else {
            require(
                status == 200 && !headers.contains_key("content-range"),
                "archive status",
            )?;
        }
        match (
            headers.get("content-length"),
            headers.get("transfer-encoding"),
        ) {
            (Some(n), None) => {
                let length = n.to_str()?.parse::<usize>()?;
                require(
                    length <= self.limit && (self.range.is_none() || length == self.limit),
                    "archive content length",
                )
            }
            (None, Some(v)) if v.as_bytes().eq_ignore_ascii_case(b"chunked") => Ok(()),
            _ => Err("unframed archive".into()),
        }
    }
}
fn checkpoint(root: &Path, key: &Hash, new: Option<(u64, Hash)>) -> Result<Option<(u64, Hash)>> {
    let path = root.join(format!("xrpla-{}.generation", hex(&sha(key))));
    if let Some((generation, digest)) = new {
        let tmp = path.with_extension("pending");
        // The database owner is exclusive. Discard only an unfinished marker.
        if tmp.try_exists()? {
            std::fs::remove_file(&tmp)?;
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&generation.to_be_bytes())?;
        f.write_all(&digest)?;
        f.sync_all()?;
        std::fs::rename(tmp, path)?;
        File::open(root)?.sync_all()?;
        return Ok(new);
    }
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let info = f.metadata()?;
    require(info.is_file() && info.len() == 40, "catalog marker")?;
    let mut g = [0; 8];
    let mut hash = [0; 32];
    f.read_exact(&mut g)?;
    f.read_exact(&mut hash)?;
    Ok(Some((u64::from_be_bytes(g), hash)))
}

#[derive(Default)]
pub(super) struct Download {
    pub root: PathBuf,
    pointer: Option<Pointer>,
    raw: Option<Vec<u8>>,
    catalog: Option<Catalog>,
    refresh: Option<Instant>,
    directory: Option<(u32, Vec<Segment>)>,
    partial: Option<(Segment, Vec<u8>)>,
    // Retain the original compressed input if a checkpoint cancels a decode
    // after the first range of the immediate predecessor has started.
    interrupted: Option<(Segment, Vec<u8>)>,
    rows: Vec<acquire::Ledger>,
}
impl Download {
    // Advisory ledger equivalents. Only the remaining suffix from the
    // selected target and its contiguous predecessor can contribute.
    pub(super) fn work(&self, n: u32) -> f64 {
        let decoded = self
            .rows
            .first()
            .zip(self.rows.last())
            .filter(|(a, b)| (a.header.sequence()..=b.header.sequence()).contains(&n))
            .map_or(0, |(a, _)| n - a.header.sequence() + 1);
        let Some(next) = n.checked_sub(decoded) else {
            return 0.;
        };
        let compressed = self
            .interrupted
            .iter()
            .chain(&self.partial)
            .find(|(s, _)| next >= s.first && next - s.first < s.count && s.size > 0)
            .map_or(0., |(s, raw)| {
                f64::from(next - s.first + 1) * raw.len() as f64 / s.size as f64
            });
        0.75 * f64::from(decoded) + 0.5 * compressed
    }

    fn request(&mut self, n: u32) -> Result<Option<Request>> {
        let Some(ptr) = &self.pointer else {
            return Ok(Some(Request::small("catalog/current.json".into(), 4096)));
        };
        let Some(catalog) = &self.catalog else {
            return Ok(Some(if self.raw.is_none() {
                Request::small(ptr.object.clone(), 4 << 20)
            } else {
                Request::small(format!("{}.sig", ptr.object), 64)
            }));
        };
        let Some(r) = catalog.covering(n) else {
            if self.refresh.is_some_and(|t| Instant::now() >= t) {
                self.reset();
            }
            return Ok(None);
        };
        let Some((_, dir)) = self
            .directory
            .as_ref()
            .filter(|(first, _)| *first == r.first)
        else {
            self.partial = None;
            return Ok(Some(Request::slice(r, 0, r.directory_len())?));
        };
        let entry = dir
            .iter()
            .find(|s| n >= s.first && n - s.first < s.count)
            .ok_or("missing segment")?;
        require(entry.size <= 128 << 20, "segment workspace limit")?;
        if !self
            .partial
            .as_ref()
            .is_some_and(|(s, _)| s.first == entry.first)
        {
            self.partial = Some((entry.clone(), Vec::new()));
        }
        let (_, bytes) = self.partial.as_ref().ok_or("missing workspace")?;
        let received = bytes.len() as u64;
        Ok(Some(Request::slice(
            r,
            entry.offset + received,
            (entry.size - received).min(CHUNK),
        )?))
    }
    fn reset(&mut self) {
        let root = std::mem::take(&mut self.root);
        *self = Self {
            root,
            ..Self::default()
        };
    }
    fn accept(&mut self, key: &Hash, n: u32, bytes: Vec<u8>) -> Result<()> {
        let Some(p) = &self.pointer else {
            self.pointer = Some(Pointer::parse(&bytes)?);
            return Ok(());
        };
        let Some(catalog) = &self.catalog else {
            if let Some(raw) = self.raw.take() {
                let old = checkpoint(&self.root, key, None)?;
                let catalog = p.verify(&raw, &bytes, key, old)?;
                if old.is_none_or(|v| v.0 < catalog.generation) {
                    checkpoint(&self.root, key, Some((catalog.generation, sha(&raw))))?;
                }
                self.catalog = Some(catalog);
                self.refresh = Some(Instant::now() + Duration::from_secs(600));
            } else {
                require(sha(&bytes) == digest(&p.sha256)?, "catalog mismatch")?;
                self.raw = Some(bytes);
            }
            return Ok(());
        };
        let r = catalog.covering(n).ok_or("catalog miss")?;
        if let Some((s, partial)) = &mut self.partial {
            require(
                partial.len() + bytes.len() <= s.size as usize,
                "segment overrun",
            )?;
            partial.extend(bytes);
        } else {
            self.directory = Some((r.first, r.directory(&bytes)?));
        }
        Ok(())
    }
    // Only the immediate predecessor of the decoded segment, never an
    // uncovered range or a speculative catalog refresh.
    fn ahead(&self, floor: u32) -> Option<u32> {
        let n = self.rows.first()?.header.sequence().checked_sub(1)?;
        if n < floor
            || self
                .partial
                .as_ref()
                .is_some_and(|(s, raw)| raw.len() == s.size as usize)
        {
            return None;
        }
        self.catalog.as_ref()?.covering(n)?;
        Some(n)
    }
    // The caller has exactly one outstanding full range at the current
    // offset. Never cross the signed segment boundary or skip unissued bytes.
    fn following(&self, n: u32) -> Result<Option<Request>> {
        let Some((s, data)) = &self.partial else {
            return Ok(None);
        };
        if n < s.first || n - s.first >= s.count {
            return Ok(None);
        }
        let offset = data.len() as u64 + CHUNK;
        if offset >= s.size {
            return Ok(None);
        }
        let r = self
            .catalog
            .as_ref()
            .and_then(|c| c.covering(n))
            .ok_or("range catalog")?;
        let start = s.offset.checked_add(offset).ok_or("range offset")?;
        Ok(Some(Request::slice(
            r,
            start,
            (s.size - offset).min(CHUNK),
        )?))
    }
    fn cached(&mut self, n: u32, hash: LedgerHash) -> Result<Option<acquire::Ledger>> {
        while self
            .rows
            .last()
            .is_some_and(|body| body.header.sequence() > n)
        {
            self.rows.pop();
        }
        if self
            .rows
            .last()
            .is_some_and(|body| body.header.sequence() == n)
        {
            // Keep the record in the segment until the guarded target advances.
            // A cancelled or expired staging attempt can then be rechecked locally.
            let body = self.rows.last().ok_or("segment exhausted")?;
            body.header.check_hash(hash)?;
            return Ok(Some(acquire::Ledger {
                header: xrplite::RawLedgerHeader::try_from(body.header.wire_bytes().as_slice())?,
                rows: body.rows.clone(),
            }));
        }
        self.rows.clear();
        Ok(None)
    }
}
// Transport workers own only a pinned client and a bounded request. The
// history worker alone mutates the catalog, segment, budget and durable state.
enum Reply {
    Data(ureq::Agent, Vec<u8>),
    Refused(u16, Option<u64>),
    Invalid,
}
struct Job {
    n: u32,
    stage: &'static str,
    start: Instant,
    limit: usize,
    valid_headers: Arc<AtomicBool>,
    discard: bool,
    task: std::thread::JoinHandle<(Duration, Result<Reply>)>,
}
#[derive(Default)]
pub(super) struct Pending(std::collections::VecDeque<Job>);
impl Drop for Pending {
    fn drop(&mut self) {
        for job in self.0.drain(..) {
            let _ = job.task.join();
        }
    }
}
impl Request {
    fn fetch(self, uri: Uri, agent: Option<ureq::Agent>, valid: &AtomicBool) -> Result<Reply> {
        let req = &self;
        let agent = match agent {
            Some(a) => a,
            None => fallback::https(&uri)?,
        };
        let url = format!("{}/{}", uri.to_string().trim_end_matches('/'), req.path);
        let mut get = agent
            .get(url)
            .config()
            .http_status_as_error(false)
            .build()
            .header("Accept-Encoding", "identity");
        if let Some((start, end, _)) = req.range {
            get = get.header("Range", format!("bytes={start}-{end}"));
        }
        let mut response = get.call()?;
        let code = response.status().as_u16();
        if !matches!(code, 200 | 206) {
            let after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .map(retry);
            return Ok(Reply::Refused(code, after));
        }
        if req.validate(code, response.headers()).is_err() {
            return Ok(Reply::Invalid);
        }
        valid.store(true, Relaxed);
        let data = response
            .body_mut()
            .with_config()
            .limit(req.limit as u64)
            .read_to_vec()?;
        require(
            !data.is_empty() && (req.range.is_none() || data.len() == req.limit),
            "short archive range",
        )?;
        Ok(Reply::Data(agent, data))
    }
}
impl Provider {
    pub(crate) fn decoding(&self, n: u32) -> bool {
        self.download
            .interrupted
            .iter()
            .chain(&self.download.partial)
            .any(|(s, v)| v.len() == s.size as usize && n >= s.first && n - s.first < s.count)
    }
    fn prefetch(&mut self, next: u32, stats: &Acquisition) -> Result<()> {
        if let Some(req) = self.download.request(next)?
            && self.budget.reserve(Instant::now())
        {
            self.diag.stage = if self.download.partial.is_some() {
                "segment prefetch"
            } else {
                "directory prefetch"
            };
            self.dispatch(req, next, stats)?;
        }
        Ok(())
    }
    fn decode(
        &mut self,
        n: u32,
        stats: &Acquisition,
        mut active: impl FnMut() -> bool,
    ) -> Result<()> {
        // A changed target may have crossed the interrupted segment.
        if self
            .download
            .interrupted
            .as_ref()
            .is_some_and(|(s, _)| n < s.first || n - s.first >= s.count)
        {
            self.download.interrupted = None;
        }
        if !self.decoding(n) {
            return Ok(());
        }
        let (segment, raw) = self
            .download
            .interrupted
            .take()
            .or_else(|| self.download.partial.take())
            .ok_or("missing compressed input")?;
        let start = Instant::now();
        let mut next = segment.first.checked_sub(1).filter(|&next| {
            self.pending.0.is_empty()
                && self.download.partial.is_none()
                && next >= self.prefetch_floor
                && self.budget.failures == 0
                && self
                    .download
                    .catalog
                    .as_ref()
                    .and_then(|c| c.covering(next))
                    .is_some()
        });
        let mut error = None;
        let rows = codec::unpack(&raw, &segment, || {
            // The codec checks the segment and section digests before the
            // first checkpoint. Only overlap one normally paced request.
            if !active() {
                return false;
            }
            if Instant::now() >= self.budget.next
                && let Some(seq) = next.take()
                && let Err(e) = self.prefetch(seq, stats)
            {
                error = Some(e);
                return false;
            }
            true
        });
        if let Some(e) = error {
            return Err(e);
        }
        self.diag.stage = "segment verification";
        match rows {
            Ok(rows) => {
                self.diag.decoded(start.elapsed());
                self.download.rows = rows;
                Ok(())
            }
            Err(e) => {
                self.download.interrupted = Some((segment, raw));
                Err(e)
            }
        }
    }
    pub(crate) fn pause(&mut self, reason: &str) {
        self.budget.serial();
        if reason == "memory pressure" {
            for job in &mut self.pending.0 {
                job.discard = true;
            }
            self.download.partial = None;
            self.download.interrupted = None;
            self.download.rows = Vec::new();
        }
    }
    fn dispatch(&mut self, req: Request, n: u32, stats: &Acquisition) -> Result<()> {
        require(
            self.pending.0.len() < self.budget.width(),
            "archive concurrency limit",
        )?;
        let start = Instant::now();
        let limit = req.limit;
        if req.range.is_some() {
            self.budget.charge(start, limit);
        }
        let valid_headers = Arc::new(AtomicBool::new(false));
        let flag = valid_headers.clone();
        let uri = self.config.url.clone();
        let agent = self.agent.clone();
        #[cfg(test)]
        let mock = self.mock.clone();
        let task = std::thread::Builder::new()
            .name("xrpla-read".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(files) = mock {
                    let result = files.read(req, &flag);
                    return (start.elapsed(), result);
                }
                let result = req.fetch(uri, agent, &flag);
                (start.elapsed(), result)
            })?;
        self.pending.0.push_back(Job {
            n,
            stage: self.diag.stage,
            start,
            limit,
            valid_headers,
            discard: false,
            task,
        });
        stats.archive_starts.fetch_add(1, Relaxed);
        Ok(())
    }
    fn finish(&mut self, job: Job, key: &Hash, stats: &Acquisition) -> Result<Step> {
        self.diag.stage = job.stage;
        self.diag.target = Some(job.n);
        let (elapsed, reply) = job.task.join().map_err(|_| "archive worker stopped")?;
        let size = match &reply {
            Ok(Reply::Data(_, data)) => data.len(),
            _ => 0,
        };
        self.diag.transfer(job.n, size, elapsed);
        self.budget
            .charge(job.start, if size == 0 { job.limit } else { size });
        match reply {
            Ok(Reply::Data(agent, bytes)) => {
                stats.archive_bytes.fetch_add(bytes.len() as u64, Relaxed);
                if job.discard {
                    return Ok(Step::Fallback);
                }
                self.agent = Some(agent);
                if self.download.partial.is_some() && size == CHUNK as usize {
                    self.budget.range_sample(elapsed);
                }
                let initial = self.download.catalog.is_none();
                self.download.accept(key, job.n, bytes)?;
                if initial
                    && let Some(c) = &self.download.catalog
                    && let Some((first, last)) = c.bounds()
                {
                    self.diag.catalog(c.generation, first, last);
                }
                self.budget.success();
                return Ok(Step::Wait(1));
            }
            Ok(Reply::Invalid) => {
                self.diag.reason = Some("invalid HTTP range or framing");
                return Err("archive HTTP framing".into());
            }
            Ok(Reply::Refused(code, after)) => {
                self.diag.status = Some(code);
                self.budget
                    .failed(Instant::now(), after, matches!(code, 300..=399 | 401 | 403));
                if matches!(code, 404 | 416) {
                    // Retiring a prefetched fragment must not discard the
                    // previously decoded and independently checked segment.
                    let rows = std::mem::take(&mut self.download.rows);
                    let interrupted = self.download.interrupted.take();
                    self.download.reset();
                    self.download.interrupted = interrupted;
                    self.download.rows = rows;
                    self.budget.next = self
                        .budget
                        .next
                        .max(Instant::now() + Duration::from_secs(60));
                }
            }
            Err(_) => self.budget.failed(Instant::now(), None, false),
        }
        // Drain a speculative suffix for its HTTP status even when the
        // predecessor failed. Its bytes cannot fill a hole or cross a reset.
        for pending in &mut self.pending.0 {
            pending.discard = true;
        }
        self.agent = None;
        stats.source_failures.fetch_add(1, Relaxed);
        Ok(Step::Fallback)
    }
    pub(super) fn archive_step(
        &mut self,
        key: Hash,
        n: u32,
        hash: LedgerHash,
        stats: &Acquisition,
        mut active: impl FnMut() -> bool,
    ) -> Result<Step> {
        if self
            .pending
            .0
            .front()
            .is_some_and(|job| job.task.is_finished())
        {
            let job = self.pending.0.pop_front().ok_or("missing download")?;
            let prefetched = job.n < n;
            let step = self.finish(job, &key, stats)?;
            // A refused older range must not send the current cached ledger
            // back to ordinary peers. Re-enter through the usual target checks.
            if prefetched
                && matches!(step, Step::Fallback)
                && !self.budget.disabled
                && (self.decoding(n)
                    || self
                        .download
                        .rows
                        .last()
                        .is_some_and(|l| l.header.sequence() == n))
            {
                return Ok(Step::Wait(1));
            }
            return Ok(step);
        }
        if self.pending.0.len() == 1
            && self.budget.width() == 2
            && let Some(first) = self.pending.0.front()
            && !first.discard
            && first.limit == CHUNK as usize
            && first.valid_headers.load(Relaxed)
            && first.n == n
            && first.start.elapsed() < Duration::from_secs(8)
            && Instant::now() >= self.budget.next
            && let Some(req) = self.download.following(n)?
            && active()
            && self.budget.reserve(Instant::now())
        {
            self.diag.stage = "overlapping segment range";
            self.dispatch(req, n, stats)?;
        }
        self.diag.stage = "segment verification";
        self.decode(n, stats, &mut active)?;
        if let Some(body) = self.download.cached(n, hash)? {
            if self.pending.0.is_empty()
                && Instant::now() >= self.budget.next
                && self.budget.failures == 0
                && let Some(next) = self.download.ahead(self.prefetch_floor)
                && active()
            {
                self.prefetch(next, stats)?;
            }
            self.diag.stage = "cached segment";
            return Ok(Step::Ready(body));
        }
        if let Some(job) = self.pending.0.front() {
            self.diag.stage = job.stage;
            return Ok(Step::Wait(20));
        }
        self.diag.stage = "catalog lookup";
        let Some(req) = self.download.request(n)? else {
            if self.diag.last_issue != Some("outside archive coverage") {
                self.diag.issue(n, "outside archive coverage", &self.budget);
            }
            return Ok(Step::Fallback);
        };
        let now = Instant::now();
        if !active() {
            return Ok(Step::Wait(50));
        }
        if !self.budget.reserve(now) {
            self.diag.stage = "waiting for download budget";
            return Ok(if self.budget.failures > 0 {
                Step::Fallback
            } else {
                Step::Wait(50)
            });
        }
        self.diag.stage = match (req.range, self.download.partial.is_some()) {
            (Some(_), true) => "segment download",
            (Some(_), false) => "directory",
            _ if self.download.pointer.is_none() => "catalog pointer",
            _ if self.download.raw.is_none() => "catalog download",
            _ => "catalog signature",
        };
        self.dispatch(req, n, stats)?;
        Ok(Step::Wait(20))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    fn provider() -> Provider {
        let config = Config::parse(
            "archive",
            "https://example.org/mainnet",
            Some(&"ab".repeat(32)),
            &[],
        )
        .unwrap();
        Provider::new(
            (config, PathBuf::new()),
            log::Log {
                level: log::Level::Fatal,
            },
        )
    }
    fn job(n: u32, read: impl FnOnce() -> Reply + Send + 'static) -> Job {
        Job {
            n,
            stage: "segment download",
            start: Instant::now(),
            limit: 4,
            valid_headers: Arc::new(AtomicBool::new(false)),
            discard: false,
            task: std::thread::spawn(move || (Duration::from_millis(1), Ok(read()))),
        }
    }
    #[test]
    fn pending_transfer_yields_and_honors_refusal() {
        let mut p = provider();
        let stats = Acquisition::default();
        let h = xrplite::RawLedgerHeader::try_from(&[0; 118][..])
            .unwrap()
            .hash();
        let (tx, rx) = std::sync::mpsc::channel();
        p.pending.0.push_back(job(7, move || {
            let _ = rx.recv_timeout(Duration::from_secs(2));
            Reply::Refused(429, Some(60))
        }));
        assert!(matches!(p.step(7, h, &stats, || true), Step::Wait(_)));
        assert!(matches!(p.step(7, h, &stats, || false), Step::Wait(_)));
        let before = Instant::now();
        tx.send(()).unwrap();
        let task = p.pending.0.pop_front().unwrap();
        assert!(matches!(
            p.finish(task, &[0; 32], &stats).unwrap(),
            Step::Fallback
        ));
        assert!(p.budget.next >= before + Duration::from_secs(60));
        assert_eq!(stats.source_failures.load(Relaxed), 1);
        assert_eq!(stats.archive_starts.load(Relaxed), 0);
    }
    #[test]
    fn busy_prefetch_does_not_trigger_redundant_peer_fetch() {
        let mut p = provider();
        let stats = Acquisition::default();
        let mut raw = [0; 118];
        raw[..4].copy_from_slice(&8u32.to_be_bytes());
        let header = xrplite::RawLedgerHeader::try_from(&raw[..]).unwrap();
        let hash = header.hash();
        p.download.rows.push(acquire::Ledger {
            header,
            rows: vec![],
        });
        let refused = job(7, || Reply::Refused(503, Some(60)));
        let start = Instant::now();
        while !refused.task.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
        p.pending.0.push_back(refused);
        assert!(matches!(p.step(8, hash, &stats, || true), Step::Wait(_)));
        assert!(matches!(p.step(8, hash, &stats, || true), Step::Ready(_)));
        assert!(p.budget.next >= start + Duration::from_secs(60));
        assert_eq!(stats.archive_starts.load(Relaxed), 0);
    }
    #[test]
    fn failed_range_invalidates_queued_suffix_without_losing_retry_after() {
        let mut p = provider();
        let stats = Acquisition::default();
        let first = job(7, || Reply::Refused(503, Some(60)));
        p.pending
            .0
            .push_back(job(7, || Reply::Data(transport::agent(), vec![1; 4])));
        let t = Instant::now();
        assert!(matches!(
            p.finish(first, &[0; 32], &stats).unwrap(),
            Step::Fallback
        ));
        let second = p.pending.0.pop_front().unwrap();
        assert!(second.discard);
        assert!(matches!(
            p.finish(second, &[0; 32], &stats).unwrap(),
            Step::Fallback
        ));
        assert!(!p.budget.reserve(t + Duration::from_secs(59)));
        assert_eq!(stats.archive_bytes.load(Relaxed), 4);
        assert!(p.download.pointer.is_none());
        assert_eq!(p.budget.failures, 1);
    }
    #[test]
    fn strict_partial_response() {
        let req = Request {
            path: String::new(),
            range: Some((7, 9, 20)),
            limit: 3,
        };
        let mut h = ureq::http::HeaderMap::new();
        h.insert("content-length", "3".parse().unwrap());
        assert!(req.validate(206, &h).is_err());
        h.insert("content-range", "bytes 7-9/20".parse().unwrap());
        req.validate(206, &h).unwrap();
        for code in [200, 403, 416, 429, 503] {
            assert!(req.validate(code, &h).is_err());
        }
        h.insert("content-range", "bytes 6-8/20".parse().unwrap());
        assert!(req.validate(206, &h).is_err());
        h.insert("content-range", "bytes 7-9/20".parse().unwrap());
        h.append("content-length", "3".parse().unwrap());
        assert!(req.validate(206, &h).is_err());
    }
    #[test]
    fn retry_same_target_after_preemption() {
        let mut d = Download::default();
        for n in 8u32..=11 {
            let mut raw = [0; 118];
            raw[..4].copy_from_slice(&n.to_be_bytes());
            d.rows.push(acquire::Ledger {
                header: xrplite::RawLedgerHeader::try_from(raw.as_slice()).unwrap(),
                rows: vec![],
            });
        }
        let target = d.rows[1].header.hash();
        d.partial = Some((
            Segment {
                first: 5,
                count: 3,
                size: 4,
                offset: 0,
                hash: [0; 32],
            },
            vec![0; 4],
        ));
        for _ in 0..2 {
            let body = d.cached(9, target).unwrap().unwrap();
            assert_eq!(body.header.hash(), target);
            assert_eq!(d.rows.len(), 2);
            assert_eq!(d.partial.as_ref().unwrap().1.len(), 4);
        }
        // Two decoded ledgers and three downloaded, none committed.
        assert_eq!(d.work(9), 3.);
        d.partial.as_mut().unwrap().1.truncate(2);
        assert_eq!(d.work(9), 2.25);
        assert_eq!(d.work(4), 0.);
        assert!(d.cached(8, target).is_err());
    }
    #[test]
    fn fragment_rollover_and_restart() {
        let paths = support::Paths::new();
        std::fs::create_dir(&paths.0).unwrap();
        let mut d = Download {
            root: paths.0.clone(),
            ..Default::default()
        };
        let sk = SigningKey::from_bytes(&[8; 32]);
        let key = sk.verifying_key().to_bytes();
        let hash = "00".repeat(32);
        let mut dir = b"XRPP\x01\0\0\0".to_vec();
        for n in [5u32, 8, 1] {
            dir.extend(n.to_le_bytes());
        }
        dir.extend([0; 72]);
        dir.extend(5u32.to_le_bytes());
        dir.extend(4u32.to_le_bytes());
        dir.extend(196u64.to_le_bytes());
        dir.extend((100 + CHUNK).to_le_bytes());
        dir.extend([0; 32]);
        dir.extend((296 + CHUNK).to_le_bytes());
        dir.extend(20u64.to_le_bytes());
        dir.extend([0; 32]);
        let raw=serde_json::to_vec(&serde_json::json!({
            "format":"xrpla-catalog-v1","generation":5,"network_id":0,"first":5,"tip":null,
            "codec":{"format":"xrph-v2","hash_recipes":10},"ranges":[],"tail":{
            "tip":{"seq":8,"ledger_hash":hash},"ranges":[{"first":5,"last":8,"object":"fragments/example.xrpp",
            "kind":"fragment","sha256":hash,"parent_hash":hash,"last_hash":hash,"segments":1,"size":348+CHUNK,
            "directory_sha256":hex(&sha(&dir)),"transactions":0}]}})).unwrap();
        let pointer=serde_json::to_vec(&serde_json::json!({"generation":5,"object":"catalog/00000005.json","sha256":hex(&sha(&raw))})).unwrap();
        let sig = sk.sign(&raw).to_bytes();
        for (name, data) in [
            ("catalog/current.json", pointer),
            ("catalog/00000005.json", raw.clone()),
            ("catalog/00000005.json.sig", sig.to_vec()),
        ] {
            assert_eq!(d.request(7).unwrap().unwrap().path, name);
            d.accept(&key, 7, data).unwrap();
        }
        let mut child = [0; 118];
        child[..4].copy_from_slice(&9u32.to_be_bytes());
        d.rows.push(acquire::Ledger {
            header: xrplite::RawLedgerHeader::try_from(&child[..]).unwrap(),
            rows: vec![],
        });
        assert_eq!(d.ahead(9), None);
        assert_eq!(d.ahead(8), Some(8));
        d.rows.clear();
        assert!(d.request(9).unwrap().is_none());
        assert_eq!(
            d.request(7).unwrap().unwrap().range,
            Some((0, 195, 348 + CHUNK))
        );
        d.accept(&key, 7, dir).unwrap();
        assert_eq!(
            d.request(7).unwrap().unwrap().range,
            Some((196, 195 + CHUNK, 348 + CHUNK))
        );
        assert_eq!(
            d.following(7).unwrap().unwrap().range,
            Some((196 + CHUNK, 295 + CHUNK, 348 + CHUNK))
        );
        assert!(d.following(9).unwrap().is_none());
        d.accept(&key, 7, vec![0; CHUNK as usize]).unwrap();
        assert!(d.following(7).unwrap().is_none());
        d.accept(&key, 7, vec![0; 100]).unwrap();
        let mut p = provider();
        p.download = d;
        assert!(p.decode(7, &Acquisition::default(), || true).is_err());
        let mut d = p.download;
        d.reset();
        assert!(d.partial.is_none());
        assert_eq!(
            checkpoint(&paths.0, &key, None).unwrap(),
            Some((5, sha(&raw)))
        );
        assert_eq!(d.request(7).unwrap().unwrap().path, "catalog/current.json");
    }
}

#[cfg(test)]
#[path = "mock.rs"]
mod mock;
#[cfg(test)]
pub(super) use mock::Mock;
