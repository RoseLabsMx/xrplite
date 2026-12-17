//! Offline inspection only. No cached authority or implicit clock.
use super::Failure;
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Write},
};
use xrplite::evidence::{Error, Manifest, SignedList, Validation};

pub const USAGE: &str = "Usage: xrplite validation FILE
       xrplite manifest FILE
       xrplite validator-list FILE PUBLISHER_HEX AT";
const HELP: &str =
    "Check raw validation or manifest bytes, or a signed JSON list at Ripple epoch second AT.
Signature-only results provide no historical authorization, quorum or network identity.";

fn read(file: OsString, max: usize) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    File::open(file)
        .map_err(Failure::Io)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(Failure::Io)?;
    if bytes.len() > max {
        return Err(Failure::Evidence(Error::Limit));
    }
    Ok(bytes)
}

pub fn run(
    cmd: &str,
    mut args: impl Iterator<Item = OsString>,
    mut out: impl Write,
) -> Result<(), Failure> {
    let file = args.next().ok_or(Failure::EvidenceUsage)?;
    if file == "--help" && args.next().is_none() {
        return writeln!(out, "{USAGE}\n{HELP}").map_err(Failure::Io);
    }
    if file.is_empty() || file.as_encoded_bytes().starts_with(b"-") {
        return Err(Failure::EvidenceUsage);
    }
    let result = match cmd {
        "validation" if args.next().is_none() => {
            let v = Validation::verify(&read(file, Validation::MAX_BYTES)?)
                .map_err(Failure::Evidence)?;
            writeln!(
                out,
                "signature-only sequence={} ledger_hash={} signing_time={} full={} signer={}",
                v.sequence(),
                v.ledger_hash(),
                v.signing_time(),
                v.is_full(),
                v.signer()
            )
        }
        "manifest" if args.next().is_none() => {
            let m =
                Manifest::verify(&read(file, Manifest::MAX_BYTES)?).map_err(Failure::Evidence)?;
            writeln!(
                out,
                "signature-only master={} sequence={} revoked={} signer={}",
                m.master(),
                m.sequence(),
                m.signer().is_none(),
                m.signer()
                    .map_or_else(|| "none".to_owned(), |k| k.to_string())
            )
        }
        "validator-list" => {
            let pin = args
                .next()
                .and_then(|v| v.to_str()?.parse().ok())
                .ok_or(Failure::EvidenceUsage)?;
            let at = args
                .next()
                .and_then(super::sequence)
                .ok_or(Failure::EvidenceUsage)?;
            if args.next().is_some() {
                return Err(Failure::EvidenceUsage);
            }
            let lists = SignedList::verify(&read(file, SignedList::MAX_BYTES)?, pin)
                .map_err(Failure::Evidence)?;
            let list = lists
                .iter()
                .rev()
                .find(|l| l.effective() <= at)
                .ok_or(Failure::Evidence(Error::Future))?;
            if at >= list.expiration() {
                return Err(Failure::Evidence(Error::Expired));
            }
            writeln!(
                out,
                "signature-only publisher={pin} sequence={} at={at} effective={} expiration={} entries={}",
                list.sequence(),
                list.effective(),
                list.expiration(),
                list.len()
            )
        }
        _ => return Err(Failure::EvidenceUsage),
    };
    result.map_err(Failure::Io)
}
