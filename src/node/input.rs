use super::*;
pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    require(f.metadata()?.is_file(), "expected regular file")?;
    let mut b = Vec::new();
    f.take(limit + 1).read_to_end(&mut b)?;
    require(b.len() as u64 <= limit, "input limit")?;
    Ok(b)
}
pub fn decode(s: &str) -> Result<Vec<u8>> {
    require(
        !s.is_empty() && s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected hex",
    )?;
    Ok((0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
        .collect::<std::result::Result<_, _>>()?)
}
