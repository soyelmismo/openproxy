use super::*;

#[test]
fn serde_roundtrip() {
    for profile in ClientProfile::ALL {
        let json = serde_json::to_string(profile).unwrap();
        assert_eq!(json, format!("\"{}\"", profile.as_str()));
        let back: ClientProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(*profile, back);
    }
}

#[test]
fn parse_aliases() {
    assert_eq!(
        "claude".parse::<ClientProfile>().unwrap(),
        ClientProfile::ClaudeCode
    );
    assert_eq!(
        "claude-code".parse::<ClientProfile>().unwrap(),
        ClientProfile::ClaudeCode
    );
    assert_eq!(
        "cmd".parse::<ClientProfile>().unwrap(),
        ClientProfile::CommandCode
    );
    assert_eq!(
        "code_buddy".parse::<ClientProfile>().unwrap(),
        ClientProfile::CodeBuddy
    );
    assert!("unknown".parse::<ClientProfile>().is_err());
}
