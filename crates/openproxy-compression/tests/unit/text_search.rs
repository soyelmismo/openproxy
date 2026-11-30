use super::*;

#[test]
fn test_contains_case_insensitive_ascii() {
    let cases: [(&str, &str, bool); 10] = [
        ("", "", true),
        ("short", "longer_needle", false),
        ("PREFIX mid end", "prefix", true),
        ("start MID end", "mid", true),
        ("start mid END", "end", true),
        ("haystack text", "missing", false),
        ("café", "CAFÉ", false),
        ("hello 🦀 world", "🦀", true),
        ("hello 🦀 world", "WORLD", true),
        ("🦀", "ab", false),
    ];

    for (haystack, needle, expected) in cases {
        assert_eq!(
            contains_case_insensitive_ascii(haystack, needle),
            expected,
            "failed case: haystack={haystack:?}, needle={needle:?}"
        );
    }
}

#[test]
fn test_strip_ansi_csi_contract_and_edge_cases() {
    // No ESC -> zero-copy Cow::Borrowed
    let plain = "plain text without escapes 🦀";
    let res = strip_ansi_csi(plain);
    assert!(matches!(res, Cow::Borrowed(_)));
    assert_eq!(res.as_ref(), plain);

    // Multiple SGR + cursor movement sequences
    assert_eq!(
        strip_ansi_csi("\x1b[31merror\x1b[0m: \x1b[1;32mok\x1b[2J\x1b[H!").as_ref(),
        "error: ok!"
    );

    // Truncated CSI at EOF (no final byte in 0x40..=0x7E)
    assert_eq!(strip_ansi_csi("prefix\x1b[31").as_ref(), "prefix");
    assert_eq!(strip_ansi_csi("\x1b[").as_ref(), "");

    // Isolated ESC not followed by '[' and trailing ESC
    assert_eq!(strip_ansi_csi("a\x1bXb").as_ref(), "aXb");
    assert_eq!(strip_ansi_csi("trailing\x1b").as_ref(), "trailing");

    // Multi-byte UTF-8 surrounding CSI sequences stays valid
    assert_eq!(
        strip_ansi_csi("🦀\x1b[38;5;208mñandú\x1b[0m🚀").as_ref(),
        "🦀ñandú🚀"
    );
}
