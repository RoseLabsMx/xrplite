//! Aggregate recovery measurements only. No keys, hashes or event payloads.
use super::*;

#[derive(Default)]
pub(super) struct Profile {
    counts: [u64; 11],
    times: [Duration; 11],
    signatures: Duration,
}

impl Profile {
    pub(super) fn event(
        &mut self,
        s: &mut Chain,
        c: &mut Collector,
        mut raw: &[u8],
    ) -> Result<Option<(u32, Vec<scan::Region>)>> {
        let mut retired = None;
        let start = Instant::now();
        let tag = part(&mut raw, 1)?[0];
        let at = num(&mut raw)?;
        require(at >= c.last_event, "replay time")?;
        match tag {
            1 => c.receive_manifest(&Manifest::verify(raw)?, at, raw)?,
            2 => {
                let verify = Instant::now();
                let vote = Validation::verify(raw)?;
                self.signatures += verify.elapsed();
                c.receive_vote(vote, at, raw)?;
            }
            3 | 4 => c.list(usize::from(tag - 3), at, raw)?,
            5 => c.refreshed_at(at)?,
            6 => c.refreshed = false,
            7 => s.apply(c, at, raw)?,
            9 => s.prepend(raw)?,
            10 => retired = Some(s.retire(raw)?),
            8 => return Err("durable trust halt".into()),
            _ => return Err("unknown event".into()),
        }
        c.last_event = at;
        require(!c.blocked, "replay halted")?;
        self.counts[tag as usize] += 1;
        self.times[tag as usize] += start.elapsed();
        Ok(retired)
    }

    pub(super) fn report(
        &self,
        log: log::Log,
        journal: &journal::Timing,
        index: Duration,
        transactions: usize,
    ) {
        let t = self.times;
        let n = self.counts;
        let overhead = journal.replay.saturating_sub(t.iter().sum());
        log.event(log::Level::Info,"Storage",format_args!(
            "Guarded journal {} disk bytes, {} logical bytes, {} blocks, {} events. Authentication {} ms, second pass including events {} ms, framing, recheck and scan coordination {} ms",
            journal.disk, journal.logical, journal.blocks, n.iter().sum::<u64>(),journal.authenticate.as_millis(),journal.replay.as_millis(),overhead.as_millis()));
        log.event(log::Level::Info,"Storage",format_args!(
            "Replay {} votes (parse and signature {} ms, collector {} ms), {} manifests {} ms, {} publisher updates {} ms, {} decisions {} ms, {} history entries {} ms, {} retirements {} ms. Index insertion within decisions and history {} ms, {} retained locators",
            n[2],self.signatures.as_millis(), t[2].saturating_sub(self.signatures).as_millis(),
            n[1],t[1].as_millis(), n[3]+n[4]+n[5]+n[6],(t[3]+t[4]+t[5]+t[6]).as_millis(),
            n[7],t[7].as_millis(),n[9],t[9].as_millis(),n[10],t[10].as_millis(),index.as_millis(),transactions));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn policy(d: &support::Paths) -> policy::Policy {
        policy::Policy {
            root: d.0.clone(),
            guard: d.1.clone(),
            count: 360000,
            days: 15,
            freshness: 900,
            floor: 21,
            rounds: 2,
        }
    }
    fn vote() -> Vec<u8> {
        let mut frame = vec![2];
        frame.extend(now().unwrap().to_be_bytes());
        frame.extend(include_bytes!("../../../../tests/fixtures/109037289.val"));
        frame
    }
    #[test]
    fn profiled_replay_checks_signatures_and_rejects_unknown_events() {
        let d = support::Paths::new();
        let (mut s, mut c) = Chain::open(
            policy(&d),
            log::Log {
                level: log::Level::Warn,
            },
        )
        .unwrap();
        let mut p = Profile::default();
        let mut raw = vote();
        p.event(&mut s, &mut c, &raw).unwrap();
        assert_eq!(p.counts[2], 1);
        assert!(p.times[2] >= p.signatures);
        raw.pop();
        assert!(p.event(&mut s, &mut c, &raw).is_err());
        raw[0] = 255;
        assert!(p.event(&mut s, &mut c, &raw).is_err());
        assert_eq!(p.counts.iter().sum::<u64>(), 1);
        assert!(s.replay_index.is_none());
    }
    #[test]
    #[ignore = "repeated public validation for verification cost only, no trusted membership"]
    fn startup_vote_cost() {
        let d = support::Paths::new();
        let p = policy(&d);
        let mut j = journal::Journal::open(&p, |_| Ok(())).unwrap();
        let raw = vote();
        let write = Instant::now();
        for _ in 0..128 {
            j.append_group(&[raw.as_slice(); 64]).unwrap();
        }
        eprintln!("8192 durable test events written in {:?}", write.elapsed());
        drop(j);
        for _ in 0..3 {
            let (s, _) = Chain::open(
                p.clone(),
                log::Log {
                    level: log::Level::Info,
                },
            )
            .unwrap();
            assert!(s.coverage().unwrap().is_none());
        }
    }
}
