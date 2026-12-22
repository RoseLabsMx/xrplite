//! Disposable, replay-checked publisher cache. It has no authority over
//! the autonomous observation journal.
use super::*;
use log::{Level, Log};
use sha2::Sha256;
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
use xrplite::evidence::{History, PublicKey, SignedList};
pub struct Sites {
    network: u32,
    pins: Vec<PublicKey>,
    urls: Vec<String>,
    cache: PathBuf,
    refresh: u32,
}
pub struct Cache {
    file: File,
    history: History,
    latest: Vec<Option<(u32, [u8; 32])>>,
    at: u32,
}
fn recheck_due(complete: bool, elapsed: u32, started: u64, current: u64) -> bool {
    complete && elapsed >= 60 && started != current
}
#[test]
fn expedite_only_after_clock_reset() {
    assert!(!recheck_due(true, 59, 1, 2));
    assert!(recheck_due(true, 60, 1, 2));
    assert!(!recheck_due(false, 120, 1, 2));
    assert!(!recheck_due(true, 240, 2, 2));
}
impl Sites {
    pub fn new(
        network: u32,
        keys: Vec<String>,
        urls: Vec<String>,
        cache: PathBuf,
        refresh: u32,
    ) -> Result<Self> {
        require(
            cache.is_absolute() && (60..=3600).contains(&refresh) && keys.len() == urls.len(),
            "publisher options",
        )?;
        for url in &urls {
            require(
                fallback::endpoint(url)?.scheme_str() == Some("https"),
                "list site requires HTTPS",
            )?;
        }
        let pins = keys
            .iter()
            .map(|k| k.parse())
            .collect::<std::result::Result<Vec<PublicKey>, _>>()?;
        History::new(&pins, 0, u32::MAX)?;
        Ok(Self {
            network,
            pins,
            urls,
            cache,
            refresh,
        })
    }
    pub fn verify_copy(mut self, root: &Path) -> Result<()> {
        self.cache = root.join("lists.bin");
        self.open()?;
        Ok(())
    }
    pub fn open(&self) -> Result<Cache> {
        let mut file = OpenOptions::new()
            .append(true)
            .read(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.cache)?;
        file.try_lock()?;
        let meta = file.metadata()?;
        require(
            meta.is_file()
                && meta.nlink() == 1
                && meta.mode() & 0o077 == 0
                && meta.len() <= 64 << 20,
            "list cache limit",
        )?;
        let mut header = format!("XRPLite-lists-v1 {} ", self.network);
        for key in &self.pins {
            header.push_str(&key.to_string());
        }
        if meta.len() == 0 {
            file.write_all(header.as_bytes())?;
            file.sync_all()?;
        } else {
            let mut buf = vec![0; header.len()];
            file.read_exact(&mut buf)?;
            require(buf == header.as_bytes(), "list cache configuration")?;
        }
        let mut cache = Cache {
            history: History::new(&self.pins, 0, u32::MAX)?,
            file,
            latest: vec![None; self.pins.len()],
            at: 0,
        };
        let mut remaining = meta.len().saturating_sub(header.len() as u64);
        while remaining != 0 {
            let mut b = [0; 9];
            cache.file.read_exact(&mut b)?;
            let len = u32::from_be_bytes(b[5..].try_into()?) as usize;
            require(len <= SignedList::MAX_BYTES, "list size")?;
            let mut raw = vec![0; len];
            cache.file.read_exact(&mut raw)?;
            let at = u32::from_be_bytes(b[1..5].try_into()?);
            cache.apply(self, b[0] as usize, at, &raw, false)?;
            remaining = remaining
                .checked_sub((9 + len) as u64)
                .ok_or("truncated cache")?;
        }
        Ok(cache)
    }
    fn download(url: &str) -> Result<Vec<u8>> {
        let uri = fallback::endpoint(url)?;
        let mut reply = fallback::https(&uri)?
            .get(uri)
            .header("Accept-Encoding", "identity")
            .call()?;
        require(reply.status() == 200, "publisher HTTP status")?;
        Ok(reply
            .body_mut()
            .with_config()
            .limit(SignedList::MAX_BYTES as u64)
            .read_to_vec()?)
    }
    fn refresh(&self, cache: &mut Cache, log: Log, live: &live::Shared) -> Result<bool> {
        let mut ok = true;
        for (i, url) in self.urls.iter().enumerate() {
            let raw = match Self::download(url) {
                Ok(raw) => raw,
                Err(e) => {
                    log.event(
                        Level::Warn,
                        "ValidatorList",
                        format_args!("Publisher {i} unavailable ({})", log::reason(e.as_ref())),
                    );
                    ok = false;
                    continue;
                }
            };
            // Check authority before the disposable cache. A conflicting
            // signed list must reach the guarded log even if the cache rejects it.
            let (seq, expiration, n) = {
                let mut c = live.lock().map_err(|_| "live evidence lock")?;
                let at = now()?;
                require(c.journal.is_some(), "missing journal")?;
                c.list(i, at, &raw)?;
                cache.apply(self, i, at, &raw, true)?
            };
            log.event(
                Level::Info,
                "ValidatorList",
                format_args!("Publisher {i} signed list {seq}, {n} entries, expires {expiration}"),
            );
        }
        Ok(ok)
    }
    pub fn watch(
        self,
        stop: &AtomicBool,
        log: Log,
        mut cache: Cache,
        live: live::Shared,
    ) -> Result<()> {
        let mut retry = 15;
        while !stop.load(Ordering::Relaxed) {
            let lock = || live.lock().map_err(|_| "live evidence lock");

            let generation = lock()?.clock_resets;
            let complete = match self.refresh(&mut cache, log, &live) {
                Ok(true) => lock()?.finish_refresh(generation, now()?)?,
                Ok(false) => false,
                Err(e) => {
                    lock()?.quarantine();
                    log.event(
                        Level::Error,
                        "ValidatorList",
                        format_args!(
                            "Publisher monitoring suspended ({})",
                            log::reason(e.as_ref())
                        ),
                    );
                    return Ok(());
                }
            };
            let wait = if complete {
                retry = 15;
                self.refresh
            } else {
                let delay = retry;
                retry = (retry * 2).min(self.refresh);
                log.event(
                    Level::Warn,
                    "ValidatorList",
                    format_args!(
                        "Incomplete refresh. Retrying in {delay} seconds without extending trust"
                    ),
                );
                delay
            };
            for elapsed in 0..wait {
                // Shorten only the normal successful-refresh interval. Leave
                // the publisher outage retry schedule alone.
                if elapsed.is_multiple_of(5)
                    && recheck_due(complete, elapsed, generation, lock()?.clock_resets)
                {
                    log.event(
                        Level::Info,
                        "ValidatorList",
                        format_args!("Rechecking both publishers after a clock fault"),
                    );
                    break;
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        Ok(())
    }
}
impl Cache {
    fn apply(
        &mut self,
        sites: &Sites,
        i: usize,
        at: u32,
        raw: &[u8],
        write: bool,
    ) -> Result<(u32, u32, usize)> {
        require(at >= self.at && at <= now()?, "publisher time")?;
        let lists = SignedList::verify(raw, *sites.pins.get(i).ok_or("publisher slot")?)?;
        let active = lists
            .iter()
            .rev()
            .find(|l| l.effective() <= at)
            .ok_or("no effective list")?;
        let key = (active.sequence(), Sha256::digest(raw).into());
        self.history.apply(active, at)?;
        if write && self.latest[i] != Some(key) {
            require(
                self.file.metadata()?.len() + 9 + raw.len() as u64 <= 64 << 20,
                "list cache full",
            )?;
            let mut record = vec![i.try_into()?];
            record.extend(at.to_be_bytes());
            record.extend(u32::try_from(raw.len())?.to_be_bytes());
            record.extend(raw);
            self.file.write_all(&record)?;
            self.file.sync_all()?;
        }
        self.latest[i] = Some(key);
        self.at = at;
        Ok((active.sequence(), active.expiration(), active.len()))
    }
}
#[cfg(test)]
#[test]
fn replay() {
    use crate::support::*;
    let f = fixture();
    let dir = Paths::new();
    let file = dir.0.parent().unwrap().join("lists");
    let mut sites = Sites::new(
        1,
        vec![f["publisher"].as_str().unwrap().into()],
        vec!["https://example.org/".into()],
        file.clone(),
        60,
    )
    .unwrap();
    let mut c = sites.open().unwrap();
    assert!(sites.open().is_err());
    let raw = serde_json::to_vec(&f["listing"]).unwrap();
    let (_, exp, _) = c.apply(&sites, 0, 900, &raw, true).unwrap();
    let size = c.file.metadata().unwrap().len();
    c.apply(&sites, 0, 901, &raw, true).unwrap();
    assert_eq!(size, c.file.metadata().unwrap().len());
    assert!(c.apply(&sites, 0, exp, &raw, true).is_err());
    drop(c);
    assert_eq!(sites.open().unwrap().at, 900);
    sites.network = 0;
    assert!(sites.open().is_err());
    sites.network = 1;
    OpenOptions::new()
        .append(true)
        .open(file)
        .unwrap()
        .write_all(&[0])
        .unwrap();
    assert!(sites.open().is_err());
}
