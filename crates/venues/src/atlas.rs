//! ATLAS (LayerZero's exchange) market definitions: what a market is, looked
//! up from the venue's `atlas.getSymbols`, and the instrument ID every
//! installation gives it.
//!
//! A host names the markets it wants by ATLAS `marketId`: a perp's is
//! `2^32 + id` (`4294967297` is the BTC perp), a spot market's is its `id`.
//! The naming rule, keeping only ASCII letters and digits, uppercased:
//!
//! - a perp is its base, its quote, `P`: `BTCUSDT-PERP` is `BTCUSDTP`;
//! - a spot market is its base then its quote: `ZRO/USDT` is `ZROUSDT`.
//!
//! A test pins every mainnet market's name.

pub(crate) mod balances;
pub mod bind;
mod live;
#[cfg(test)]
mod order_entry_tests;
mod orders;
pub(crate) mod signing;
mod typed;
mod units;

pub use live::{AtlasLiveConfig, connect_atlas_live_venue};
pub use signing::{InstructionKeyScope, MAINNET_CHAIN_ID, NonceMode};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The instrument ID prefix.
pub const VENUE: &str = "ATLAS";
/// The production HTTP API: `/market/rpc`, `/account/rpc`, `/seq/tx`.
pub const DEFAULT_API_URL: &str = "https://api.atlas.layerzero.network";
/// The production websocket root: `/market/ws`, `/account/ws`, `/seq/ws`.
pub const DEFAULT_WEBSOCKET_URL: &str = "wss://ws.atlas.layerzero.network";
/// Bumped when [`MarketDefinition`] changes shape.
pub const DEFINITION_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketKind {
    Perp,
    Spot,
}

/// Everything needed to read and trade one ATLAS market, as `getSymbols`
/// described it when the market was resolved. Recorders write it into each
/// segment's header. Sizes and prices are decimal strings as the venue
/// writes them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketDefinition {
    pub schema_version: u32,
    /// `ATLAS.<symbol>`.
    pub instrument: String,
    /// The `marketId` reads and streams name the market by.
    pub market_id: u64,
    pub kind: MarketKind,
    /// The venue's display symbol, `BTCUSDT-PERP`.
    pub venue_symbol: String,
    pub base: String,
    pub quote: String,
    /// The price grid.
    pub tick_size: String,
    /// The size grid.
    pub lot_size: String,
    pub min_order_size: String,
    pub max_order_size: String,
    /// The least quote value an order may be: `size × price × multiplier`.
    pub min_order_notional: String,
    pub max_order_notional: String,
    /// Base units per unit of size; `1` on every market today.
    pub multiplier: String,
    /// How far from the mark a taking order's limit may be, above it for a
    /// buy and below for a sell, before the venue refuses it whole (`55`).
    pub aggressive_collar_bps: u32,
}

impl MarketDefinition {
    /// The part of the instrument ID after the first dot: `BTCUSDTP`.
    pub fn symbol(&self) -> &str {
        crate::market_rest::instrument_symbol(&self.instrument)
    }

    /// The market's directory under its kind's stream: the symbol.
    pub fn market_dir(&self) -> String {
        self.symbol().to_owned()
    }
}

/// One row of `atlas.getSymbols`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolInfo {
    pub symbol: String,
    /// Absent only while the market bootstraps.
    #[serde(default)]
    pub market_id: Option<u64>,
    pub base_asset: String,
    pub quote_asset: String,
    pub kind: String,
    pub tick_size: String,
    pub lot_size: String,
    pub min_order_size: String,
    pub max_order_size: String,
    pub min_order_notional: String,
    pub max_order_notional: String,
    #[serde(default = "one")]
    pub multiplier: String,
    pub aggressive_collar_bps: u32,
    #[serde(default)]
    pub status: Option<String>,
}

fn one() -> String {
    "1".to_owned()
}

/// The definitions of `market_ids`, in order, from the `getSymbols` listing.
/// Refuses a market the venue does not list, one whose size is not in base
/// units, and two markets given one name.
pub fn resolve(
    market_ids: &[u64],
    symbols: &[SymbolInfo],
) -> Result<Vec<MarketDefinition>, String> {
    let mut names = crate::market_rest::DistinctNames::new("ATLAS markets");
    market_ids
        .iter()
        .map(|&market_id| {
            let info = symbols
                .iter()
                .find(|info| info.market_id == Some(market_id))
                .ok_or_else(|| format!("ATLAS lists no market {market_id}"))?;
            if info.multiplier.parse::<f64>().ok() != Some(1.0) {
                return Err(format!(
                    "ATLAS market {market_id} ({}) has size multiplier {}, not base units",
                    info.symbol, info.multiplier
                ));
            }
            let kind = match (info.kind.as_str(), market_id >> 32) {
                ("perp", 1) => MarketKind::Perp,
                ("spot", 0) => MarketKind::Spot,
                (kind, _) => {
                    return Err(format!(
                        "ATLAS market {market_id} ({}) has kind {kind}, which its ID does not name",
                        info.symbol
                    ));
                }
            };
            let base = symbol_part(&info.base_asset)?;
            let quote = symbol_part(&info.quote_asset)?;
            let symbol = match kind {
                MarketKind::Perp => format!("{base}{quote}P"),
                MarketKind::Spot => format!("{base}{quote}"),
            };
            let instrument = format!("{VENUE}.{symbol}");
            names.insert(&instrument, market_id)?;
            Ok(MarketDefinition {
                schema_version: DEFINITION_SCHEMA_VERSION,
                instrument,
                market_id,
                kind,
                venue_symbol: info.symbol.clone(),
                base: info.base_asset.clone(),
                quote: info.quote_asset.clone(),
                tick_size: info.tick_size.clone(),
                lot_size: info.lot_size.clone(),
                min_order_size: info.min_order_size.clone(),
                max_order_size: info.max_order_size.clone(),
                min_order_notional: info.min_order_notional.clone(),
                max_order_notional: info.max_order_notional.clone(),
                multiplier: info.multiplier.clone(),
                aggressive_collar_bps: info.aggressive_collar_bps,
            })
        })
        .collect()
}

fn symbol_part(value: &str) -> Result<String, String> {
    crate::market_rest::symbol_part("ATLAS", value)
}

/// A JSON-RPC request body with named `params`.
pub(crate) fn rpc_body(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string()
}

/// A JSON-RPC reply's `result`, or its error.
pub(crate) fn rpc_result(method: &str, mut reply: Value) -> Result<Value, String> {
    if let Some(error) = reply.get("error").filter(|error| !error.is_null()) {
        return Err(format!("ATLAS {method} refused: {error}"));
    }
    match reply.get_mut("result") {
        Some(result) => Ok(result.take()),
        None => Err(format!("ATLAS {method}: no result in {reply}")),
    }
}

fn parse_symbols(result: Value) -> Result<Vec<SymbolInfo>, String> {
    serde_json::from_value(result).map_err(|error| format!("bad ATLAS getSymbols reply: {error}"))
}

/// Look `market_ids` up on `getSymbols` at `api_url` and resolve them.
pub async fn fetch_definitions(
    http: &reqwest::Client,
    api_url: &str,
    market_ids: &[u64],
) -> Result<Vec<MarketDefinition>, String> {
    let url = format!("{}/market/rpc", api_url.trim_end_matches('/'));
    let reply = http
        .post(&url)
        .header("content-type", "application/json")
        .body(rpc_body("atlas.getSymbols", json!({})))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("ATLAS getSymbols: {error}"))?
        .json::<Value>()
        .await
        .map_err(|error| format!("ATLAS getSymbols: {error}"))?;
    resolve(
        market_ids,
        &parse_symbols(rpc_result("getSymbols", reply)?)?,
    )
}

/// The definition of market `market_id` from `getSymbols` at `api_url`,
/// blocking: for live startup, before the venue's worker runs.
pub fn fetch_definition_blocking(
    api_url: &str,
    market_id: u64,
) -> Result<MarketDefinition, String> {
    let url = format!("{}/market/rpc", api_url.trim_end_matches('/'));
    let reply: Value = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .and_then(|client| {
            client
                .post(&url)
                .header("content-type", "application/json")
                .body(rpc_body("atlas.getSymbols", json!({})))
                .send()
        })
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::json)
        .map_err(|error| format!("ATLAS getSymbols: {}", error.without_url()))?;
    resolve(
        &[market_id],
        &parse_symbols(rpc_result("getSymbols", reply)?)?,
    )?
    .pop()
    .ok_or_else(|| format!("ATLAS lists no market {market_id}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Mainnet's `getSymbols` on 2026-12-09, trimmed to the fields read.
    pub(crate) fn symbols() -> Vec<SymbolInfo> {
        let row = |symbol: &str,
                   id: u64,
                   base: &str,
                   quote: &str,
                   kind: &str,
                   tick: &str,
                   lot: &str,
                   collar: u32| {
            json!({"symbol": symbol, "marketId": id, "baseAsset": base, "quoteAsset": quote,
                   "kind": kind, "tickSize": tick, "lotSize": lot, "minOrderSize": lot,
                   "maxOrderSize": "5400", "minOrderNotional": "10", "maxOrderNotional": "500000",
                   "multiplier": "1", "aggressiveCollarBps": collar, "status": "ACTIVE",
                   "passiveCollarBps": 5000, "priceScale": 1, "qtyScale": 1})
        };
        let rows = vec![
            row(
                "ANTUSDT-PERP",
                4294967323,
                "ANT",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "BRENTUSDT-PERP",
                4294967310,
                "BRENT",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "BTCUSDT-PERP",
                4294967297,
                "BTC",
                "USDT",
                "perp",
                "1",
                "0.00001",
                125,
            ),
            row(
                "DRAMUSDT-PERP",
                4294967321,
                "DRAM",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "ETHUSDT-PERP",
                4294967298,
                "ETH",
                "USDT",
                "perp",
                "0.1",
                "0.0001",
                250,
            ),
            row(
                "EWYUSDT-PERP",
                4294967322,
                "EWY",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                500,
            ),
            row(
                "HYPEUSDT-PERP",
                4294967301,
                "HYPE",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "INTCUSDT-PERP",
                4294967318,
                "INTC",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "LITUSDT-PERP",
                4294967304,
                "LIT",
                "USDT",
                "perp",
                "0.0001",
                "0.1",
                500,
            ),
            row(
                "MRVLUSDT-PERP",
                4294967319,
                "MRVL",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                500,
            ),
            row(
                "MUUSDT-PERP",
                4294967315,
                "MU",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                500,
            ),
            row(
                "NVDAUSDT-PERP",
                4294967314,
                "NVDA",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                500,
            ),
            row(
                "PUMPUSDT-PERP",
                4294967303,
                "PUMP",
                "USDT",
                "perp",
                "0.0000001",
                "100",
                500,
            ),
            row(
                "SKHYUSDT-PERP",
                4294967320,
                "SKHY",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                500,
            ),
            row(
                "SNDKUSDT-PERP",
                4294967316,
                "SNDK",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "SOLUSDT-PERP",
                4294967299,
                "SOL",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                250,
            ),
            row(
                "SPCXUSDT-PERP",
                4294967317,
                "SPCX",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                500,
            ),
            row(
                "US100USDT-PERP",
                4294967313,
                "US100",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                250,
            ),
            row(
                "US500USDT-PERP",
                4294967312,
                "US500",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                250,
            ),
            row(
                "WTIUSDT-PERP",
                4294967309,
                "WTI",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "XAGUSDT-PERP",
                4294967308,
                "XAG",
                "USDT",
                "perp",
                "0.001",
                "0.01",
                500,
            ),
            row(
                "XAUUSDT-PERP",
                4294967307,
                "XAU",
                "USDT",
                "perp",
                "0.1",
                "0.0001",
                250,
            ),
            row(
                "XRPUSDT-PERP",
                4294967300,
                "XRP",
                "USDT",
                "perp",
                "0.00001",
                "1",
                250,
            ),
            row(
                "ZECUSDT-PERP",
                4294967302,
                "ZEC",
                "USDT",
                "perp",
                "0.01",
                "0.001",
                500,
            ),
            row("ZRO/USDT", 1, "ZRO", "USDT", "spot", "0.0001", "0.1", 500),
            row(
                "ZROUSDT-PERP",
                4294967306,
                "ZRO",
                "USDT",
                "perp",
                "0.0001",
                "0.1",
                500,
            ),
        ];
        serde_json::from_value(Value::Array(rows)).unwrap()
    }

    pub(crate) fn btc() -> MarketDefinition {
        resolve(&[4294967297], &symbols()).unwrap().remove(0)
    }

    /// Every mainnet market's name, pinned.
    #[test]
    fn every_mainnet_market_has_its_name() {
        let ids: Vec<u64> = symbols().iter().filter_map(|info| info.market_id).collect();
        let names: Vec<String> = resolve(&ids, &symbols())
            .unwrap()
            .into_iter()
            .map(|definition| definition.instrument)
            .collect();
        assert_eq!(
            names,
            [
                "ANTUSDTP",
                "BRENTUSDTP",
                "BTCUSDTP",
                "DRAMUSDTP",
                "ETHUSDTP",
                "EWYUSDTP",
                "HYPEUSDTP",
                "INTCUSDTP",
                "LITUSDTP",
                "MRVLUSDTP",
                "MUUSDTP",
                "NVDAUSDTP",
                "PUMPUSDTP",
                "SKHYUSDTP",
                "SNDKUSDTP",
                "SOLUSDTP",
                "SPCXUSDTP",
                "US100USDTP",
                "US500USDTP",
                "WTIUSDTP",
                "XAGUSDTP",
                "XAUUSDTP",
                "XRPUSDTP",
                "ZECUSDTP",
                "ZROUSDT",
                "ZROUSDTP",
            ]
            .map(|symbol| format!("ATLAS.{symbol}"))
        );
    }

    #[test]
    fn a_definition_records_what_trading_the_market_needs() {
        let definition = btc();
        assert_eq!(definition.instrument, "ATLAS.BTCUSDTP");
        assert_eq!(definition.kind, MarketKind::Perp);
        assert_eq!(definition.tick_size, "1");
        assert_eq!(definition.lot_size, "0.00001");
        assert_eq!(definition.aggressive_collar_bps, 125);
        assert_eq!(definition.market_dir(), "BTCUSDTP");
    }

    #[test]
    fn a_market_the_venue_does_not_list_is_refused() {
        let error = resolve(&[4294967999], &symbols()).unwrap_err();
        assert!(error.contains("lists no market 4294967999"), "{error}");
    }

    /// `getSymbols` on mainnet still names every market as pinned above.
    /// Run with `cargo test -p monte-venues -- --ignored atlas_live_api`.
    #[tokio::test]
    #[ignore = "calls the live ATLAS API"]
    async fn atlas_live_api_names_markets_as_pinned() {
        let definitions = fetch_definitions(
            &reqwest::Client::new(),
            DEFAULT_API_URL,
            &[4294967297, 4294967298],
        )
        .await
        .unwrap();
        assert_eq!(definitions[0].instrument, "ATLAS.BTCUSDTP");
        assert_eq!(definitions[1].instrument, "ATLAS.ETHUSDTP");
    }
}
