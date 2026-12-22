//! Stopped-store copy. Replay both ends, retaining the source locks throughout.
//! A backup checksum detects accidents. Only the separately protected guard
//! can establish continuity for a restore.
use super::*;
use sha2::Sha256;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::PathBuf,
};

fn private(dir: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    require(
        f.metadata()?.mode() & 0o077 == 0,
        "private directory required",
    )?;
    Ok(f)
}
fn create(dir: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(dir)?;
    Ok(())
}
fn reader(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    segment::check_file(&file.metadata()?)?;
    Ok(file)
}
fn head(dir: &Path) -> Result<[u8; 72]> {
    let mut file = reader(&dir.join("head"))?;
    require(file.metadata()?.len() == 72, "guard checksum")?;
    let mut data = [0; 72];
    file.read_exact(&mut data)?;
    Ok(data)
}
fn new_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}
fn transfer(src: &Path, dst: Option<&Path>) -> Result<(u64, [u8; 32])> {
    let mut source = reader(src)?;
    let len = source.metadata()?.len();
    let mut dest = dst.map(new_file).transpose()?;
    let mut hash = Sha256::new();
    let mut block = vec![0; 128 << 10];
    let mut left = len;
    while left != 0 {
        let size = left.min(block.len() as u64) as usize;
        let b = &mut block[..size];
        source.read_exact(b)?;
        hash.update(&*b);
        if let Some(f) = dest.as_mut() {
            disk_write!(Snapshot, *f, b)?;
        }
        left -= size as u64;
    }
    require(source.metadata()?.len() == len, "snapshot changed")?;
    if let Some(out) = dest {
        disk_op!(SnapshotSync, out.sync_all())?;
    }
    Ok((len, hash.finalize().into()))
}

fn inventory(chain: &Chain, target: &Path, restore: bool) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(b"XRPLite snapshot v1");
    hash.update(chain.policy.fingerprint());
    let mut copy = |name: &str, src: PathBuf, save: bool| -> Result<()> {
        let dst = target.join(name);
        let stamp = transfer(&src, save.then_some(dst.as_path()))?;
        if save {
            require(transfer(&dst, None)? == stamp, "snapshot changed")?;
        }
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name);
        hash.update(stamp.0.to_be_bytes());
        hash.update(stamp.1);
        Ok(())
    };
    let root = &chain.policy.root;
    private(&root.join("identity"))?;
    require(
        reader(&root.join("identity/overlay.key"))?
            .metadata()?
            .len()
            == 32,
        "invalid node key",
    )?;
    require(
        (1..=64 << 20).contains(&reader(&root.join("lists.bin"))?.metadata()?.len()),
        "list size",
    )?;
    copy("guard/head", chain.policy.guard.join("head"), true)?;
    let journal = if chain.versioned {
        "observations.v1"
    } else {
        "observations"
    };
    for name in [journal, "lists.bin", "identity/overlay.key"] {
        copy(
            name,
            root.join(name),
            !restore || name != "identity/overlay.key",
        )?;
    }
    for &group in chain.ends.keys() {
        let name = format!("ledger-{group}.bin");
        copy(&name, root.join(&name), true)?;
    }
    Ok(format!(
        "XRPLite-v1 {} {} {}\n",
        chain.through,
        chain.entries.len(),
        hex(&hash.finalize())
    ))
}

impl Chain {
    pub fn snapshot(
        policy: policy::Policy,
        log: log::Log,
        archive: PathBuf,
        trusted: Option<PathBuf>,
        sites: publisher::Sites,
    ) -> Result<serde_json::Value> {
        let start = Instant::now();
        let restore = trusted.is_some();
        let separate = policy.guard != policy.root.join("guard");
        let target = if restore { &policy.root } else { &archive };
        require(
            !archive.starts_with(&policy.root)
                && !policy.root.starts_with(&archive)
                && !archive.starts_with(&policy.guard)
                && !policy.guard.starts_with(&archive)
                && matches!(fs::symlink_metadata(target),Err(e) if e.kind()==io::ErrorKind::NotFound),
            "unsafe snapshot destination",
        )?;
        let parent = target.parent().ok_or("snapshot parent")?;
        let parent_dir = private(parent)?;
        // A fresh container often has the same PID after an interrupted copy.
        let mut nonce = [0; 16];
        openssl::rand::rand_bytes(&mut nonce)?;
        let stage = parent.join(format!(".xrplite-staging-{}", hex(&nonce)));
        let source = if restore {
            private(&archive)?;
            let root = archive.join("store");
            private(&root)?;
            private(&root.join("guard"))?;
            policy::Policy {
                guard: root.join("guard"),
                root,
                ..policy.clone()
            }
        } else {
            policy.clone()
        };
        let mut protection = None;
        if let Some(dir) = &trusted {
            require(
                !dir.starts_with(&archive)
                    && !archive.starts_with(dir)
                    && !target.starts_with(dir)
                    && !dir.starts_with(target)
                    && (!separate || dir == &policy.guard),
                "independent guard required",
            )?;
            let lock = private(dir)?;
            lock.try_lock().map_err(|_| "guard lock")?;
            require(head(dir)? == head(&source.guard)?, "trusted guard mismatch")?;
            protection = Some(lock);
        }
        let (chain, mut collector, plan) = Self::recover(source, log, journal::Mode::Verify)?;
        let journal = collector.journal.take().ok_or("missing journal")?;
        drop((collector, plan));
        let (through, count) = (chain.through, chain.entries.len());
        create(&stage)?;
        let store = if restore {
            stage.clone()
        } else {
            stage.join("store")
        };
        if !restore {
            create(&store)?;
        }
        for name in ["guard", "identity"] {
            create(&store.join(name))?;
        }
        let manifest = inventory(&chain, &store, restore)?;
        drop(chain); // Reclaim indexes before replaying the destination.
        if restore {
            let path = archive.join("manifest");
            let mut bytes = vec![0; manifest.len()];
            let mut file = reader(&path)?;
            require(
                file.metadata()?.len() == bytes.len() as u64,
                "snapshot changed",
            )?;
            file.read_exact(&mut bytes)?;
            require(bytes == manifest.as_bytes(), "snapshot changed")?;
        } else {
            let mut file = new_file(&stage.join("manifest"))?;
            disk_write!(Snapshot, file, manifest.as_bytes())?;
            disk_op!(SnapshotSync, file.sync_all())?;
        }
        // Never run a second copy of the archived overlay identity.
        peer::identity(Some(&store.join("identity")))?;
        sites.verify_copy(&store)?;
        for path in [
            store.join("guard"),
            store.join("identity"),
            store.clone(),
            stage.clone(),
        ] {
            disk_op!(SnapshotDir, private(&path)?.sync_all())?;
        }
        let staged = policy::Policy {
            root: store.clone(),
            guard: store.join("guard"),
            ..policy.clone()
        };
        let report = Self::verify_store(staged, log)?;
        require(report["retained_bodies"] == count, "snapshot changed")?;
        journal.stable()?;
        if let (Some(dir), Some(held)) = (&trusted, protection.as_ref()) {
            let a = held.metadata()?;
            let b = private(dir)?.metadata()?;
            require(
                a.dev() == b.dev()
                    && a.ino() == b.ino()
                    && head(dir)? == head(&store.join("guard"))?,
                "trusted guard mismatch",
            )?;
            if separate {
                // The configured guard is already locked and verified. Remove
                // only our own new temporary copy before publishing the root.
                fs::remove_file(store.join("guard/head"))?;
                fs::remove_dir(store.join("guard"))?;
                private(&store)?.sync_all()?;
            }
        }
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        disk_op!(
            SnapshotPublish,
            renameat_with(CWD, &stage, CWD, target, RenameFlags::NOREPLACE)
        )?;
        disk_op!(SnapshotDir, parent_dir.sync_all())?;
        Ok(
            serde_json::json!({"restored":restore,"through":through,"retained_bodies":count,
            "elapsed_ms":start.elapsed().as_millis(),"verified":true}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fault::{Fault, Site, inject};

    const LOG: log::Log = log::Log {
        level: log::Level::Warn,
    };

    fn settings(dir: &support::Paths) -> policy::Policy {
        policy::Policy {
            root: dir.0.clone(),
            guard: dir.1.clone(),
            count: 100,
            days: 1,
            freshness: 900,
            floor: 21,
            rounds: 2,
        }
    }
    fn sites(p: &policy::Policy) -> publisher::Sites {
        publisher::Sites::new(
            0,
            policy::PINS.iter().map(|v| v.to_string()).collect(),
            vec![
                "https://vl.ripple.com/".into(),
                "https://unl.xrplf.org/".into(),
            ],
            p.root.join("lists.bin"),
            300,
        )
        .unwrap()
    }
    fn setup() -> (support::Paths, policy::Policy, PathBuf) {
        let dir = support::Paths::new();
        let p = settings(&dir);
        let root = dir.0.parent().unwrap();
        create(&root.join("private")).unwrap();
        let archive = root.join("private/copy");
        drop(Chain::open(p.clone(), LOG).unwrap());
        peer::identity(Some(&p.root.join("identity"))).unwrap();
        sites(&p).open().unwrap();
        (dir, p, archive)
    }
    fn backup(p: &policy::Policy, archive: &Path) -> Result<serde_json::Value> {
        Chain::snapshot(p.clone(), LOG, archive.to_owned(), None, sites(p))
    }
    fn restore(p: &policy::Policy, archive: &Path, separate: bool) -> Result<serde_json::Value> {
        let mut dest = p.clone();
        dest.root = archive.with_file_name("restored");
        if !separate {
            dest.guard = dest.root.join("guard");
        }
        Chain::snapshot(
            dest,
            LOG,
            archive.to_owned(),
            Some(p.guard.clone()),
            sites(p),
        )
    }
    #[test]
    fn locked_and_guarded() {
        for separate in [false, true] {
            let (_dir, p, archive) = setup();
            let (_, live) = Chain::open(p.clone(), LOG).unwrap();
            assert!(backup(&p, &archive).is_err());
            drop(live);
            backup(&p, &archive).unwrap();
            assert!(backup(&p, &archive).is_err());
            restore(&p, &archive, separate).unwrap();
            assert!(restore(&p, &archive, separate).is_err());
            let mut dest = p.clone();
            dest.root = archive.with_file_name("restored");
            if !separate {
                dest.guard = dest.root.join("guard");
            }
            assert_eq!(head(&dest.guard).unwrap(), head(&p.guard).unwrap());
            assert_ne!(
                fs::read(dest.root.join("identity/overlay.key")).unwrap(),
                fs::read(p.root.join("identity/overlay.key")).unwrap()
            );
            Chain::verify_store(dest, LOG).unwrap();
        }
    }
    #[test]
    fn refuse_stale_or_damaged() {
        for damage in [
            "manifest",
            "store/observations.v1",
            "store/guard/head",
            "store/lists.bin",
            "newer",
        ] {
            let (_dir, p, archive) = setup();
            backup(&p, &archive).unwrap();
            if damage == "newer" {
                let (_, mut c) = Chain::open(p.clone(), LOG).unwrap();
                c.record(6, now().unwrap(), &[]).unwrap();
            } else {
                fs::write(archive.join(damage), b"torn").unwrap();
            }
            assert!(restore(&p, &archive, false).is_err());
            assert!(!archive.with_file_name("restored").exists());
            Chain::verify_store(p, LOG).unwrap();
        }
    }
    #[test]
    fn snapshot_faults() {
        for (site, fault) in [
            (Site::Snapshot, Fault::Torn),
            (Site::Snapshot, Fault::Zero),
            (Site::SnapshotSync, Fault::Full),
            (Site::SnapshotDir, Fault::Io),
            (Site::SnapshotPublish, Fault::Io),
        ] {
            for restoring in [false, true] {
                let (_dir, p, archive) = setup();
                if restoring {
                    backup(&p, &archive).unwrap();
                }
                let result = inject(site, fault, 0, || {
                    if restoring {
                        restore(&p, &archive, false)
                    } else {
                        backup(&p, &archive)
                    }
                });
                assert!(result.is_err());
                assert_eq!(archive.exists(), restoring);
                assert!(!archive.with_file_name("restored").exists());
                Chain::verify_store(p.clone(), LOG).unwrap();
                if !restoring {
                    backup(&p, &archive).unwrap();
                }
                restore(&p, &archive, false).unwrap();
            }
        }
    }
    #[test]
    fn refuse_linked_and_missing_state() {
        for name in ["lists.bin", "identity/overlay.key", "guard/head"] {
            let (_dir, p, archive) = setup();
            let path = if name == "guard/head" {
                p.guard.join("head")
            } else {
                p.root.join(name)
            };
            let other = archive.with_file_name("alias");
            fs::hard_link(&path, &other).unwrap();
            assert!(backup(&p, &archive).is_err());
            fs::remove_file(&path).unwrap();
            assert!(backup(&p, &archive).is_err());
            std::os::unix::fs::symlink(&other, &path).unwrap();
            assert!(backup(&p, &archive).is_err());
            assert!(!archive.exists());
        }
    }
}
