mod fixtures;

use fixtures::{PUBLIC, SYNTHETIC};
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_xrplite"))
}

fn input(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&file, bytes).unwrap();
    file
}

fn failure(output: Output, code: i32) -> String {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!((1..=512).contains(&output.stderr.len()), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn prints_only_digest_with_or_without_expectation() {
    for (body, hex) in PUBLIC.into_iter().chain(SYNTHETIC) {
        let file = input("valid.bin", body);
        for args in [vec![], vec!["--expect".into(), hex.to_ascii_lowercase()]] {
            let output = cli()
                .arg("header-hash")
                .arg(&file)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "{output:?}");
            assert_eq!(output.stdout, format!("{hex}\n").as_bytes());
            assert!(output.stderr.is_empty());
        }
    }
}

#[test]
fn mismatch_reports_both_hashes_only_on_stderr() {
    let file = input("mismatch.bin", PUBLIC[0].0);
    let output = cli()
        .arg("header-hash")
        .arg(file)
        .args(["--expect", PUBLIC[1].1])
        .output()
        .unwrap();
    let diagnostic = failure(output, 1);
    assert!(diagnostic.contains(PUBLIC[0].1));
    assert!(diagnostic.contains(PUBLIC[1].1));
}

#[test]
fn rejects_other_framings_and_trailing_bytes() {
    let (body, hex) = PUBLIC[0];
    let hash: Vec<_> = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let mut text = String::new();
    for byte in body {
        write!(text, "{byte:02X}").unwrap();
    }
    for bytes in [
        vec![],
        body[..117].to_vec(),
        [body.as_slice(), b"\n"].concat(),
        [b"LWR\0".as_slice(), body].concat(),
        [body.as_slice(), &hash].concat(),
        format!(r#"{{"ledger_data":"{text}"}}"#).into_bytes(),
        text.into_bytes(),
    ] {
        let file = input("invalid.bin", &bytes);
        failure(cli().arg("header-hash").arg(file).output().unwrap(), 2);
    }
}

#[test]
fn malformed_expectations_are_usage_errors() {
    let file = input("expect.bin", PUBLIC[0].0);
    for invalid in ["", "0x", " ", "g", "+", "é", "\n"] {
        let value = format!("{invalid}{}", "0".repeat(63));
        failure(
            cli()
                .arg("header-hash")
                .arg(&file)
                .args(["--expect", &value])
                .output()
                .unwrap(),
            2,
        );
    }
}

#[test]
fn missing_or_unknown_command_points_to_node_help() {
    for args in [vec![], vec!["unknown"]] {
        let message = failure(cli().args(args).output().unwrap(), 2);
        assert!(message.contains("run|check|compact"));
        assert!(message.contains("xrplite --help"));
    }
}

#[test]
fn rejects_missing_and_extra_arguments_before_opening_files() {
    for args in [
        vec!["header-hash"],
        vec!["header-hash", "--expect"],
        vec!["header-hash", "missing", "--expect"],
        vec!["header-hash", "missing", "--other", PUBLIC[0].1],
        vec!["header-hash", "missing", "--expect", PUBLIC[0].1, "extra"],
        vec!["--help", "extra"],
        vec!["header-hash", "--help", "extra"],
        vec![
            "header-hash",
            "missing",
            "--expect",
            PUBLIC[0].1,
            "--expect",
            PUBLIC[1].1,
        ],
    ] {
        failure(cli().args(args).output().unwrap(), 2);
    }
}

#[test]
fn open_and_read_errors_are_io_failures() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    for path in [dir.join("does-not-exist"), dir.to_owned()] {
        failure(cli().arg("header-hash").arg(path).output().unwrap(), 3);
    }
}

#[cfg(unix)]
#[test]
fn non_utf8_expectation_is_rejected_without_panicking() {
    use std::os::unix::ffi::OsStrExt;
    let invalid = std::ffi::OsStr::from_bytes(&[0xff; 64]);
    failure(
        cli()
            .args(["header-hash", "missing", "--expect"])
            .arg(invalid)
            .output()
            .unwrap(),
        2,
    );
}

#[test]
fn help_explains_trust_boundary() {
    for args in [vec!["--help"], vec!["header-hash", "--help"]] {
        let output = cli().args(args).output().unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.contains("header-hash FILE [--expect HEX]"));
        assert!(help.contains("untrusted"));
        assert!(help.contains("118"));
    }
}

#[cfg(unix)]
#[test]
fn broken_output_pipe_is_an_io_failure() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let file = input("broken-pipe.bin", PUBLIC[0].0);
    let output = cli()
        .arg("header-hash")
        .arg(file)
        .stdout(writer)
        .output()
        .unwrap();
    failure(output, 3);
}
