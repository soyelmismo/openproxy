//! Strict decoding of USDC `Transfer` logs returned by `eth_getLogs`.
//!
//! Money-path rule, the reason this module exists:
//!
//! - A **structurally malformed** log (bad topic/data size, non-hex word,
//!   wrong contract, native JSON numbers) is `Err`. The caller must hold the
//!   cursor: skipping it silently would lose a real payment forever.
//! - A **valid ERC-20 transfer we deliberately never credit** — zero value,
//!   or a uint256 value that does not fit the ledger's `i64` micro-USDC
//!   domain — is [`DecodedLog::Ignored`]. It is terminal (never retried) but
//!   MUST NOT hold the cursor: otherwise anyone could send a 0-value
//!   `transfer(collector, 0)` every block and wedge the watcher forever
//!   (a dust attack on the whole checkout).
//!
//! Values are never truncated: an oversized amount is ignored whole, never
//! wrapped into a small credit.

use serde::Serialize;

/// ERC-20 `Transfer(address,address,uint256)` topic0 (keccak of the sig).
pub(super) const TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

/// Hex digits in a 20-byte EVM address.
const ADDRESS_HEX: usize = 40;
/// Hex digits in one 32-byte ABI word (topic or `data`).
const WORD_HEX: usize = 64;

/// A decoded USDC transfer to the collector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsdcTransfer {
    pub tx_hash: String,
    pub log_index: i64,
    pub block_number: i64,
    pub block_hash: String,
    /// Amount in micro-USDC (6 decimals).
    pub amount_units: i64,
    pub from_address: String,
    pub to_address: String,
}

/// Result of decoding one `eth_getLogs` entry.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DecodedLog {
    /// Ours, well-formed and creditable.
    Transfer(UsdcTransfer),
    /// Well-formed but never creditable (zero, or > `i64`). The
    /// scanner advances past it; it is NOT a reason to retry the range.
    Ignored(&'static str),
    /// Removed by a reorg: carries the best-effort `(tx_hash, log_index)`
    /// identity so the scanner can cross-check it against payments that
    /// already credited an order (a CRITICAL, not dust).
    Removed(Option<String>, Option<i64>),
}

/// Strip a required `0x` prefix and enforce an exact hex length.
fn hex_body<'a>(raw: &'a str, len: usize, what: &str) -> Result<&'a str, String> {
    let body = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .ok_or_else(|| format!("{what} must start with 0x"))?;
    if body.len() != len || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "{what} must be exactly 0x followed by {len} hex chars"
        ));
    }
    Ok(body)
}

pub(super) fn block_hash(raw: &str) -> Result<String, String> {
    Ok(format!(
        "0x{}",
        hex_body(raw, WORD_HEX, "block hash")?.to_ascii_lowercase()
    ))
}

/// Validate and canonicalise a 20-byte address (`0x` + 40 hex).
fn normalize_address(raw: &str, what: &str) -> Result<String, String> {
    let body = hex_body(raw, ADDRESS_HEX, what)?;
    Ok(format!("0x{}", body.to_ascii_lowercase()))
}

/// Extract the address from an indexed-address topic.
///
/// A topic is a 32-byte ABI word: the 20-byte address sits in the last 40 hex
/// chars, left-padded with 12 zero bytes. The padding is validated, not
/// skipped: a topic whose high bytes are non-zero is not an address.
fn topic_address(raw: &str, what: &str) -> Result<String, String> {
    let body = hex_body(raw, WORD_HEX, what)?;
    let (padding, address) = body.split_at(WORD_HEX - ADDRESS_HEX);
    if padding.bytes().any(|b| b != b'0') {
        return Err(format!("{what} has non-zero address padding"));
    }
    Ok(format!("0x{}", address.to_ascii_lowercase()))
}

/// Parse a JSON-RPC hex quantity (`0x1a`) into an `i64`.
///
/// Leading zeroes are tolerated (some providers pad), but the value must fit
/// in `i64`. Sign characters and native JSON numbers are rejected.
pub(super) fn parse_quantity(raw: &str) -> Result<i64, String> {
    let body = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .ok_or("quantity is not a hex string")?;
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid hex quantity".into());
    }
    let digits = body.trim_start_matches('0');
    if digits.is_empty() {
        return Ok(0);
    }
    if digits.len() > 16 {
        return Err("hex quantity exceeds i64".into());
    }
    i64::from_str_radix(digits, 16).map_err(|_| "hex quantity exceeds i64".into())
}

/// Decode one `eth_getLogs` entry.
///
/// - `Ok(Transfer)`: ours and creditable.
/// - `Ok(Ignored)`: valid but terminal — never credit, never retry.
/// - `Err(reason)`: the filter selected it but it cannot be trusted; the
///   caller must hold the cursor.
pub(super) fn decode_log(
    log: &serde_json::Value,
    usdc: &str,
    collector: &str,
    from_block: i64,
    to_block: i64,
) -> Result<DecodedLog, String> {
    if log.get("removed").and_then(serde_json::Value::as_bool) == Some(true) {
        // Best-effort identity for the reorg cross-check in the scanner.
        let tx_hash = log
            .get("transactionHash")
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| block_hash(raw).ok());
        let log_index = log
            .get("logIndex")
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| parse_quantity(raw).ok());
        return Ok(DecodedLog::Removed(tx_hash, log_index));
    }
    let usdc = normalize_address(usdc, "configured usdc_address")?;
    let collector = normalize_address(collector, "configured collector_address")?;

    let address = log
        .get("address")
        .and_then(serde_json::Value::as_str)
        .ok_or("log has no address")?;
    if normalize_address(address, "log address")? != usdc {
        return Err("log address is not the USDC contract".into());
    }

    let topics = log
        .get("topics")
        .and_then(serde_json::Value::as_array)
        .ok_or("log has no topics array")?;
    if topics.len() != 3 {
        return Err(format!("expected 3 topics, got {}", topics.len()));
    }
    let topic_str = |i: usize, what: &str| {
        topics
            .get(i)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("{what} is missing or not a string"))
    };
    let topic0 = hex_body(topic_str(0, "topic0")?, WORD_HEX, "topic0")?;
    if !topic0.eq_ignore_ascii_case(&TRANSFER_TOPIC[2..]) {
        return Err("topic0 is not Transfer".into());
    }
    let from_address = topic_address(topic_str(1, "from topic")?, "from topic")?;
    let to_address = topic_address(topic_str(2, "to topic")?, "to topic")?;
    if to_address != collector {
        return Err(format!("transfer to {to_address} is not the collector"));
    }

    let data = log
        .get("data")
        .and_then(serde_json::Value::as_str)
        .ok_or("log has no data")?;
    let word = hex_body(data, WORD_HEX, "data")?;
    let digits = word.trim_start_matches('0');
    if digits.is_empty() {
        return Ok(DecodedLog::Ignored("zero-value transfer"));
    }
    if digits.len() > 16 {
        return Ok(DecodedLog::Ignored("transfer value exceeds i64"));
    }
    // A 16-digit word can still be > i64::MAX: that is a valid uint256, so
    // ignore it rather than wedging the cursor on a parse error.
    let Ok(amount_units) = i64::from_str_radix(digits, 16) else {
        return Ok(DecodedLog::Ignored("transfer value exceeds i64"));
    };
    if amount_units <= 0 {
        return Ok(DecodedLog::Ignored("non-positive transfer value"));
    }

    let tx_hash = format!(
        "0x{}",
        hex_body(
            log.get("transactionHash")
                .and_then(serde_json::Value::as_str)
                .ok_or("log has no transactionHash")?,
            WORD_HEX,
            "transactionHash"
        )?
        .to_ascii_lowercase()
    );
    let log_index = parse_quantity(
        log.get("logIndex")
            .and_then(serde_json::Value::as_str)
            .ok_or("logIndex is not a hex string")?,
    )?;
    let block_number = parse_quantity(
        log.get("blockNumber")
            .and_then(serde_json::Value::as_str)
            .ok_or("blockNumber is not a hex string")?,
    )?;
    if block_number < from_block || block_number > to_block {
        return Err(format!(
            "block {block_number} outside requested range [{from_block}, {to_block}]"
        ));
    }

    Ok(DecodedLog::Transfer(UsdcTransfer {
        tx_hash,
        log_index,
        block_number,
        block_hash: block_hash(
            log.get("blockHash")
                .and_then(serde_json::Value::as_str)
                .ok_or("log has no blockHash")?,
        )?,
        amount_units,
        from_address,
        to_address,
    }))
}

#[cfg(test)]
#[path = "../../../tests/unit/background__credits_watcher__logs.rs"]
mod tests;
