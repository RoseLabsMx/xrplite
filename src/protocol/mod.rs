//! Structural binary codec for the pinned field registry. Values are borrowed,
//! exact wire scalars. Parsing does not imply transaction or rule validity.
mod catalog;
use crate::transaction::{MAX_VL, vl_prefix};
pub use catalog::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Truncated,
    Limit,
    Unknown,
    Order,
    Encoding,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XRPL binary field error ({self:?})")
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
pub struct Field<'a> {
    tag: (u8, u8),
    name: &'static str,
    value: &'a [u8],
    children: Vec<Field<'a>>,
}
impl<'a> Field<'a> {
    pub fn tag(&self) -> (u8, u8) {
        self.tag
    }
    pub fn name(&self) -> &'static str {
        self.name
    }
    /// Scalar without its variable-length prefix, or exact container contents
    /// including its terminator.
    pub fn value(&self) -> &'a [u8] {
        self.value
    }
    pub fn children(&self) -> &[Self] {
        &self.children
    }
    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        let (t, n) = self.tag;
        let short = |x| if x < 16 { x } else { 0 };
        out.push(short(t) << 4 | short(n));
        for x in [t, n] {
            if x >= 16 {
                out.push(x);
            }
        }
        if matches!(t, 14 | 15) {
            for f in &self.children {
                f.write(out)?;
            }
            out.push((t << 4) | 1);
        } else {
            if matches!(t, 7 | 8 | 19) {
                let (prefix, n) = vl_prefix(self.value.len()).ok_or(Error::Limit)?;
                out.extend_from_slice(&prefix[..n]);
            }
            out.extend_from_slice(self.value);
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct Object<'a>(Vec<Field<'a>>);
impl<'a> Object<'a> {
    pub fn decode(raw: &'a [u8]) -> Result<Self> {
        if raw.is_empty() || raw.len() > MAX_VL {
            return Err(Error::Limit);
        }
        Ok(Self(Reader { raw, left: 32768 }.fields(0, 0)?))
    }
    pub fn fields(&self) -> &[Field<'a>] {
        &self.0
    }
    pub fn get(&self, name: &str) -> Option<&Field<'a>> {
        self.0.iter().find(|f| f.name == name)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for f in &self.0 {
            f.write(&mut out)?;
        }
        Ok(out)
    }
}
struct Reader<'a> {
    raw: &'a [u8],
    left: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.raw.split_off(..n).ok_or(Error::Truncated)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn ext(&mut self, n: u8) -> Result<u8> {
        if n != 0 {
            return Ok(n);
        }
        let x = self.byte()?;
        if x < 16 {
            return Err(Error::Encoding);
        }
        Ok(x)
    }
    fn variable(&mut self) -> Result<&'a [u8]> {
        let n = match usize::from(self.byte()?) {
            x @ 0..=192 => x,
            x @ 193..=240 => 193 + (x - 193) * 256 + usize::from(self.byte()?),
            x @ 241..=254 => {
                12481
                    + (x - 241) * 65536
                    + usize::from(self.byte()?) * 256
                    + usize::from(self.byte()?)
            }
            _ => return Err(Error::Encoding),
        };
        if n > MAX_VL {
            return Err(Error::Limit);
        }
        self.take(n)
    }
    fn issue(&mut self) -> Result<()> {
        if self.take(20)? != [0; 20] {
            let issuer = self.take(20)?;
            if issuer[..19] == [0; 19] && issuer[19] == 1 {
                self.take(4)?;
            }
        }
        Ok(())
    }
    fn scalar(&mut self, t: u8) -> Result<&'a [u8]> {
        let start = self.raw;
        let len = match t {
            1 => 2,
            2 | 10 => 4,
            3 | 11 => 8,
            4 => 16,
            5 => 32,
            9 | 20 => 12,
            16 => 1,
            17 | 26 => 20,
            21 => 24,
            22 => 48,
            23 => 64,
            6 => match self.raw.first().ok_or(Error::Truncated)? {
                128..=255 => 48,
                32..=63 | 96..=127 => 33,
                _ => 8,
            },
            7 | 8 | 19 => {
                let value = self.variable()?;
                if t == 8 && !matches!(value.len(), 0 | 20) || t == 19 && value.len() % 32 != 0 {
                    return Err(Error::Encoding);
                }
                return Ok(value);
            }
            18 => {
                let mut step = false;
                loop {
                    let mode = self.byte()?;
                    match mode {
                        0 | 255 if !step => return Err(Error::Encoding),
                        0 => break,
                        255 => step = false,
                        _ if mode & !0x71 != 0 || mode & 0x50 == 0x50 => {
                            return Err(Error::Encoding);
                        }
                        _ => {
                            self.take(
                                20 * (mode & 0x31).count_ones() as usize
                                    + if mode & 64 != 0 { 24 } else { 0 },
                            )?;
                            step = true;
                        }
                    }
                }
                0
            }
            24 => {
                self.issue()?;
                0
            }
            25 => {
                for _ in 0..2 {
                    if self.variable()?.len() != 20 {
                        return Err(Error::Encoding);
                    }
                    self.issue()?;
                }
                0
            }
            _ => return Err(Error::Unknown),
        };
        self.take(len)?;
        Ok(&start[..start.len() - self.raw.len()])
    }
    fn fields(&mut self, container: u8, depth: u8) -> Result<Vec<Field<'a>>> {
        if depth > 16 {
            return Err(Error::Limit);
        }
        let mut out = Vec::new();
        let mut last = (0, 0);
        while !self.raw.is_empty() || container != 0 {
            self.left = self.left.checked_sub(1).ok_or(Error::Limit)?;
            let b = self.byte()?;
            let tag = (self.ext(b >> 4)?, self.ext(b & 15)?);
            if matches!(tag, (14 | 15, 1)) {
                if tag.0 != container {
                    return Err(Error::Encoding);
                }
                break;
            }
            if (container == 15 && tag.0 != 14) || (container != 15 && tag <= last) {
                return Err(Error::Order);
            }
            last = tag;
            let name = field_name(tag).ok_or(Error::Unknown)?;
            let start = self.raw;
            let (value, children) = if matches!(tag.0, 14 | 15) {
                let children = self.fields(tag.0, depth + 1)?;
                (&start[..start.len() - self.raw.len()], children)
            } else {
                (self.scalar(tag.0)?, vec![])
            };
            out.push(Field {
                tag,
                name,
                value,
                children,
            });
        }
        Ok(out)
    }
}

fn code(field: Option<&Field<'_>>) -> Result<u16> {
    Ok(u16::from_be_bytes(
        field
            .ok_or(Error::Encoding)?
            .value
            .try_into()
            .map_err(|_| Error::Encoding)?,
    ))
}
impl Object<'_> {
    fn check_format(&self, common: &[(&str, bool)], specific: &[(&str, bool)]) -> Result<()> {
        let all = common.iter().chain(specific);
        if all
            .clone()
            .any(|(n, required)| *required && self.get(n).is_none())
            || self
                .0
                .iter()
                .any(|f| !all.clone().any(|(n, _)| *n == f.name))
        {
            return Err(Error::Encoding);
        }
        Ok(())
    }
    pub fn transaction_type(&self) -> Result<&'static str> {
        let id = code(self.get("TransactionType"))?;
        self.check_format(
            TRANSACTION_COMMON,
            transaction_format(id).ok_or(Error::Unknown)?,
        )?;
        transaction_name(id).ok_or(Error::Unknown)
    }
    pub fn entry_type(&self) -> Result<&'static str> {
        let id = code(self.get("LedgerEntryType"))?;
        self.check_format(ENTRY_COMMON, entry_format(id).ok_or(Error::Unknown)?)?;
        entry_name(id).ok_or(Error::Unknown)
    }
    /// Extract a closed outcome without inferring execution or delivered funds.
    pub fn outcome(&self) -> Result<(u32, &'static str)> {
        let index = self.get("TransactionIndex").ok_or(Error::Encoding)?.value;
        let result = self.get("TransactionResult").ok_or(Error::Encoding)?.value;
        let affected = self.get("AffectedNodes").ok_or(Error::Encoding)?;
        for node in &affected.children {
            if !matches!(node.name, "CreatedNode" | "ModifiedNode" | "DeletedNode")
                || !node.children.iter().any(|f| f.name == "LedgerIndex")
            {
                return Err(Error::Encoding);
            }
            let id = code(node.children.iter().find(|f| f.name == "LedgerEntryType"))?;
            entry_name(id).ok_or(Error::Unknown)?;
        }
        Ok((
            u32::from_be_bytes(index.try_into().map_err(|_| Error::Encoding)?),
            result_name(result[0]).ok_or(Error::Unknown)?,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Retired,
    Supported,
    Unsupported,
}

/// The hash of the exact case-sensitive protocol feature name.
pub fn amendment_id(name: &str) -> [u8; 32] {
    use sha2::{Digest, Sha512};
    let mut id = [0; 32];
    id.copy_from_slice(&Sha512::digest(name.as_bytes())[..32]);
    id
}

/// A structural review against one supplied parent, never a global rule set.
#[derive(Debug)]
pub struct Rules(std::collections::BTreeSet<&'static str>, MajorityRisk);

/// Advisory summary only. Timestamps are XRPL seconds from the parent entry.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct MajorityRisk {
    pub unreviewed: usize,
    pub earliest: Option<(u32, [u8; 32])>,
    pub malformed: bool,
}

fn majority(item: &Field<'_>) -> Option<(u32, [u8; 32])> {
    if item.name() != "Majority" {
        return None;
    }
    let value = |key: &str| {
        item.children()
            .iter()
            .find(|f| f.name() == key)
            .map(Field::value)
    };
    Some((
        u32::from_be_bytes(value("CloseTime")?.try_into().ok()?),
        value("Amendment")?.try_into().ok()?,
    ))
}

impl Rules {
    pub fn from_entry(raw: &[u8]) -> Result<Self> {
        let object = Object::decode(raw)?;
        if object.entry_type()? != "Amendments" {
            return Err(Error::Encoding);
        }
        let mut enabled = std::collections::BTreeSet::new();
        let mut risk = MajorityRisk::default();
        if object.get("Amendments").is_some() || object.get("Majorities").is_some() {
            let known: std::collections::BTreeMap<_, _> = FEATURES
                .iter()
                .map(|&(name, status)| (amendment_id(name), (name, status)))
                .collect();
            if let Some(array) = object.get("Majorities") {
                for item in array.children() {
                    let Some((time, id)) = majority(item) else {
                        risk.malformed = true;
                        continue;
                    };
                    if known
                        .get(&id)
                        .is_none_or(|(_, s)| *s == Status::Unsupported)
                    {
                        risk.unreviewed += 1;
                        if risk.earliest.is_none_or(|old| (time, id) < old) {
                            risk.earliest = Some((time, id));
                        }
                    }
                }
            }
            if let Some(ids) = object.get("Amendments") {
                if ids.value.len() / 32 > FEATURES.len() {
                    return Err(Error::Limit);
                }
                for id in ids.value.as_chunks::<32>().0 {
                    let &(name, status) = known.get(id).ok_or(Error::Unknown)?;
                    if status == Status::Unsupported || !enabled.insert(name) {
                        return Err(Error::Encoding);
                    }
                }
            }
        }
        Ok(Self(enabled, risk))
    }
    pub fn majority_risk(&self) -> MajorityRisk {
        self.1
    }
    /// Activated amendments persist. Majority changes have no effect on this set.
    pub fn retains(&self, earlier: &Self) -> bool {
        self.0.is_superset(&earlier.0)
    }

    /// Check only the feature explicitly attached to the transaction format.
    /// No inference about preflight, field rules or successful execution.
    pub fn check_gate(&self, id: u16) -> Result<()> {
        transaction_name(id).ok_or(Error::Unknown)?;
        if transaction_gate(id).is_some_and(|name| !self.0.contains(name)) {
            return Err(Error::Encoding);
        }
        Ok(())
    }
}

/// A concise transaction locator. This is never a proof of membership.
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub struct Ctid {
    pub sequence: u32,
    pub index: u32,
    pub network: u32,
}
impl Ctid {
    pub fn parse(s: &str) -> Result<Self> {
        if s.len() != 16
            || !s.starts_with('C')
            || !s
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
        {
            return Err(Error::Encoding);
        }
        let n = u64::from_str_radix(s, 16).map_err(|_| Error::Encoding)?;
        Ok(Self {
            sequence: ((n >> 32) as u32) & 0x0fff_ffff,
            index: (n >> 16) as u16 as u32,
            network: n as u16 as u32,
        })
    }
    pub fn for_pair(sequence: u32, network: u32, tx: &[u8], meta: &[u8]) -> Result<Self> {
        let fields = Object::decode(tx)?;
        if let Some(n) = fields.get("NetworkID")
            && n.value() != network.to_be_bytes()
        {
            return Err(Error::Encoding);
        }
        let meta = Object::decode(meta)?;
        let field = meta.get("TransactionIndex").ok_or(Error::Encoding)?;
        let index = u32::from_be_bytes(field.value.try_into().map_err(|_| Error::Encoding)?);
        if sequence > 0x0fff_ffff || network > 65535 || index > 65535 {
            return Err(Error::Limit);
        }
        Ok(Self {
            sequence,
            index,
            network,
        })
    }
    pub fn encode(self) -> Result<String> {
        if self.sequence > 0x0fff_ffff || self.network > 65535 || self.index > 65535 {
            return Err(Error::Limit);
        }
        Ok(format!(
            "C{:07X}{:04X}{:04X}",
            self.sequence, self.index, self.network
        ))
    }
}

#[test]
fn majority_is_advisory_only() {
    let mut raw = vec![
        0x11, 0, 102, 0x22, 0, 0, 0, 0, 0xf0, 16, 0xe0, 18, 0x27, 0, 0, 0, 42, 0x50, 19,
    ];
    raw.extend([0xab; 32]);
    raw.extend([0xe1, 0xf1]);
    let rules = Rules::from_entry(&raw).unwrap();
    assert_eq!(rules.majority_risk().earliest, Some((42, [0xab; 32])));
    let supported = Rules::from_entry(&raw[..8]).unwrap();
    assert!(rules.retains(&supported) && supported.retains(&rules));
    raw[19..51].copy_from_slice(&amendment_id("SmartEscrow"));
    assert_eq!(
        Rules::from_entry(&raw).unwrap().majority_risk().unreviewed,
        1
    );
    raw[19..51].copy_from_slice(&amendment_id("fixAmendmentMajorityCalc"));
    assert_eq!(
        Rules::from_entry(&raw).unwrap().majority_risk().unreviewed,
        0
    );
    raw.extend([0x03, 19, 32]);
    raw.extend([0xab; 32]);
    assert!(Rules::from_entry(&raw).is_err());
}
