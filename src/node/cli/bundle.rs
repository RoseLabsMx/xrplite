//! Offline only. A matching child from the caller is not a trust anchor.
use crate::*;
use xrplite::{RawLedgerHeader as Header, body::Body};

const MULTI: usize = 8 << 20;
const MAX_PAYLOAD: usize = Header::LEN + Body::MAX_BYTES;
const SINGLE: usize = 20 + 36 + MAX_PAYLOAD;

fn take<'a>(raw: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    raw.split_off(..len).ok_or("truncated bundle".into())
}
fn number(raw: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(take(raw, 4)?.try_into()?))
}

fn verify(mut raw: &[u8], mut child: Header) -> Result<u32> {
    let size = raw.len();
    require(
        take(&mut raw, 4)? == b"XLHB" && number(&mut raw)? == 1 && number(&mut raw)? == 0,
        "bundle format or network",
    )?;
    let high = number(&mut raw)?;
    let count = number(&mut raw)?;
    require(
        (1..=32).contains(&count)
            && count <= high
            && high.checked_add(1) == Some(child.sequence())
            && size <= if count == 1 { SINGLE } else { MULTI },
        "invalid bundle range or size",
    )?;
    for _ in 0..count {
        let length = number(&mut raw)? as usize;
        require(
            (Header::LEN + 4..=MAX_PAYLOAD).contains(&length),
            "bundle frame length",
        )?;
        let expected = take(&mut raw, 32)?;
        let payload = take(&mut raw, length)?;
        require(
            sha2::Sha256::digest(payload)[..] == *expected,
            "bundle checksum",
        )?;
        let (header, body) = payload.split_at(Header::LEN);
        let parent = Header::try_from(header)?;
        child.check_parent_body(&parent, &Body::decode(body)?)?;
        child = parent;
    }
    require(raw.is_empty(), "bundle trailer")?;
    Ok(count)
}

pub fn check(child: &Path, bundle: &Path) -> Result<()> {
    let child = Header::try_from(input::read(child, Header::LEN as u64)?.as_slice())?;
    let raw = input::read(bundle, SINGLE as u64)?;
    let count = verify(&raw, child)?;
    println!("Unanchored comparison matched {count} predecessor bodies");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(high: u32, frames: &[Vec<u8>]) -> Vec<u8> {
        let mut raw = b"XLHB".to_vec();
        for word in [1, 0, high, frames.len() as u32] {
            raw.extend(word.to_be_bytes());
        }
        for f in frames {
            raw.extend((f.len() as u32).to_be_bytes());
            raw.extend(sha2::Sha256::digest(f));
            raw.extend(f);
        }
        raw
    }

    fn child(parent: &Header) -> Header {
        let mut raw = [0; 118];
        raw[..4].copy_from_slice(&(parent.sequence() + 1).to_be_bytes());
        raw[12..44].copy_from_slice(parent.hash().as_bytes());
        raw[108..112].copy_from_slice(&parent.close_time().to_be_bytes());
        raw[112..116].copy_from_slice(&(parent.close_time() + 1).to_be_bytes());
        Header::try_from(raw.as_slice()).unwrap()
    }

    #[test]
    fn independent_public_vector() {
        let mut lines = include_str!("../../../tests/fixtures/109037289.txt").lines();
        let header =
            input::decode(lines.next().unwrap().split_whitespace().next().unwrap()).unwrap();
        let parent = Header::try_from(header.as_slice()).unwrap();
        let data = lines
            .map(|line| {
                let mut row = line.split_whitespace();
                (
                    input::decode(row.next().unwrap()).unwrap(),
                    input::decode(row.next().unwrap()).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let pairs = data
            .iter()
            .map(|(t, m)| (t.as_slice(), m.as_slice()))
            .collect::<Vec<_>>();
        let mut payload = header;
        payload.extend(Body::encode(&parent, &pairs).unwrap().bytes());
        let raw = bundle(parent.sequence(), &[payload.clone()]);
        assert_eq!(
            hex(&sha2::Sha256::digest(&raw)),
            "FEA5140414CA9426E43ED6DAB904A195D22E8B4B7D192A4542EC5B20E60D4F12"
        );
        assert_eq!(verify(&raw, child(&parent)).unwrap(), 1);
        // A checksum recomputed over altered metadata grants no authority.
        *payload.last_mut().unwrap() ^= 1;
        assert!(verify(&bundle(parent.sequence(), &[payload]), child(&parent)).is_err());
    }

    #[test]
    fn reject_invalid_ranges_links_and_frames() {
        let low = child(&Header::try_from([0; 118].as_slice()).unwrap());
        let high = child(&low);
        let frame = |h: &Header| [h.wire_bytes().as_slice(), &[0; 4]].concat();
        let raw = bundle(2, &[frame(&high), frame(&low)]);
        assert_eq!(verify(&raw, child(&high)).unwrap(), 2);
        for i in 0..raw.len() {
            assert!(verify(&raw[..i], child(&high)).is_err());
        }
        for i in [0, 7, 11, 15, 19, 20, 24, 56, raw.len() - 1] {
            let mut bad = raw.clone();
            bad[i] ^= 1;
            assert!(verify(&bad, child(&high)).is_err());
        }
        for bad in [
            bundle(2, &[]),
            bundle(2, &[frame(&low), frame(&high)]),
            bundle(2, &[frame(&high), frame(&high)]),
            [raw.as_slice(), &[1]].concat(),
        ] {
            assert!(verify(&bad, child(&high)).is_err());
        }
    }
}
