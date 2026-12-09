use super::*;
use openproxy_types::usage::{
    USAGE_FLAG_CLIENT_RESPONSE, USAGE_FLAG_COMPLETION_ESTIMATED, USAGE_FLAG_IS_STREAMING,
    USAGE_FLAG_PROMPT_ESTIMATED, USAGE_FLAG_PROXY_ROTATED, USAGE_FLAG_RACE_LOST,
    USAGE_FLAG_STREAM_COMPLETE,
};

#[test]
fn pack_usage_flags_empty_all_and_individual_bits() {
    assert_eq!(std::mem::size_of::<UsageFlagBits>(), 1);
    assert_eq!(std::mem::size_of::<SqlParam<'_>>(), 16);
    assert_eq!(pack_usage_flags(UsageFlagBits::empty()), 0);
    assert_eq!(UsageFlagBits::empty().bits(), 0);

    assert_eq!(
        pack_usage_flags(UsageFlagBits::empty().with_race_lost(true)),
        USAGE_FLAG_RACE_LOST
    );
    assert_eq!(
        pack_usage_flags(UsageFlagBits::empty().with_is_streaming(true)),
        USAGE_FLAG_IS_STREAMING
    );
    assert_eq!(
        pack_usage_flags(UsageFlagBits::empty().with_stream_complete(true)),
        USAGE_FLAG_STREAM_COMPLETE
    );
    assert_eq!(
        pack_usage_flags(UsageFlagBits::empty().with_client_response(true)),
        USAGE_FLAG_CLIENT_RESPONSE
    );
    assert_eq!(
        pack_usage_flags(UsageFlagBits::empty().with_prompt_estimated(true)),
        USAGE_FLAG_PROMPT_ESTIMATED
    );
    assert_eq!(
        pack_usage_flags(UsageFlagBits::empty().with_completion_estimated(true)),
        USAGE_FLAG_COMPLETION_ESTIMATED
    );
    assert_eq!(
        pack_usage_flags(UsageFlagBits::empty().with_proxy_rotated(true)),
        USAGE_FLAG_PROXY_ROTATED
    );

    let all = UsageFlagBits::empty()
        .with_race_lost(true)
        .with_is_streaming(true)
        .with_stream_complete(true)
        .with_client_response(true)
        .with_prompt_estimated(true)
        .with_completion_estimated(true)
        .with_proxy_rotated(true);
    let expected_all = USAGE_FLAG_RACE_LOST
        | USAGE_FLAG_IS_STREAMING
        | USAGE_FLAG_STREAM_COMPLETE
        | USAGE_FLAG_CLIENT_RESPONSE
        | USAGE_FLAG_PROMPT_ESTIMATED
        | USAGE_FLAG_COMPLETION_ESTIMATED
        | USAGE_FLAG_PROXY_ROTATED;
    assert_eq!(pack_usage_flags(all), expected_all);
    assert_eq!(all.bits(), expected_all);
    assert_eq!(
        expected_all.count_ones(),
        7,
        "all 7 flags must be distinct bits"
    );
    // Clearing a bit with `false` restores the exact prior mask.
    assert_eq!(
        all.with_race_lost(false).bits(),
        expected_all & !USAGE_FLAG_RACE_LOST
    );
}
