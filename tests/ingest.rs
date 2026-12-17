use serde_json::{Value, json};
use xrplite::TransactionError;
use xrplite::ingest::{FetchError, IngestError, MAX_RESPONSE_BYTES, Problem, check_range};

fn reply(seq: u32) -> Vec<u8> {
    include_str!("fixtures/chain.jsonl")
        .lines()
        .nth((seq - 101) as usize)
        .unwrap()
        .as_bytes()
        .to_vec()
}

fn edit(seq: u32, change: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut msg: Value = serde_json::from_slice(&reply(seq)).unwrap();
    change(&mut msg["result"]);
    serde_json::to_vec(&msg).unwrap()
}

fn reject(bytes: Vec<u8>) -> Problem {
    let mut calls = vec![];
    let error = check_range(101, 103, |seq, _| {
        calls.push(seq);
        Ok(if seq == 102 {
            bytes.clone()
        } else {
            reply(seq)
        })
    })
    .unwrap_err();
    assert_eq!(calls, [101, 102]);
    let IngestError::Gap {
        sequence: 102,
        last: 103,
        attempts: 1,
        reason,
    } = error
    else {
        panic!("{error:?}")
    };
    reason
}

#[test]
fn public_api_v2_reconstruction() {
    let mut lines = include_str!("fixtures/109037289.txt").lines();
    let (body, hash) = lines.next().unwrap().split_once(' ').unwrap();
    let txs: Vec<_> = lines
        .map(|line| {
            let mut p = line.split(' ');
            json!({
                "tx_blob": p.next().unwrap(),
                "meta_blob": p.next().unwrap(),
                "hash": p.next().unwrap()
            })
        })
        .collect();
    let msg = json!({
        "result": {
            "ledger_index": 109037289, "ledger_hash": hash, "status": "success",
            "validated": true,
            "ledger": {"closed": true, "ledger_data": body, "transactions": txs}
        },
        "warnings": [{"id": 2001, "message": "clio"}]
    });
    let result = check_range(109037289, 109037289, |_, _| {
        Ok(serde_json::to_vec(&msg).unwrap())
    })
    .unwrap();
    assert_eq!(result.transactions(), 83);
    assert_eq!(result.last_hash().to_string(), hash);
    assert!(result.to_string().starts_with("unanchored "));
    // First provider row has metadata position 50, not zero.
    let mut msg = msg;
    let mut with = |value: Value| {
        msg["result"]["ledger"]["transactions"][0]["ctid"] = value;
        serde_json::to_vec(&msg).unwrap()
    };
    let valid = with(json!("C67FC6E900320000"));
    assert!(xrplite::ingest::compare_ledger(&valid, 109037289, None).is_ok());
    assert!(xrplite::ingest::compare_body_network(&valid, 109037289, Some(1)).is_err());
    for bad in [
        json!(null),
        json!("C67FC6E900330000"),
        json!("C67FC6E800320000"),
    ] {
        assert!(xrplite::ingest::compare_ledger(&with(bad), 109037289, None).is_err());
    }
}

#[test]
fn retries_only_the_gap_and_keeps_the_previous_header() {
    let mut calls = Vec::new();
    let result = check_range(101, 103, |seq, attempt| {
        calls.push((seq, attempt));
        match (seq, attempt) {
            (101, 1) => Err(FetchError::Timeout),
            (102, 1) => Err(FetchError::Disconnected),
            (102, 2) => Ok(reply(102)[..120].to_vec()),
            (103, 1) => Ok(br#"{"result":{"status":"error","error":"lgrNotFound"}}"#.to_vec()),
            _ => Ok(reply(seq)),
        }
    })
    .unwrap();
    assert_eq!(
        calls,
        [
            (101, 1),
            (101, 2),
            (102, 1),
            (102, 2),
            (102, 3),
            (103, 1),
            (103, 2)
        ]
    );
    assert_eq!(result.retries(), 4);
    assert_eq!(result.transactions(), 1);
    assert_eq!(
        result.last_hash().to_string(),
        "68DA32B9CD307A3CF34C1195ABC143D5B485867E1B30AB50285149BEEFE78CD9"
    );
    assert!(result.to_string().contains("ledgers=3"));
}

#[test]
fn exhaustion_never_skips_or_emits_a_successful_prefix() {
    let mut calls = vec![];
    let error = check_range(101, 103, |seq, _| {
        calls.push(seq);
        if seq == 102 {
            Err(FetchError::Disconnected)
        } else {
            Ok(reply(seq))
        }
    })
    .unwrap_err();
    assert_eq!(calls, [101, 102, 102, 102]);
    assert!(matches!(
        error,
        IngestError::Gap {
            sequence: 102,
            last: 103,
            attempts: 3,
            ..
        }
    ));
    assert!(error.to_string().contains("102"));
    check_range(101, 103, |seq, _| Ok(reply(seq))).unwrap();
}

#[test]
fn checks_sequence_and_both_parent_fields_independently() {
    assert!(matches!(reject(reply(103)), Problem::Sequence { .. }));
    assert!(matches!(
        reject(edit(103, |r| r["ledger_index"] = json!(102))),
        Problem::Sequence { .. }
    ));
    // Rehashed independently after flipping byte 12 or 108 of header 102.
    for (pos, digit, hash) in [
        (
            12,
            "5F",
            "B6D360A60BC9BE6DA9CC93F2D125D9A38EAA5E96799E6EC0D43A3451B7C04F0D",
        ),
        (
            108,
            "01",
            "0EE48C1028ABE248936824067A316ABAD24591A1C82ABB168B627BE1FC3B3914",
        ),
    ] {
        let err = reject(edit(102, |r| {
            let mut body = r["ledger"]["ledger_data"].as_str().unwrap().to_owned();
            body.replace_range(pos * 2..pos * 2 + 2, digit);
            r["ledger"]["ledger_data"] = json!(body);
            r["ledger_hash"] = json!(hash);
        }));
        assert!(matches!(
            (pos, err),
            (12, Problem::ParentHash { .. }) | (108, Problem::ParentTime { .. })
        ));
    }
}

#[test]
fn checks_hash_id_complete_root_and_duplicates_even_when_provider_claims_success() {
    assert!(matches!(
        reject(edit(102, |r| {
            r["validated"] = json!(true);
            r["ledger_hash"] = json!("00".repeat(32));
        })),
        Problem::Header(_)
    ));
    assert!(matches!(
        reject(edit(102, |r| r["ledger"]["transactions"][0]["hash"] =
            json!("00".repeat(32)))),
        Problem::TransactionId { .. }
    ));
    for msg in [
        edit(102, |r| {
            r["ledger"]["transactions"][0]["meta_blob"] = json!("60")
        }),
        edit(102, |r| r["ledger"]["transactions"] = json!([])),
    ] {
        assert!(matches!(
            reject(msg),
            Problem::Transactions(TransactionError::RootMismatch { .. })
        ));
    }
    assert!(matches!(
        reject(edit(102, |r| {
            let list = r["ledger"]["transactions"].as_array_mut().unwrap();
            list.push(list[0].clone());
        })),
        Problem::Transactions(TransactionError::DuplicateId(_))
    ));
}

#[test]
fn missing_data_is_never_empty_and_ambiguous_data_is_rejected() {
    for seq in [101, 102] {
        let msg = edit(seq, |r| {
            r["ledger"].as_object_mut().unwrap().remove("transactions");
        });
        assert!(check_range(seq, seq, |_, _| Ok(msg.clone())).is_err());
    }
    let dup = String::from_utf8(reply(102))
        .unwrap()
        .replace("\"closed\":true", "\"closed\":false,\"closed\":true");
    for msg in [
        dup.into_bytes(),
        [reply(102), b"{}".to_vec()].concat(),
        edit(102, |r| r["ledger"]["closed"] = json!(false)),
        edit(102, |r| {
            r["ledger"]["transactions"][0]["meta_blob"] = Value::Null
        }),
        edit(102, |r| {
            r["ledger"]["transactions"][0]
                .as_object_mut()
                .unwrap()
                .remove("hash");
        }),
        edit(102, |r| {
            r["ledger"]["transactions"][0]["tx_blob"] = json!("f")
        }),
        edit(102, |r| {
            r["ledger"]["transactions"][0]["meta_blob"] = json!("+1")
        }),
        edit(102, |r| {
            r["ledger"]["transactions"][0]["meta_blob"] = json!("é")
        }),
        edit(102, |r| {
            r["ledger"]["ledger_data"] = json!("00".repeat(119))
        }),
        edit(102, |r| r["error"] = json!("bad")),
        edit(102, |r| {
            r["ledger"]["transactions"][0] = json!(["01", "02", "03"])
        }),
    ] {
        reject(msg);
    }
}

#[test]
fn bounds_apply_before_requests_or_decoding() {
    for (first, last) in [(0, 1), (101, 100), (1, 257), (1, u32::MAX)] {
        assert!(matches!(
            check_range(first, last, |_, _| panic!("unexpected fetch")),
            Err(IngestError::Range)
        ));
    }
    assert!(matches!(
        reject(vec![b' '; MAX_RESPONSE_BYTES + 1]),
        Problem::Fetch(FetchError::TooLarge)
    ));
    let error = check_range(u32::MAX, u32::MAX, |_, _| Ok(reply(101))).unwrap_err();
    assert!(matches!(
        error,
        IngestError::Gap {
            sequence: u32::MAX,
            ..
        }
    ));
}

#[test]
fn malformed_envelopes_and_array_limits_fail_closed() {
    reject(edit(102, |r| r["error_code"] = json!(21)));
    reject(edit(102, |r| r["type"] = json!("transaction")));
    reject(edit(102, |r| r["partial"] = json!(true)));
    let mut msg = String::from_utf8(reply(102)).unwrap();
    msg.insert_str(
        1,
        &format!(r#""warnings":{}0{},"#, "[".repeat(128), "]".repeat(128)),
    );
    reject(msg.into_bytes());
    let row = r#"{"tx_blob":"00","meta_blob":"00","hash":"00"}"#;
    let mut msg: Value = serde_json::from_slice(&reply(102)).unwrap();
    msg["result"]["ledger"]["transactions"] = json!([]);
    let msg = msg.to_string().replace(
        "[]",
        &format!("[{}{}]", format!("{row},").repeat(65_536), row),
    );
    assert!(matches!(reject(msg.into_bytes()), Problem::Malformed));
}

#[test]
fn transport_budget_is_inclusive_and_fatal_errors_are_not_retried() {
    let mut body = reply(101);
    body.resize(MAX_RESPONSE_BYTES, b' ');
    check_range(101, 101, |_, _| Ok(body.clone())).unwrap();
    for reason in [
        FetchError::Http(403),
        FetchError::Framing,
        FetchError::Transport,
    ] {
        let mut calls = 0;
        let mut err = Some(reason);
        let failure = check_range(101, 101, |_, _| {
            calls += 1;
            Err(err.take().unwrap())
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert!(matches!(failure, IngestError::Gap { attempts: 1, .. }));
    }
}

#[test]
fn contradiction_after_timeout_stops_recovery() {
    let mut requests = vec![];
    let error = check_range(101, 103, |seq, attempt| {
        requests.push(seq);
        match (seq, attempt) {
            (102, 1) => Err(FetchError::Http(503)),
            (102, 2) => Ok(edit(102, |r| r["ledger"]["transactions"] = json!([]))),
            _ => Ok(reply(seq)),
        }
    })
    .unwrap_err();
    assert_eq!(requests, [101, 102, 102]);
    assert!(matches!(
        error,
        IngestError::Gap {
            sequence: 102,
            attempts: 2,
            reason: Problem::Transactions(_),
            ..
        }
    ));
}

#[test]
fn clio_missing_ledger_retries_without_skipping() {
    let error = check_range(1, 2, |seq, _| {
        assert_eq!(seq, 1);
        Ok(include_bytes!("fixtures/missing-ledger.json").to_vec())
    })
    .unwrap_err();
    assert!(
        matches!(
            error,
            IngestError::Gap {
                sequence: 1,
                last: 2,
                attempts: 3,
                reason: Problem::Unavailable,
            }
        ),
        "{error}"
    );
}

#[test]
fn reject_null_control_fields_and_contradictory_retry_replies() {
    for field in [
        "error",
        "error_code",
        "error_message",
        "request",
        "type",
        "validated",
    ] {
        assert_eq!(
            reject(edit(102, |r| r[field] = Value::Null)),
            Problem::Malformed
        );
    }
    for extra in [
        json!({"ledger_index":103}),
        json!({"ledger":null}),
        json!({"ledger_hash":null}),
    ] {
        let mut response = json!({"result":{"status":"error","error":"notReady"}});
        response["result"]
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        reject(serde_json::to_vec(&response).unwrap());
    }
}
