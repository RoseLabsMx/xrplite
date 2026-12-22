use std::{fs, process::Command};

#[test]
fn xrpla_archive_errors_explain_transport_and_key_without_echoing_settings() {
    let work = std::env::temp_dir().join(format!("xrplite-archive-config-{}", std::process::id()));
    fs::create_dir(&work).unwrap();
    let file = work.join("node.cfg");
    let base = include_str!("../deploy/local.cfg");
    let key = "ab".repeat(32);
    for (mode, scheme, publisher, expected) in [
        ("archive", "wss", "", Some("mode=rpc")),
        ("archive", "https", "", Some("publisher_key")),
        ("archive", "wss", key.as_str(), Some("HTTPS")),
        ("archive", "https", "bad-key", Some("64 hex digits")),
        ("rpc", "wss", key.as_str(), Some("remove publisher_key")),
        ("rpc", "wss", "", None),
        ("rpc", "wss", "", Some("automatic")),
        ("archive", "https", key.as_str(), None),
    ] {
        let mut cfg = format!("{base}\n[xrpla]\nmode={mode}\nurl={scheme}://example.org/\n");
        if expected == Some("automatic") {
            cfg.push_str("requests_per_second=1\nbytes_per_second=1048576\nin_flight=1\n");
        }
        if !publisher.is_empty() {
            cfg.push_str(&format!("publisher_key={publisher}\n"));
        }
        fs::write(&file, cfg).unwrap();
        for op in ["check", "run"] {
            let out = Command::new(env!("CARGO_BIN_EXE_xrplite"))
                .arg(op)
                .arg(&file)
                .output()
                .unwrap();
            let message = String::from_utf8(out.stderr).unwrap();
            assert!(!work.join("db").exists());
            let Some(reason) = expected else {
                assert!(out.status.success(), "{message}");
                break; // Never start a valid node in an offline test.
            };
            assert!(!out.status.success());
            assert!(
                message.contains("[xrpla]") && message.contains(reason),
                "{message}"
            );
            assert!(!message.contains("example.org"));
            assert!(publisher.is_empty() || !message.contains(publisher));
        }
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
fn only_autonomous_service() {
    let binary = env!("CARGO_BIN_EXE_xrplite");
    let work = std::env::temp_dir().join(format!("xrplite-config-{}", std::process::id()));
    fs::create_dir(&work).unwrap();
    let file = work.join("node.cfg");
    let check = |op: &str| {
        let out = Command::new(binary).arg(op).arg(&file).output().unwrap();
        assert!(out.stdout.is_empty());
        out.status.success()
    };
    let version = Command::new(binary).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("XRPLite ", env!("CARGO_PKG_VERSION"))
    );
    fs::write(&file, include_str!("../deploy/local.cfg")).unwrap();
    assert!(check("check"));
    assert!(!check("verify-store"));
    assert!(!check("compact"));
    assert!(!work.join("db").exists());
    let cfg = include_str!("../deploy/xrplite.cfg").replace("/var/lib/xrplite/mainnet", "db");
    fs::write(&file, &cfg).unwrap();
    assert!(check("check"));
    assert!(
        Command::new(binary)
            .args(["check", "--config"])
            .arg(&file)
            .status()
            .unwrap()
            .success()
    );
    assert!(!check("init"));
    for ip in ["", "ip=127.0.0.1", "ip=::1"] {
        fs::write(&file, cfg.replace("ip=0.0.0.0", ip)).unwrap();
        assert!(check("check"));
    }
    let proxy = cfg.replace("ip=0.0.0.0", "ip=192.168.1.8\ntrusted_proxy=192.168.1.9");
    fs::write(&file, &proxy).unwrap();
    assert!(check("check"));
    assert!(!work.join("db").exists());
    for (entry, reason) in [
        ("10.1.2.3:51235", "private IPv4"),
        ("127.0.0.1:51235", "public IPv4"),
        ("example.org:51235", "IPv4:port"),
        ("8.8.8.8:0", "port"),
    ] {
        let seeds = format!("r.ripple.com:51235\n\n# second seed\n{entry}");
        fs::write(&file, cfg.replace("r.ripple.com:51235", &seeds)).unwrap();
        for op in ["check", "run"] {
            let out = Command::new(binary).arg(op).arg(&file).output().unwrap();
            assert!(!out.status.success());
            let message = String::from_utf8(out.stderr).unwrap();
            assert!(
                message.contains("[ips] entry 2") && message.contains(reason),
                "{message}"
            );
            assert!(!message.contains(entry.split_once(':').unwrap().0));
            assert!(!message.contains("unclassified failure"));
            assert!(!work.join("db").exists());
        }
    }
    for (from, to, reason) in [
        ("quorum_floor=21", "quorum_floor=8", "quorum_floor"),
        ("refresh_seconds=300", "refresh_seconds=910", "list_max_age"),
        ("main", "testnet", "network_id"),
        ("clients=12", "clients=17", "[node]"),
    ] {
        fs::write(&file, cfg.replace(from, to)).unwrap();
        let out = Command::new(binary)
            .arg("check")
            .arg(&file)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{to} {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let validators = work.join("validators.txt");
    fs::write(&validators, "# empty").unwrap();
    for bad in [
        format!("{cfg}\n[validators_file]\nvalidators.txt"),
        proxy.replace("192.168.1.9", "1.1.1.1"),
        cfg.replace("ip=0.0.0.0", "ip=::"),
        cfg.replace("ip=0.0.0.0\nport=6006", "ip=127.0.0.1\nport=5005"),
        proxy.replace("ip=192.168.1.8", "ip=0.0.0.0"),
        cfg.replace("main", "testnet"),
        cfg.replace("floor=21", "floor=1"),
        cfg.replace("rounds=2", "rounds=1"),
        cfg.replace("db", "../db"),
        format!("{cfg}\n[storage]\nevidence=/fake"),
        format!("{cfg}\n[validator_list_keys]\nBAD"),
    ] {
        fs::write(&file, bad).unwrap();
        assert!(!check("check"));
        assert!(!check("run"));
    }
    fs::remove_file(validators).unwrap();
    fs::remove_file(&file).unwrap();
    fs::remove_dir(&work).unwrap();
}
