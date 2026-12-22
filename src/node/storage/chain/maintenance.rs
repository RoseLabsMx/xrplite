//! Offline maintenance under both writer locks. Never infer retirement from a
//! filename, a missing index entry, or the current coverage floor.
use super::*;
use journal::Mode;
use segment::check_file;
use std::fs;

struct Change {
    segment: u32,
    before: scan::Stamp,
    keep: u64, // zero only for an explicit guarded retirement
}

#[derive(Default)]
pub(super) struct Plan {
    changes: Vec<Change>,
    retired_bytes: u64,
    tail_bytes: u64,
    stored_bytes: u64,
    v1_segments: usize,
}

impl Plan {
    // Called only for authenticated retirements. Most files will already
    // be absent. Do not change anything until replay AND body checks finish.
    pub(super) fn retired(
        &mut self,
        chain: &Chain,
        segment: u32,
        regions: &[scan::Region],
    ) -> Result<()> {
        let before = match fs::symlink_metadata(chain.segment(segment * 256)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        check_file(&before)?;
        let (_, end) = chain.segment_layout(segment, regions)?;
        require(before.len() == end, "changed segment")?;
        self.retired_bytes = self
            .retired_bytes
            .checked_add(end)
            .ok_or("invalid location")?;
        self.changes.try_reserve(1)?;
        self.changes.push(Change {
            segment,
            before: scan::Stamp::from_metadata(&before),
            keep: 0,
        });
        Ok(())
    }
    pub(super) fn retained(&mut self, chain: &Chain) -> Result<()> {
        for change in &self.changes {
            require(!chain.ends.contains_key(&change.segment), "unsafe prune")?;
        }
        for &segment in chain.ends.keys() {
            let (versioned, keep) = chain.segment_layout(segment, &chain.regions(segment))?;
            require(!versioned || chain.versioned, "unexpected segment version")?;
            self.stored_bytes = self
                .stored_bytes
                .checked_add(keep)
                .ok_or("invalid location")?;
            self.v1_segments += usize::from(versioned);
            let before = fs::symlink_metadata(chain.segment(segment * 256))?;
            check_file(&before)?;
            require(keep > 0 && before.len() >= keep, "truncated segment")?;
            if before.len() > keep {
                self.tail_bytes = self
                    .tail_bytes
                    .checked_add(before.len() - keep)
                    .ok_or("invalid location")?;
                self.changes.try_reserve(1)?;
                self.changes.push(Change {
                    segment,
                    before: scan::Stamp::from_metadata(&before),
                    keep,
                });
            }
        }
        Ok(())
    }
    pub(super) fn reclaim(&self, chain: &Chain, journal: &journal::Journal) -> Result<()> {
        require(
            !chain.failed && chain.repair.is_empty(),
            "body repair required",
        )?;
        for change in &self.changes {
            journal.stable()?;
            let path = chain.segment(change.segment * 256);
            let file = OpenOptions::new()
                .read(true)
                .write(change.keep != 0)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            let current = file.metadata()?;
            check_file(&current)?;
            let keep = if chain.ends.contains_key(&change.segment) {
                chain
                    .segment_layout(change.segment, &chain.regions(change.segment))?
                    .1
            } else {
                0
            };
            require(
                scan::Stamp::from_metadata(&current) == change.before && keep == change.keep,
                "changed segment",
            )?;
            if change.keep == 0 {
                disk_op!(RemoveRetired, fs::remove_file(path))?;
                #[cfg(test)]
                journal::interrupt("reclaim_retired");
            } else {
                disk_op!(TrimSegment, file.set_len(change.keep))?;
                #[cfg(test)]
                journal::interrupt("reclaim_tail");
                disk_op!(TrimSegmentSync, file.sync_all())?;
                #[cfg(test)]
                journal::interrupt("reclaim_sync");
            }
        }
        if self.retired_bytes != 0 {
            chain.sync_root()?;
        }
        Ok(())
    }
}

impl Chain {
    pub fn verify_store(policy: policy::Policy, log: log::Log) -> Result<serde_json::Value> {
        let (chain, collector, plan) = Self::recover(policy, log, Mode::Verify)?;
        let journal = collector.journal.as_ref().ok_or("missing journal")?;
        let report = serde_json::json!({
            "retained_bodies": chain.entries.len(),
            "retained_body_bytes": chain.entries.values().map(|e| e.size as u64).sum::<u64>(),
            "body_store_version": u8::from(chain.versioned),
            "versioned_segments": plan.v1_segments,
            "raw_segments": chain.ends.len() - plan.v1_segments,
            "stored_segment_bytes": plan.stored_bytes,
            "pending_join": chain.pending.is_some(),
            "journal_logical_bytes": journal.len,
            "journal_guarded_bytes": journal.disk,
            "journal_tail_bytes": journal.tail,
            "packing_bytes": journal.packing_bytes()?,
            "segment_tail_bytes": plan.tail_bytes,
            "retired_segment_bytes": plan.retired_bytes,
            "database_free_bytes": chain.headroom()?,
            "guard_free_bytes": journal::space(&chain.policy.guard)?,
        });
        journal.stable()?;
        Ok(report)
    }

    pub fn compact(policy: policy::Policy, log: log::Log) -> Result<String> {
        let (chain, mut collector, plan) = Self::recover(policy, log, Mode::Compact)?;
        let journal = collector.journal.take().ok_or("missing journal")?;
        let scratch = journal.packing_bytes()?;
        let tail = journal.tail;
        chain.discard_replacement()?;
        plan.reclaim(&chain, &journal)?;
        let (old, new) = journal.compact()?;
        Ok(format!(
            "Verified observations packed from {old} to {new} bytes. Removed {tail} journal tail bytes, {scratch} temporary bytes, {} segment tail bytes and {} retired segment bytes",
            plan.tail_bytes, plan.retired_bytes
        ))
    }
}

#[cfg(test)]
mod tests;
