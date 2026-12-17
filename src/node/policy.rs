//! The network trust roots and storage policy are bound at first creation.
use super::*;
use sha2::Sha256;
use std::path::PathBuf;
pub const PINS: [&str; 2] = [
    "ED2677ABFFD1B33AC6FBC3062B71F1E8397C1505E1C42C64D11AD1B28FF73F4734",
    "ED42AEC58B701EEBB77356FFFEC26F83C1F0407263530F068C7C73D392C7E06FD1",
];
#[derive(Clone)]
pub struct Policy {
    pub root: PathBuf,
    pub guard: PathBuf,
    pub count: u32,
    pub days: u32,
    pub freshness: u32,
    pub floor: usize,
    pub rounds: usize,
}
impl Policy {
    pub fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(format!(
            "main-v1/{:?}/{}/{}/{}/{}/{}",
            PINS, self.count, self.days, self.freshness, self.floor, self.rounds
        ))
        .into()
    }
    pub fn validate(&self) -> Result<()> {
        require(
            (1..=1_000_000).contains(&self.count)
                && (1..=3650).contains(&self.days)
                && (60..=3600).contains(&self.freshness)
                && (21..=2048).contains(&self.floor)
                && (2..=10).contains(&self.rounds),
            "unsafe node policy",
        )?;
        require(
            !self.root.starts_with(&self.guard)
                && (!self.guard.starts_with(&self.root) || self.guard == self.root.join("guard")),
            "overlapping guard",
        )
    }
}
pub fn resolve(base: &Path, value: &str) -> Result<PathBuf> {
    let path = base.join(value);
    require(
        !value.is_empty()
            && path.is_absolute()
            && path.file_name().is_some()
            && !path
                .components()
                .any(|p| p == std::path::Component::ParentDir),
        "invalid node path",
    )?;
    for p in path.ancestors() {
        if p.try_exists()? {
            require(
                std::fs::symlink_metadata(p)?.is_dir(),
                "unsafe node directory",
            )?;
        }
    }
    Ok(path)
}
#[test]
fn root_contract() {
    let d = std::env::temp_dir().canonicalize().unwrap();
    assert!(resolve(&d, "../test").is_err());
    let root = resolve(&d, "node").unwrap();
    let mut p = Policy {
        guard: root.join("guard"),
        root,
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    p.validate().unwrap();
    let a = p.fingerprint();
    p.rounds = 1;
    assert!(p.validate().is_err());
    assert_ne!(p.fingerprint(), a);
}
