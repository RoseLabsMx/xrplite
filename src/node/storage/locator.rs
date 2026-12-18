//! One compact search table per body segment. The journal is the durable
//! source of the eight-byte prefixes. Callers always compare the full ID.
use crate::*;
use std::{collections::BTreeMap, ops::RangeInclusive};
pub const LIMIT: usize = 167_772_160;
#[derive(Default)]
struct Segment {
    rows: Vec<[u8; 9]>,
    ledgers: usize,
}
#[derive(Default)]
pub struct Index(BTreeMap<u32, Segment>);
impl Index {
    pub fn insert(&mut self, n: u32, ids: Vec<[u8; 8]>) -> bool {
        let s = self.0.entry(n / 256).or_default();
        s.rows.extend(ids.into_iter().map(|prefix| {
            let mut row = [0; 9];
            row[..8].copy_from_slice(&prefix);
            row[8] = n as u8;
            row
        }));
        s.ledgers += 1;
        if s.ledgers == 256 {
            s.rows.sort_unstable();
            s.rows.shrink_to_fit();
        }
        s.ledgers == 256
    }
    pub fn retire(&mut self, segment: u32) -> usize {
        self.0.remove(&segment).map_or(0, |s| s.rows.len())
    }
    pub fn find(&self, id: &[u8; 32], range: RangeInclusive<u32>) -> Result<Vec<u32>> {
        let key = &id[..8];
        let mut hits = std::collections::BTreeSet::new();
        for (&k, s) in self.0.range(range.start() / 256..=range.end() / 256) {
            let rows = if s.ledgers == 256 {
                &s.rows[s.rows.partition_point(|v| &v[..8] < key)
                    ..s.rows.partition_point(|v| &v[..8] <= key)]
            } else {
                &s.rows[..]
            };
            for row in rows {
                let n = k * 256 + u32::from(row[8]);
                if &row[..8] == key && range.contains(&n) {
                    hits.insert(n);
                    require(hits.len() <= 16, "tooBusy")?;
                }
            }
        }
        Ok(hits.into_iter().collect())
    }
}
#[test]
fn reverse_fill_and_collisions() {
    let mut table = Index::default();
    for n in (256..=512).rev() {
        table.insert(n, vec![[n as u8; 8]; 2]);
    }
    assert_eq!(table.find(&[0; 32], 256..=512).unwrap(), vec![256, 512]);
    assert_eq!(table.find(&[0; 32], 257..=512).unwrap(), vec![512]);
    assert_eq!(table.retire(1), 512);
    assert_eq!(table.find(&[0; 32], 1..=512).unwrap(), vec![512]);
    for n in 513..530 {
        table.insert(n, vec![[0; 8]]);
    }
    assert!(table.find(&[0; 32], 1..=530).is_err());
}
