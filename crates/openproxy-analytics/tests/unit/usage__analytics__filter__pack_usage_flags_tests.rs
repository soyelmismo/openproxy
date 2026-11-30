use super::*;
use openproxy_types::usage::{
    USAGE_FLAG_CLIENT_RESPONSE, USAGE_FLAG_COMPLETION_ESTIMATED, USAGE_FLAG_IS_STREAMING,
    USAGE_FLAG_PROMPT_ESTIMATED, USAGE_FLAG_PROXY_ROTATED, USAGE_FLAG_RACE_LOST,
    USAGE_FLAG_STREAM_COMPLETE,
};

fn empty_bits() -> UsageFlagBits {
    UsageFlagBits {
        race_lost: false,
        is_streaming: false,
        stream_complete: false,
        client_response: false,
        prompt_tokens_estimated: false,
        completion_tokens_estimated: false,
        is_proxy_rotated: false,
    }
}

#[test]
fn pack_usage_flags_empty_all_and_individual_bits() {
    assert_eq!(pack_usage_flags(&empty_bits()), 0);

    let mut b = empty_bits();
    b.race_lost = true;
    assert_eq!(pack_usage_flags(&b), USAGE_FLAG_RACE_LOST);

    let mut b = empty_bits();
    b.is_streaming = true;
    assert_eq!(pack_usage_flags(&b), USAGE_FLAG_IS_STREAMING);

    let mut b = empty_bits();
    b.stream_complete = true;
    assert_eq!(pack_usage_flags(&b), USAGE_FLAG_STREAM_COMPLETE);

    let mut b = empty_bits();
    b.client_response = true;
    assert_eq!(pack_usage_flags(&b), USAGE_FLAG_CLIENT_RESPONSE);

    let mut b = empty_bits();
    b.prompt_tokens_estimated = true;
    assert_eq!(pack_usage_flags(&b), USAGE_FLAG_PROMPT_ESTIMATED);

    let mut b = empty_bits();
    b.completion_tokens_estimated = true;
    assert_eq!(pack_usage_flags(&b), USAGE_FLAG_COMPLETION_ESTIMATED);

    let mut b = empty_bits();
    b.is_proxy_rotated = true;
    assert_eq!(pack_usage_flags(&b), USAGE_FLAG_PROXY_ROTATED);

    let all = UsageFlagBits {
        race_lost: true,
        is_streaming: true,
        stream_complete: true,
        client_response: true,
        prompt_tokens_estimated: true,
        completion_tokens_estimated: true,
        is_proxy_rotated: true,
    };
    let expected_all = USAGE_FLAG_RACE_LOST
        | USAGE_FLAG_IS_STREAMING
        | USAGE_FLAG_STREAM_COMPLETE
        | USAGE_FLAG_CLIENT_RESPONSE
        | USAGE_FLAG_PROMPT_ESTIMATED
        | USAGE_FLAG_COMPLETION_ESTIMATED
        | USAGE_FLAG_PROXY_ROTATED;
    assert_eq!(pack_usage_flags(&all), expected_all);
    assert_eq!(
        expected_all.count_ones(),
        7,
        "all 7 flags must be distinct bits"
    );
}
