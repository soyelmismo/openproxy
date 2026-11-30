use super::*;

#[test]
fn test_stopwords_sorted() {
    for window in STOPWORDS.windows(2) {
        assert!(
            window[0] < window[1],
            "STOPWORDS not sorted: {:?} >= {:?}",
            window[0],
            window[1]
        );
    }
}

#[test]
fn test_is_stopword_matches() {
    assert!(is_stopword("the"));
    assert!(is_stopword("THE"));
    assert!(is_stopword("The"));
    assert!(is_stopword("anthropic"));
    assert!(is_stopword("OpenAI"));
    assert!(is_stopword("workspace"));
    assert!(!is_stopword("Alice"));
    assert!(!is_stopword("Bob"));
    assert!(!is_stopword("cryptocurrency"));
}
