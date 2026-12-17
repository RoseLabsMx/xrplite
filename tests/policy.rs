use serde_json::Value;
use sha2::{Digest, Sha256};
use xrplite::{
    RawLedgerHeader,
    evidence::{History, Manifest, PublicKey, SignedList, Validation},
    quorum::{
        Checkpoint, Clock, Error, Observation, Observer, ParentProofs, Policy, Quorum,
        ReviewedAmendments, required_votes,
    },
};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/policy.json")).unwrap()
}
fn bytes(x: &Value) -> Vec<u8> {
    let s = x.as_str().unwrap();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
fn header(x: &Value) -> RawLedgerHeader {
    RawLedgerHeader::try_from(bytes(&x["header"]).as_slice()).unwrap()
}
fn key(x: &Value) -> PublicKey {
    x.as_str().unwrap().parse().unwrap()
}
fn list(x: &Value, publisher: usize) -> SignedList {
    SignedList::verify(
        &serde_json::to_vec(x).unwrap(),
        key(&fixture()["publishers"][publisher]),
    )
    .unwrap()
    .remove(0)
}
fn history(n: usize) -> History {
    let f = fixture();
    let pins = f["publishers"]
        .as_array()
        .unwrap()
        .iter()
        .map(key)
        .collect::<Vec<_>>();
    let mut h = History::new(&pins, 800, 1300).unwrap();
    for i in 0..n {
        h.apply(&list(&f["lists"][i], i), 900).unwrap();
    }
    h
}
fn policy() -> Policy {
    Policy {
        network: 1,
        revision: [7; 32],
        list_threshold: 2,
        quorum_floor: 3,
        max_clock_error: 2,
        amendments: ReviewedAmendments::ObjectSha256(
            bytes(&fixture()["rule_pin"]).try_into().unwrap(),
        ),
    }
}
fn anchor(x: &Value) -> Checkpoint {
    Checkpoint {
        network: 1,
        sequence: 41,
        hash: x["hash"].as_str().unwrap().parse().unwrap(),
        provenance: [8; 32],
    }
}
fn start(x: &Value, p: Policy, h: History) -> Observer {
    Observer::bootstrap(p, anchor(x), header(x), h).unwrap()
}
fn observer() -> Observer {
    start(&fixture()["parent"], policy(), history(3))
}
fn clock(now: u32) -> Clock {
    Clock {
        now,
        uncertainty: 0,
        complete_through: now,
    }
}
fn vote(x: &Value) -> Validation {
    Validation::verify(&bytes(x)).unwrap()
}
fn votes(x: &Value, indices: &[usize]) -> Vec<Validation> {
    indices.iter().map(|&i| vote(&x["votes"][i])).collect()
}
fn attempt(
    o: &mut Observer,
    child: &Value,
    proof: &Value,
    c: Clock,
    vs: &[Validation],
) -> Result<Quorum, Error> {
    attempt_dated(o, child, proof, c, vs, |_| c.now)
}

fn attempt_dated(
    o: &mut Observer,
    child: &Value,
    proof: &Value,
    c: Clock,
    vs: &[Validation],
    seen: impl Fn(&Validation) -> u32,
) -> Result<Quorum, Error> {
    let path = |name: &str| {
        proof[name]
            .as_array()
            .unwrap()
            .iter()
            .map(bytes)
            .collect::<Vec<_>>()
    };
    let n = path("negative");
    let a = path("amendments");
    let obs = vs
        .iter()
        .map(|v| Observation {
            validation: v,
            seen: seen(v),
        })
        .collect::<Vec<_>>();
    o.advance(
        header(child),
        ParentProofs {
            negative_unl: &n.iter().map(Vec::as_slice).collect::<Vec<_>>(),
            amendments: &a.iter().map(Vec::as_slice).collect::<Vec<_>>(),
        },
        c,
        &obs,
    )
}
fn submit(o: &mut Observer, vs: &[Validation], now: u32) -> Result<Quorum, Error> {
    let f = fixture();
    attempt(o, &f["child"], &f["parent"]["proof"], clock(now), vs)
}
#[test]
fn pinned_reference_all_sizes() {
    // SHA-256 over big-endian u16s from tools/check_quorum.py.
    assert_eq!(required_votes(25, 18), Ok(16));
    let mut digest = Sha256::new();
    for n in 1..=2048 {
        for e in 0..=n {
            digest.update(
                u16::try_from(required_votes(n, e).unwrap())
                    .unwrap()
                    .to_be_bytes(),
            );
        }
    }
    assert_eq!(
        digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        "b6f3cc6332552b7395c87eccbd8496145eebc61f894923e2c48c8201246cb1cf"
    );
    for (n, e) in [(0, 0), (2, 3), (2049, 2), (usize::MAX, 0)] {
        assert!(required_votes(n, e).is_err());
    }
}
#[test]
fn bootstrap_binds_network_provenance_and_parent() {
    let f = fixture();
    let a = anchor(&f["parent"]);
    let h = history(3);
    let boot = |p, a| Observer::bootstrap(p, a, header(&f["parent"]), h.clone());
    for bad in [
        Checkpoint { network: 2, ..a },
        Checkpoint { sequence: 42, ..a },
        Checkpoint {
            provenance: [0; 32],
            ..a
        },
        anchor(&f["unknown"]),
    ] {
        assert!(boot(policy(), bad).is_err());
    }
    for bad in [
        Policy {
            quorum_floor: 0,
            ..policy()
        },
        Policy {
            list_threshold: 4,
            ..policy()
        },
        Policy {
            list_threshold: 0,
            ..policy()
        },
        Policy {
            revision: [0; 32],
            ..policy()
        },
    ] {
        assert!(boot(bad, a).is_err());
    }
}
#[test]
fn partition_gap_repair_and_parent_activation() {
    let f = fixture();
    let c = &f["child"];
    let g = &f["grand"];
    let mut o = observer();
    assert_eq!(
        attempt(
            &mut o,
            g,
            &f["next_proof"],
            clock(1010),
            &votes(g, &[0, 1, 2, 3, 4])
        )
        .unwrap_err(),
        Error::Sequence
    );
    let mut batch = votes(c, &[0, 1, 1, 2, 3, 6]);
    batch.push(vote(&f["partial"]));
    assert_eq!(
        submit(&mut o, &batch, 1000).unwrap_err(),
        Error::Insufficient {
            counted: 3,
            required: 4
        }
    );
    assert_eq!(o.tip().0, 41);
    assert_eq!(
        submit(&mut o, &votes(c, &[4]), 1000).unwrap_err(),
        Error::Insufficient {
            counted: 1,
            required: 4
        }
    );
    batch.push(vote(&c["votes"][4]));
    let q = submit(&mut o, &batch, 1000).unwrap();
    assert_eq!(q.checkpoint(), anchor(&f["parent"]));
    assert_eq!(q.policy(), policy());
    assert_eq!((q.trusted(), q.enabled(), q.required()), (6, 5, 4));
    assert_eq!(q.voters().len(), 4);
    for i in 1..=4 {
        assert!(q.voters().contains(&key(&f["masters"][i])));
    }
    assert_eq!((q.sequence(), q.hash()), o.tip());
    assert_eq!(q.hash().to_string(), c["hash"]);
    assert_eq!(submit(&mut o, &batch, 1000).unwrap_err(), Error::Sequence);
    let q = attempt(
        &mut o,
        g,
        &f["next_proof"],
        clock(1010),
        &votes(g, &[0, 1, 2, 3, 4]),
    )
    .unwrap();
    assert_eq!((q.trusted(), q.enabled(), q.required()), (6, 6, 5));
    assert_eq!(o.tip(), (43, g["hash"].as_str().unwrap().parse().unwrap()));
}
#[test]
fn exact_links_and_authenticated_state_only() {
    let f = fixture();
    let p = &f["parent"]["proof"];
    let vs = votes(&f["child"], &[1, 2, 3, 4, 5]);
    let mut o = observer();
    for i in [12, 108] {
        let mut c = f["child"].clone();
        let mut b = bytes(&c["header"]);
        b[i] ^= 1;
        c["header"] = Value::String(b.iter().map(|v| format!("{v:02x}")).collect());
        assert_eq!(
            attempt(&mut o, &c, p, clock(1000), &vs).unwrap_err(),
            Error::Parent
        );
    }
    for field in ["negative", "amendments"] {
        for variant in 0..7 {
            let mut bad = p.clone();
            let path = bad[field].as_array_mut().unwrap();
            match variant {
                0 => path.clear(),
                1 => {
                    path.remove(0);
                }
                2 => path.reverse(),
                3 => path.push(path[0].clone()),
                4 => path[0] = Value::String("00".repeat(65570)),
                5 => path.resize(66, Value::String("00".into())),
                _ => {
                    let s = path[0].as_str().unwrap();
                    path[0] = Value::String(format!("FF{}", &s[2..]));
                }
            }
            assert!(attempt(&mut o, &f["child"], &bad, clock(1000), &vs).is_err());
            assert_eq!(o.tip().0, 41);
        }
    }
    assert!(attempt(&mut o, &f["child"], &f["next_proof"], clock(1000), &vs).is_err());
    submit(&mut o, &vs, 1000).unwrap();
}
#[test]
fn exclusion_rules_and_malformed_committed_objects() {
    let f = fixture();
    let h = history(3);
    for (name, err) in [
        ("duplicate", Error::NegativeUnl),
        ("unknown", Error::Rules),
        (
            "divergent",
            Error::Insufficient {
                counted: 0,
                required: 5,
            },
        ),
    ] {
        let mut o = start(&f[name], policy(), h.clone());
        let mut c = f["child"].clone();
        let mut b = bytes(&c["header"]);
        b[12..44].copy_from_slice(&bytes(&f[name]["hash"]));
        c["header"] = Value::String(b.iter().map(|v| format!("{v:02x}")).collect());
        assert_eq!(
            attempt(&mut o, &c, &f[name]["proof"], clock(1000), &[]).unwrap_err(),
            err
        );
    }
    let mut o = start(
        &f["parent"],
        Policy {
            amendments: ReviewedAmendments::Absent,
            ..policy()
        },
        h,
    );
    assert_eq!(submit(&mut o, &[], 1000).unwrap_err(), Error::Rules);
}
#[test]
fn missing_publisher_expiry_and_floor_never_reduce_quorum() {
    let f = fixture();
    let vs = votes(&f["child"], &[1, 2, 3, 4, 5]);
    let mut o = start(&f["parent"], policy(), history(2));
    assert_eq!(submit(&mut o, &vs, 1000).unwrap_err(), Error::Publisher);

    // With publisher 2 missing, the reference calculation would require
    // just masters 1 and 2. Isolate the availability rule from the floor.
    let mut o = start(
        &f["parent"],
        Policy {
            quorum_floor: 2,
            ..policy()
        },
        history(2),
    );
    let checkpoint = o.tip();
    assert_eq!(
        submit(&mut o, &vs[..2], 1000).unwrap_err(),
        Error::Publisher
    );
    assert_eq!(o.tip(), checkpoint);
    o.apply_list(&list(&f["lists"][2], 2), 1000).unwrap();
    assert_eq!(
        submit(&mut o, &vs[..2], 1000).unwrap_err(),
        Error::Insufficient {
            counted: 2,
            required: 4
        }
    );
    assert_eq!(o.tip(), checkpoint);
    let q = submit(&mut o, &vs[..4], 1000).unwrap();
    assert_eq!(
        (q.sequence(), q.trusted(), q.enabled(), q.required()),
        (42, 6, 5, 4)
    );

    let mut o = start(
        &f["parent"],
        Policy {
            quorum_floor: 6,
            ..policy()
        },
        history(3),
    );
    assert_eq!(
        submit(&mut o, &vs, 1000).unwrap_err(),
        Error::Insufficient {
            counted: 5,
            required: 6
        }
    );
    let mut o = observer();
    o.apply_list(&list(&f["expired"], 2), 950).unwrap();
    assert_eq!(submit(&mut o, &vs, 1001).unwrap_err(), Error::Publisher);
    assert_eq!(submit(&mut o, &vs, 1000).unwrap_err(), Error::Clock);
    let mut o = observer();
    o.apply_manifest(
        &Manifest::verify(&bytes(&f["publisher_revoke"])).unwrap(),
        950,
    )
    .unwrap();
    assert_eq!(submit(&mut o, &vs, 1000).unwrap_err(), Error::Publisher);
}
#[test]
fn removal_and_terminal_revocation_recompute_membership() {
    let f = fixture();
    let vs = votes(&f["child"], &[1, 2, 3, 4, 5]);
    for removed in [true, false] {
        let mut o = observer();
        if removed {
            o.apply_list(&list(&f["removed"], 2), 950).unwrap();
        } else {
            o.apply_manifest(&Manifest::verify(&bytes(&f["revoked"])).unwrap(), 950)
                .unwrap();
        }
        let q = submit(&mut o, &vs, 1000).unwrap();
        assert_eq!(
            (q.trusted(), q.enabled(), q.required(), q.voters().len()),
            (5, 4, 4, 4)
        );
        assert!(
            !q.voters()
                .contains(&key(&f["masters"][if removed { 3 } else { 4 }]))
        );
    }
}
#[test]
fn fork_quarantine_survives_rotation_and_retry() {
    let f = fixture();
    let c = &f["child"];
    let mut o = observer();
    let mut batch = votes(c, &[1, 2, 3]);
    batch.push(vote(&f["fork"]["votes"][4]));
    assert_eq!(
        submit(&mut o, &batch, 1000).unwrap_err(),
        Error::Insufficient {
            counted: 3,
            required: 4
        }
    );
    o.apply_manifest(&Manifest::verify(&bytes(&f["rotate"])).unwrap(), 1001)
        .unwrap();
    let mut next = votes(c, &[1, 2, 3, 5]);
    assert_eq!(
        submit(&mut o, &next, 1002).unwrap_err(),
        Error::Insufficient {
            counted: 3,
            required: 4
        }
    );
    next.push(vote(&f["rotated"]));
    next.push(vote(&f["equivocation"]));
    assert_eq!(submit(&mut o, &next, 1002).unwrap_err(), Error::Conflict);
    assert_eq!(submit(&mut o, &next[..5], 1002).unwrap_err(), Error::Halted);
    assert_eq!(o.tip().0, 41);
}
#[test]
fn uncertain_time_staleness_and_trust_gaps() {
    let f = fixture();
    let mut o = observer();
    let vs = votes(&f["child"], &[1, 2, 3, 4]);
    for c in [
        Clock {
            uncertainty: 3,
            complete_through: 1010,
            ..clock(1000)
        },
        Clock {
            uncertainty: 1,
            ..clock(1000)
        },
        clock(1300),
        Clock {
            uncertainty: 1,
            ..clock(u32::MAX)
        },
    ] {
        assert!(attempt(&mut o, &f["child"], &f["parent"]["proof"], c, &vs).is_err());
    }
    let mut o = observer();
    assert_eq!(
        submit(&mut o, &vs, 1180).unwrap_err(),
        Error::Insufficient {
            counted: 0,
            required: 4
        }
    );
    o.report_gap();
    assert_eq!(submit(&mut o, &vs, 1181).unwrap_err(), Error::Halted);
}

#[test]
fn wrong_candidate_needs_the_supported_header_and_a_complete_retry() {
    let f = fixture();
    let mut o = observer();
    let vs = votes(&f["child"], &[1, 2, 3, 4]);
    assert_eq!(
        attempt(&mut o, &f["fork"], &f["parent"]["proof"], clock(1000), &vs).unwrap_err(),
        Error::DifferentHeader(f["child"]["hash"].as_str().unwrap().parse().unwrap())
    );
    assert_eq!(o.tip().0, 41);
    assert!(matches!(
        submit(&mut o, &[], 1000),
        Err(Error::Insufficient { counted: 0, .. })
    ));
    submit(&mut o, &vs, 1000).unwrap();
    let late = Manifest::verify(&bytes(&f["revoked"])).unwrap();
    assert_eq!(o.apply_manifest(&late, 1000), Err(Error::Clock));
    assert_eq!(o.apply_manifest(&late, 1001), Err(Error::Halted));
}

#[test]
fn conflicting_hash_across_attempts_and_rotation_alone_halts() {
    let f = fixture();
    let mut o = observer();
    assert!(matches!(
        submit(&mut o, &votes(&f["child"], &[1]), 1000),
        Err(Error::Insufficient { counted: 1, .. })
    ));
    o.apply_manifest(&Manifest::verify(&bytes(&f["rotate"])).unwrap(), 1001)
        .unwrap();
    assert_eq!(
        submit(&mut o, &[vote(&f["equivocation"])], 1002).unwrap_err(),
        Error::Conflict
    );
    assert_eq!(o.tip().0, 41);
}

#[test]
fn limits_and_eligibility_at_signing_time() {
    let f = fixture();
    let mut o = observer();
    let vs = votes(&f["child"], &[1, 2, 3, 4, 5]);
    let obs = Observation {
        validation: &vs[0],
        seen: 1000,
    };
    assert_eq!(
        o.advance(
            header(&f["child"]),
            ParentProofs {
                negative_unl: &[],
                amendments: &[]
            },
            clock(1000),
            &vec![obs; 4097]
        )
        .unwrap_err(),
        Error::Limit
    );
    o.apply_list(&list(&f["removed"], 2), 1001).unwrap();
    // The remaining third-publisher members require its new listing. Only
    // masters 1 and 2 have two current listings dating back to signing.
    assert_eq!(
        submit(&mut o, &vs, 1002).unwrap_err(),
        Error::Insufficient {
            counted: 2,
            required: 4
        }
    );
    let mut o = observer();
    let c = Clock {
        now: 1179,
        uncertainty: 1,
        complete_through: 1180,
    };
    assert_eq!(
        attempt(&mut o, &f["child"], &f["parent"]["proof"], c, &vs).unwrap_err(),
        Error::Insufficient {
            counted: 0,
            required: 4
        }
    );
}

#[test]
fn missing_parent_witness_cannot_erase_a_conflicting_vote() {
    let f = fixture();
    let mut o = observer();
    let mut proof = f["parent"]["proof"].clone();
    proof["negative"] = serde_json::json!([]);
    let first = votes(&f["fork"], &[1]);
    assert_eq!(
        attempt(&mut o, &f["child"], &proof, clock(1000), &first).unwrap_err(),
        Error::MissingProof
    );
    let enough = votes(&f["child"], &[1, 2, 3, 4]);
    assert_eq!(submit(&mut o, &enough, 1000).unwrap_err(), Error::Conflict);
    assert_eq!(o.tip().0, 41);
    assert_eq!(submit(&mut o, &enough, 1000).unwrap_err(), Error::Halted);

    // Until the path arrives, a disabled master's status is unknown.
    let mut o = observer();
    let disabled = votes(&f["fork"], &[0]);
    assert_eq!(
        attempt(&mut o, &f["child"], &proof, clock(1000), &disabled).unwrap_err(),
        Error::MissingProof
    );
    let with_disabled = votes(&f["child"], &[0, 1, 2, 3, 4]);
    assert_eq!(
        submit(&mut o, &with_disabled, 1000).unwrap().voters().len(),
        4
    );
}

#[test]
fn delayed_batch_preserves_pre_rotation_conflict_but_never_old_support() {
    let f = fixture();
    let mut h = history(3);
    h.apply_manifest(&Manifest::verify(&bytes(&f["rotate"])).unwrap(), 1001)
        .unwrap();
    let mut vs = votes(&f["child"], &[1, 2, 3, 4, 5]);
    let mut o = start(&f["parent"], policy(), h.clone());
    let result = attempt_dated(
        &mut o,
        &f["child"],
        &f["parent"]["proof"],
        clock(1002),
        &vs[..4],
        |_| 1000,
    );
    assert_eq!(
        result.unwrap_err(),
        Error::Insufficient {
            counted: 3,
            required: 4
        }
    );

    vs.push(vote(&f["equivocation"]));
    for reverse in [false, true] {
        let mut o = start(&f["parent"], policy(), h.clone());
        if reverse {
            vs.reverse();
        }
        let result = attempt_dated(
            &mut o,
            &f["child"],
            &f["parent"]["proof"],
            clock(1002),
            &vs,
            Validation::signing_time,
        );
        assert_eq!(result.unwrap_err(), Error::Conflict);
        assert_eq!(o.tip().0, 41);
    }
    // Receipt after retirement cannot establish the old delegate's eligibility.
    let mut o = start(&f["parent"], policy(), h);
    assert_eq!(submit(&mut o, &vs, 1002).unwrap().voters().len(), 4);
}

#[test]
fn exact_list_replay_after_rotation_keeps_the_current_delegate() {
    let f = fixture();
    let mut o = observer();
    o.apply_manifest(&Manifest::verify(&bytes(&f["rotate"])).unwrap(), 1001)
        .unwrap();
    o.apply_list(&list(&f["lists"][0], 0), 1002).unwrap();
    let mut vs = votes(&f["child"], &[1, 2, 3, 4]);
    assert_eq!(
        submit(&mut o, &vs, 1002).unwrap_err(),
        Error::Insufficient {
            counted: 3,
            required: 4
        }
    );
    vs.push(vote(&f["rotated"]));
    assert_eq!(submit(&mut o, &vs, 1002).unwrap().voters().len(), 4);
}

#[test]
fn impossible_clock_does_not_poison_a_valid_retry() {
    let f = fixture();
    let vs = votes(&f["child"], &[1, 2, 3, 4]);
    for bad in [
        clock(1300),
        Clock {
            complete_through: 1300,
            ..clock(1000)
        },
    ] {
        let mut o = observer();
        assert_eq!(
            attempt(&mut o, &f["child"], &f["parent"]["proof"], bad, &vs).unwrap_err(),
            Error::Clock
        );
        assert_eq!(submit(&mut o, &vs, 1000).unwrap().sequence(), 42);
    }
}

#[test]
fn renewed_lists_only_restore_historical_conflict_evidence() {
    let f = fixture();
    let mut h = history(3);
    h.apply(&list(&f["removed"], 2), 1001).unwrap();
    let mut o = start(&f["parent"], policy(), h.clone());
    // Master 3 was eligible under the old list and is no longer eligible.
    let mut batch = votes(&f["child"], &[1, 2, 3, 4, 5]);
    let check = |o: &mut Observer, vs: &[Validation]| {
        attempt_dated(
            o,
            &f["child"],
            &f["parent"]["proof"],
            clock(1002),
            vs,
            |_| 1000,
        )
    };
    assert_eq!(
        check(&mut o, &batch).unwrap_err(),
        Error::Insufficient {
            counted: 2,
            required: 4
        }
    );
    batch.push(vote(&f["fork"]["votes"][3]));
    let mut delayed = start(&f["parent"], policy(), h.clone());
    assert_eq!(check(&mut delayed, &batch).unwrap_err(), Error::Conflict);

    // Master 6 was never listed by the required number of publishers.
    let mut o = start(&f["parent"], policy(), h);
    let mut noise = votes(&f["child"], &[6]);
    noise.push(vote(&f["fork"]["votes"][6]));
    assert_eq!(
        check(&mut o, &noise).unwrap_err(),
        Error::Insufficient {
            counted: 0,
            required: 4
        }
    );
}

#[test]
fn bootstrap_rejects_already_conflicted_history() {
    let f = fixture();
    let mut h = history(3);
    h.apply(&list(&f["removed"], 2), 950).unwrap();
    assert_eq!(
        h.apply(&list(&f["expired"], 2), 960),
        Err(xrplite::evidence::Error::Conflict)
    );
    let p = &f["parent"];
    assert!(matches!(
        Observer::bootstrap(policy(), anchor(p), header(p), h),
        Err(Error::History(xrplite::evidence::Error::Conflict))
    ));
}
