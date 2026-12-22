//! Build the framing and guard independently of the node. Only suspension
//! markers are present. The fixture cannot authorize any ledger.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    process::Command,
};

#[test]
fn offline_verification_preserves_evidence_and_compaction_is_repeatable() {
    let root = std::env::temp_dir().join(format!("xrplite-maintenance-{}", std::process::id()));
    let db = root.join("db");
    let guard = db.join("guard");
    for dir in [&root, &db, &guard] {
        fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
    }
    let cfg = root.join("node.cfg");
    fs::write(&cfg, include_bytes!("../deploy/local.cfg")).unwrap();
    let run = |op: &str| {
        Command::new(env!("CARGO_BIN_EXE_xrplite"))
            .args([op, "--config"])
            .arg(&cfg)
            .output()
            .unwrap()
    };
    // SHA-256 of the local.cfg Mainnet policy with the two pinned keys.
    let pin = "20b0f2b4020a31b3871c0aa790b18e5380c881b058e91ae7edae267088af0c19";
    let mut genesis = [0; 64];
    for (i, b) in genesis[..32].iter_mut().enumerate() {
        *b = u8::from_str_radix(&pin[i * 2..i * 2 + 2], 16).unwrap();
    }
    let mut data = Vec::new();
    let mut digest = [0; 32];
    for raw in
        std::iter::once(genesis.as_slice()).chain(std::iter::repeat_n(&[6, 0, 0, 0, 1][..], 512))
    {
        let start = data.len();
        data.extend((raw.len() as u32).to_be_bytes());
        data.extend(raw);
        digest = Sha256::new()
            .chain_update(digest)
            .chain_update(&data[start..])
            .finalize()
            .into();
    }
    let len = data.len();
    let mut head = (len as u64).to_be_bytes().to_vec();
    head.extend(digest);
    head.extend(Sha256::digest(&head));
    data.extend(b"torn");
    let journal = db.join("observations");
    let packing = db.join("observations.packing");
    let unrelated = db.join("ledger-12.bin");
    for (path, bytes) in [
        (&journal, data.as_slice()),
        (&guard.join("head"), &head),
        (&packing, b"scratch"),
        (&unrelated, b"unknown"),
    ] {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    let verify = || {
        let out = run("verify-store");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let initial = verify();
    assert_eq!(initial["journal_guarded_bytes"], len);
    assert_eq!(initial["journal_logical_bytes"], len);
    assert_eq!(initial["journal_tail_bytes"], 4);
    assert_eq!(initial["retained_bodies"], 0);
    assert_eq!(initial["packing_bytes"], 7);
    assert_eq!(initial["retired_segment_bytes"], 0);
    assert_eq!(fs::read(&journal).unwrap(), data);
    assert_eq!(fs::read(&packing).unwrap(), b"scratch");
    assert!(!db.join("identity").exists());

    for path in [&guard, &journal, &packing] {
        let lock = File::open(path).unwrap();
        lock.try_lock().unwrap();
        for op in [
            "verify-store",
            "compact",
            "migrate-bodies",
            "rollback-bodies",
        ] {
            if path == &packing && op.ends_with("-bodies") {
                continue;
            }
            let out = run(op);
            assert!(!out.status.success() && out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("cannot lock"));
        }
    }
    let alias = db.join("scratch-link");
    fs::hard_link(&packing, &alias).unwrap();
    assert!(!run("compact").status.success());
    assert_eq!(fs::read(&packing).unwrap(), b"scratch");
    fs::remove_file(alias).unwrap();
    // A valid chain ending in a durable halt must not be repacked or trimmed.
    let mut halted = data[..len].to_vec();
    let event = [0, 0, 0, 5, 8, 0, 0, 0, 1];
    halted.extend(event);
    let mut stopped = (halted.len() as u64).to_be_bytes().to_vec();
    stopped.extend(
        Sha256::new()
            .chain_update(digest)
            .chain_update(event)
            .finalize(),
    );
    stopped.extend(Sha256::digest(&stopped));
    halted.extend(b"tail");
    fs::write(&journal, &halted).unwrap();
    fs::write(guard.join("head"), &stopped).unwrap();
    for op in [
        "verify-store",
        "compact",
        "migrate-bodies",
        "rollback-bodies",
    ] {
        let out = run(op);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("trust conflict"));
        assert_eq!(fs::read(&journal).unwrap(), halted);
        assert_eq!(fs::read(guard.join("head")).unwrap(), stopped);
        assert_eq!(fs::read(&packing).unwrap(), b"scratch");
    }
    fs::write(guard.join("head"), &head).unwrap();
    // Damage in the guarded prefix must prevent any cleanup.
    data[42] ^= 1;
    fs::write(&journal, &data).unwrap();
    for op in [
        "verify-store",
        "compact",
        "migrate-bodies",
        "rollback-bodies",
    ] {
        let out = run(op);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("integrity"));
        assert_eq!(fs::read(&journal).unwrap(), data);
        assert_eq!(fs::read(&packing).unwrap(), b"scratch");
    }
    data[42] ^= 1;
    fs::write(&journal, data).unwrap();
    assert!(run("compact").status.success());
    let after = verify();
    assert_eq!(after["journal_tail_bytes"], 0);
    assert_eq!(after["packing_bytes"], 0);
    assert!(!packing.exists());
    assert_eq!(after["journal_logical_bytes"], len);
    let packed = fs::metadata(&journal).unwrap();
    assert!(packed.len() < len as u64);
    assert_eq!(after["journal_guarded_bytes"], packed.len());
    assert!(run("compact").status.success());
    assert_eq!(fs::metadata(&journal).unwrap().ino(), packed.ino());
    assert_eq!(fs::read(&unrelated).unwrap(), b"unknown");
    assert_eq!(fs::read(guard.join("head")).unwrap(), head);
    assert_eq!(after["body_store_version"], 0);
    let versioned = db.join("observations.v1");
    for op in [
        "migrate-bodies",
        "migrate-bodies",
        "rollback-bodies",
        "rollback-bodies",
    ] {
        assert!(run(op).status.success());
        let v1 = op == "migrate-bodies";
        assert_eq!(verify()["body_store_version"], u8::from(v1));
        assert_eq!(versioned.exists(), v1);
        assert_ne!(journal.exists(), v1);
        assert_eq!(
            fs::metadata(if v1 { &versioned } else { &journal })
                .unwrap()
                .ino(),
            packed.ino()
        );
        assert_eq!(fs::read(guard.join("head")).unwrap(), head);
        assert_eq!(fs::read(&unrelated).unwrap(), b"unknown");
    }
    fs::copy(&journal, &versioned).unwrap();
    assert!(!run("verify-store").status.success());
    assert!(!run("migrate-bodies").status.success());
    fs::remove_dir_all(root).unwrap();
}
