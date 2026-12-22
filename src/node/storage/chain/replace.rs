//! One disposable replacement at a time under the existing writer locks.
//! Neither an interrupted copy nor its presence on restart grants authority.
use super::*;
use std::fs;

fn stamp(path: &Path) -> Result<Option<scan::Stamp>> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            segment::check_file(&m)?;
            Ok(Some(scan::Stamp::from_metadata(&m)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn source(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    segment::check_file(&f.metadata()?)?;
    Ok(f)
}

impl Chain {
    pub(super) fn discard_replacement(&self) -> Result<()> {
        let tmp = self.policy.root.join("ledger.replacing");
        if let Some(before) = stamp(&tmp)? {
            let file = source(&tmp)?;
            file.try_lock()?;
            require(
                scan::Stamp::from_metadata(&file.metadata()?) == before,
                "changed segment",
            )?;
            disk_op!(SwapCleanup, fs::remove_file(tmp))?;
            #[cfg(test)]
            journal::interrupt("discard_replacement");
            self.sync_root()?;
        }
        Ok(())
    }

    pub(super) fn replace_segment(
        &mut self,
        group: u32,
        versioned: bool,
        repair: Option<(u32, &Body)>,
    ) -> Result<()> {
        let path = self.segment(group * 256);
        let before = stamp(&path)?;
        let regions = self.regions(group);
        require(!regions.is_empty(), "missing segment")?;
        let mut original = if before.is_some() {
            let mut f = source(&path)?;
            let layout = segment::Layout::read(&mut f)?;
            if repair.is_none() && layout.versioned() == versioned {
                return Ok(());
            }
            Some((f, layout))
        } else {
            require(repair.is_some(), "missing segment")?;
            None
        };

        self.discard_replacement()?;
        let tmp = self.policy.root.join("ledger.replacing");
        let worst = self
            .ends
            .get(&group)
            .ok_or("missing segment")?
            .checked_add((512 << 20) + segment::HEADER as u64)
            .ok_or("disk reserve")?;
        require(self.headroom()? > worst, "disk reserve")?;
        let mut out = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&tmp)?;
        out.try_lock()?;
        #[cfg(test)]
        journal::interrupt("replace_create");
        let mut end = segment::initialize(&mut out, versioned)?;
        let mut expected = Vec::with_capacity(regions.len());
        for row in &regions {
            let entry = self.entries.get(&row.n).ok_or("missing entry")?;
            let other;
            let body = if let Some((_, replacement)) = repair.filter(|(n, _)| *n == row.n) {
                replacement
            } else {
                // An RPC request for one ledger can discover damage to an
                // entire segment. Preserve every readable neighbor. Never
                // turn a device read error into permission to drop data.
                let existing = match &mut original {
                    Some((file, layout)) => {
                        disk_op!(SiblingRead, Self::read_body(file, layout, entry))
                    }
                    None => Err("missing segment".into()),
                };
                match existing {
                    Ok(body) => other = body,
                    Err(error) => {
                        if repair.is_none()
                            || error
                                .downcast_ref::<io::Error>()
                                .is_some_and(|e| e.kind() != io::ErrorKind::UnexpectedEof)
                        {
                            return Err(error);
                        }
                        self.repair.insert(row.n);
                        // Absent v1 slots require repair on restart. In raw
                        // files leave a sparse gap at the logical position.
                        if !versioned {
                            end = end.checked_add(row.size as u64).ok_or("invalid location")?;
                        }
                        continue;
                    }
                }
                &other
            };
            require(body.bytes().len() == row.size, "repair size")?;
            expected.push((entry, sha2::Sha256::digest(body.bytes())));
            end = segment::write(&mut out, row.n, end, body.bytes(), versioned, true)?;
        }
        if !versioned && out.metadata()?.len() < end {
            out.set_len(end)?;
        }
        disk_op!(RepairSync, out.sync_all())?;
        #[cfg(test)]
        journal::interrupt("segment");

        let layout = segment::Layout::read(&mut out)?;
        require(
            layout.versioned() == versioned && out.metadata()?.len() == end,
            "changed segment",
        )?;
        for (entry, digest) in expected {
            let body = Self::read_body(&mut out, &layout, entry)?;
            require(sha2::Sha256::digest(body.bytes()) == digest, "changed body")?;
        }
        require(
            stamp(&path)? == before
                && stamp(&tmp)? == Some(scan::Stamp::from_metadata(&out.metadata()?)),
            "changed segment",
        )?;
        disk_op!(SwapRename, fs::rename(&tmp, &path))?;
        #[cfg(test)]
        journal::interrupt("replace_rename");
        self.sync_root()?;
        Ok(())
    }

    fn convert(&mut self, journal: &mut journal::Journal, versioned: bool) -> Result<()> {
        require(
            !self.failed && self.repair.is_empty(),
            "body repair required",
        )?;
        journal.stable()?;
        self.discard_replacement()?;
        if versioned {
            journal.set_version(true)?;
            self.versioned = true;
        }
        let groups: Vec<_> = self.ends.keys().copied().collect();
        for group in groups {
            journal.stable()?;
            self.replace_segment(group, versioned, None)?;
        }
        // Covers a previous rename followed by a failed directory sync.
        self.sync_root()?;
        if !versioned {
            journal.set_version(false)?;
            self.versioned = false;
        }
        journal.stable()
    }

    pub fn convert_bodies(
        policy: policy::Policy,
        log: log::Log,
        versioned: bool,
    ) -> Result<String> {
        let (mut chain, mut collector, plan) = Self::recover(policy, log, journal::Mode::Convert)?;
        if !versioned && chain.versioned {
            // The old reader checks retired raw lengths during compaction.
            // Finish any guarded retirements before exposing its path.
            plan.reclaim(&chain, collector.journal.as_ref().ok_or("missing journal")?)?;
        }
        let journal = collector.journal.as_mut().ok_or("missing journal")?;
        chain.convert(journal, versioned)?;
        Ok(format!(
            "Verified {} retained bodies in {} segments. Body store version {}",
            chain.entries.len(),
            chain.ends.len(),
            u8::from(versioned)
        ))
    }
}

#[cfg(test)]
mod tests;
