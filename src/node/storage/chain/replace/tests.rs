//! Independent raw files and an in-memory index. No synthetic ledger is
//! journaled or accepted as an anchor. The CLI trial uses real decisions.
use super::*;
use crate::storage::fault::{Fault, Site, inject};
use std::{env, path::PathBuf, process::Command};

const LOG: log::Log = log::Log {
    level: log::Level::Warn,
};
fn policy(root: PathBuf, guard: PathBuf) -> policy::Policy {
    policy::Policy {
        root,
        guard,
        count: 1,
        days: 1,
        freshness: 900,
        floor: 21,
        rounds: 2,
    }
}

fn fixture(n: u32) -> acquire::Ledger {
    let mut l = public_body();
    let mut h = *l.header.wire_bytes();
    h[..4].copy_from_slice(&n.to_be_bytes());
    if n == 257 {
        l.rows.clear();
        h[44..76].fill(0);
    }
    l.header = Header::try_from(h.as_slice()).unwrap();
    l
}

fn indexed(p: policy::Policy, create: bool) -> (Chain, Collector) {
    if create {
        let (_, mut c) = Chain::open(p.clone(), LOG).unwrap();
        c.record(6, 1, &[]).unwrap();
        drop(c);
        Chain::convert_bodies(p.clone(), LOG, false).unwrap();
    }
    let (mut s, c, _) = Chain::recover(p, LOG, journal::Mode::Convert).unwrap();
    assert!(s.coverage().unwrap().is_none());
    for n in [258, 257, 256, 255] {
        let l = fixture(n);
        let b = Body::encode(&l.header, &l.pairs()).unwrap();
        let raw = b.bytes();
        let offset = s.ends.get(&(n / 256)).copied().unwrap_or(0);
        if create {
            let mut f = OpenOptions::new()
                .mode(0o600)
                .append(true)
                .create(true)
                .open(s.segment(n))
                .unwrap();
            f.write_all(raw).unwrap();
            f.sync_all().unwrap();
        }
        s.insert(Entry {
            ids: prefixes(&l.pairs()).unwrap(),
            h: l.header,
            offset,
            size: raw.len(),
            support: 258,
            checksum: [0; 32],
            body_digest: sha2::Sha256::digest(raw).into(),
        })
        .unwrap();
    }
    s.through = 258;
    s.verify_retained(LOG).unwrap();
    assert!(s.repair.is_empty());
    (s, c)
}

fn convert(s: &mut Chain, c: &mut Collector, upgrade: bool) -> Result<()> {
    s.convert(c.journal.as_mut().unwrap(), upgrade)
}

fn check(s: &Chain) {
    assert_eq!(s.coverage().unwrap(), Some(255..=258));
    for n in 255..=258 {
        assert_eq!(s.body(n).unwrap().pairs().unwrap(), fixture(n).pairs());
        assert_eq!(s.support(n).unwrap(), 258);
    }
}

#[test]
fn interrupted_conversion_can_resume_or_roll_back() {
    let _trial = journal::CRASH_TRIAL.lock().unwrap();
    if let Some(root) = env::var_os("XRPLITE_CONVERT_ROOT") {
        let p = policy(
            root.into(),
            env::var_os("XRPLITE_CONVERT_GUARD").unwrap().into(),
        );
        let (mut s, mut c) = indexed(p, false);
        convert(&mut s, &mut c, env::var_os("XRPLITE_UPGRADE").is_some()).unwrap();
        panic!("missed interruption");
    }
    for upgrade in [true, false] {
        for stage in [
            "discard_replacement",
            "version_rename",
            "version_dir",
            "replace_create",
            "segment_header",
            "partial_repair",
            "body",
            "segment_slot",
            "segment",
            "replace_rename",
            "segments",
        ] {
            if !upgrade && matches!(stage, "segment_header" | "segment_slot") {
                continue;
            }
            let d = support::Paths::new();
            let p = policy(d.0.clone(), d.1.clone());
            let (mut s, mut c) = indexed(p.clone(), true);
            let raw = fs::read(s.segment(258)).unwrap();
            let guard = fs::read(p.guard.join("head")).unwrap();
            let journal = fs::read(p.root.join("observations")).unwrap();
            if !upgrade {
                convert(&mut s, &mut c, true).unwrap();
                assert!(fs::metadata(s.segment(258)).unwrap().len() < raw.len() as u64);
            }
            if stage == "discard_replacement" {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(p.root.join("ledger.replacing"))
                    .unwrap()
                    .write_all(b"interrupted")
                    .unwrap();
            }
            drop(c);
            let mut child = Command::new(env::current_exe().unwrap());
            if upgrade {
                child.env("XRPLITE_UPGRADE", "1");
            } else {
                child.env_remove("XRPLITE_UPGRADE");
            }
            let test =
                "storage::chain::replace::tests::interrupted_conversion_can_resume_or_roll_back";
            let out = child
                .args(["--exact", test])
                .env("XRPLITE_CONVERT_ROOT", &p.root)
                .env("XRPLITE_CONVERT_GUARD", &p.guard)
                .env("XRPLITE_TEST_INTERRUPT", stage)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(97), "{stage} {out:?}");
            let (mut s, mut c) = indexed(p.clone(), false);
            check(&s);
            if !s.versioned {
                assert_eq!(fs::read(s.segment(258)).unwrap(), raw);
            }
            if matches!(stage, "replace_rename" | "segments") {
                assert_eq!(s.segment_layout(0, &s.regions(0)).unwrap().0, upgrade);
                assert_ne!(s.segment_layout(1, &s.regions(1)).unwrap().0, upgrade);
            }
            // Reverse direction immediately after a crash, then complete
            // both conversions including an idempotent retry.
            for target in [!upgrade, true, true, false, false] {
                convert(&mut s, &mut c, target).unwrap();
                check(&s);
                assert_eq!(fs::read(p.guard.join("head")).unwrap(), guard);
                assert_eq!(s.versioned, target);
                assert!(!p.root.join("ledger.replacing").exists());
            }
            assert_eq!(fs::read(p.root.join("observations")).unwrap(), journal);
            assert_eq!(fs::read(s.segment(258)).unwrap(), raw);
            drop(c);
            assert!(Chain::open(p, LOG).unwrap().0.coverage().unwrap().is_none());
        }
    }
}

#[test]
fn returned_migration_errors_leave_a_readable_store() {
    use Site::*;
    for (site, fault) in [
        (VersionRename, Fault::Full),
        (VersionDir, Fault::Io),
        (SegmentHeader, Fault::Torn),
        (SegmentSlot, Fault::Zero),
        (Repair, Fault::Torn),
        (RepairSync, Fault::Io),
        (SwapRename, Fault::Full),
        (SegmentDir, Fault::Io),
    ] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (mut s, mut c) = indexed(p.clone(), true);
        let head = fs::read(p.guard.join("head")).unwrap();
        assert!(inject(site, fault, 0, || convert(&mut s, &mut c, true)).is_err());
        drop(c);
        let (mut s, mut c) = indexed(p.clone(), false);
        check(&s);
        if p.root.join("ledger.replacing").exists() {
            assert!(inject(SwapCleanup, Fault::Io, 0, || convert(&mut s, &mut c, false)).is_err());
        }
        convert(&mut s, &mut c, false).unwrap();
        check(&s);
        assert_eq!(fs::read(p.guard.join("head")).unwrap(), head);
    }
}

#[test]
fn changed_size_repair_preserves_neighbors_and_handles_partial_loss() {
    let d = support::Paths::new();
    let p = policy(d.0.clone(), d.1.clone());
    let (mut s, mut c) = indexed(p.clone(), true);
    convert(&mut s, &mut c, true).unwrap();
    let file = s.segment(258);
    let mut data = fs::read(&file).unwrap();
    let len = data.len();
    data[segment::HEADER] ^= 1;
    fs::write(&file, &data).unwrap();
    assert!(s.checked_body(258).is_err());
    let mut reordered = fixture(258);
    reordered.rows.reverse();
    for site in [Site::SiblingRead, Site::RepairSync, Site::SwapRename] {
        assert!(inject(site, Fault::Io, 0, || s.restore(&reordered)).is_err());
        assert_eq!(fs::read(&file).unwrap(), data);
        assert!(s.coverage().is_err());
    }
    s.restore(&reordered).unwrap();
    assert_ne!(fs::metadata(&file).unwrap().len(), len as u64);
    s.verify_retained(LOG).unwrap();
    assert!(s.repair.is_empty());
    assert_eq!(s.body(258).unwrap().pairs().unwrap(), reordered.pairs());
    for n in [256, 257] {
        assert_eq!(s.body(n).unwrap().pairs().unwrap(), fixture(n).pairs());
    }
    // Only one body has been requested when the lost segment is discovered.
    OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(15)
        .unwrap();
    assert!(s.checked_body(256).is_err());
    s.restore(&fixture(256)).unwrap();
    assert!(s.coverage().is_err());
    s.repair.clear();
    s.verify_retained(LOG).unwrap();
    assert_eq!(s.repair.iter().copied().collect::<Vec<_>>(), [257, 258]);
    s.restore(&fixture(258)).unwrap();
    s.restore(&fixture(257)).unwrap();
    check(&s);
    convert(&mut s, &mut c, false).unwrap();
    check(&s);
}

#[test]
fn batch_append_ignores_torn_slots_and_preserves_older_frames() {
    let d = support::Paths::new();
    let p = policy(d.0.clone(), d.1.clone());
    let (mut s, mut c) = indexed(p, true);
    convert(&mut s, &mut c, true).unwrap();
    let len = fs::metadata(s.segment(256)).unwrap().len();
    let pending = fixture(259);
    assert!(
        inject(Site::SegmentSlot, Fault::Torn, 0, || s
            .write_body(&pending, &mut vec![]))
        .is_err()
    );
    assert!(fs::metadata(s.segment(256)).unwrap().len() > len);
    assert_eq!(s.segment_layout(1, &s.regions(1)).unwrap().1, len);
    check(&s);
    let mut staged = BTreeMap::new();
    let mut records = Vec::new();
    let original = s.ends.clone();
    for n in 259..262 {
        let l = fixture(n);
        let b = Body::encode(&l.header, &l.pairs()).unwrap();
        s.store_encoded(&l, b.bytes(), &mut records, &mut staged)
            .unwrap();
    }
    s.ends = original;
    s.sync_root().unwrap();
    let mut entries = records.as_slice();
    for n in 259..262 {
        s.insert(s.read_entry(&mut entries).unwrap()).unwrap();
        assert_eq!(s.body(n).unwrap().pairs().unwrap(), fixture(n).pairs());
    }
    assert!(entries.is_empty());
    assert_eq!(
        s.segment_layout(1, &s.regions(1)).unwrap().1,
        fs::metadata(s.segment(256)).unwrap().len()
    );
    convert(&mut s, &mut c, false).unwrap();
    for n in 255..262 {
        assert_eq!(s.body(n).unwrap().pairs().unwrap(), fixture(n).pairs());
    }
}

#[test]
fn reject_links_and_unverified_replacements() {
    let d = support::Paths::new();
    let p = policy(d.0.clone(), d.1.clone());
    let (mut s, mut c) = indexed(p.clone(), true);
    let raw = fs::read(s.segment(255)).unwrap();
    let scratch = p.root.join("ledger.replacing");
    std::os::unix::fs::symlink(s.segment(255), &scratch).unwrap();
    assert!(convert(&mut s, &mut c, true).is_err());
    fs::remove_file(&scratch).unwrap();
    fs::hard_link(s.segment(255), &scratch).unwrap();
    assert!(convert(&mut s, &mut c, true).is_err());
    fs::remove_file(&scratch).unwrap();
    assert_eq!(fs::read(s.segment(255)).unwrap(), raw);
    let mut corrupt = raw.clone();
    corrupt[0] ^= 0xff;
    fs::write(s.segment(255), &corrupt).unwrap();
    assert!(convert(&mut s, &mut c, true).is_err());
    assert_eq!(fs::read(s.segment(255)).unwrap(), corrupt);
    assert!(!p.root.join("observations").exists());
}
