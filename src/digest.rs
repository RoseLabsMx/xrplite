use sha2::{Digest, Sha512};
use std::fmt;

pub(crate) fn sha512_half(domain: &[u8; 4], parts: &[&[u8]]) -> [u8; 32] {
    let mut state = Sha512::new();
    state.update(domain);
    for part in parts {
        state.update(part);
    }
    let mut hash = [0; 32];
    hash.copy_from_slice(&state.finalize()[..32]);
    hash
}

pub(crate) fn display_hex(bytes: &[u8; 32], f: &mut fmt::Formatter<'_>) -> fmt::Result {
    for byte in bytes {
        write!(f, "{byte:02X}")?;
    }
    Ok(())
}

pub(crate) fn parse_hex(hex: &str) -> Option<[u8; 32]> {
    // Check ASCII before slicing. from_str_radix alone would allow '+'.
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut hash = [0; 32];
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(hash)
}
