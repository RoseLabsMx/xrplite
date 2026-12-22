mod cli;
mod config;
mod input;
mod network;
mod policy;
mod publisher;
mod rpc;
mod storage;
#[cfg(test)]
mod support;
mod sync;
mod telemetry;
mod upstream;
use sha2::{Digest, Sha512};
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
fn require(ok: bool, msg: &'static str) -> Result<()> {
    if ok { Ok(()) } else { Err(msg.into()) }
}
fn now() -> Result<u32> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .checked_sub(946684800)
        .ok_or("clock")?
        .try_into()?)
}
fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02X}");
    }
    s
}
fn network(s: &str) -> Result<u32> {
    match s {
        "mainnet" => Ok(0),
        "testnet" => Ok(1),
        "devnet" => Ok(2),
        _ => Err("choose mainnet, testnet or devnet".into()),
    }
}
fn run(args: &[String]) -> Result<()> {
    match args {
        [op, flag, file, archive] if op == "backup" && flag == "--config" => {
            return config::snapshot(file, archive, None);
        }
        [op, flag, file, archive, trust, guard]
            if op == "restore" && flag == "--config" && trust == "--trusted-guard" =>
        {
            return config::snapshot(file, archive, Some(guard));
        }
        [op] if op == "check-xrpld" => return upstream::check(),
        [op, flag, file, ready] if op == "health" && flag == "--config" && ready == "--ready" => {
            return config::health(Path::new(file), true);
        }
        [op, flag, file] if op == "health" && flag == "--config" => {
            return config::health(Path::new(file), false);
        }
        [op, child, bundle] if op == "check-bundle" => {
            return cli::bundle::check(Path::new(child), Path::new(bundle));
        }
        [op, file]
            if matches!(
                op.as_str(),
                "check" | "run" | "compact" | "verify-store" | "migrate-bodies" | "rollback-bodies"
            ) =>
        {
            return config::node(op, Path::new(file));
        }
        [op, flag, file]
            if flag == "--config"
                && matches!(
                    op.as_str(),
                    "check"
                        | "run"
                        | "compact"
                        | "verify-store"
                        | "migrate-bodies"
                        | "rollback-bodies"
                ) =>
        {
            return config::node(op, Path::new(file));
        }
        [op] if matches!(op.as_str(), "version" | "--version" | "-V") => {
            println!("XRPLite {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {}
    }
    if let [op, url, seq] = args
        && op == "compare"
    {
        let ledger = fallback::fetch(url, seq.parse()?, None)?;
        println!(
            "unanchored {} {} transactions {}",
            ledger.header.sequence(),
            ledger.header.hash(),
            ledger.rows.len()
        );
        return Ok(());
    }
    if let [op, net, addr, seq, account] = args
        && op == "account-compare"
    {
        let id = account::decode(account)?;
        let mut session = wire::Session::new(
            peer::connect(addr.parse()?, network(net)?, &peer::identity(None)?)?,
            30,
        );
        let h = acquire::header(&mut session, seq.parse()?)?;
        let value = acquire::state_object(&mut session, &h, account::key(&id))?;
        let result = if let Some(bytes) = value {
            let obj = xrplite::protocol::Object::decode(&bytes)?;
            require(
                obj.entry_type()? == "AccountRoot"
                    && account::project(&obj)?["Account"] == *account,
                "account mismatch",
            )?;
            hex(&sha2::Sha256::digest(bytes))
        } else {
            "excluded".into()
        };
        println!("unanchored {} {} account {result}", h.sequence(), h.hash());
        return Ok(());
    }
    if let [op, net, addr, seq] = args
        && op == "fetch"
    {
        let mut session = wire::Session::new(
            peer::connect(addr.parse()?, network(net)?, &peer::identity(None)?)?,
            40,
        );
        let ledger = acquire::ledger(&mut session, seq.parse()?)?;
        println!(
            "unanchored {} {} transactions {}",
            ledger.header.sequence(),
            ledger.header.hash(),
            ledger.rows.len()
        );
        let paths = acquire::ProofCache::default().paths(&mut session, &ledger.header)?;
        println!(
            "unanchored parent paths {:?}",
            paths.compare(&ledger.header)?
        );
        return Ok(());
    }
    if let [op, net, addr] = args
        && op == "probe"
    {
        let _stream = peer::connect(addr.parse()?, network(net)?, &peer::identity(None)?)?;
        println!("signed peer session, unanchored");
        return Ok(());
    }
    Err("invalid arguments. See xrplite --help".into())
}
fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(op) = args.next() else {
        return cli::offline();
    };
    let Some(op) = op.to_str() else {
        return cli::offline();
    };
    if !matches!(
        op,
        "run"
            | "backup"
            | "restore"
            | "health"
            | "check-xrpld"
            | "check"
            | "compact"
            | "verify-store"
            | "migrate-bodies"
            | "rollback-bodies"
            | "version"
            | "-V"
            | "--version"
            | "probe"
            | "fetch"
            | "account-compare"
            | "check-bundle"
            | "compare"
    ) {
        return cli::offline();
    }
    let result = std::iter::once(Ok(op.to_owned()))
        .chain(args.map(|v| v.into_string().map_err(|_| "non-UTF-8 argument".into())))
        .collect::<Result<Vec<_>>>()
        .and_then(|argv| run(&argv));
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            if let Some(action) = match op {
                "backup" | "restore" => Some("Snapshot failed"),
                "health" => Some("Health check failed"),
                "check" => Some("Configuration check failed"),
                "compact" => Some("Store compaction failed"),
                "verify-store" => Some("Store verification failed"),
                "migrate-bodies" | "rollback-bodies" => Some("Body conversion failed"),
                "run" => Some("Observer stopped"),
                _ => None,
            } {
                log::Log {
                    level: log::Level::Fatal,
                }
                .event(
                    log::Level::Fatal,
                    "Application",
                    format_args!("{action} ({})", log::startup_reason(e.as_ref())),
                );
            } else {
                eprintln!("xrplite: {e}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}
use network::{fallback, peer, wire};
use rpc::{account, server};
use storage::{chain, journal, locator};
use sync::{acquire, anchor, live, worker};
use telemetry::{log, status};
