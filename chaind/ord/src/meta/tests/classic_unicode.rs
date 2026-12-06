//! tests/classic_unicode.rs (ord-metaprotocols 0.1.1); sha256 per sha2 statt bitcoin::hashes (gleiche Bytes)
use crate::meta::plugins::classic_unicode;
use sha2::{Digest, Sha256};

// Captured from the deployed Rust 1.90 / Unicode 16 implementation before the
// compiler upgrade. Covers every scalar, whitespace/control and sigma context.
const UNICODE16_DIGEST: &str = "6efe32b02eee7b65bf3fb7a3ce7940e1de9302b053dc7495a39b86216310af0b";

#[test]
fn classic_rules_match_the_complete_unicode16_reference() {
    assert_eq!(classic_unicode::VERSION, (16, 0, 0));
    let reference_compiler = std::char::UNICODE_VERSION == (16, 0, 0);
    let mut digest = Sha256::new();
    for cp in 0..=0x10ffff {
        let Some(c) = char::from_u32(cp) else {
            continue;
        };
        if reference_compiler {
            assert_eq!(
                classic_unicode::is_whitespace(c),
                c.is_whitespace(),
                "U+{cp:X}"
            );
            assert_eq!(classic_unicode::is_control(c), c.is_control(), "U+{cp:X}");
        }
        digest.update(&[
            u8::from(classic_unicode::is_whitespace(c)),
            u8::from(classic_unicode::is_control(c)),
        ]);
        for text in [
            c.to_string(),
            format!("A\u{3a3}{c}"),
            format!("A\u{3a3}{c}A"),
            format!("A{c}\u{3a3}"),
        ] {
            let frozen = classic_unicode::lowercase(&text);
            if reference_compiler {
                assert_eq!(frozen, text.to_lowercase(), "U+{cp:X}: {text:?}");
            }
            digest.update(&(frozen.len() as u32).to_le_bytes());
            digest.update(frozen.as_bytes());
        }
    }
    let digest = hex::encode(digest.finalize());
    println!("Unicode 16 reference digest: {digest}");
    assert_eq!(digest, UNICODE16_DIGEST);
}
