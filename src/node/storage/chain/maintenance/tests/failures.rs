//! Unlike the exit matrix, these errors return to the running writer.
use super::*;
use crate::storage::fault::{
    Fault::{self, *},
    Site::{self, *},
    inject,
};

fn failed(site: Site, fault: Fault, run: impl FnOnce() -> Result<()>) {
    let err = inject(site, fault, 0, run).unwrap_err();
    let io = err
        .downcast_ref::<io::Error>()
        .unwrap_or_else(|| panic!("{site:?}: {err}"));
    match fault {
        Full | Torn => assert_eq!(io.raw_os_error(), Some(libc::ENOSPC)),
        Io => assert_eq!(io.raw_os_error(), Some(libc::EIO)),
        Zero => assert_eq!(io.kind(), io::ErrorKind::WriteZero),
        Short => panic!("short writes should complete"),
    }
}

#[test]
fn failed_observation_quarantines_and_never_replaces_prior_evidence() {
    for (site, fault) in [
        (Frame, Torn),
        (Payload, Torn),
        (Payload, Zero),
        (JournalSync, Io),
        (JournalSync, Full),
        (Head, Full),
        (Head, Torn),
        (HeadSync, Io),
        (HeadRename, Full),
        (GuardDir, Io),
    ] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (_, mut c) = Chain::open(p.clone(), LOG).unwrap();
        let vote = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/109037289.val"
        ));
        c.record(2, 1, vote).unwrap();
        let old = fs::read(p.guard.join("head")).unwrap();
        failed(site, fault, || c.record(8, 2, b"fork"));
        assert!(c.blocked);
        assert!(c.journal.as_ref().unwrap().stable().is_err());
        assert!(c.record(6, 3, &[]).is_err());
        drop(c);
        // Once rename succeeds the new head is visible even when the
        // directory sync fails. Its persistence across power loss is unknown.
        let renamed = site == GuardDir;
        assert_eq!(old != fs::read(p.guard.join("head")).unwrap(), renamed);
        let mut seen = vec![];
        let j = journal::Journal::open(&p, |raw| {
            seen.push(raw.to_vec());
            Ok(())
        })
        .unwrap();
        let mut expected = vec![[&[2, 0, 0, 0, 1][..], vote].concat()];
        if renamed {
            expected.push([&[8, 0, 0, 0, 2][..], b"fork"].concat());
        }
        assert_eq!(seen, expected);
        drop(j);
        if renamed {
            assert!(matches!(Chain::open(p, LOG), Err(e) if e.to_string() == "durable trust halt"));
        } else {
            let (s, mut c) = Chain::open(p, LOG).unwrap();
            assert!(s.coverage().unwrap().is_none());
            c.record(6, 2, &[]).unwrap();
        }
    }
}

#[test]
fn short_group_write_retries_or_discards_the_whole_suffix() {
    for (site, skip) in [(Frame, 1), (Payload, 2), (Head, 0)] {
        for fault in [Short, Torn] {
            let d = support::Paths::new();
            let p = policy(d.0.clone(), d.1.clone());
            let mut j = journal::Journal::open(&p, |_| Ok(())).unwrap();
            j.append(b"prior evidence").unwrap();
            let frames: [&[u8]; 3] = [b"first", b"second", b"conflict"];
            let result = inject(site, fault, skip, || j.append_group(&frames));
            assert_eq!(result.is_ok(), matches!(fault, Short));
            drop(j);
            let mut want = vec![b"prior evidence".as_slice()];
            if matches!(fault, Short) {
                want.extend(frames);
            }
            let mut actual = Vec::new();
            journal::Journal::open(&p, |raw| {
                actual.push(raw.to_vec());
                Ok(())
            })
            .unwrap();
            assert_eq!(actual, want);
        }
    }
}

#[test]
fn failed_history_fill_never_exposes_the_new_range() {
    let parent = public_body();
    let n = parent.header.sequence();
    for (site, fault) in [
        (Body, Full),
        (SegmentSlot, Torn),
        (Body, Torn),
        (Body, Zero),
        (BodySync, Io),
        (SegmentDir, Io),
        (Payload, Torn),
        (HeadSync, Io),
        (GuardDir, Io),
        (Body, Short),
    ] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (mut chain, mut c) = Chain::open(p.clone(), LOG).unwrap();
        c.record(6, 1, &[]).unwrap();
        let head = fs::read(p.guard.join("head")).unwrap();
        // Seed only an in-memory child. Without a real anchor, a journaled
        // history event must still fail closed on normal startup.
        let mut raw = [0; 118];
        raw[..4].copy_from_slice(&(n + 1).to_be_bytes());
        raw[12..44].copy_from_slice(parent.header.hash().as_bytes());
        raw[108..112].copy_from_slice(&parent.header.close_time().to_be_bytes());
        raw[112..116].copy_from_slice(&(parent.header.close_time() + 1).to_be_bytes());
        let child = acquire::Ledger {
            header: Header::try_from(raw.as_slice()).unwrap(),
            rows: vec![],
        };
        let mut entry = vec![];
        chain.write_body(&child, &mut entry).unwrap();
        chain
            .insert(chain.read_entry(&mut entry.as_slice()).unwrap())
            .unwrap();
        chain.through = n + 1;
        if matches!(fault, Short) {
            inject(site, fault, 0, || chain.fill(&mut c, &parent)).unwrap();
            assert_eq!(chain.coverage().unwrap(), Some(n..=n + 1));
            assert_eq!(
                chain.checked_body(n).unwrap().pairs().unwrap(),
                parent.pairs()
            );
        } else {
            failed(site, fault, || chain.fill(&mut c, &parent));
            assert!(chain.failed && chain.coverage().is_err());
            assert_eq!(chain.filled, 0);
            assert!(chain.fill(&mut c, &parent).is_err());
        }
        drop(c);
        let renamed = site == GuardDir || matches!(fault, Short);
        assert_eq!(fs::read(p.guard.join("head")).unwrap() != head, renamed);
        if renamed {
            assert!(
                matches!(Chain::open(p, LOG), Err(e) if e.to_string() == "wrong history target")
            );
        } else {
            let (s, c) = Chain::open(p, LOG).unwrap();
            assert!(s.coverage().unwrap().is_none());
            assert_eq!(c.last_event, 1);
        }
    }
}

#[test]
fn failed_repairs_stay_unavailable_until_verified() {
    for (site, fault) in [
        (SegmentHeader, Torn),
        (Repair, Torn),
        (Repair, Zero),
        (SegmentSlot, Torn),
        (SwapRename, Full),
        (RepairSync, Full),
        (RepairSync, Io),
        (SegmentDir, Io),
    ] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (mut chain, _c) = Chain::open(p.clone(), LOG).unwrap();
        let old = fs::read(p.guard.join("head")).unwrap();
        repair_seed(&mut chain);
        for _ in 0..2 {
            failed(site, fault, || chain.restore(&public_body()));
            assert!(chain.coverage().is_err());
            if site == Repair {
                assert!(chain.body(chain.through).is_err());
            }
        }
        inject(Repair, Short, 0, || chain.restore(&public_body())).unwrap();
        chain.verify_retained(LOG).unwrap();
        assert!(chain.coverage().unwrap().is_some());
        assert_eq!(old, fs::read(p.guard.join("head")).unwrap());
    }
}

#[test]
fn failed_direct_persistence_halts_the_writer() {
    // Signed, time-limited collector fixture. Fail before applying any
    // decision. A persistence error cannot authorize the test candidate.
    for site in [Body, BodySync, SegmentDir] {
        let d = support::Paths::new();
        let (mut s, mut c) = rpc_fixture(&d);
        let head = fs::read(d.1.join("head")).unwrap();
        let through = s.through;
        let candidate = anchor::Candidate {
            body: public_body(),
            parent: Header::try_from(
                &include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/109037288.bin"
                ))[..],
            )
            .unwrap(),
            paths: acquire::Paths(vec![], vec![]),
            chain: vec![],
        };
        failed(site, Io, || s.commit_at(&mut c, &[candidate], 850777400));
        assert!(s.failed && s.coverage().is_err(), "{site:?}");
        assert!(s.prune(&mut c).is_err());
        assert!(s.coverage().is_err());
        assert_eq!(through, s.through);
        assert_eq!(fs::read(d.1.join("head")).unwrap(), head);
    }
}

#[test]
fn failed_retirement_cannot_reopen_a_gap() {
    for site in [HeadSync, GuardDir, Prune, SegmentDir] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (mut s, mut c) = Chain::open(p.clone(), LOG).unwrap();
        c.record(6, 1, &[]).unwrap();
        seed(&mut s);
        segments(&s);
        failed(site, Io, || s.prune(&mut c));
        assert!(s.failed && s.coverage().is_err());
        assert!(s.prune(&mut c).is_err());
        drop(c);
        let head = fs::read(p.guard.join("head")).unwrap();
        let mut events = vec![];
        let j = journal::Journal::open(&p, |v| {
            events.push(v.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(events[0], [6, 0, 0, 0, 1]);
        assert_eq!(s.segment(255).exists(), site != SegmentDir);
        if site == HeadSync {
            assert_eq!(events.len(), 1);
            assert_eq!(fs::read(s.segment(255)).unwrap(), [0; 4]);
        } else {
            assert_eq!(events.len(), 2);
            assert_eq!(events[1][0], 10);
            assert_eq!(&events[1][5..], 256u32.to_be_bytes());
        }
        assert_eq!(&fs::read(s.segment(256)).unwrap()[..16], &[0; 16]);
        drop(j);
        assert_eq!(head, fs::read(p.guard.join("head")).unwrap());
        assert_eq!(Chain::open(p, LOG).is_err(), site != HeadSync);
    }
}

#[test]
fn failed_segment_cleanup_is_repeatable() {
    for site in [RemoveRetired, TrimSegment, TrimSegmentSync, SegmentDir] {
        let d = support::Paths::new();
        let (mut s, mut c) = Chain::open(policy(d.0.clone(), d.1.clone()), LOG).unwrap();
        seed(&mut s);
        segments(&s);
        let raw = 256u32.to_be_bytes();
        let (segment, end) = s.retire(&raw).unwrap();
        c.record(10, now().unwrap(), &raw).unwrap();
        let j = c.journal.as_ref().unwrap();
        let head = fs::read(d.1.join("head")).unwrap();
        let inspect = |s: &mut Chain| {
            let mut plan = Plan::default();
            plan.retired(s, segment, &end).unwrap();
            s.verify_retained(LOG).unwrap();
            assert!(s.repair.is_empty());
            plan.retained(s).unwrap();
            plan
        };
        let plan = inspect(&mut s);
        failed(site, Io, || plan.reclaim(&s, j));
        assert_eq!(s.segment(255).exists(), site == RemoveRetired);
        inspect(&mut s).reclaim(&s, j).unwrap();
        assert!(!s.segment(255).exists());
        assert_eq!(fs::read(s.segment(256)).unwrap(), [0; 16]);
        assert_eq!(head, fs::read(d.1.join("head")).unwrap());
    }
}

#[test]
fn failed_compaction_replays_identical_evidence_before_retry() {
    for (site, fault) in [
        (TrimJournal, Io),
        (TrimJournalSync, Io),
        (Packed, Torn),
        (Packed, Zero),
        (PackedSync, Full),
        (PackedSync, Io),
        (PackedRename, Full),
        (PackedDir, Io),
    ] {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (_, mut c) = Chain::open(p.clone(), LOG).unwrap();
        let frames: Vec<_> = (1u32..=64)
            .map(|at| [&[6][..], &at.to_be_bytes()].concat())
            .collect();
        c.journal
            .as_mut()
            .unwrap()
            .append_group(&frames.iter().map(Vec::as_slice).collect::<Vec<_>>())
            .unwrap();
        drop(c);
        let path = d.0.join("observations.v1");
        let head = fs::read(p.guard.join("head")).unwrap();
        let len = fs::metadata(&path).unwrap().len();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"torn")
            .unwrap();
        failed(site, fault, || Chain::compact(p.clone(), LOG).map(drop));
        let status = Chain::verify_store(p.clone(), LOG).unwrap();
        assert_eq!(status["journal_logical_bytes"], len);
        assert_eq!(
            status["journal_guarded_bytes"].as_u64().unwrap() < len,
            site == PackedDir
        );
        assert_eq!(
            status["journal_tail_bytes"],
            if site == TrimJournal { 4 } else { 0 }
        );
        assert_eq!(head, fs::read(p.guard.join("head")).unwrap());
        Chain::compact(p.clone(), LOG).unwrap();
        let mut replayed = vec![];
        journal::Journal::open(&p, |raw| {
            replayed.push(raw.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(frames, replayed);
        assert!(!d.0.join("observations.packing").exists());
        assert_eq!(head, fs::read(p.guard.join("head")).unwrap());
    }
}
