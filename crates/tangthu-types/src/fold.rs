//! Vietnamese diacritic folding and SHA-256 content-addressing utilities.

use sha2::{Digest, Sha256};
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// Folds Vietnamese & Latin text for accent-insensitive FTS5 and slug search:
/// - NFD decomposes accents and drops combining marks
/// - Maps `đ` / `Đ` to `d`
/// - Lowercases and collapses consecutive whitespace
pub fn fold_vietnamese(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.nfd() {
        if is_combining_mark(ch) {
            continue;
        }
        let mapped = match ch {
            'đ' | 'Đ' => 'd',
            other => other,
        };
        if mapped.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        for lower in mapped.to_lowercase() {
            out.push(lower);
        }
        prev_space = false;
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Produces a URL/filesystem-safe ASCII slug from Vietnamese or multilingual text.
pub fn slugify(input: &str) -> String {
    let folded = fold_vietnamese(input);
    let mut out = String::with_capacity(folded.len());
    let mut prev_dash = true;
    for ch in folded.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && (ch == '-' || ch == '_' || ch == ' ' || ch == '/' || ch == '.') {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "untitled".to_string()
    } else {
        out
    }
}

/// Computes SHA-256 digest of arbitrary bytes.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// Encodes a 32-byte digest into lowercase hex.
pub fn hex_encode_32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decodes a 64-char hex string into a 32-byte array.
pub fn hex_decode_32(hex: &str) -> Option<[u8; 32]> {
    let s = hex.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
