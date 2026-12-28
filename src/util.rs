//! Small shared helpers.

use sha2::{Digest, Sha256};

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let out = h.finalize();
    let mut s = String::with_capacity(64);
    for b in out {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn short_hash(s: &str, n: usize) -> String {
    let h = sha256_hex(s.as_bytes());
    h.chars().take(n).collect()
}

/// Truncate `input` to at most `limit` bytes, keeping head and tail with a
/// marker in the middle. Returns `(truncated_output, was_truncated)`.
pub fn truncate_head_tail(input: &str, limit: usize) -> (String, bool) {
    if input.len() <= limit {
        return (input.to_string(), false);
    }
    if limit < 64 {
        let mut s = input[..limit].to_string();
        s.push('…');
        return (s, true);
    }
    let head = limit / 2;
    let tail = limit - head;
    let mut start_tail = input.len() - tail;
    while !input.is_char_boundary(start_tail) {
        start_tail += 1;
    }
    let mut start_head = head;
    while !input.is_char_boundary(start_head) {
        start_head -= 1;
    }
    let omitted = start_tail.saturating_sub(start_head);
    let out = format!(
        "{}\n… [truncated {} bytes] …\n{}",
        &input[..start_head],
        omitted,
        &input[start_tail..]
    );
    (out, true)
}

pub fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn random_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{}_{}", prefix, &raw[..12])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_keeps_head_and_tail() {
        let s: String = (0..1000)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let (out, t) = truncate_head_tail(&s, 100);
        assert!(t);
        assert!(out.contains("truncated"));
        assert!(out.starts_with("abc"));
        assert!(out.ends_with(&s[s.len() - 10..]));
        assert!(out.len() < s.len());
    }

    #[test]
    fn no_truncation_when_small() {
        let (out, t) = truncate_head_tail("hello", 100);
        assert!(!t);
        assert_eq!(out, "hello");
    }

    #[test]
    fn sha_is_hex_64() {
        let h = sha256_hex(b"abc");
        assert_eq!(h.len(), 64);
        assert_eq!(
            h,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
