//! An ATLAS account's balances, for wallet telemetry.

use crate::evm::EvmError;
use crate::wallet_balances::WalletBalance;
use serde_json::Value;
use std::time::Duration;

type Result<T> = std::result::Result<T, EvmError>;

/// The owner of an ATLAS balance read is the account's address.
pub(crate) fn check_atlas_owner(owner: &str) -> Result<()> {
    crate::evm::hex::parse_hex_bytes::<20>(owner)
        .map(|_| ())
        .map_err(|_| EvmError::new("ATLAS account address invalid"))
}

/// An ATLAS account's cross cash (`atlas.getBalances`, place `cross`) and
/// its signed position on `market_id` (`atlas.getPositions`).
pub(crate) fn read_atlas_balances(
    api_url: &str,
    account: &str,
    market_id: u64,
    instrument: &str,
) -> Result<Vec<WalletBalance>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| EvmError::new(format!("ATLAS HTTP client: {e}")))?;
    let url = format!("{}/account/rpc", api_url.trim_end_matches('/'));
    let call = |method: &str, params: Value| -> Result<Value> {
        let reply: Value = client
            .post(&url)
            .header("content-type", "application/json")
            .body(crate::atlas::rpc_body(method, params))
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .and_then(reqwest::blocking::Response::json)
            .map_err(|e| EvmError::new(format!("ATLAS {method}: {}", e.without_url())))?;
        crate::atlas::rpc_result(method, reply).map_err(EvmError::new)
    };
    let balances = call(
        "atlas.getBalances",
        serde_json::json!({"accountAddress": account}),
    )?;
    let positions = call(
        "atlas.getPositions",
        serde_json::json!({"accountAddress": account, "marketId": market_id}),
    )?;
    atlas_balances(&balances, &positions, market_id, instrument)
}

fn atlas_balances(
    balances: &Value,
    positions: &Value,
    market_id: u64,
    instrument: &str,
) -> Result<Vec<WalletBalance>> {
    let mut out: Vec<WalletBalance> = balances
        .as_array()
        .ok_or_else(|| EvmError::new("ATLAS balances missing"))?
        .iter()
        .filter(|balance| balance["place"] == "cross")
        .filter_map(|balance| {
            Some(WalletBalance {
                asset: balance["symbol"]
                    .as_str()
                    .or_else(|| balance["asset"].as_str())?
                    .to_owned(),
                amount: balance["total"].as_str()?.to_owned(),
                kind: "deposited collateral".into(),
            })
        })
        .collect();
    let size = positions
        .as_array()
        .ok_or_else(|| EvmError::new("ATLAS positions missing"))?
        .iter()
        .find(|position| position["marketId"].as_u64() == Some(market_id))
        .map(|position| {
            position["size"]
                .as_str()
                .filter(|text| text.parse::<f64>().is_ok_and(f64::is_finite))
                .ok_or_else(|| EvmError::new("ATLAS position invalid"))
        })
        .transpose()?
        .unwrap_or("0");
    out.push(WalletBalance {
        asset: instrument.to_owned(),
        amount: size.to_owned(),
        kind: "position".into(),
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An ATLAS account's cross cash, then its signed position on the
    /// market; no position reads as flat.
    #[test]
    fn atlas_balances_are_cross_cash_and_the_position() {
        let balances = json!([
            {"place": "cross", "symbol": "USDT", "asset": "USDT", "assetId": 1,
             "total": "1000.5", "available": "900", "held": "100.5"},
            {"place": "staked", "symbol": "ZRO", "asset": "ZRO", "assetId": 0,
             "total": "20", "available": "20", "held": "0"},
        ]);
        let positions = json!([{"marketId": 4294967297u64, "size": "-0.25"}]);
        let read = atlas_balances(&balances, &positions, 4294967297, "ATLAS.BTCUSDTP").unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(
            (read[0].asset.as_str(), read[0].amount.as_str()),
            ("USDT", "1000.5")
        );
        assert_eq!(
            (read[1].kind.as_str(), read[1].amount.as_str()),
            ("position", "-0.25")
        );
        let flat = atlas_balances(&balances, &json!([]), 4294967297, "ATLAS.BTCUSDTP").unwrap();
        assert_eq!(flat[1].amount, "0");
    }
}
