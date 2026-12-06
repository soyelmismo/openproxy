use super::*;

const COLLECTOR: &str = "0x12c7ab78f21ba0253a21d34a0151d44ddb824950";
const USDC: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
const TX: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn log(to: &str, value_hex: &str, idx: &str) -> serde_json::Value {
    serde_json::json!({
        "address": USDC,
        "topics": [
            TRANSFER_TOPIC,
            "0x0000000000000000000000001111111111111111111111111111111111111111",
            format!("0x000000000000000000000000{}", to.trim_start_matches("0x")),
        ],
        "data": format!("0x{value_hex:0>64}"),
        "logIndex": idx,
        "blockNumber": "0x10",
        "blockHash": TX,
        "transactionHash": TX,
    })
}

fn decode(v: &serde_json::Value) -> Result<DecodedLog, String> {
    decode_log(v, USDC, COLLECTOR, 1, 100)
}

fn ignored(v: &serde_json::Value) -> &'static str {
    match decode(v) {
        Ok(DecodedLog::Ignored(reason)) => reason,
        other => panic!("expected Ignored, got {other:?}"),
    }
}

#[test]
fn parses_a_usdc_transfer_to_the_collector() {
    let DecodedLog::Transfer(t) = decode(&log(COLLECTOR, "989680", "0x0")).expect("decode") else {
        panic!("expected transfer");
    };
    assert_eq!(t.amount_units, 10_000_000, "10 USDC in micro units");
    assert_eq!(t.log_index, 0);
    assert_eq!(t.block_number, 16);
    assert_eq!(t.from_address, "0x1111111111111111111111111111111111111111");
    assert_eq!(t.to_address, COLLECTOR.to_ascii_lowercase());
    assert_eq!(t.tx_hash, TX);
}

#[test]
fn uppercase_hex_and_checksummed_config_are_accepted() {
    let mut l = log(COLLECTOR, "989680", "0x0");
    l["topics"][2] = serde_json::Value::String(format!(
        "0x000000000000000000000000{}",
        COLLECTOR.trim_start_matches("0x").to_uppercase()
    ));
    assert!(matches!(decode(&l), Ok(DecodedLog::Transfer(_))));
}

#[test]
fn removed_logs_are_skipped_not_credited() {
    // A reorg is not a malformed log: nothing was paid, advance. ROOT-FIX
    // INVARIANT: the removed flag now carries the (tx_hash, log_index)
    // identity out of the decoder so the scanner can cross-check it
    // against payments that already credited an order (audit A2-06).
    let mut l = log(COLLECTOR, "989680", "0x7");
    l["removed"] = serde_json::json!(true);
    assert_eq!(
        decode_log(&l, USDC, COLLECTOR, 0, 100).unwrap(),
        DecodedLog::Removed(Some(TX.to_string()), Some(7))
    );
}

#[test]
fn zero_value_transfer_is_terminal_not_cursor_blocking() {
    // Dust attack: transfer(collector, 0) is a VALID ERC-20 transfer.
    // It must never credit and must never hold the cursor.
    assert_eq!(ignored(&log(COLLECTOR, "0", "0x0")), "zero-value transfer");
}

#[test]
fn oversized_uint256_value_is_ignored_whole_never_truncated() {
    // 2^255-ish: 64 hex digits, far beyond i64. Valid uint256.
    let huge = format!("8{}", "0".repeat(63));
    assert_eq!(
        ignored(&log(COLLECTOR, &huge, "0x0")),
        "transfer value exceeds i64"
    );
    // Exactly 2^64-1: 16 digits, valid uint256, still > i64::MAX.
    assert_eq!(
        ignored(&log(COLLECTOR, &"f".repeat(16), "0x0")),
        "transfer value exceeds i64"
    );
    // 2^63 (i64::MAX + 1): 16 digits that fail i64 parsing.
    assert_eq!(
        ignored(&log(COLLECTOR, &format!("8{}", "0".repeat(15)), "0x0")),
        "transfer value exceeds i64"
    );
}

#[test]
fn wrong_token_address_is_malformed_not_ignored() {
    let mut l = log(COLLECTOR, "989680", "0x0");
    l["address"] = serde_json::json!("0x9999999999999999999999999999999999999999");
    assert!(decode(&l).is_err());
}

#[test]
fn malformed_contract_addresses_hold_the_cursor() {
    let mut l = log(COLLECTOR, "989680", "0x0");
    // 39 hex digits: a short address must never be zero-padded by guess.
    l["address"] = serde_json::json!("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA0291");
    assert!(decode(&l).is_err());
    assert!(
        decode_log(
            &log(COLLECTOR, "989680", "0x0"),
            "0x1234",
            COLLECTOR,
            1,
            100
        )
        .is_err()
    );
}

#[test]
fn transfer_to_another_address_is_malformed() {
    let other = "0x9999999999999999999999999999999999999999";
    assert!(decode(&log(other, "989680", "0x0")).is_err());
}

#[test]
fn topic_size_and_address_padding_are_enforced() {
    let mut short = log(COLLECTOR, "989680", "0x0");
    short["topics"][2] = serde_json::json!("0x1111111111111111111111111111111111111111");
    assert!(decode(&short).is_err(), "20-byte topic must not parse");

    let mut bad_pad = log(COLLECTOR, "989680", "0x0");
    bad_pad["topics"][2] = serde_json::json!(format!(
        "0x010000000000000000000000{}",
        COLLECTOR.trim_start_matches("0x")
    ));
    assert!(
        decode(&bad_pad).is_err(),
        "non-zero padding is not an address"
    );

    let mut numeric = log(COLLECTOR, "989680", "0x0");
    numeric["topics"][1] = serde_json::json!(1);
    assert!(decode(&numeric).is_err());
}

#[test]
fn data_must_be_exactly_one_word() {
    let mut short = log(COLLECTOR, "989680", "0x0");
    short["data"] = serde_json::json!("0x989680");
    assert!(decode(&short).is_err());
    let mut long = log(COLLECTOR, "989680", "0x0");
    long["data"] = serde_json::json!(format!("0x{}", "0".repeat(128)));
    assert!(decode(&long).is_err());
    let mut non_hex = log(COLLECTOR, "989680", "0x0");
    non_hex["data"] = serde_json::json!(format!("0x{}", "z".repeat(64)));
    assert!(decode(&non_hex).is_err());
}

#[test]
fn tx_hash_requires_a_full_32_byte_hex_word() {
    for bad in ["", "0xwatch1", "0xdeadbeef", "not-a-hash"] {
        let mut l = log(COLLECTOR, "989680", "0x0");
        l["transactionHash"] = serde_json::json!(bad);
        assert!(decode(&l).is_err(), "{bad} must be rejected");
    }
    let mut numeric = log(COLLECTOR, "989680", "0x0");
    numeric["transactionHash"] = serde_json::json!(1);
    assert!(decode(&numeric).is_err());
}

#[test]
fn tx_hash_is_canonicalised_for_idempotency() {
    let mut l = log(COLLECTOR, "989680", "0x0");
    l["transactionHash"] = serde_json::json!(TX.to_uppercase().replace("0X", "0x"));
    let DecodedLog::Transfer(t) = decode(&l).expect("decode") else {
        panic!("expected transfer");
    };
    assert_eq!(t.tx_hash, TX, "mixed-case hashes must not double-credit");
}

#[test]
fn quantity_parsing_is_strict() {
    assert_eq!(parse_quantity("0x10").unwrap(), 16);
    assert_eq!(parse_quantity("0x0000010").unwrap(), 16);
    assert_eq!(parse_quantity("0x0").unwrap(), 0);
    assert!(parse_quantity("10").is_err(), "missing 0x");
    assert!(parse_quantity("0x").is_err(), "empty digits");
    assert!(parse_quantity("-0x1").is_err(), "sign");
    assert!(parse_quantity("zz").is_err());
    assert!(parse_quantity("0x10000000000000000").is_err(), "> u64");
}

#[test]
fn numeric_log_index_is_malformed_not_silently_dropped() {
    let mut l = log(COLLECTOR, "989680", "0x0");
    l["logIndex"] = serde_json::json!(3);
    assert!(decode(&l).is_err());
}

#[test]
fn out_of_range_block_is_malformed() {
    assert!(decode_log(&log(COLLECTOR, "989680", "0x0"), USDC, COLLECTOR, 20, 100).is_err());
}

#[test]
fn non_transfer_topic_is_malformed() {
    let mut bad = log(COLLECTOR, "989680", "0x0");
    bad["topics"][0] = serde_json::json!(format!("0x{}", "ab".repeat(32)));
    assert!(decode(&bad).is_err());
}

#[test]
fn six_decimal_precision_is_preserved_exactly() {
    // 10.987654 USDC in micro units: the parser must preserve every digit.
    let amount_units: i64 = 10_000_000 + 987_654;
    let hex = format!("{amount_units:x}");
    let DecodedLog::Transfer(t) = decode(&log(COLLECTOR, &hex, "0x1")).expect("decode") else {
        panic!("expected transfer");
    };
    assert_eq!(t.amount_units, amount_units);
}

#[test]
fn malformed_rpc_fields_do_not_echo_credentials() {
    let secret = "https://rpc.example/v2/fake-secret";
    for field in ["logIndex", "blockNumber"] {
        let mut v = log(COLLECTOR, "1", "0x0");
        v[field] = serde_json::json!(secret);
        let error = decode(&v).expect_err("reject malformed field");
        assert!(!error.contains(secret));
    }
    let mut removed = log(COLLECTOR, "1", "0x0");
    removed["removed"] = serde_json::json!(true);
    removed["transactionHash"] = serde_json::json!(secret);
    assert_eq!(decode(&removed), Ok(DecodedLog::Removed(None, Some(0))));
}
