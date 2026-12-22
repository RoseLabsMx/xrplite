use super::*;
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

// The in-memory seed exercises the real pruning floor and replay of
// the retirement only. It is never journaled as a trusted decision.
fn seed(chain: &mut Chain) {
    for n in 255u32..=259 {
        let mut h = [0; 118];
        h[..4].copy_from_slice(&n.to_be_bytes());
        h[112..116].copy_from_slice(&((n - 255) * 86401).to_be_bytes());
        chain
            .insert(Entry {
                h: Header::try_from(h.as_slice()).unwrap(),
                offset: u64::from(n.saturating_sub(256)) * 4,
                size: 4,
                support: 259,
                ids: Vec::new(),
                checksum: [0; 32],
                body_digest: sha2::Sha256::digest([0; 4]).into(),
            })
            .unwrap();
    }
    chain.through = 259;
}

fn segments(chain: &Chain) {
    for (n, bytes) in [
        (255, vec![0; 4]),
        (256, [vec![0; 16], vec![7; 32]].concat()),
    ] {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(chain.segment(n))
            .unwrap();
        f.write_all(&bytes).unwrap();
        f.sync_all().unwrap();
    }
    chain.sync_root().unwrap();
}

#[test]
fn interrupted_retirement_and_cleanup() {
    let _trial = journal::CRASH_TRIAL.lock().unwrap();
    if let Some(root) = env::var_os("XRPLITE_RETIRE_ROOT") {
        let p = policy(
            root.into(),
            env::var_os("XRPLITE_RETIRE_GUARD").unwrap().into(),
        );
        let (mut chain, mut c) = Chain::open(p, LOG).unwrap();
        seed(&mut chain);
        if env::var_os("XRPLITE_RECLAIM").is_some() {
            // Model an exit after the retirement was guarded but before unlink.
            let raw = 256u32.to_be_bytes();
            let (segment, end) = chain.retire(&raw).unwrap();
            c.record(10, now().unwrap(), &raw).unwrap();
            let mut plan = Plan::default();
            plan.retired(&chain, segment, &end).unwrap();
            chain.verify_retained(LOG).unwrap();
            plan.retained(&chain).unwrap();
            plan.reclaim(&chain, c.journal.as_ref().unwrap()).unwrap();
        } else {
            chain.prune(&mut c).unwrap();
        }
        panic!("missed interruption");
    }
    for (reclaim, stage) in [
        (false, "journal"),
        (false, "head"),
        (false, "rename"),
        (false, "directory"),
        (false, "retirement"),
        (false, "retired_unlink"),
        (false, "segments"),
        (true, "reclaim_retired"),
        (true, "reclaim_tail"),
        (true, "reclaim_sync"),
        (true, "segments"),
    ] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (mut s, mut c) = Chain::open(p.clone(), LOG).unwrap();
        seed(&mut s);
        segments(&s);
        drop(c.journal.take());
        let mut child = Command::new(env::current_exe().unwrap());
        if reclaim {
            child.env("XRPLITE_RECLAIM", "1");
        }
        let out = child
            .args([
                "--exact",
                "storage::chain::maintenance::tests::interrupted_retirement_and_cleanup",
            ])
            .env("XRPLITE_RETIRE_ROOT", &p.root)
            .env("XRPLITE_RETIRE_GUARD", &p.guard)
            .env("XRPLITE_TEST_INTERRUPT", stage)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(97), "{stage} {out:?}");
        let head = fs::read(p.guard.join("head")).unwrap();
        let mut plan = Plan::default();
        let mut profile = replay::Profile::default();
        let (j, _) = journal::Journal::open_profiled(&p, Mode::Compact, |raw| {
            let (segment, end) = profile.event(&mut s, &mut c, raw)?.unwrap();
            plan.retired(&s, segment, &end)
        })
        .unwrap();
        s.verify_retained(LOG).unwrap();
        assert!(s.repair.is_empty());
        plan.retained(&s).unwrap();
        let retired = !matches!(stage, "journal" | "head");
        assert_eq!(
            s.coverage().unwrap(),
            Some(if retired { 256..=259 } else { 255..=259 })
        );
        assert_eq!(
            plan.retired_bytes,
            if retired && s.segment(255).exists() {
                4
            } else {
                0
            }
        );
        assert_eq!(
            plan.tail_bytes,
            if reclaim && stage != "reclaim_retired" {
                0
            } else {
                32
            }
        );
        plan.reclaim(&s, &j).unwrap();
        assert_eq!(s.segment(255).exists(), !retired);
        assert_eq!(fs::read(s.segment(256)).unwrap(), [0; 16]);
        s.verify_retained(LOG).unwrap();
        assert!(s.repair.is_empty());
        assert_eq!(fs::read(p.guard.join("head")).unwrap(), head);
        drop(j);
        // The normal opener must never trust this test-only seed.
        assert_eq!(Chain::open(p, LOG).is_err(), retired);
    }
}

#[test]
fn refuse_unsafe_cleanup() {
    let d = support::Paths::new();
    let (mut chain, c) = Chain::open(policy(d.0.clone(), d.1.clone()), LOG).unwrap();
    seed(&mut chain);
    segments(&chain);
    let j = c.journal.as_ref().unwrap();
    let file = chain.segment(256);
    let mut plan = Plan::default();
    plan.retained(&chain).unwrap();
    chain.repair.insert(258);
    assert!(plan.reclaim(&chain, j).is_err());
    chain.repair.clear();
    let alias = d.0.join("alias");
    fs::hard_link(&file, &alias).unwrap();
    assert!(Plan::default().retained(&chain).is_err());
    assert!(plan.reclaim(&chain, j).is_err());
    fs::remove_file(&alias).unwrap();
    fs::rename(&file, &alias).unwrap();
    std::os::unix::fs::symlink(&alias, &file).unwrap();
    assert!(Plan::default().retained(&chain).is_err());
    assert!(plan.reclaim(&chain, j).is_err());
    fs::remove_file(&file).unwrap();
    fs::copy(&alias, &file).unwrap();
    assert!(plan.reclaim(&chain, j).is_err());
    assert_eq!(fs::metadata(&file).unwrap().len(), 48);
    assert_eq!(fs::metadata(&alias).unwrap().len(), 48);
    let mut regions = chain.regions(1);
    assert!(Plan::default().retired(&chain, 1, &regions).is_err());
    regions.last_mut().unwrap().size += 32;
    let mut disputed = Plan::default();
    disputed.retired(&chain, 1, &regions).unwrap();
    assert!(disputed.retained(&chain).is_err());
    assert!(disputed.reclaim(&chain, j).is_err());
}

#[test]
fn replay_rejects_overlaps_and_holes_before_planning_cleanup() {
    let d = support::Paths::new();
    let (mut chain, _c) = Chain::open(policy(d.0.clone(), d.1.clone()), LOG).unwrap();
    chain.replay_index = Some(scan::Progress::default());
    seed(&mut chain);
    for offset in [0, 15, 17, u64::MAX] {
        let mut h = [0; 118];
        h[..4].copy_from_slice(&260u32.to_be_bytes());
        let bad = Entry {
            h: Header::try_from(h.as_slice()).unwrap(),
            offset,
            size: 4,
            support: 260,
            ids: vec![],
            checksum: [0; 32],
            body_digest: [0; 32],
        };
        assert!(chain.insert(bad).is_err());
        assert_eq!(chain.ends[&1], 16);
        assert!(chain.header(260).is_err());
    }
}

fn repair_seed(chain: &mut Chain) {
    let l = public_body();
    let n = l.header.sequence();
    let body = Body::encode(&l.header, &l.pairs()).unwrap();
    chain
        .insert(Entry {
            ids: prefixes(&l.pairs()).unwrap(),
            h: l.header,
            offset: 0,
            size: body.bytes().len(),
            support: n,
            checksum: [0; 32],
            body_digest: sha2::Sha256::digest(body.bytes()).into(),
        })
        .unwrap();
    chain.through = n;
    chain.verify_retained(LOG).unwrap();
}

#[test]
fn interrupted_repair_rechecks_the_complete_body() {
    let _trial = journal::CRASH_TRIAL.lock().unwrap();
    if let Some(root) = env::var_os("XRPLITE_REPAIR_ROOT") {
        let p = policy(
            root.into(),
            env::var_os("XRPLITE_REPAIR_GUARD").unwrap().into(),
        );
        let (mut chain, _c) = Chain::open(p, LOG).unwrap();
        repair_seed(&mut chain);
        assert!(chain.coverage().is_err());
        chain.restore(&public_body()).unwrap();
        panic!("missed interruption");
    }
    for stage in [
        "replace_create",
        "segment_header",
        "partial_repair",
        "body",
        "segment_slot",
        "segment",
        "replace_rename",
        "segments",
    ] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        drop(Chain::open(p.clone(), LOG).unwrap());
        let head = fs::read(p.guard.join("head")).unwrap();
        let out = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::chain::maintenance::tests::interrupted_repair_rechecks_the_complete_body",
            ])
            .env("XRPLITE_REPAIR_ROOT", &p.root)
            .env("XRPLITE_REPAIR_GUARD", &p.guard)
            .env("XRPLITE_TEST_INTERRUPT", stage)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(97), "{stage} {out:?}");
        let (mut chain, _c) = Chain::open(p.clone(), LOG).unwrap();
        assert!(chain.coverage().unwrap().is_none());
        repair_seed(&mut chain);
        let incomplete = !matches!(stage, "replace_rename" | "segments");
        assert_eq!(chain.coverage().is_err(), incomplete);
        if incomplete {
            chain.restore(&public_body()).unwrap();
        }
        assert!(chain.repair.is_empty());
        assert_eq!(
            chain
                .checked_body(chain.through)
                .unwrap()
                .pairs()
                .unwrap()
                .len(),
            83
        );
        assert_eq!(fs::read(p.guard.join("head")).unwrap(), head);
    }
}

mod failures;

#[test]
fn versioned_cleanup_uses_physical_limits() {
    let d = support::Paths::new();
    let (mut chain, c) = Chain::open(policy(d.0.clone(), d.1.clone()), LOG).unwrap();
    for n in 255..=259u32 {
        let mut l = public_body();
        let mut bytes = *l.header.wire_bytes();
        bytes[..4].copy_from_slice(&n.to_be_bytes());
        bytes[112..116].copy_from_slice(&((n - 255) * 86401).to_be_bytes());
        l.header = Header::try_from(bytes.as_slice()).unwrap();
        let mut event = vec![];
        chain.write_body(&l, &mut event).unwrap();
        chain
            .insert(chain.read_entry(&mut event.as_slice()).unwrap())
            .unwrap();
    }
    chain.sync_root().unwrap();
    chain.through = 259;
    let physical = fs::metadata(chain.segment(256)).unwrap().len();
    assert!(physical < chain.ends[&1]);
    let retired = fs::metadata(chain.segment(255)).unwrap().len();
    let (group, regions) = chain.retire(&256u32.to_be_bytes()).unwrap();
    let mut plan = Plan::default();
    plan.retired(&chain, group, &regions).unwrap();
    OpenOptions::new()
        .append(true)
        .open(chain.segment(256))
        .unwrap()
        .write_all(b"uncommitted")
        .unwrap();
    plan.retained(&chain).unwrap();
    assert_eq!(plan.retired_bytes, retired);
    assert_eq!(plan.stored_bytes, physical);
    assert_eq!(plan.tail_bytes, 11);
    plan.reclaim(&chain, c.journal.as_ref().unwrap()).unwrap();
    assert!(!chain.segment(255).exists());
    assert_eq!(fs::metadata(chain.segment(256)).unwrap().len(), physical);
    chain.verify_retained(LOG).unwrap();
    assert!(chain.repair.is_empty());
}
