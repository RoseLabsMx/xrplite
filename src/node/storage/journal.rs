//! Single-writer, length-delimited journal. Authenticate the complete prefix
//! before decoding any event. Verify the same bytes again on replay.
use crate::*;
use sha2::Sha256;
use std::{
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::PathBuf,
};
const LIMIT: usize = 16 << 20;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Run,
    Verify,
    Compact,
    Convert,
}
fn private(dir: &Path, create: bool) -> Result<()> {
    if create {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
        File::open(dir.parent().ok_or("root")?)?.sync_all()?;
    }
    let m = fs::symlink_metadata(dir)?;
    require(
        m.is_dir() && m.mode() & 0o077 == 0,
        "private directory required",
    )
}
fn open(path: &Path, new: bool, writable: bool) -> Result<File> {
    let f = OpenOptions::new()
        .create_new(new)
        .read(true)
        .write(writable)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = f.metadata()?;
    require(
        m.is_file() && m.nlink() == 1 && m.mode() & 0o077 == 0,
        "journal file",
    )?;
    Ok(f)
}
fn remove_locked(path: &Path, file: File) -> Result<()> {
    let held = file.metadata()?;
    let current = fs::symlink_metadata(path)?;
    require(
        held.nlink() == 1
            && held.mode() & 0o077 == 0
            && held.dev() == current.dev()
            && held.ino() == current.ino(),
        "changed journal",
    )?;
    fs::remove_file(path)?;
    Ok(())
}
type Hash = [u8; 32];
struct Authenticated {
    blocks: Vec<(usize, Hash)>,
    packed_only: bool,
}
#[derive(Default)]
pub(super) struct Timing {
    pub authenticate: Duration,
    pub replay: Duration,
    pub disk: u64,
    pub logical: u64,
    pub blocks: usize,
}
pub struct Journal {
    file: File,
    path: PathBuf,
    guard: PathBuf,
    guard_dir: File,
    mode: Mode,
    pub(super) disk: u64,
    pub(super) tail: u64,
    pub(super) len: u64,
    digest: Hash,
    failed: bool,
}
fn chain(prev: Hash, data: &[u8]) -> Hash {
    Sha256::new()
        .chain_update(prev)
        .chain_update((data.len() as u32).to_be_bytes())
        .chain_update(data)
        .finalize()
        .into()
}
fn frame<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (len, body) = data.split_at_checked(4).ok_or("short frame")?;
    let n = u32::from_be_bytes(len.try_into()?) as usize;
    require((1..=LIMIT).contains(&n), "frame size")?;
    let (event, rest) = body.split_at_checked(n).ok_or("short body")?;
    *data = rest;
    Ok(event)
}
#[cfg(test)]
pub fn interrupt(stage: &str) {
    if std::env::var("XRPLITE_TEST_INTERRUPT").as_deref() == Ok(stage) {
        std::process::exit(97);
    }
}
// A concurrent child launch can briefly hold a duplicate of another
// test's locked descriptor before exec. Keep the crash trials separate
// through their immediate reopens. The real locks must still succeed once.
#[cfg(test)]
pub(super) static CRASH_TRIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

const BLOCK: usize = 4 << 20;
// An unpacked unit is either one original frame or a bounded group of
// complete frames. Authenticate the original logical chain in both cases.
fn packet(file: &mut impl Read, left: u64) -> Result<(Vec<u8>, bool)> {
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes)?;
    let word = u32::from_be_bytes(bytes);
    let size = (word & 0x7fff_ffff) as usize;
    if word >> 31 == 0 {
        require(
            (1..=LIMIT).contains(&size) && size as u64 + 4 <= left,
            "journal length",
        )?;
        let mut buf = vec![0; size + 4];
        buf[..4].copy_from_slice(&bytes);
        file.read_exact(&mut buf[4..])?;
        return Ok((buf, false));
    }
    file.read_exact(&mut bytes)?;
    let len = u32::from_be_bytes(bytes) as usize;
    require(
        size > 0 && size < len && len <= BLOCK + LIMIT + 4 && len as u64 <= left,
        "packed length",
    )?;
    let mut checksum = [0; 32];
    file.read_exact(&mut checksum)?;
    let mut packed = vec![0; size];
    file.read_exact(&mut packed)?;
    require(Sha256::digest(&packed)[..] == checksum, "packed checksum")?;
    let mut raw = vec![0; len];
    require(
        lz4_flex::block::decompress_into(&packed, &mut raw)? == len,
        "packed payload",
    )?;
    Ok((raw, true))
}
// Stop writing as soon as the replacement cannot be smaller, even if a
// previously packed journal expands when its last block is regrouped.
fn pack(out: &mut File, block: &mut Vec<u8>, remaining: &mut u64) -> Result<()> {
    let packed = lz4_flex::block::compress(block);
    let size = (packed.len() + 40).min(block.len());
    *remaining = remaining.saturating_sub(size as u64);
    if *remaining == 0 {
        block.clear();
        return Ok(());
    }
    if packed.len() + 40 < block.len() {
        out.write_all(&((packed.len() as u32) | (1 << 31)).to_be_bytes())?;
        out.write_all(&(block.len() as u32).to_be_bytes())?;
        out.write_all(&Sha256::digest(&packed))?;
        disk_write!(Packed, *out, &packed)?;
    } else {
        disk_write!(Packed, *out, block)?;
    }
    block.clear();
    Ok(())
}
fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

impl Journal {
    pub(super) fn versioned(&self) -> bool {
        self.path.ends_with("observations.v1")
    }

    // Keep both locks on the same inodes across the change. Move to v1
    // before publishing any compressed segment, back only after every raw
    // replacement has reached disk. Never change the protected head.
    pub(super) fn set_version(&mut self, versioned: bool) -> Result<()> {
        require(self.mode == Mode::Convert, "read-only journal")?;
        self.stable()?;
        if self.versioned() != versioned {
            let name = if versioned {
                "observations.v1"
            } else {
                "observations"
            };
            let next = self.path.with_file_name(name);
            require(!exists(&next)?, "ambiguous journal")?;
            disk_op!(VersionRename, fs::rename(&self.path, &next))?;
            self.path = next;
            #[cfg(test)]
            interrupt("version_rename");
        }
        // Also repeat a possibly failed directory sync on retry.
        disk_op!(
            VersionDir,
            File::open(self.path.parent().ok_or("root")?)?.sync_all()
        )?;
        #[cfg(test)]
        interrupt("version_dir");
        self.stable()
    }

    fn packing_file(&self) -> Result<Option<File>> {
        let path = self.path.with_file_name("observations.packing");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => require(result?.is_file(), "journal file")?,
        }
        let file = open(&path, false, false)?;
        file.try_lock().map_err(|_| "journal lock")?;
        Ok(Some(file))
    }
    pub(super) fn packing_bytes(&self) -> Result<u64> {
        match self.packing_file()? {
            Some(f) => Ok(f.metadata()?.len()),
            None => Ok(0),
        }
    }
    fn discard_tail(&mut self) -> Result<()> {
        self.stable()?;
        require(self.mode != Mode::Verify, "read-only journal")?;
        if self.tail != 0 {
            disk_op!(TrimJournal, self.file.set_len(self.disk))?;
            #[cfg(test)]
            interrupt("tail");
            disk_op!(TrimJournalSync, self.file.sync_all())?;
            #[cfg(test)]
            interrupt("tail_sync");
            self.tail = 0;
        }
        Ok(())
    }
    pub(super) fn compact(self) -> Result<(u64, u64)> {
        self.compact_with_space(space)
    }
    fn compact_with_space(
        mut self,
        available: impl FnOnce(&Path) -> Result<u64>,
    ) -> Result<(u64, u64)> {
        self.stable()?;
        require(self.mode != Mode::Verify, "read-only journal")?;
        let root = self.path.parent().ok_or("root")?.to_owned();
        let tmp = root.join("observations.packing");
        let scratch = self.packing_file()?;
        let auth = self.authenticate()?;
        self.discard_tail()?;
        if let Some(file) = scratch {
            remove_locked(&tmp, file)?;
            #[cfg(test)]
            interrupt("scratch");
            File::open(&root)?.sync_all()?;
            #[cfg(test)]
            interrupt("scratch_dir");
        }
        if auth.packed_only {
            return Ok((self.disk, self.disk));
        }
        require(
            available(&root)? > self.disk.saturating_add(512 << 20),
            "disk reserve",
        )?;
        let mut out = open(&tmp, true, true)?;
        out.try_lock()?;
        #[cfg(test)]
        interrupt("packing_create");
        let mut remaining = self.disk;
        let mut buffer = Vec::new();
        self.replay(&auth.blocks, |raw| {
            if remaining == 0 {
                return Ok(());
            }
            buffer.extend((raw.len() as u32).to_be_bytes());
            buffer.extend(raw);
            if buffer.len() >= BLOCK {
                pack(&mut out, &mut buffer, &mut remaining)?;
                #[cfg(test)]
                interrupt("packing_block");
            }
            Ok(())
        })?;
        if !buffer.is_empty() {
            pack(&mut out, &mut buffer, &mut remaining)?;
        }
        if remaining == 0 {
            self.stable()?;
            remove_locked(&tmp, out)?;
            #[cfg(test)]
            interrupt("packing_discard");
            File::open(root)?.sync_all()?;
            #[cfg(test)]
            interrupt("packing_discard_dir");
            return Ok((self.disk, self.disk));
        }
        disk_op!(PackedSync, out.sync_all())?;
        #[cfg(test)]
        interrupt("packed");
        let mut next = Self {
            file: out,
            path: tmp.clone(),
            guard: self.guard.clone(),
            guard_dir: self.guard_dir.try_clone()?,
            mode: self.mode,
            tail: 0,
            disk: 0,
            len: self.len,
            digest: self.digest,
            failed: false,
        };
        next.authenticate()?;
        next.disk = next.file.stream_position()?;
        next.stable()?;
        self.stable()?;
        require(next.disk == self.disk - remaining, "packed length")?;
        disk_op!(PackedRename, fs::rename(tmp, &self.path))?;
        #[cfg(test)]
        interrupt("packed_rename");
        disk_op!(PackedDir, File::open(root)?.sync_all())?;
        #[cfg(test)]
        interrupt("packed_dir");
        Ok((self.disk, next.disk))
    }
    #[cfg(test)]
    pub fn open(p: &policy::Policy, replay: impl FnMut(&[u8]) -> Result<()>) -> Result<Self> {
        Self::open_profiled(p, Mode::Run, replay).map(|(journal, _)| journal)
    }
    pub(super) fn open_profiled(
        p: &policy::Policy,
        mode: Mode,
        mut replay: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<(Self, Timing)> {
        let mut timing = Timing::default();
        p.validate()?;
        let new = !p.root.try_exists()?;
        require(!new || mode == Mode::Run, "missing existing journal")?;
        require(
            new == !p.guard.try_exists()?,
            "missing guard or mismatched store",
        )?;
        private(&p.root, new)?;
        private(&p.guard, new)?;
        // The guard may be mounted independently and shared by two copies of
        // a store. Lock the directory since the head is replaced on append.
        let guard_dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&p.guard)?;
        guard_dir.try_lock().map_err(|_| "guard lock")?;
        // The journal name gates the physical segment format. Old binaries
        // require the legacy path and must fail before touching a v1 store.
        let legacy = p.root.join("observations");
        let versioned = p.root.join("observations.v1");
        let path = if new || exists(&versioned)? {
            require(!exists(&legacy)?, "ambiguous journal")?;
            versioned
        } else {
            legacy
        };
        let file = open(&path, new, mode != Mode::Verify)?;
        file.try_lock().map_err(|_| "journal lock")?;
        let mut j = Self {
            mode,
            tail: 0,
            file,
            path,
            guard: p.guard.clone(),
            guard_dir,
            disk: 0,
            len: 0,
            digest: [0; 32],
            failed: false,
        };
        let mut genesis = p.fingerprint().to_vec();
        if new {
            let mut nonce = [0; 32];
            openssl::rand::rand_bytes(&mut nonce)?;
            genesis.extend(nonce);
            File::open(&p.root)?.sync_all()?;
            j.append(&genesis)?;
        } else {
            let head = input::read(&p.guard.join("head"), 72)?;
            require(
                head.len() == 72 && Sha256::digest(&head[..40])[..] == head[40..],
                "guard checksum",
            )?;
            j.len = u64::from_be_bytes(head[..8].try_into()?);
            j.digest = head[8..40].try_into()?;
            require(j.len >= 68, "short journal")?;
            let start = Instant::now();
            let auth = j.authenticate()?;
            timing.authenticate = start.elapsed();
            timing.blocks = auth.blocks.len();
            let start = Instant::now();
            let mut first = true;
            // The replay visitor owns any read-ahead worker. Drop it (and
            // join the worker) before either lock can be released on error.
            j.replay(&auth.blocks, move |raw| {
                if first {
                    first = false;
                    require(raw.len() == 64 && raw[..32] == genesis, "foreign policy")
                } else {
                    replay(raw)
                }
            })?;
            timing.replay = start.elapsed();
            j.disk = j.file.stream_position()?;
            j.tail = j
                .file
                .metadata()?
                .len()
                .checked_sub(j.disk)
                .ok_or("changed journal")?;
            if mode == Mode::Run && j.tail > 0 {
                j.discard_tail()?;
            }
        }
        j.stable()?;
        timing.disk = j.disk;
        timing.logical = j.len;
        Ok((j, timing))
    }
    fn authenticate(&mut self) -> Result<Authenticated> {
        let mut blocks = Vec::new();
        let mut packed_only = true;
        let mut size = 0;

        self.file.rewind()?;
        let mut reader = io::BufReader::with_capacity(256 << 10, &mut self.file);
        let mut left = self.len;
        let mut digest = [0; 32];
        while left > 0 {
            let (packet, packed) = packet(&mut reader, left)?;
            packed_only &= packed;
            let mut data = packet.as_slice();
            while !data.is_empty() {
                digest = chain(digest, frame(&mut data)?);
            }
            size += packet.len();
            left -= packet.len() as u64;
            if size >= BLOCK || left == 0 {
                require(blocks.len() < 1 << 20, "journal replay limit")?;
                blocks.push((size, digest));
                size = 0;
            }
        }
        // Read-ahead may include an unguarded tail. Truncate at the logical cursor.
        let end = reader.stream_position()?;
        self.file.seek(SeekFrom::Start(end))?;
        require(digest == self.digest, "journal integrity")?;
        Ok(Authenticated {
            blocks,
            packed_only,
        })
    }
    fn replay(
        &mut self,
        blocks: &[(usize, Hash)],
        mut visit: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.file.rewind()?;
        let mut reader = io::BufReader::with_capacity(256 << 10, &mut self.file);
        let mut digest = [0; 32];
        for &(size, expected) in blocks {
            // Recheck whole record-aligned blocks in memory before decoding.
            let mut block = Vec::with_capacity(size);
            while block.len() < size {
                block.extend(packet(&mut reader, (size - block.len()) as u64)?.0);
            }
            let mut data = block.as_slice();
            while !data.is_empty() {
                digest = chain(digest, frame(&mut data)?);
            }
            require(digest == expected, "journal changed during replay")?;
            data = &block;
            while !data.is_empty() {
                visit(frame(&mut data)?)?;
            }
        }
        // Read-ahead may include an unguarded tail. Truncate at the logical cursor.
        let end = reader.stream_position()?;
        self.file.seek(SeekFrom::Start(end))?;
        require(digest == self.digest, "missing replay data")
    }
    pub fn stable(&self) -> Result<()> {
        let held = self.guard_dir.metadata()?;
        let current = fs::symlink_metadata(&self.guard)?;
        require(
            current.is_dir()
                && current.mode() & 0o077 == 0
                && held.dev() == current.dev()
                && held.ino() == current.ino(),
            "guard changed",
        )?;
        let a = self.file.metadata()?;
        let b = fs::symlink_metadata(&self.path)?;
        require(
            !self.failed
                && a.ino() == b.ino()
                && a.dev() == b.dev()
                && a.nlink() == 1
                && a.mode() & 0o077 == 0
                && self.disk.checked_add(self.tail) == Some(a.len()),
            "changed journal",
        )?;
        if self.len != 0 {
            let head = input::read(&self.guard.join("head"), 72)?;
            require(
                head.len() == 72
                    && head[..8] == self.len.to_be_bytes()
                    && head[8..40] == self.digest
                    && head[40..] == Sha256::digest(&head[..40])[..],
                "guard changed",
            )?;
        }
        Ok(())
    }
    pub fn append(&mut self, raw: &[u8]) -> Result<()> {
        self.append_group(&[raw])
    }
    // Keep original frames and digest chaining. One guard replacement covers
    // the entire prefix, including every individual event in this group.
    pub fn append_group(&mut self, frames: &[&[u8]]) -> Result<()> {
        require(
            self.mode == Mode::Run
                && !self.failed
                && (1..=64).contains(&frames.len())
                && frames.iter().all(|raw| {
                    (1..=LIMIT).contains(&raw.len())
                        && (frames.len() == 1
                            || raw.len() <= xrplite::evidence::Validation::MAX_BYTES + 5)
                }),
            "journal unavailable",
        )?;
        self.stable()?;
        require(
            space(&self.guard)? >= 128 << 20
                && space(self.path.parent().ok_or("store root")?)? >= 512 << 20,
            "disk reserve",
        )?;
        self.failed = true;
        self.file.seek(SeekFrom::Start(self.disk))?;
        for raw in frames {
            disk_write!(Frame, self.file, &(raw.len() as u32).to_be_bytes())?;
            #[cfg(test)]
            interrupt("frame");
            disk_write!(Payload, self.file, raw)?;
            #[cfg(test)]
            interrupt("payload");
            self.len = self
                .len
                .checked_add(4 + raw.len() as u64)
                .ok_or("journal overflow")?;
            self.digest = chain(self.digest, raw);
            #[cfg(test)]
            interrupt("group_frame");
        }
        disk_op!(JournalSync, self.file.sync_all())?;
        #[cfg(test)]
        interrupt("journal");
        self.disk = self.file.stream_position()?;
        let mut head = self.len.to_be_bytes().to_vec();
        head.extend(self.digest);
        head.extend(Sha256::digest(&head));
        let tmp = self.guard.join("pending");
        if tmp.try_exists()? {
            fs::remove_file(&tmp)?;
        }
        let mut f = open(&tmp, true, true)?;
        disk_write!(Head, f, &head)?;
        #[cfg(test)]
        interrupt("pending");
        disk_op!(HeadSync, f.sync_all())?;
        #[cfg(test)]
        interrupt("head");
        disk_op!(HeadRename, fs::rename(tmp, self.guard.join("head")))?;
        #[cfg(test)]
        interrupt("rename");
        disk_op!(GuardDir, File::open(&self.guard)?.sync_all())?;
        #[cfg(test)]
        interrupt("directory");
        self.failed = false;
        Ok(())
    }
}
#[test]
fn guarded_prefix() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let mut j = Journal::open(&p, |_| Ok(())).unwrap();
    assert!(Journal::open(&p, |_| Ok(())).is_err());
    // A cloned journal has a different inode but must not share this guard.
    let mut copy = p.clone();
    copy.root = p.root.with_file_name("copy");
    private(&copy.root, true).unwrap();
    fs::copy(&j.path, copy.root.join("observations.v1")).unwrap();
    assert_eq!(
        Journal::open(&copy, |_| Ok(())).err().unwrap().to_string(),
        "guard lock"
    );
    let old = p.guard.with_file_name("original");
    fs::rename(&p.guard, &old).unwrap();
    private(&p.guard, true).unwrap();
    fs::copy(old.join("head"), p.guard.join("head")).unwrap();
    assert!(j.stable().is_err());
    fs::rename(&p.guard, p.guard.with_file_name("substitute")).unwrap();
    fs::rename(old, &p.guard).unwrap();
    j.append(b"failed observation").unwrap();
    j.file.write_all(b"partial").unwrap();
    drop(j);
    let mut n = 0;
    let mut j = Journal::open(&p, |r| {
        assert_eq!(r, b"failed observation");
        n += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(n, 1);
    assert_eq!(j.file.metadata().unwrap().len(), j.len);
    let auth = j.authenticate().unwrap();
    j.file.seek(SeekFrom::End(-1)).unwrap();
    j.file.write_all(b"Z").unwrap();
    assert!(
        j.replay(&auth.blocks, |_| panic!("changed bytes reached decoder"))
            .is_err()
    );
    j.file.rewind().unwrap();
    j.file.write_all(&[42]).unwrap();
    drop(j);
    assert!(Journal::open(&p, |_| panic!("bad replay")).is_err());
}

pub fn space(p: &Path) -> Result<u64> {
    let s = rustix::fs::statvfs(p)?;
    Ok(s.f_bavail.saturating_mul(s.f_frsize))
}

#[test]
fn packing_preserves_guard_and_survives_interruptions() {
    let _trial = CRASH_TRIAL.lock().unwrap();
    let policy = |root, guard| policy::Policy {
        root,
        guard,
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    if let Some(root) = std::env::var_os("XRPLITE_PACK_TEST") {
        let p = policy(
            root.into(),
            std::env::var_os("XRPLITE_PACK_GUARD").unwrap().into(),
        );
        Journal::open_profiled(&p, Mode::Compact, |_| Ok(()))
            .unwrap()
            .0
            .compact()
            .unwrap();
        panic!("interruption missed");
    }
    for stage in [
        "tail",
        "tail_sync",
        "scratch",
        "scratch_dir",
        "packing_create",
        "packing_block",
        "packed",
        "packed_rename",
        "packed_dir",
        "packing_discard",
        "packing_discard_dir",
    ] {
        let d = crate::support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let mut j = Journal::open(&p, |_| Ok(())).unwrap();
        let compressible = !stage.starts_with("packing_discard");
        if compressible {
            j.append(&vec![73; BLOCK + 12]).unwrap();
            j.append(b"failed vote").unwrap();
        }
        j.file.write_all(b"incomplete").unwrap();
        j.file.sync_all().unwrap();
        let tmp = p.root.join("observations.packing");
        open(&tmp, true, true)
            .unwrap()
            .write_all(b"abandoned")
            .unwrap();
        let head = fs::read(p.guard.join("head")).unwrap();
        drop(j);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::journal::packing_preserves_guard_and_survives_interruptions",
            ])
            .env("XRPLITE_PACK_TEST", &p.root)
            .env("XRPLITE_PACK_GUARD", &p.guard)
            .env("XRPLITE_TEST_INTERRUPT", stage)
            .output()
            .unwrap();
        assert_eq!(status.status.code(), Some(97), "{stage}: {status:?}");
        assert_eq!(head, fs::read(p.guard.join("head")).unwrap());
        let j = Journal::open(&p, |_| Ok(())).unwrap();
        let (_, size) = j.compact().unwrap();
        assert!(!tmp.exists());
        assert!(size < 1 << 20);
        assert_eq!(head, fs::read(p.guard.join("head")).unwrap());
        if !compressible {
            assert_eq!(size, 68);
            Journal::open(&p, |_| panic!("unexpected event")).unwrap();
            continue;
        }
        let mut j = Journal::open(&p, |_| Ok(())).unwrap();
        j.append(b"after").unwrap();
        drop(j);
        let mut rows = Vec::new();
        let mut j = Journal::open(&p, |r| {
            rows.push(r.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            rows,
            [
                vec![73; BLOCK + 12],
                b"failed vote".to_vec(),
                b"after".to_vec()
            ]
        );
        j.file.seek(SeekFrom::Start(44)).unwrap();
        j.file.write_all(&[0xff; 8]).unwrap();
        drop(j);
        assert!(Journal::open(&p, |_| panic!("corrupt")).is_err());
    }
}

#[test]
#[ignore = "disposable vote-sized guarded append profile"]
fn vote_append_profile() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let mut j = Journal::open(&p, |_| Ok(())).unwrap();
    let sample = include_bytes!("../../../tests/fixtures/109037289.val");
    let mut durations = Vec::new();
    for _ in 0..64 {
        let start = Instant::now();
        j.append(sample).unwrap();
        durations.push(start.elapsed());
    }
    drop(j);
    let mut j = Journal::open(&p, |_| Ok(())).unwrap();
    let start = Instant::now();
    for _ in 0..8 {
        j.append_group(&[sample.as_slice(); 8]).unwrap();
    }
    eprintln!("64 more appends in groups of 8 {:?}", start.elapsed());
    drop(j);
    let mut replayed = 0;
    Journal::open(&p, |entry| {
        assert_eq!(entry, sample);
        replayed += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(replayed, 128);
    durations.sort_unstable();
    eprintln!(
        "64 guarded sample appends median {:?}, p95 {:?}",
        durations[31], durations[60]
    );
}

#[test]
fn interrupted_vote_group() {
    let _trial = CRASH_TRIAL.lock().unwrap();
    let policy = |root, guard| policy::Policy {
        root,
        guard,
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let events: [&[u8]; 3] = [b"first", b"second", b"conflict"];
    if let Some(root) = std::env::var_os("XRPLITE_GROUP_ROOT") {
        let p = policy(
            root.into(),
            std::env::var_os("XRPLITE_GROUP_GUARD").unwrap().into(),
        );
        Journal::open(&p, |_| Ok(()))
            .unwrap()
            .append_group(&events)
            .unwrap();
        panic!("missed interrupt");
    }
    for boundary in [
        "frame",
        "payload",
        "group_frame",
        "journal",
        "pending",
        "head",
        "rename",
        "directory",
    ] {
        let d = crate::support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let mut j = Journal::open(&p, |_| Ok(())).unwrap();
        j.append(b"prior").unwrap();
        let old = j.digest;
        let expected = events.iter().fold(old, |prev, v| chain(prev, v));
        drop(j);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "storage::journal::interrupted_vote_group"])
            .env("XRPLITE_GROUP_ROOT", &p.root)
            .env("XRPLITE_GROUP_GUARD", &p.guard)
            .env("XRPLITE_TEST_INTERRUPT", boundary)
            .output()
            .unwrap();
        assert_eq!(status.status.code(), Some(97));
        let mut seen = Vec::new();
        let mut reopened = Journal::open(&p, |v| {
            seen.push(v.to_vec());
            Ok(())
        })
        .unwrap();
        let durable = matches!(boundary, "rename" | "directory");
        let mut want = vec![b"prior".to_vec()];
        if durable {
            want.extend(events.iter().map(|v| v.to_vec()));
        }
        assert_eq!(seen, want);
        if !durable {
            assert_eq!(reopened.digest, old);
            reopened.append_group(&events).unwrap();
        }
        assert_eq!(reopened.digest, expected);
    }
}

#[test]
#[ignore = "disposable journal with repeated public samples, no trust decisions"]
fn compaction_cost() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let sample = include_bytes!("../../../tests/fixtures/109037289.txt");
    let mut j = Journal::open(&p, |_| Ok(())).unwrap();
    let start = Instant::now();
    for _ in 0..128 {
        j.append(sample).unwrap();
    }
    eprintln!("128 synced writes {:?}", start.elapsed());
    drop(j);
    let head = fs::read(p.guard.join("head")).unwrap();
    for i in 0..3 {
        let start = Instant::now();
        let mut count = 0;
        let journal = Journal::open(&p, |r| {
            assert_eq!(r, sample);
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 128);
        eprintln!(
            "Verified read {i} of {} file bytes {:?}",
            journal.disk,
            start.elapsed()
        );
        if i < 2 {
            let start = Instant::now();
            let (old, new) = journal.compact().unwrap();
            eprintln!("Pack {i} from {old} to {new} bytes {:?}", start.elapsed());
            assert_eq!(head, fs::read(p.guard.join("head")).unwrap());
        }
    }
}

#[test]
fn compaction_reserve_is_measured_after_cleanup_and_bounds_output() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let mut j = Journal::open(&p, |_| Ok(())).unwrap();
    j.append(&vec![42; BLOCK]).unwrap();
    j.compact().unwrap();
    let j = Journal::open(&p, |_| Ok(())).unwrap();
    let size = j.disk;
    assert_eq!(
        j.compact_with_space(|_| panic!("already packed")).unwrap(),
        (size, size)
    );

    let mut j = Journal::open(&p, |_| Ok(())).unwrap();
    j.append(&[71; 4096]).unwrap();
    let file = j.path.clone();
    let tmp = p.root.join("observations.packing");
    let head = fs::read(p.guard.join("head")).unwrap();
    let original = fs::read(&file).unwrap();
    let required = j.disk + (512 << 20);
    assert!(required < j.len + (512 << 20));
    open(&tmp, true, true)
        .unwrap()
        .write_all(&[1; 4096])
        .unwrap();
    let result = j.compact_with_space(|_| {
        assert!(!tmp.exists());
        Ok(required)
    });
    assert_eq!(result.unwrap_err().to_string(), "disk reserve");
    assert_eq!(fs::read(&file).unwrap(), original);
    let j = Journal::open(&p, |_| Ok(())).unwrap();
    let (old, new) = j.compact_with_space(|_| Ok(required + 1)).unwrap();
    assert!(new < old);
    assert_eq!(head, fs::read(p.guard.join("head")).unwrap());

    // An incompressible unit exactly at the remaining limit is never written.
    let mut f = open(&tmp, true, true).unwrap();
    let mut budget = 3;
    pack(&mut f, &mut vec![1, 2, 3], &mut budget).unwrap();
    assert_eq!(budget, 0);
    assert_eq!(f.metadata().unwrap().len(), 0);
}
