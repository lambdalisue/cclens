//! Authentication, one-time exchange codes, and DNS-rebinding / CSRF guards.

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::http::WebError;

/// Lifetime of a single-use browser-launch exchange code.
pub const EXCHANGE_TTL: Duration = Duration::from_secs(30);
const MAX_PENDING_EXCHANGES: usize = 64;

/// 256-bit session bearer token whose `Debug` output is always redacted.
#[derive(Clone)]
pub struct SessionToken([u8; 32]);

impl SessionToken {
    /// Generate a fresh 256-bit random session token using the OS CSPRNG.
    pub fn generate() -> Result<Self> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|err| anyhow::anyhow!("CSPRNG failure: {err}"))?;
        Ok(Self(bytes))
    }

    /// Construct a token from raw 32 bytes, for tests only: the public
    /// construction path is [`SessionToken::generate`], so nothing outside
    /// the test builds — and nothing outside the crate at all — can mint a
    /// token from chosen bytes.
    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Encode the token as 64 lowercase hex characters.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for &byte in &self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    /// Verify a 64-char hex candidate in constant time over all 32 decoded bytes.
    pub fn verify(&self, candidate_hex: &str) -> bool {
        let Some(candidate) = decode_hex_32(candidate_hex) else {
            return false;
        };
        constant_time_eq(&self.0, &candidate)
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl PartialEq for SessionToken {
    fn eq(&self, other: &Self) -> bool {
        constant_time_eq(&self.0, &other.0)
    }
}

impl Eq for SessionToken {}

/// Decode one ASCII hex nibble (`0-9`, `a-f`, `A-F`).
pub(crate) fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decode a 64-character hex string into 32 bytes, rejecting any other length
/// or non-hex character.
pub(crate) fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let (chunks, remainder) = hex.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() || chunks.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, &[hi_b, lo_b]) in out.iter_mut().zip(chunks) {
        let hi = hex_nibble(hi_b)?;
        let lo = hex_nibble(lo_b)?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

/// Compare two 32-byte arrays in constant time over all 32 bytes using
/// `std::hint::black_box` to inhibit short-circuit optimization.
pub fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff = std::hint::black_box(diff | (x ^ y));
    }
    std::hint::black_box(diff) == 0
}

#[derive(Debug)]
struct PendingExchange {
    code: SessionToken,
    issued_at: Instant,
}

/// Thread-safe store of single-use, short-lived launch exchange codes.
#[derive(Debug, Default)]
pub struct ExchangeStore {
    pending: Mutex<Vec<PendingExchange>>,
}

impl ExchangeStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Issue a fresh 256-bit single-use exchange code stamped at `now`.
    pub fn issue_exchange_code(&self, now: Instant) -> Result<String> {
        let code = SessionToken::generate()?;
        let hex = code.to_hex();
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|entry| now.saturating_duration_since(entry.issued_at) <= EXCHANGE_TTL);
        if guard.len() >= MAX_PENDING_EXCHANGES {
            let overflow = guard.len() + 1 - MAX_PENDING_EXCHANGES;
            guard.drain(..overflow);
        }
        guard.push(PendingExchange {
            code,
            issued_at: now,
        });
        Ok(hex)
    }

    /// Atomically consume a valid, unexpired exchange code in constant time.
    pub fn consume_exchange_code(&self, candidate_hex: &str, now: Instant) -> bool {
        let Some(candidate) = decode_hex_32(candidate_hex) else {
            return false;
        };
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut matched_idx: Option<usize> = None;
        for (idx, entry) in guard.iter().enumerate() {
            if constant_time_eq(&entry.code.0, &candidate) {
                matched_idx = Some(idx);
            }
        }
        let valid = if let Some(idx) = matched_idx {
            let entry = guard.swap_remove(idx);
            now.saturating_duration_since(entry.issued_at) <= EXCHANGE_TTL
        } else {
            false
        };
        guard.retain(|entry| now.saturating_duration_since(entry.issued_at) <= EXCHANGE_TTL);
        valid
    }
}

fn is_loopback_authority(authority: &str, bound_port: u16) -> bool {
    let Some((host, port_str)) = authority.split_once(':') else {
        return false;
    };
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    if port_str.is_empty()
        || !port_str.bytes().all(|b| b.is_ascii_digit())
        || (port_str.len() > 1 && port_str.starts_with('0'))
    {
        return false;
    }
    port_str.parse::<u16>() == Ok(bound_port)
}

/// Validate the HTTP `Host` header against `127.0.0.1:<port>` or `localhost:<port>`.
pub fn validate_host(host: Option<&str>, bound_port: u16) -> Result<(), WebError> {
    match host {
        Some(value) if is_loopback_authority(value, bound_port) => Ok(()),
        _ => Err(WebError::Forbidden("invalid host header")),
    }
}

/// Validate the HTTP `Origin` header for non-GET/HEAD requests.
pub fn validate_origin(origin: Option<&str>, bound_port: u16) -> Result<(), WebError> {
    let Some(value) = origin else {
        return Err(WebError::Forbidden("missing origin header"));
    };
    let Some(scheme) = value.get(..7) else {
        return Err(WebError::Forbidden("invalid origin header"));
    };
    if !scheme.eq_ignore_ascii_case("http://") {
        return Err(WebError::Forbidden("invalid origin header"));
    }
    if is_loopback_authority(&value[7..], bound_port) {
        Ok(())
    } else {
        Err(WebError::Forbidden("invalid origin header"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_token_debug_is_redacted_and_never_exposes_bytes() {
        let token = SessionToken::from_bytes([0xab; 32]);
        let dbg = format!("{token:?}");
        assert_eq!(dbg, "[REDACTED]");
        assert!(!dbg.contains("abab"));
    }

    #[test]
    fn session_token_verify_accepts_exact_hex_and_rejects_mismatches() {
        let mut bytes = [0u8; 32];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(1);
        }
        let token = SessionToken::from_bytes(bytes);
        let hex = token.to_hex();
        assert_eq!(hex.len(), 64);
        assert!(token.verify(&hex));
        assert!(token.verify(&hex.to_ascii_uppercase()));

        // Wrong length
        assert!(!token.verify(&hex[..63]));
        assert!(!token.verify(&format!("{hex}00")));
        assert!(!token.verify(""));

        // Invalid hex of length 64
        let bad_hex = format!("zz{}", &hex[2..]);
        assert!(!token.verify(&bad_hex));

        // 1-bit flip in first byte and last byte
        let mut flipped_first = bytes;
        flipped_first[0] ^= 0x01;
        assert!(!token.verify(&SessionToken::from_bytes(flipped_first).to_hex()));

        let mut flipped_last = bytes;
        flipped_last[31] ^= 0x80;
        assert!(!token.verify(&SessionToken::from_bytes(flipped_last).to_hex()));
    }

    #[test]
    fn session_token_generate_produces_distinct_256_bit_tokens() {
        let a = SessionToken::generate().unwrap();
        let b = SessionToken::generate().unwrap();
        assert_ne!(a, b);
        assert_eq!(a.to_hex().len(), 64);
    }

    #[test]
    fn exchange_code_succeeds_once_and_rejects_replay_and_expiry() {
        let store = ExchangeStore::new();
        let t0 = Instant::now();
        let code = store.issue_exchange_code(t0).unwrap();
        assert_eq!(code.len(), 64);

        // Consuming once succeeds; replaying fails.
        assert!(store.consume_exchange_code(&code, t0 + Duration::from_secs(5)));
        assert!(!store.consume_exchange_code(&code, t0 + Duration::from_secs(5)));

        // Exactly at TTL succeeds.
        let code_boundary = store.issue_exchange_code(t0).unwrap();
        assert!(store.consume_exchange_code(&code_boundary, t0 + EXCHANGE_TTL));

        // Past TTL (> 30s) fails and cannot be replayed.
        let code_expired = store.issue_exchange_code(t0).unwrap();
        assert!(
            !store.consume_exchange_code(&code_expired, t0 + EXCHANGE_TTL + Duration::from_secs(1))
        );
        assert!(!store.consume_exchange_code(&code_expired, t0));
    }

    #[test]
    fn validate_host_allows_loopback_with_exact_port_and_rejects_rebinding() {
        for valid in [
            "127.0.0.1:4321",
            "localhost:4321",
            "LOCALHOST:4321",
            "LocalHost:4321",
        ] {
            assert!(
                validate_host(Some(valid), 4321).is_ok(),
                "should accept {valid}"
            );
        }
        for invalid in [
            None,
            Some(""),
            Some("localhost"),
            Some("127.0.0.1"),
            Some("127.0.0.1:9999"),
            Some("localhost:9999"),
            Some("localhost.:4321"),
            Some("sub.localhost:4321"),
            Some("127.0.0.1.evil.com:4321"),
            Some("evil.com:4321"),
            Some("user@localhost:4321"),
            Some("localhost:04321"),
            Some("[::1]:4321"),
            Some(" 127.0.0.1:4321"),
        ] {
            let err = validate_host(invalid, 4321).unwrap_err();
            assert_eq!(err.status_code(), 403, "expected 403 for {invalid:?}");
        }
    }

    #[test]
    fn validate_origin_allows_loopback_http_and_rejects_foreign_or_missing() {
        for valid in [
            "http://127.0.0.1:4321",
            "http://localhost:4321",
            "HTTP://LOCALHOST:4321",
        ] {
            assert!(
                validate_origin(Some(valid), 4321).is_ok(),
                "should accept {valid}"
            );
        }
        for invalid in [
            None,
            Some(""),
            Some("null"),
            Some("https://127.0.0.1:4321"),
            Some("https://localhost:4321"),
            Some("http://127.0.0.1:9999"),
            Some("http://localhost:4321/"),
            Some("http://localhost:4321/api"),
            Some("http://localhost:4321?a=1"),
            Some("http://127.0.0.1.evil.com:4321"),
            Some("http://evil.com:4321"),
            Some("http://user@localhost:4321"),
            Some("http://[::1]:4321"),
        ] {
            let err = validate_origin(invalid, 4321).unwrap_err();
            assert_eq!(err.status_code(), 403, "expected 403 for {invalid:?}");
        }
    }
}
