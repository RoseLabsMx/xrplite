//! Test-only transport. No DNS, socket, or fallback to a live provider.
use super::*;
use ed25519_dalek::{Signer, SigningKey};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(in crate::network::xrpla) struct Mock(Arc<BTreeMap<String, Vec<u8>>>);
impl Mock {
    pub(super) fn read(self, req: Request, valid: &AtomicBool) -> Result<Reply> {
        let raw = self.0.get(&req.path).ok_or("unexpected request")?;
        let mut headers = ureq::http::HeaderMap::new();
        let (code, body) = if let Some((a, b, total)) = req.range {
            require(raw.len() as u64 == total, "incorrect object size")?;
            headers.insert("content-range", format!("bytes {a}-{b}/{total}").parse()?);
            (
                206,
                raw.get(a as usize..=b as usize).ok_or("unexpected range")?,
            )
        } else {
            (200, raw.as_slice())
        };
        headers.insert("content-length", body.len().to_string().parse()?);
        req.validate(code, &headers)?;
        valid.store(true, Relaxed);
        let delay = if req.limit == CHUNK as usize && body[0] == 1 {
            5000
        } else {
            50
        };
        std::thread::sleep(Duration::from_millis(delay));
        Ok(Reply::Data(transport::agent(), body.to_vec()))
    }
}
impl Provider {
    pub(crate) fn synthetic(root: PathBuf, fixtures: &Path) -> Self {
        Self::segments(
            root,
            std::fs::read(fixtures.join("older")).unwrap(),
            std::fs::read(fixtures.join("newer")).unwrap(),
        )
    }
    fn segments(root: PathBuf, older: Vec<u8>, newer: Vec<u8>) -> Self {
        let key = SigningKey::from_bytes(&[42; 32]);
        let mut dir = b"XRPP\x01\0\0\0".to_vec();
        for n in [256u32, 355, 2] {
            dir.extend(n.to_le_bytes());
        }
        dir.extend([0; 72]);
        let mut data = Vec::new();
        for (segment, first, count) in [(older, 256u32, 30u32), (newer, 286, 70)] {
            dir.extend(first.to_le_bytes());
            dir.extend(count.to_le_bytes());
            dir.extend((252 + data.len() as u64).to_le_bytes());
            dir.extend((segment.len() as u64).to_le_bytes());
            dir.extend(sha(&segment));
            data.extend(segment);
        }
        dir.extend((252 + data.len() as u64).to_le_bytes());
        dir.extend(0u64.to_le_bytes());
        dir.extend([0; 32]);
        let directory = hex(&sha(&dir));
        dir.extend(data);
        dir.extend([0; 32]);
        let hash = "00".repeat(32);
        let catalog=serde_json::to_vec(&serde_json::json!({
            "format":"xrpla-catalog-v1","generation":1,"network_id":0,"first":256,"tip":null,
            "codec":{"format":"xrph-v2","hash_recipes":10},"ranges":[],"tail":{
            "tip":{"seq":355,"ledger_hash":hash},"ranges":[{"first":256,"last":355,"object":"fixture.xrpp",
            "kind":"fragment","sha256":hex(&sha(&dir)),"parent_hash":hash,"last_hash":hash,"segments":2,"size":dir.len(),
            "directory_sha256":directory,"transactions":0}]}})).unwrap();
        let pointer=serde_json::to_vec(&serde_json::json!({"generation":1,"object":"catalog/00000001.json","sha256":hex(&sha(&catalog))})).unwrap();
        let files = BTreeMap::from([
            ("catalog/current.json".into(), pointer),
            (
                "catalog/00000001.json.sig".into(),
                key.sign(&catalog).to_bytes().to_vec(),
            ),
            ("catalog/00000001.json".into(), catalog),
            ("fixture.xrpp".into(), dir),
        ]);
        let cfg = Config::parse(
            "archive",
            "https://example.org/mainnet",
            Some(&hex(&key.verifying_key().to_bytes())),
            &[],
        )
        .unwrap();
        let mut p = Self::new(
            (cfg, root),
            log::Log {
                level: log::Level::Debug,
            },
        );
        p.mock = Some(Mock(Arc::new(files)));
        p.prefetch_floor = 256;
        p
    }
}

#[test]
#[ignore = "clocked, local-only archive range concurrency trial"]
fn xrph_reordered_ranges() {
    let dir = support::Paths::new();
    std::fs::create_dir(&dir.0).unwrap();
    let mut bytes = vec![1; CHUNK as usize];
    bytes.resize(2 * CHUNK as usize, 2);
    let mut p = Provider::segments(dir.0.clone(), vec![0], bytes.clone());
    let stats = Acquisition::default();
    let hash = xrplite::RawLedgerHeader::try_from(&[0; 118][..])
        .unwrap()
        .hash();
    for _ in 0..4 {
        p.budget.range_sample(Duration::from_secs(5));
    }
    let t = Instant::now();
    let mut reversed = false;
    while !p
        .download
        .partial
        .as_ref()
        .is_some_and(|(_, v)| v.len() == bytes.len())
    {
        assert!(t.elapsed() < Duration::from_secs(20));
        assert!(matches!(p.step(355, hash, &stats, || true), Step::Wait(_)));
        if p.pending.0.len() == 2 {
            let (a, b) = (&p.pending.0[0], &p.pending.0[1]);
            assert!(b.start - a.start >= Duration::from_secs(4));
            assert!(p.budget.next >= b.start + Duration::from_secs(4));
            reversed |= b.task.is_finished() && !a.task.is_finished();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(reversed);
    assert_eq!(p.download.partial.as_ref().unwrap().1, bytes);
    assert_eq!(stats.archive_starts.load(Relaxed), 6);
    // Ordered bytes alone confer no authority. This segment has a valid
    // digest but invalid XRPH data, and must fail closed before staging.
    assert!(matches!(p.step(355, hash, &stats, || true), Step::Fallback));
    assert!(p.budget.disabled);
    assert_eq!(stats.archive_commits.load(Relaxed), 0);
}

#[test]
#[ignore = "signed fixture through tools/check_xrph.py"]
fn xrph_decode_overlap_survives_cancellation() {
    let root = PathBuf::from(std::env::var("XRPH_FIXTURES").unwrap());
    let paths = support::Paths::new();
    std::fs::create_dir(&paths.0).unwrap();
    let mut p = Provider::synthetic(paths.0.clone(), &root);
    let stats = Acquisition::default();
    let mut ledgers =
        crate::network::xrpla::sample_segment(&std::fs::read(root.join("window")).unwrap())
            .unwrap();
    ledgers.pop();
    let hash = ledgers.pop().unwrap().header.hash();
    let started = Instant::now();
    while !p.decoding(355) {
        assert!(started.elapsed() < Duration::from_secs(12));
        assert!(matches!(p.step(355, hash, &stats, || true), Step::Wait(_)));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(stats.archive_starts.load(Relaxed), 5);
    // Make the existing byte debt expire before the first checkpoint.
    std::thread::sleep(p.budget.next.saturating_duration_since(Instant::now()));
    let step = p.step(355, hash, &stats, || {
        stats.archive_starts.load(Relaxed) == 5
    });
    assert!(matches!(step, Step::Wait(_)));
    assert!(p.download.interrupted.is_some());
    assert_eq!(stats.archive_starts.load(Relaxed), 6);
    assert_eq!(p.pending.0.len(), 1);
    while !p.pending.0.is_empty() {
        assert!(started.elapsed() < Duration::from_secs(16));
        std::thread::sleep(Duration::from_millis(10));
        if p.pending.0[0].task.is_finished() {
            assert!(matches!(p.step(355, hash, &stats, || true), Step::Wait(_)));
        }
    }
    assert!(matches!(p.step(355, hash, &stats, || true), Step::Ready(_)));
    assert!(p.decoding(285));
    assert_eq!(stats.archive_starts.load(Relaxed), 6);
    assert_eq!(stats.archive_commits.load(Relaxed), 0);
    assert_eq!(stats.source_failures.load(Relaxed), 0);
}
