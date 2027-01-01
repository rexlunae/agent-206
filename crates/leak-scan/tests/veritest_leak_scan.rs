use a206_leak_scan::{kinds, redact};
use veritest::property;

const UPPER_ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

fn synthetic_token(
    prefix: &str,
    alphabet: &[u8],
    raw_bytes: &[u8],
    len: usize,
    seed: u8,
) -> String {
    let mut out = String::with_capacity(prefix.len() + len);
    out.push_str(prefix);
    for i in 0..len {
        let b = raw_bytes
            .get(i % raw_bytes.len().max(1))
            .copied()
            .unwrap_or(seed)
            .wrapping_add(i as u8)
            .wrapping_mul(31);
        out.push(alphabet[usize::from(b) % alphabet.len()] as char);
    }
    out
}

#[property(cases = 256, seed = 0xa206_0001)]
fn redact_is_idempotent_and_well_formed(text: String) {
    let allowed = kinds();
    if let Some(redacted) = redact(&text) {
        assert!(
            redact(&redacted.text).is_none(),
            "redact must be idempotent"
        );
        assert!(!redacted.found.is_empty());
        for pair in redacted.found.windows(2) {
            assert!(pair[0].kind < pair[1].kind, "found must be strictly sorted");
        }
        for item in &redacted.found {
            assert!(item.count > 0);
            assert!(allowed.contains(&item.kind));
        }
    }
}

#[property(cases = 128, seed = 0xa206_0002)]
fn redact_removes_synthetic_credentials(prefix: String, suffix: String, raw_bytes: Vec<u8>) {
    let aws = synthetic_token("AKIA", UPPER_ALNUM, &raw_bytes, 16, 7);
    let gh = synthetic_token("ghp_", ALNUM, &raw_bytes, 36, 19);
    let sample = format!("{prefix} {aws} {gh} {suffix}");

    let redacted = redact(&sample).expect("synthetic credentials must be redacted");
    assert!(!redacted.text.contains(&aws));
    assert!(!redacted.text.contains(&gh));
    assert!(redact(&redacted.text).is_none());
}
