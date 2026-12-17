//! Offline, policy-relative support for one consecutive header at a time.
//! The caller authenticates the checkpoint, policy and completeness of the
//! dated evidence history out of band. This module makes no execution claim.
mod state;

use crate::{
    LedgerHash, RawLedgerHeader,
    evidence::{self, History, MAX_MASTERS, Manifest, PublicKey, SignedList, Validation},
};
pub use state::{
    ParentProofs, UnanchoredPresence, expand as expand_inner, lookup as compare_state_path,
};
use std::collections::{BTreeMap, BTreeSet};

/// External trust input. Provenance identifies the independently reviewed source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Checkpoint {
    pub network: u32,
    pub sequence: u32,
    pub hash: LedgerHash,
    pub provenance: [u8; 32],
}

/// Exact parent-state assumption reviewed with this policy revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewedAmendments {
    Absent,
    ObjectSha256([u8; 32]),
}

/// No default network, publisher threshold or minimum vote count.
/// The revision should identify the full review including the History pins.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    pub network: u32,
    pub revision: [u8; 32],
    pub list_threshold: usize,
    pub quorum_floor: usize,
    pub max_clock_error: u32,
    pub amendments: ReviewedAmendments,
}

/// Ripple epoch seconds. The caller attests that all trust updates through
/// complete_through have been supplied, including rotations and revocations.
/// That inclusive endpoint must fall inside the history's half-open window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Clock {
    pub now: u32,
    pub uncertainty: u32,
    pub complete_through: u32,
}

#[derive(Clone, Copy)]
pub struct Observation<'a> {
    pub validation: &'a Validation,
    pub seen: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Policy,
    Checkpoint,
    Sequence,
    Parent,
    MissingProof,
    InvalidProof,
    NegativeUnl,
    Rules,
    Clock,
    Publisher,
    NoTrustedMasters,
    Limit,
    History(evidence::Error),
    Insufficient { counted: usize, required: usize },
    DifferentHeader(LedgerHash),
    Conflict,
    Halted,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "quorum check failed ({self:?})")
    }
}
impl std::error::Error for Error {}

/// Pinned normal-case calculation before applying the local absolute floor.
/// A result above the enabled count means quorum is unreachable.
pub fn required_votes(trusted: usize, enabled: usize) -> Result<usize, Error> {
    if trusted == 0 {
        return Err(Error::NoTrustedMasters);
    }
    if trusted > MAX_MASTERS || enabled > trusted {
        return Err(Error::Limit);
    }
    // Match calculateQuorum's binary32 products before rounding up.
    // Exact rational arithmetic would lower q at e.g. N=25, E=18.
    let effective = (enabled as f32 * 0.8_f32).ceil();
    let minimum = (trusted as f32 * 0.6_f32).ceil();
    Ok(effective.max(minimum) as usize)
}

/// Support observed in one batch. No transaction, execution or durable coverage.
#[derive(Debug)]
pub struct Quorum {
    checkpoint: Checkpoint,
    policy: Policy,
    clock: Clock,
    sequence: u32,
    hash: LedgerHash,
    trusted: usize,
    enabled: usize,
    required: usize,
    voters: BTreeSet<PublicKey>,
}

impl Quorum {
    pub fn checkpoint(&self) -> Checkpoint {
        self.checkpoint
    }
    pub fn policy(&self) -> Policy {
        self.policy
    }
    pub fn clock(&self) -> Clock {
        self.clock
    }
    pub fn sequence(&self) -> u32 {
        self.sequence
    }
    pub fn hash(&self) -> LedgerHash {
        self.hash
    }
    pub fn trusted(&self) -> usize {
        self.trusted
    }
    pub fn enabled(&self) -> usize {
        self.enabled
    }
    pub fn required(&self) -> usize {
        self.required
    }
    pub fn voters(&self) -> &BTreeSet<PublicKey> {
        &self.voters
    }
}

/// A single in-memory chain. Retry the exact next sequence after a gap.
/// A halt requires external review and a new bootstrap.
pub struct Observer {
    checkpoint: Checkpoint,
    policy: Policy,
    tip: RawLedgerHeader,
    history: History,
    last_time: u32,
    covered: Option<u32>,
    pending: Option<LedgerHash>,
    halted: bool,
    // Only for conflict detection across attempts, never carried as support.
    observed: BTreeMap<PublicKey, Option<LedgerHash>>,
}

impl Observer {
    pub fn bootstrap(
        policy: Policy,
        checkpoint: Checkpoint,
        parent: RawLedgerHeader,
        history: History,
    ) -> Result<Self, Error> {
        if checkpoint.network != policy.network
            || checkpoint.provenance == [0; 32]
            || checkpoint.sequence == 0
            || parent.sequence() != checkpoint.sequence
            || parent.hash() != checkpoint.hash
        {
            return Err(Error::Checkpoint);
        }
        if policy.revision == [0; 32]
            || !(1..=history.publisher_count()).contains(&policy.list_threshold)
            || !(1..=MAX_MASTERS).contains(&policy.quorum_floor)
        {
            return Err(Error::Policy);
        }
        Ok(Self {
            checkpoint,
            policy,
            tip: parent,
            last_time: history.last_update().map_err(Error::History)?,
            history,
            covered: None,
            pending: None,
            halted: false,
            observed: BTreeMap::new(),
        })
    }

    /// Last supported sequence and digest, initially the checkpoint.
    pub fn tip(&self) -> (u32, LedgerHash) {
        (self.tip.sequence(), self.tip.hash())
    }

    /// Report lost trust history or a contradiction detected outside this
    /// observer's pending sequence. Missing individual votes only cost support.
    pub fn report_gap(&mut self) {
        self.halted = true;
    }

    fn update(
        &mut self,
        at: u32,
        apply: impl FnOnce(&mut History) -> Result<(), evidence::Error>,
    ) -> Result<(), Error> {
        if self.halted {
            return Err(Error::Halted);
        }
        if at < self.last_time || self.covered.is_some_and(|end| at <= end) {
            self.report_gap();
            return Err(Error::Clock);
        }
        if let Err(e) = apply(&mut self.history) {
            self.report_gap();
            return Err(Error::History(e));
        }
        self.last_time = at;
        Ok(())
    }
    /// Submit an active verified list in observation order. Defer future lists.
    pub fn apply_list(&mut self, list: &SignedList, at: u32) -> Result<(), Error> {
        self.update(at, |h| h.apply(list, at))
    }
    pub fn apply_manifest(&mut self, manifest: &Manifest, at: u32) -> Result<(), Error> {
        self.update(at, |h| h.apply_manifest(manifest, at))
    }

    fn note_quorum(&mut self, digest: LedgerHash) -> Result<(), Error> {
        if self.pending.is_some_and(|old| old != digest) {
            self.report_gap();
            return Err(Error::Conflict);
        }
        self.pending = Some(digest);
        Ok(())
    }

    fn observe_batch(
        &mut self,
        sequence: u32,
        now: u32,
        low: u32,
        high: u32,
        roster: Option<&BTreeMap<PublicKey, (PublicKey, u32)>>,
        batch: &[Observation<'_>],
    ) -> BTreeMap<PublicKey, LedgerHash> {
        // A provider may withhold a path or supply the wrong candidate.
        // Preserve contradictions independently, but do not act on them
        // until the parent's disabled set is known.
        let mut current = BTreeMap::new();
        for &Observation {
            validation: v,
            seen,
        } in batch
        {
            if v.sequence() != sequence
                || !v.is_full()
                || seen == 0
                || seen > now
                || v.signing_time() > high
                || !v.current(seen, seen)
                || !v.current(low, seen)
                || !v.current(high, seen)
            {
                continue;
            }
            let signed = v.ledger_hash();
            let active = roster
                .and_then(|r| r.get(&v.signer()))
                .filter(|(_, since)| seen.min(v.signing_time()) >= *since);
            let master = if let Some(&(master, _)) = active {
                current.insert(master, signed);
                master
            } else if let Some(master) =
                self.history
                    .historical_master(v, seen, self.policy.list_threshold)
            {
                master
            } else {
                continue;
            };
            let prior = self.observed.entry(master).or_insert(Some(signed));
            if *prior != Some(signed) {
                *prior = None;
            }
        }
        current
    }

    /// Check all observations, including any conflicts after the threshold.
    /// Every retry requires a fresh complete batch. A failure never moves tip.
    /// For the next sequence, even a bad parent link or missing path may leave
    /// conflict evidence. Only proved, enabled masters can halt progress.
    pub fn advance(
        &mut self,
        child: RawLedgerHeader,
        proofs: ParentProofs<'_>,
        clock: Clock,
        batch: &[Observation<'_>],
    ) -> Result<Quorum, Error> {
        if self.halted {
            return Err(Error::Halted);
        }
        if batch.len() > 4096 {
            return Err(Error::Limit);
        }
        let sequence = self.tip.sequence().checked_add(1).ok_or(Error::Sequence)?;
        if child.sequence() != sequence {
            return Err(Error::Sequence);
        }
        let low = clock
            .now
            .checked_sub(clock.uncertainty)
            .ok_or(Error::Clock)?;
        let high = clock
            .now
            .checked_add(clock.uncertainty)
            .ok_or(Error::Clock)?;
        if clock.now < self.last_time
            || clock.uncertainty > self.policy.max_clock_error
            || self.covered.is_some_and(|end| clock.complete_through < end)
            || high > clock.complete_through
        {
            return Err(Error::Clock);
        }
        // Validate the whole claimed horizon before committing any clock
        // progress. An out-of-window attempt cannot poison a valid retry.
        let roster = match self.history.roster(
            low,
            high,
            clock.complete_through,
            self.policy.list_threshold,
        ) {
            Ok(r) => Some(r),
            Err(evidence::Error::Unavailable) => None,
            Err(evidence::Error::Clock) => return Err(Error::Clock),
            Err(e) => {
                self.report_gap();
                return Err(Error::History(e));
            }
        };
        self.last_time = clock.now;

        let current = self.observe_batch(sequence, clock.now, low, high, roster.as_ref(), batch);
        if child.parent_hash() != self.tip.hash()
            || child.parent_close_time() != self.tip.close_time()
        {
            return Err(Error::Parent);
        }
        let roster = roster.ok_or(Error::Publisher)?;
        let disabled = proofs.check(&self.tip, self.policy.amendments)?;
        if self
            .observed
            .iter()
            .any(|(m, digest)| digest.is_none() && !disabled.contains(m))
        {
            self.report_gap();
            return Err(Error::Conflict);
        }
        let trusted = roster.len();
        let enabled = roster
            .values()
            .filter(|(master, _)| !disabled.contains(master))
            .count();
        let required = required_votes(trusted, enabled)?.max(self.policy.quorum_floor);
        let hash = child.hash();
        let mut voters = BTreeSet::new();
        let mut other = BTreeMap::<[u8; 32], usize>::new();
        for (master, signed) in current {
            if disabled.contains(&master) {
                continue;
            }
            if signed == hash {
                voters.insert(master);
            } else {
                *other.entry(signed.0).or_default() += 1;
            }
        }
        // An incorrect candidate body alone cannot create a conflict. Remember
        // the supported digest and require the caller to supply its header
        // and repeat the full vote check. Never choose between quorums.
        for (digest, votes) in other {
            if votes >= required {
                self.note_quorum(LedgerHash(digest))?;
            }
        }
        if voters.len() >= required {
            self.note_quorum(hash)?;
        }
        if let Some(expected) = self.pending
            && expected != hash
        {
            return Err(Error::DifferentHeader(expected));
        }
        if voters.len() < required {
            return Err(Error::Insufficient {
                counted: voters.len(),
                required,
            });
        }
        self.covered = Some(clock.complete_through);
        self.pending = None;
        self.tip = child;
        self.observed.clear();
        Ok(Quorum {
            checkpoint: self.checkpoint,
            policy: self.policy,
            clock,
            sequence,
            hash,
            trusted,
            enabled,
            required,
            voters,
        })
    }
}
