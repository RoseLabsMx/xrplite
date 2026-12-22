pub(crate) mod bundle;
mod signatures;
use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::process::ExitCode;
use xrplite::{HashMismatch, ParseLedgerHashError, RawLedgerHeader};

const NODE_USAGE: &str = "Usage: xrplite run|check|compact|verify-store [--config] FILE
       xrplite migrate-bodies|rollback-bodies [--config] FILE
       xrplite backup --config FILE DEST
       xrplite restore --config FILE BACKUP --trusted-guard DIR
       xrplite health --config FILE [--ready]
       xrplite check-xrpld
       xrplite version
       xrplite --help";
const DIAGNOSTICS: &str = "Diagnostics (untrusted observations)
  xrplite check-bundle CHILD_HEADER BUNDLE
  xrplite compare URL SEQUENCE
  xrplite probe NETWORK IP:PORT
  xrplite fetch NETWORK IP:PORT SEQUENCE
  xrplite account-compare NETWORK IP:PORT SEQUENCE ACCOUNT";
const USAGE: &str = "Usage: xrplite header-hash FILE [--expect HEX]";
const HELP: &str = "Read one unprefixed 118-byte binary header and print its uppercase digest.
HEX must contain exactly 64 ASCII hex digits (case-insensitive).
This is an untrusted comparison. A match does not authenticate a ledger.";

#[derive(Debug)]
enum Failure {
    NodeUsage,
    EvidenceUsage,
    Evidence(xrplite::evidence::Error),
    Usage,
    Expectation(ParseLedgerHashError),
    Length,
    Mismatch(HashMismatch),
    Io(io::Error),
}

fn read_header(reader: impl Read) -> Result<RawLedgerHeader, Failure> {
    // One extra byte distinguishes exact EOF from any amount of trailing data.
    const LIMIT: usize = RawLedgerHeader::LEN + 1;
    let mut bytes = Vec::with_capacity(LIMIT);
    reader
        .take(LIMIT as u64)
        .read_to_end(&mut bytes)
        .map_err(Failure::Io)?;
    RawLedgerHeader::try_from(bytes.as_slice()).map_err(|_| Failure::Length)
}

fn sequence(value: std::ffi::OsString) -> Option<u32> {
    let text = value.to_str()?;
    if text.len() > 10 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn run(mut out: impl Write) -> Result<(), Failure> {
    let mut args = env::args_os().skip(1);
    let cmd = args.next().ok_or(Failure::NodeUsage)?;
    let file = match cmd.to_str() {
        Some(name @ ("validation" | "manifest" | "validator-list")) => {
            return signatures::run(name, args, out);
        }
        Some("--help") => None,
        Some("header-hash") => {
            let file = args.next().ok_or(Failure::Usage)?;
            if file == "--help" { None } else { Some(file) }
        }
        _ => return Err(Failure::NodeUsage),
    };
    let Some(file) = file else {
        if args.next().is_some() {
            return Err(Failure::Usage);
        }
        if cmd == "--help" {
            writeln!(
                out,
                "XRPLite {} | Read-only XRPL node\n\n{NODE_USAGE}\n\n{DIAGNOSTICS}\n",
                env!("CARGO_PKG_VERSION")
            )
            .map_err(Failure::Io)?;
        }
        writeln!(out, "{USAGE}\n{HELP}").map_err(Failure::Io)?;
        if cmd == "--help" {
            writeln!(
                out,
                "\n{}\nCheck signatures offline without granting authority.",
                signatures::USAGE
            )
            .map_err(Failure::Io)?;
        }
        return Ok(());
    };
    if file.is_empty() || file.as_encoded_bytes().starts_with(b"-") {
        return Err(Failure::Usage);
    }
    let expected = match args.next() {
        None => None,
        Some(flag) if flag == "--expect" => {
            let hex = args.next().ok_or(Failure::Usage)?;
            let hex = hex
                .to_str()
                .ok_or(Failure::Expectation(ParseLedgerHashError))?;
            Some(hex.parse().map_err(Failure::Expectation)?)
        }
        _ => return Err(Failure::Usage),
    };
    if args.next().is_some() {
        return Err(Failure::Usage);
    }
    let header = read_header(File::open(file).map_err(Failure::Io)?)?;
    let digest = match expected {
        Some(hash) => {
            header.check_hash(hash).map_err(Failure::Mismatch)?;
            hash
        }
        None => header.hash(),
    };
    writeln!(out, "{digest}").map_err(Failure::Io)
}

pub fn offline() -> ExitCode {
    let mut out = io::stdout().lock();
    let (code, message) = match run(&mut out).and_then(|()| out.flush().map_err(Failure::Io)) {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Failure::EvidenceUsage) => (2, signatures::USAGE.to_owned()),
        Err(Failure::Evidence(e)) => (1, e.to_string()),
        Err(Failure::Mismatch(e)) => (1, e.to_string()),
        Err(Failure::NodeUsage) => (2, NODE_USAGE.to_owned()),
        Err(Failure::Usage) => (2, USAGE.to_owned()),
        Err(Failure::Expectation(e)) => (2, e.to_string()),
        Err(Failure::Length) => (2, "expected exactly 118 unprefixed header bytes".to_owned()),
        Err(Failure::Io(e)) => (3, format!("I/O error ({})", e.kind())),
    };
    let _ = writeln!(io::stderr().lock(), "{message}");
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, ErrorKind};

    struct FailOnce(Option<ErrorKind>);

    impl Read for FailOnce {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            match self.0.take() {
                Some(kind) => Err(kind.into()),
                None => Ok(0),
            }
        }
    }

    #[test]
    fn short_reads_and_interruptions_preserve_every_byte() {
        let body = include_bytes!("../../tests/fixtures/109037288.bin");
        let reader = body[..17]
            .chain(FailOnce(Some(ErrorKind::Interrupted)))
            .chain(&body[17..]);
        let header = read_header(reader).unwrap();
        assert_eq!(
            header.hash(),
            "BF4677D62FA6D27A4E7F89C9E3ACC159DC929A6213EEA095482584AEF8A20A2D"
                .parse()
                .unwrap()
        );
    }

    #[test]
    fn failed_read_is_never_eof_even_after_a_complete_body() {
        for len in [0, 57, 118] {
            let reader = io::repeat(0)
                .take(len)
                .chain(FailOnce(Some(ErrorKind::Other)));
            assert!(matches!(read_header(reader), Err(Failure::Io(_))));
        }
    }

    #[test]
    fn stops_after_the_first_trailing_byte() {
        let mut reader = Cursor::new([0; 4096]);
        assert!(matches!(read_header(&mut reader), Err(Failure::Length)));
        assert_eq!(reader.position(), 119);
    }
}
