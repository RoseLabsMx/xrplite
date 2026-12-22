//! Physical storage only. Guarded offsets, sizes and digests always describe
//! the original raw encoding. A segment can therefore be replaced atomically
//! without modifying evidence or transferring authority to its directory.
use super::*;
use std::{borrow::Cow, os::unix::fs::MetadataExt};

const MAGIC: &[u8; 8] = b"XRPLSG\0\x01";
const SLOT: usize = 12;
pub(super) const HEADER: usize = MAGIC.len() + SLOT * 256;
const ZSTD: u32 = 1 << 31;

pub(super) fn decompress(bytes: &[u8], size: usize) -> Result<Vec<u8>> {
    require(
        (4..=Body::MAX_BYTES).contains(&size)
            && bytes.len() < size
            && bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
            && zstd::zstd_safe::find_frame_compressed_size(bytes) == Ok(bytes.len())
            && zstd::zstd_safe::get_frame_content_size(bytes).ok() == Some(Some(size as u64)),
        "invalid body frame",
    )?;
    let mut d = zstd::bulk::Decompressor::new()?;
    d.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(27))?;
    let mut raw = vec![0; size];
    require(
        d.decompress_to_buffer(bytes, raw.as_mut_slice())
            .map_err(|_| "invalid body frame")?
            == size,
        "body length",
    )?;
    Ok(raw)
}

fn encode(raw: &[u8], versioned: bool) -> Result<Cow<'_, [u8]>> {
    if versioned && raw.len() > 4 {
        let packed = zstd::bulk::compress(raw, 1)?;
        if packed.len() < raw.len() {
            require(decompress(&packed, raw.len())? == raw, "body compression")?;
            return Ok(Cow::Owned(packed));
        }
    }
    Ok(Cow::Borrowed(raw))
}

fn slot(n: u32) -> usize {
    MAGIC.len() + (n as u8 as usize) * SLOT
}

pub(super) struct Layout(Option<Box<[u8; HEADER]>>);

impl Layout {
    pub(super) fn read(f: &mut File) -> Result<Self> {
        f.rewind()?;
        let mut magic = [0; 8];
        if f.metadata()?.len() < 8 {
            return Ok(Self(None));
        }
        f.read_exact(&mut magic)?;
        if magic[..6] != MAGIC[..6] {
            return Ok(Self(None));
        }
        require(&magic == MAGIC, "unknown segment version")?;
        let mut header = Box::new([0; HEADER]);
        // A truncated directory cannot contain any payload. Mark every
        // slot absent so a verified repair can recreate the whole segment.
        if f.metadata()?.len() >= HEADER as u64 {
            f.read_exact(&mut header[MAGIC.len()..])?;
        }
        Ok(Self(Some(header)))
    }

    pub(super) fn versioned(&self) -> bool {
        self.0.is_some()
    }

    // Slot metadata is untrusted. The journal alone bounds every allocation
    // and each physical span. Verify the logical body after decoding.
    pub(super) fn span(&self, n: u32, logical: u64, size: usize) -> Result<(u64, usize)> {
        require((4..=Body::MAX_BYTES).contains(&size), "body length")?;
        let Some(header) = &self.0 else {
            return Ok((logical, size));
        };
        let mut data = &header[slot(n)..];
        let offset = u64::from_be_bytes(part(&mut data, 8)?.try_into()?);
        let word = num(&mut data)?;
        let stored = (word & !ZSTD) as usize;
        require(
            offset >= HEADER as u64
                && offset - HEADER as u64 <= logical
                && if word & ZSTD != 0 {
                    stored > 0 && stored < size
                } else {
                    stored == size
                },
            "invalid body slot",
        )?;
        Ok((offset, stored))
    }

    pub(super) fn end(&self, regions: &[scan::Region]) -> Result<u64> {
        let mut end = if self.versioned() { HEADER as u64 } else { 0 };
        for row in regions {
            let (offset, stored) = self.span(row.n, row.offset, row.size)?;
            require(offset == end, "invalid body location")?;
            end = end.checked_add(stored as u64).ok_or("invalid location")?;
        }
        Ok(end)
    }

    pub(super) fn load(
        &self,
        f: &mut File,
        n: u32,
        logical: u64,
        size: usize,
        buffer: &mut Vec<u8>,
    ) -> Result<()> {
        let (offset, stored) = self.span(n, logical, size)?;
        f.seek(SeekFrom::Start(offset))?;
        buffer.resize(stored, 0);
        f.read_exact(buffer)?;
        if stored < size {
            *buffer = decompress(buffer, size)?;
        }
        Ok(())
    }
}

pub(super) fn initialize(file: &mut File, versioned: bool) -> Result<u64> {
    if !versioned {
        return Ok(0);
    }
    let mut header = [0; HEADER];
    header[..MAGIC.len()].copy_from_slice(MAGIC);
    file.rewind()?;
    disk_write!(SegmentHeader, *file, &header)?;
    #[cfg(test)]
    journal::interrupt("segment_header");
    Ok(HEADER as u64)
}

pub(super) fn write(
    file: &mut File,
    n: u32,
    end: u64,
    bytes: &[u8],
    versioned: bool,
    replacement: bool,
) -> Result<u64> {
    let data = encode(bytes, versioned)?;
    file.seek(SeekFrom::Start(end))?;
    if replacement {
        let data = data.as_ref();
        #[cfg(test)]
        let data = {
            let (first, rest) = data.split_at(data.len() / 2);
            file.write_all(first)?;
            journal::interrupt("partial_repair");
            rest
        };
        disk_write!(Repair, *file, data)?;
    } else {
        disk_write!(Body, *file, &data)?;
    }
    #[cfg(test)]
    journal::interrupt("body");
    if versioned {
        let word = u32::try_from(data.len())? | if data.len() < bytes.len() { ZSTD } else { 0 };
        let mut entry = [0; SLOT];
        entry[..8].copy_from_slice(&end.to_be_bytes());
        entry[8..].copy_from_slice(&word.to_be_bytes());
        file.seek(SeekFrom::Start(slot(n) as u64))?;
        disk_write!(SegmentSlot, *file, &entry)?;
        #[cfg(test)]
        journal::interrupt("segment_slot");
    }
    end.checked_add(data.len() as u64)
        .ok_or("invalid location".into())
}

pub(super) fn check_file(m: &std::fs::Metadata) -> Result<()> {
    require(
        m.is_file() && m.nlink() == 1 && m.mode() & 0o077 == 0,
        "unsafe segment",
    )
}

impl Chain {
    pub(super) fn segment_layout(
        &self,
        group: u32,
        regions: &[scan::Region],
    ) -> Result<(bool, u64)> {
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.segment(group * 256))?;
        check_file(&f.metadata()?)?;
        let layout = Layout::read(&mut f)?;
        Ok((layout.versioned(), layout.end(regions)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_ambiguous_frames_and_unbounded_lengths() {
        let data = vec![42; 1 << 16];
        let compressed = encode(&data, true).unwrap();
        assert_eq!(decompress(&compressed, data.len()).unwrap(), data);
        let mut garbage = compressed.to_vec();
        garbage.push(0);
        assert!(decompress(&garbage, data.len()).is_err());
        let mut extra = compressed.to_vec();
        extra.extend(compressed.iter());
        assert!(decompress(&extra, data.len()).is_err());
        for size in [
            0,
            4,
            data.len() - 1,
            data.len() + 1,
            Body::MAX_BYTES + 1,
            usize::MAX,
        ] {
            assert!(decompress(&compressed, size).is_err());
        }
        let mut dict = compressed.to_vec();
        dict[0] ^= 1;
        assert!(decompress(&dict, data.len()).is_err());
        assert!(matches!(encode(&[0; 4], true).unwrap(), Cow::Borrowed(_)));
        assert!(matches!(encode(&data, false).unwrap(), Cow::Borrowed(_)));
    }

    #[test]
    fn reject_unknown_versions_and_invalid_slots() {
        let d = support::Paths::new();
        let mut f = File::create_new(&d.0).unwrap();
        f.write_all(b"XRPLSG\0\x02").unwrap();
        assert!(Layout::read(&mut f).is_err());
        initialize(&mut f, true).unwrap();
        for (offset, word) in [
            (u64::MAX, 100),
            (HEADER as u64 - 1, 100),
            (HEADER as u64 + 1, 100),
            (HEADER as u64, 0),
            (HEADER as u64, 99),
            (HEADER as u64, ZSTD | 100),
            (HEADER as u64, ZSTD),
            (HEADER as u64, u32::MAX),
        ] {
            f.seek(SeekFrom::Start(slot(256) as u64)).unwrap();
            f.write_all(&offset.to_be_bytes()).unwrap();
            f.write_all(&word.to_be_bytes()).unwrap();
            let layout = Layout::read(&mut f).unwrap();
            assert!(layout.span(256, 0, 100).is_err());
        }
    }
}
