//! One bounded, caller-dated observation history. No threshold or fork choice.
use super::{Error, Manifest, PublicKey, SignedList, Validation};
use crate::LedgerHash;
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    sync::Arc,
};

const MAX_PUBLISHERS: usize = 8;
pub(crate) const MAX_MASTERS: usize = 2048;
const MAX_SIGNERS: usize = 4096;
const MAX_PRIOR_LISTS: usize = 256;

// Signers cannot be reused once retired. Keep their half-open authority
// intervals for conflict checks, never for granting current vote weight.
#[derive(Clone)]
struct Owner {
    master: PublicKey,
    since: u32,
    until: u32,
}

#[derive(Clone)]
struct Binding {
    manifest: Manifest,
    since: u32,
}

#[derive(Clone)]
struct Listing {
    sequence: u32,
    fingerprint: [u8; 32],
    publisher_sequence: u32,
    since: u32,
    expiration: u32,
    members: Arc<BTreeSet<PublicKey>>,
}

/// In-memory high-water marks within an explicit evidence window. Replay
/// updates in order. Reconstruct a separate history for an earlier instant.
#[derive(Clone)]
pub struct History {
    pins: BTreeSet<PublicKey>,
    bindings: BTreeMap<PublicKey, Binding>,
    // Retain former signers to prevent reassignment or promotion to master.
    owners: BTreeMap<PublicKey, Owner>,
    // Indexed by (publisher, activation time). Membership is immutable and
    // shared across staged history updates.
    prior_lists: BTreeMap<(PublicKey, u32), Listing>,
    lists: BTreeMap<PublicKey, Listing>,
    at: u32,
    until: u32,
    blocked: bool,
}

impl History {
    /// Caller supplies out-of-band pins and a half-open interval of evidence
    /// availability in Ripple epoch seconds. Never infer these from list JSON.
    pub fn new(pins: &[PublicKey], from: u32, until: u32) -> Result<Self, Error> {
        if from >= until {
            return Err(Error::Clock);
        }
        if pins.is_empty() || pins.len() > MAX_PUBLISHERS {
            return Err(Error::Limit);
        }
        let masters: BTreeSet<_> = pins.iter().copied().collect();
        if masters.len() != pins.len() {
            return Err(Error::Duplicate);
        }
        Ok(Self {
            pins: masters,
            bindings: BTreeMap::new(),
            owners: BTreeMap::new(),
            prior_lists: BTreeMap::new(),
            lists: BTreeMap::new(),
            at: from,
            until,
            blocked: false,
        })
    }

    fn clock(&self, at: u32) -> Result<(), Error> {
        if self.blocked {
            return Err(Error::Conflict);
        }
        if at < self.at || at >= self.until {
            return Err(Error::Clock);
        }
        Ok(())
    }

    // Never publish part of an update. A signed contradiction blocks further
    // observations, even though the last consistent snapshot is retained.
    fn update(
        &mut self,
        at: u32,
        change: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.clock(at)?;
        let mut next = self.clone();
        next.at = at;
        match change(&mut next) {
            Ok(()) => {
                *self = next;
                Ok(())
            }
            Err(error) => {
                if matches!(error, Error::Conflict | Error::Limit) {
                    self.blocked = true;
                }
                Err(error)
            }
        }
    }

    fn bind(&mut self, m: &Manifest) -> Result<(), Error> {
        let master = m.master();
        if self.owners.contains_key(&master) {
            return Err(Error::Conflict);
        }
        if let Some(old) = self.bindings.get(&master) {
            if old.manifest == *m {
                return Ok(());
            }
            if old.manifest.signer().is_none() {
                return Err(Error::Revoked);
            }
            if m.sequence() < old.manifest.sequence() {
                return Err(Error::Stale);
            }
            if m.sequence() == old.manifest.sequence() {
                return Err(Error::Conflict);
            }
        } else if self.bindings.len() >= MAX_MASTERS {
            return Err(Error::Limit);
        }
        if let Some(s) = m.signer() {
            if self.pins.contains(&s) || self.bindings.contains_key(&s) {
                return Err(Error::Conflict);
            }
            if let Some(owner) = self.owners.get(&s) {
                if owner.master != master
                    || self.bindings.get(&master).and_then(|b| b.manifest.signer()) != Some(s)
                {
                    return Err(Error::Conflict);
                }
            } else if self.owners.len() >= MAX_SIGNERS {
                return Err(Error::Limit);
            }
            self.owners.entry(s).or_insert(Owner {
                master,
                since: self.at,
                until: self.until,
            });
        }
        if let Some(old) = self.bindings.get(&master).and_then(|b| b.manifest.signer())
            && Some(old) != m.signer()
        {
            self.owners.get_mut(&old).ok_or(Error::Conflict)?.until = self.at;
        }
        // A publisher manifest change immediately suspends its old list,
        // including when no replacement list has arrived yet.
        if let Some(list) = self.lists.get_mut(&master) {
            list.expiration = list.expiration.min(self.at);
        }
        self.bindings.insert(
            master,
            Binding {
                manifest: m.clone(),
                since: self.at,
            },
        );
        Ok(())
    }

    /// Record a rotation or terminal revocation independently of list updates.
    pub fn apply_manifest(&mut self, m: &Manifest, at: u32) -> Result<(), Error> {
        // A known terminal revocation must also prevent a later first listing.
        if m.signer().is_some()
            && !self.pins.contains(&m.master())
            && !self.bindings.contains_key(&m.master())
        {
            return Err(Error::Untrusted);
        }
        self.update(at, |state| state.bind(m))
    }

    /// Activate a verified list at its actual observation time. Future lists
    /// remain the caller's responsibility until their effective time.
    pub fn apply(&mut self, list: &SignedList, at: u32) -> Result<(), Error> {
        self.clock(at)?;
        let publisher = list.publisher();
        if !self.pins.contains(&publisher) {
            return Err(Error::Untrusted);
        }
        // Master-signed revocations stand independently of list freshness.
        // A stale sibling must never roll back an observed terminal event.
        for member in list.members().iter().filter(|m| m.signer().is_none()) {
            self.apply_manifest(member, at)?;
        }
        if list.effective() > at {
            return Err(Error::Future);
        }
        if list.expiration() <= at {
            return Err(Error::Expired);
        }
        self.update(at, |state| {
            if let Some(current) = state.lists.get(&publisher) {
                if list.sequence() < current.sequence {
                    return Err(Error::Stale);
                }
                if list.sequence() == current.sequence && list.fingerprint != current.fingerprint {
                    return Err(Error::Conflict);
                }
            }
            state.bind(&list.authority)?;
            // Replaying an identical payload under the same current authority
            // must not replay its embedded, potentially superseded delegates.
            if state.lists.get(&publisher).is_some_and(|l| {
                l.sequence == list.sequence() && l.publisher_sequence == list.authority.sequence()
            }) {
                return Ok(());
            }
            let mut members = BTreeSet::new();
            for m in &list.entries {
                if state.pins.contains(&m.master()) {
                    return Err(Error::Conflict);
                }
                state.bind(m)?;
                members.insert(m.master());
            }
            if let Some(mut old) = state.lists.remove(&publisher) {
                old.expiration = old.expiration.min(at);
                // A current signing time must be strictly newer than
                // now - 180. Older lists cannot qualify any fresh message.
                let cutoff = at.saturating_sub(180);
                state.prior_lists.retain(|_, l| l.expiration > cutoff);
                if old.expiration > old.since.max(cutoff) {
                    if state.prior_lists.len() >= MAX_PRIOR_LISTS {
                        return Err(Error::Limit);
                    }
                    state.prior_lists.insert((publisher, old.since), old);
                }
            }
            state.lists.insert(
                publisher,
                Listing {
                    sequence: list.sequence(),
                    fingerprint: list.fingerprint,
                    publisher_sequence: list.authority.sequence(),
                    since: at,
                    expiration: list.expiration(),
                    members: Arc::new(members),
                },
            );
            Ok(())
        })
    }

    pub(crate) fn last_update(&self) -> Result<u32, Error> {
        self.clock(self.at)?;
        Ok(self.at)
    }

    pub(crate) fn publisher_count(&self) -> usize {
        self.pins.len()
    }

    /// Current delegate-to-master bindings and inclusive activation times
    /// for local observation. A snapshot cannot establish update completeness.
    pub fn current_signers(
        &self,
        at: u32,
        threshold: usize,
    ) -> Result<BTreeMap<PublicKey, (PublicKey, u32)>, Error> {
        self.roster(at, at, at, threshold)
    }

    // For each signer return its current master and the earliest instant
    // covered by both its binding and at least threshold current listings.
    pub(crate) fn roster(
        &self,
        low: u32,
        high: u32,
        complete_through: u32,
        threshold: usize,
    ) -> Result<BTreeMap<PublicKey, (PublicKey, u32)>, Error> {
        self.clock(low)?;
        self.clock(high)?;
        self.clock(complete_through)?;
        let index = threshold.checked_sub(1).ok_or(Error::Limit)?;
        let mut listings = BTreeMap::<PublicKey, Vec<u32>>::new();
        for pin in &self.pins {
            let list = self.lists.get(pin).ok_or(Error::Unavailable)?;
            let authority = self.bindings.get(pin).ok_or(Error::Unavailable)?;
            if authority.manifest.signer().is_none()
                || authority.manifest.sequence() != list.publisher_sequence
                || list.since > low
                || list.expiration <= high
            {
                return Err(Error::Unavailable);
            }
            for &master in list.members.iter() {
                listings.entry(master).or_default().push(list.since);
            }
        }
        let mut roster = BTreeMap::new();
        for (master, mut times) in listings {
            times.sort_unstable();
            let Some(&since) = times.get(index) else {
                continue;
            };
            let binding = self.bindings.get(&master).ok_or(Error::Conflict)?;
            if let Some(signer) = binding.manifest.signer()
                && roster
                    .insert(signer, (master, since.max(binding.since)))
                    .is_some()
            {
                return Err(Error::Conflict);
            }
        }
        Ok(roster)
    }

    // Only for detecting equivocation in a delayed batch. Both timestamps
    // must be covered by the same delegation and enough then-active lists.
    pub(crate) fn historical_master(
        &self,
        v: &Validation,
        seen: u32,
        threshold: usize,
    ) -> Option<PublicKey> {
        let owner = self.owners.get(&v.signer())?;
        let first = seen.min(v.signing_time());
        let last = seen.max(v.signing_time());
        if first < owner.since || last >= owner.until {
            return None;
        }
        let mut count = 0;
        for &pin in &self.pins {
            let current = self.lists.get(&pin)?;
            let list = if current.since <= last {
                current
            } else {
                self.prior_lists
                    .range((pin, 0)..=(pin, last))
                    .next_back()?
                    .1
            };
            if last >= list.expiration {
                return None;
            }
            if list.since <= first && list.members.contains(&owner.master) {
                count += 1;
            }
        }
        (count >= threshold).then_some(owner.master)
    }

    /// Resolve a current full validation to one master listed by at least one
    /// active publisher. This is an observation, never quorum eligibility.
    pub fn resolve(&self, v: &Validation, now: u32, seen: u32) -> Result<PublicKey, Error> {
        self.clock(now)?;
        if v.sequence() == 0 {
            return Err(Error::Sequence);
        }
        if !v.is_full() {
            return Err(Error::Partial);
        }
        if seen == 0 || !v.current(now, seen) {
            return Err(Error::Clock);
        }
        let earliest = seen.min(v.signing_time()).min(now);
        let latest = seen.max(v.signing_time()).max(now);
        if latest >= self.until {
            return Err(Error::Clock);
        }
        let master = self.owners.get(&v.signer()).ok_or(Error::Untrusted)?.master;
        let binding = self.bindings.get(&master).ok_or(Error::Unavailable)?;
        if binding.manifest.signer().ok_or(Error::Revoked)? != v.signer()
            || earliest < binding.since
        {
            return Err(Error::Stale);
        }
        for (publisher, list) in &self.lists {
            if list.since > earliest || list.expiration <= latest || !list.members.contains(&master)
            {
                continue;
            }
            if let Some(active) = self.bindings.get(publisher)
                && active.manifest.signer().is_some()
                && active.manifest.sequence() == list.publisher_sequence
            {
                return Ok(master);
            }
        }
        Err(Error::Unavailable)
    }
}

/// Duplicate and equivocation detector for one ledger sequence. Never returns a tally.
pub struct Votes {
    sequence: u32,
    observed: BTreeMap<PublicKey, Option<LedgerHash>>,
}

impl Votes {
    pub fn new(sequence: u32) -> Result<Self, Error> {
        if sequence == 0 {
            return Err(Error::Sequence);
        }
        Ok(Self {
            sequence,
            observed: BTreeMap::new(),
        })
    }

    /// Return the listed master only on its first observation. A second hash
    /// permanently quarantines this master for this sequence.
    pub fn record(
        &mut self,
        history: &History,
        v: &Validation,
        now: u32,
        seen: u32,
    ) -> Result<PublicKey, Error> {
        if v.sequence() != self.sequence {
            return Err(Error::Sequence);
        }
        let master = history.resolve(v, now, seen)?;
        let full = self.observed.len() >= MAX_MASTERS;
        match self.observed.entry(master) {
            Entry::Vacant(e) => {
                if full {
                    return Err(Error::Limit);
                }
                e.insert(Some(v.ledger_hash()));
                Ok(master)
            }
            Entry::Occupied(mut e) => {
                if *e.get() == Some(v.ledger_hash()) {
                    return Err(Error::Duplicate);
                }
                e.insert(None);
                Err(Error::Conflict)
            }
        }
    }
}
