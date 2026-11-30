use super::*;

#[test]
fn test_default_gemini_safety_settings_borrowed_cow() {
    let settings = build_default_gemini_safety_settings();
    assert_eq!(settings.len(), 5);
    for s in &settings {
        assert!(matches!(s.category, std::borrow::Cow::Borrowed(_)));
        assert!(matches!(
            s.threshold,
            std::borrow::Cow::Borrowed("BLOCK_NONE")
        ));
    }
}
