use super::*;

#[test]
fn kiro_tool_index_caps_at_max_tool_calls() {
    let mut state = KiroStreamState::default();
    for i in 0..(MAX_TOOL_CALLS + 32) {
        let res = state.get_or_create_tool_index(&format!("tool_{i}"));
        if i < MAX_TOOL_CALLS {
            assert_eq!(res, Some((i as u32, true)));
        } else {
            assert_eq!(res, None);
        }
    }
    assert_eq!(state.tool_index_by_id.len(), MAX_TOOL_CALLS);
    assert_eq!(state.get_or_create_tool_index("tool_0"), Some((0, false)));
}
