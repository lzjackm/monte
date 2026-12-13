//! An instrument's order size rules, as its recording describes its market:
//! what a simulation sizes orders by, as live trading reads them from the
//! venue at startup.
//!
//! The rules come from the market's definition in its newest segment's
//! header, or its `legacy-market.json` sidecar for a market recorded before
//! its venue wrote definitions (see [`super::recorded_markets`]). They are
//! read as raw JSON fields rather than through the venue's definition type,
//! so a definition that has gained a field still reads.

use super::recorded_markets::{RecordedMarket, recorded_market};
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::Path;

/// What a recording says about an instrument's order sizes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecordedSizeRules {
    /// Size units per unit of the instrument: every size is a whole number
    /// of `1 / size_units`.
    pub size_units: Option<f64>,
    /// The least an order may be worth, in quote.
    pub min_notional: Option<f64>,
    /// The least quantity an order may be.
    pub min_quantity: Option<f64>,
}

/// The size rules `instrument`'s recording under `market_data_root` gives,
/// or `None` for a venue whose recordings carry none or an instrument with
/// no recording:
///
/// - KURU2: its size grid, and its minimum order value;
/// - Perpl: its lot size;
/// - Kuru: its size grid, and its minimum order size;
/// - Crystal: its minimum order value;
/// - HelloTrade: its quantity step (else `10^-quantity_precision`) and
///   minimum quantity;
/// - Hyperliquid: its size decimals;
/// - ATLAS: its lot size, minimum order size, and minimum order notional;
/// - Lighter: its size decimals, and, from definition schema 2, its minimum
///   quantity and minimum order value.
///
/// A limit a venue's older segments were recorded without is absent.
pub fn recorded_size_rules(
    market_data_root: &Path,
    instrument: &str,
) -> Result<Option<RecordedSizeRules>> {
    let Some((stream, dir, found, read)) = recorded(market_data_root, instrument)? else {
        return Ok(None);
    };
    let market = match &found {
        RecordedMarket::Definition(definition) => definition,
        RecordedMarket::Legacy(legacy) => &legacy.market,
    };
    read(market)
        .with_context(|| format!("{instrument}'s market in {stream}/{dir}"))
        .map(Some)
}

/// The base asset `instrument`'s recorded definition names, such as `MON`.
/// `None` for a market with no recording, or recorded before its venue wrote
/// definitions: a `legacy-market.json` sidecar does not name it.
pub fn recorded_base_asset(market_data_root: &Path, instrument: &str) -> Result<Option<String>> {
    Ok(recorded(market_data_root, instrument)?.and_then(|(_, _, found, _)| base_asset(&found)))
}

fn base_asset(found: &RecordedMarket<Value, Value>) -> Option<String> {
    match found {
        RecordedMarket::Definition(definition) => definition["base"].as_str().map(str::to_owned),
        RecordedMarket::Legacy(_) => None,
    }
}

type ReadRules = fn(&Value) -> Result<RecordedSizeRules>;

/// A recorded market: its stream, its market directory, what it says, and how
/// its size rules are read.
type Recorded = (
    &'static str,
    String,
    RecordedMarket<Value, Value>,
    ReadRules,
);

/// `instrument`'s recorded market, with its stream, market directory, and how
/// its size rules are read; `None` for a venue without one here, or an
/// instrument with no recording.
fn recorded(market_data_root: &Path, instrument: &str) -> Result<Option<Recorded>> {
    let Some((venue, symbol)) = instrument.split_once('.') else {
        return Ok(None);
    };
    let (stream, read): (&str, ReadRules) = match venue {
        "AFPERPS" => ("afperps/order_events", afperps_rules),
        "KURU2" => ("kuru2/incremental", kuru2_rules),
        "PERPL" => ("perpl/order_events", perpl_rules),
        "KURU1" | "KURU" => ("kuru/incremental", kuru_rules),
        "CRYSTAL" => ("crystal/incremental", crystal_rules),
        "HELLOTRADE" => ("hellotrade/events", hellotrade_rules),
        "HYPERLIQUID" => ("hyperliquid/events", hyperliquid_rules),
        "ATLAS" if monte_core::is_perp_symbol(symbol) => ("atlas/perp/events", atlas_rules),
        "ATLAS" => ("atlas/spot/events", atlas_rules),
        "LIGHTER" if monte_core::is_perp_symbol(symbol) => ("lighter/perp/events", lighter_rules),
        "LIGHTER" => ("lighter/spot/events", lighter_rules),
        "KRAKEN" => ("kraken/events", kraken_rules),
        "OKX" if monte_core::is_perp_symbol(symbol) => ("okx/swap/events", okx_rules),
        "OKX" => ("okx/spot/events", okx_rules),
        "BINANCE" if monte_core::is_perp_symbol(symbol) => ("binance/usdm/events", binance_rules),
        "BINANCE" => ("binance/spot/events", binance_rules),
        "BITGET" if monte_core::is_perp_symbol(symbol) => ("bitget/perp/events", bitget_rules),
        "BITGET" => ("bitget/spot/events", bitget_rules),
        "BYBIT" if monte_core::is_perp_symbol(symbol) => ("bybit/linear/events", bybit_rules),
        "BYBIT" => ("bybit/spot/events", bybit_rules),
        "COINBASE" => ("coinbase/events", coinbase_rules),
        "TRAVIX" => ("travix/events", travix_rules),
        "EXTENDED" if monte_core::is_perp_symbol(symbol) => {
            ("extended/perp/events", extended_rules)
        }
        "EXTENDED" => ("extended/spot/events", extended_rules),
        "POLYMARKET" => ("polymarket/events", polymarket_rules),
        _ => return Ok(None),
    };
    // Recordings name a market as its venue's archive does: `KURU1` is `KURU`.
    let recorded_name = format!("{}.{symbol}", monte_core::persisted_venue(venue));
    Ok(
        recorded_market::<Value, Value>(&market_data_root.join(stream), &recorded_name)?
            .map(|(dir, found)| (stream, dir, found, read)),
    )
}

/// `size_precision` raw units per base unit, and `min_quote_notional` quote
/// atoms at `quote_decimals`.
fn kuru2_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let size_precision = decimal(definition, "size_precision")?.context("has no size_precision")?;
    let min_notional = match decimal(definition, "min_quote_notional")? {
        Some(atoms) => {
            let decimals = definition["quote_decimals"]
                .as_u64()
                .context("has no quote_decimals")?;
            Some(atoms / 10f64.powi(i32::try_from(decimals)?))
        }
        None => None,
    };
    Ok(RecordedSizeRules {
        size_units: Some(size_precision),
        min_notional,
        min_quantity: None,
    })
}

/// Whole lots of `lot_size * 10^-size_decimals`.
fn afperps_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let decimals = definition["size_decimals"]
        .as_u64()
        .context("has no size_decimals")?;
    let lot_size = definition["lot_size"]
        .as_u64()
        .filter(|&n| n > 0)
        .context("has no positive lot_size")?;
    let step = lot_size as f64 / 10f64.powi(i32::try_from(decimals)?);
    Ok(RecordedSizeRules {
        size_units: units_per_step(step),
        min_notional: None,
        min_quantity: Some(step),
    })
}

/// Whole lots of `10^-size_decimals`.
fn perpl_rules(market: &Value) -> Result<RecordedSizeRules> {
    let decimals = market["size_decimals"]
        .as_u64()
        .context("has no size_decimals")?;
    Ok(RecordedSizeRules {
        size_units: Some(10f64.powi(i32::try_from(decimals)?)),
        min_notional: None,
        min_quantity: None,
    })
}

/// `size_precision` raw units per base unit, and `min_size` raw units.
fn kuru_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let size_precision = decimal(definition, "size_precision")?;
    let min_quantity = match (decimal(definition, "min_size")?, size_precision) {
        (Some(min_size), Some(precision)) => Some(min_size / precision),
        _ => None,
    };
    Ok(RecordedSizeRules {
        size_units: size_precision,
        min_notional: None,
        min_quantity,
    })
}

/// `min_size` quote atoms at `quote_decimals`: the quote an order must lock.
fn crystal_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let min_notional = match decimal(definition, "min_size")? {
        Some(atoms) => {
            let decimals = definition["quote_decimals"]
                .as_u64()
                .context("has no quote_decimals")?;
            Some(atoms / 10f64.powi(i32::try_from(decimals)?))
        }
        None => None,
    };
    Ok(RecordedSizeRules {
        size_units: None,
        min_notional,
        min_quantity: None,
    })
}

/// Whole steps of `quantity_increment` (or `10^-quantity_precision` when no
/// increment is recorded), and `min_quantity`, both decimal text.
fn hellotrade_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let size_units = match decimal_field(definition, "quantity_increment")? {
        Some(step) => Some(units_per_step(step).with_context(|| {
            format!("quantity_increment {step} is not one over a whole number")
        })?),
        None => match definition["quantity_precision"].as_i64() {
            Some(precision) if precision >= 0 => Some(10f64.powi(i32::try_from(precision)?)),
            _ => None,
        },
    };
    Ok(RecordedSizeRules {
        size_units,
        min_notional: None,
        min_quantity: decimal_field(definition, "min_quantity")?,
    })
}

/// Whole steps of `quantity_step`, `min_notional`, and `min_quantity`, all
/// decimal text in Travix's `MarketDefinition`.
fn travix_rules(definition: &Value) -> Result<RecordedSizeRules> {
    step_and_min_rules(definition, "quantity_step", "min_quantity", "min_notional")
}

/// Whole lots of `10^-sz_decimals`. A sidecar written before Hyperliquid
/// definitions carries none.
fn hyperliquid_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let size_units = match definition["sz_decimals"].as_u64() {
        Some(decimals) => Some(10f64.powi(i32::try_from(decimals)?)),
        None => None,
    };
    Ok(RecordedSizeRules {
        size_units,
        min_notional: None,
        min_quantity: None,
    })
}

/// Whole steps of `size_step` (`minOrderSizeChange`) and minimum quantity
/// `min_order_size` (`minOrderSize`) from Extended's recorded market definition.
fn extended_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let size_units = decimal_field(definition, "size_step")?
        .map(|step| {
            (step.is_finite() && step > 0.0)
                .then(|| units_per_step(step).unwrap_or(1.0 / step))
                .with_context(|| format!("size_step {step} is not a positive number"))
        })
        .transpose()?;
    let min_quantity = decimal_field(definition, "min_order_size")?
        .map(|min| {
            (min.is_finite() && min > 0.0)
                .then_some(min)
                .with_context(|| format!("min_order_size {min} is not a positive number"))
        })
        .transpose()?;
    Ok(RecordedSizeRules {
        size_units,
        min_notional: None,
        min_quantity,
    })
}

/// Whole lots of `lot_size`, `min_order_size`, and `min_order_notional`,
/// each decimal text. A lot larger than one unit (e.g. PUMP's 100) uses
/// fractional `size_units = 1.0 / lot`.
fn atlas_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let lot = decimal_field(definition, "lot_size")?.context("has no lot_size")?;
    anyhow::ensure!(
        lot.is_finite() && lot > 0.0,
        "lot_size {lot} is not a positive finite number"
    );
    let min_notional = decimal_field(definition, "min_order_notional")?
        .map(|min| {
            (min.is_finite() && min >= 0.0)
                .then_some(min)
                .with_context(|| format!("min_order_notional {min} is invalid"))
        })
        .transpose()?;
    let min_quantity = decimal_field(definition, "min_order_size")?
        .map(|min| {
            (min.is_finite() && min >= 0.0)
                .then_some(min)
                .with_context(|| format!("min_order_size {min} is invalid"))
        })
        .transpose()?;
    Ok(RecordedSizeRules {
        size_units: Some(units_per_step(lot).unwrap_or(1.0 / lot)),
        min_notional,
        min_quantity,
    })
}

/// Polymarket outcome shares size in 0.01-share lots (2 decimal places across
/// every tick size in `ROUNDING_CONFIG`) and enforce `min_order_size` from the
/// recorded market definition.
fn polymarket_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let min_quantity = decimal_field(definition, "min_order_size")?
        .map(|min| {
            (min.is_finite() && min > 0.0)
                .then_some(min)
                .with_context(|| format!("min_order_size {min} is not a positive number"))
        })
        .transpose()?;
    Ok(RecordedSizeRules {
        size_units: Some(100.0),
        min_notional: None,
        min_quantity,
    })
}

/// Whole steps of `10^-size_decimals`, `min_base_amount`, and
/// `min_quote_amount`, the last two decimal text. A sidecar, written before
/// Lighter definitions, carries none of them.
fn lighter_rules(definition: &Value) -> Result<RecordedSizeRules> {
    decimal_and_min_rules(definition, "size_decimals")
}

/// Whole steps of `10^-qty_precision`, `min_base_amount` (`ordermin`), and
/// `min_quote_amount` (`costmin`), the last two decimal text. Segments
/// recorded before schema 2 carry only `qty_precision`.
fn kraken_rules(definition: &Value) -> Result<RecordedSizeRules> {
    decimal_and_min_rules(definition, "qty_precision")
}

fn decimal_and_min_rules(definition: &Value, decimals_field: &str) -> Result<RecordedSizeRules> {
    let size_units = match definition[decimals_field].as_u64() {
        Some(decimals) => Some(10f64.powi(i32::try_from(decimals)?)),
        None => None,
    };
    Ok(RecordedSizeRules {
        size_units,
        min_notional: decimal_field(definition, "min_quote_amount")?,
        min_quantity: decimal_field(definition, "min_base_amount")?,
    })
}

/// Whole steps of `lot_size * contract_value` (where `contract_value` is 1 on
/// spot), and `min_size * contract_value` from schema 2 definitions. A sidecar
/// written before OKX definitions carries none.
fn okx_rules(definition: &Value) -> Result<RecordedSizeRules> {
    let positive = |field: &str| -> Result<Option<f64>> {
        decimal_field(definition, field)?
            .map(|v| {
                (v.is_finite() && v > 0.0)
                    .then_some(v)
                    .with_context(|| format!("{field} {v} is not a positive number"))
            })
            .transpose()
    };
    let multiplier = positive("contract_value")?.unwrap_or(1.0);
    let size_units = positive("lot_size")?.map(|lot| 1.0 / (lot * multiplier));
    let min_quantity = positive("min_size")?.map(|min| min * multiplier);
    Ok(RecordedSizeRules {
        size_units,
        min_notional: None,
        min_quantity,
    })
}

/// Whole steps of `step_size`, `min_qty`, and `min_notional`, all decimal
/// text. A sidecar written before Binance definitions carries none of them.
fn binance_rules(definition: &Value) -> Result<RecordedSizeRules> {
    step_and_min_rules(definition, "step_size", "min_qty", "min_notional")
}

/// Whole steps of `qty_step`, `min_size`, and `min_notional`, all decimal text.
fn bitget_rules(definition: &Value) -> Result<RecordedSizeRules> {
    step_and_min_rules(definition, "qty_step", "min_size", "min_notional")
}

/// Whole steps of `qty_step`, `min_order_qty`, and `min_notional` (schema v2).
/// A schema v1 definition carries `qty_step` only; a legacy sidecar carries none.
fn bybit_rules(definition: &Value) -> Result<RecordedSizeRules> {
    step_and_min_rules(definition, "qty_step", "min_order_qty", "min_notional")
}

/// Whole steps of `base_increment`, `base_min_size`, and `quote_min_size`
/// (all decimal text). A sidecar written before Coinbase definitions carries
/// none of them.
fn coinbase_rules(definition: &Value) -> Result<RecordedSizeRules> {
    step_and_min_rules(definition, "base_increment", "base_min_size", "quote_min_size")
}

fn step_and_min_rules(
    definition: &Value,
    step_field: &str,
    min_qty_field: &str,
    min_notional_field: &str,
) -> Result<RecordedSizeRules> {
    let size_units = match decimal_field(definition, step_field)? {
        Some(step) => Some(
            units_per_step(step)
                .with_context(|| format!("{step_field} {step} is not one over a whole number"))?,
        ),
        None => None,
    };
    Ok(RecordedSizeRules {
        size_units,
        min_notional: decimal_field(definition, min_notional_field)?,
        min_quantity: decimal_field(definition, min_qty_field)?,
    })
}

/// The decimal text `field` of a market definition, or `None` when absent or
/// blank.
fn decimal_field(definition: &Value, field: &str) -> Result<Option<f64>> {
    definition[field]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(|text| {
            text.parse::<f64>()
                .with_context(|| format!("{field} {text:?} is not a number"))
        })
        .transpose()
}
/// `1 / step` when it is a whole number, as `100_000_000` for 0.00000001:
/// the `size_units` of a size grid of `step`. `None` for a step no
/// `size_units` can express, such as 0.3 or 10. Live trading reads a venue's
/// step through this too, so the two size by the same grid.
pub fn units_per_step(step: f64) -> Option<f64> {
    let units = 1.0 / step;
    let whole = units.round();
    (step > 0.0 && whole >= 1.0 && (units - whole).abs() <= whole * 1e-9).then_some(whole)
}

/// A field written as a decimal string, as a chain integer too wide for a
/// JSON number is; `None` when absent.
fn decimal(definition: &Value, field: &str) -> Result<Option<f64>> {
    match &definition[field] {
        Value::Null => Ok(None),
        Value::String(text) => text
            .parse::<u128>()
            .map(|value| Some(value as f64))
            .with_context(|| format!("{field} {text:?} is not a whole number")),
        other => anyhow::bail!("{field} {other} is not a decimal string"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::recorded_markets::{write_legacy_market, write_segment};
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn a_kuru2_definition_gives_its_size_grid_and_minimum() {
        let definition = json!({
            "size_precision": "100000000",
            "quote_decimals": 6,
            "min_quote_notional": "10000000",
        });
        assert_eq!(
            kuru2_rules(&definition).unwrap(),
            RecordedSizeRules {
                size_units: Some(1e8),
                min_notional: Some(10.0),
                min_quantity: None,
            }
        );
        // Recorded before the definition carried the minimum.
        let older = json!({"size_precision": "10000000000", "quote_decimals": 6});
        assert_eq!(
            kuru2_rules(&older).unwrap(),
            RecordedSizeRules {
                size_units: Some(1e10),
                min_notional: None,
                min_quantity: None,
            }
        );
        assert!(kuru2_rules(&json!({"size_precision": 1})).is_err());
    }

    /// The checked-in recordings: a KURU2 segment's header with its minimum
    /// notional, and a Perpl sidecar.
    #[test]
    fn checked_in_recordings_give_their_markets_rules() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/market_data");
        assert_eq!(
            recorded_size_rules(&root, "KURU2.MONUSDC").unwrap(),
            Some(RecordedSizeRules {
                size_units: Some(1e10),
                min_notional: Some(10.0),
                min_quantity: None,
            })
        );
        assert_eq!(
            recorded_size_rules(&root, "PERPL.MONAUSDP").unwrap(),
            Some(RecordedSizeRules {
                size_units: Some(1.0),
                min_notional: None,
                min_quantity: None,
            })
        );
    }

    #[test]
    fn a_definition_names_its_base_asset_and_a_sidecar_none() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/market_data");
        let definition = json!({"instrument": "KURU2.MONUSDC", "base": "MON"});
        assert_eq!(
            base_asset(&RecordedMarket::Definition(definition)).as_deref(),
            Some("MON")
        );
        // The checked-in KURU2 and PERPL.MONAUSDP headers name their base asset;
        // PERPL.BTCAUSDP is a legacy sidecar with no header definition.
        assert_eq!(
            recorded_base_asset(&root, "KURU2.MONUSDC").unwrap().as_deref(),
            Some("MON")
        );
        assert_eq!(
            recorded_base_asset(&root, "PERPL.MONAUSDP").unwrap().as_deref(),
            Some("MON")
        );
        assert_eq!(recorded_base_asset(&root, "PERPL.BTCAUSDP").unwrap(), None);
        assert_eq!(recorded_base_asset(&root, "KURU2.NONEUSDC").unwrap(), None);
    }

    #[test]
    fn kuru_crystal_and_hellotrade_definitions_give_their_limits() {
        // Kuru: 1e10 raw units per MON, and a minimum of 12,500 raw units.
        assert_eq!(
            kuru_rules(&json!({"size_precision": "10000000000", "min_size": "12500"})).unwrap(),
            RecordedSizeRules {
                size_units: Some(1e10),
                min_notional: None,
                min_quantity: Some(0.00000125),
            }
        );
        // Crystal: 5,000,000 quote atoms at six decimals is 5 USDC.
        assert_eq!(
            crystal_rules(&json!({"quote_decimals": 6, "min_size": "5000000"})).unwrap(),
            RecordedSizeRules {
                size_units: None,
                min_notional: Some(5.0),
                min_quantity: None,
            }
        );
        // HelloTrade: steps and minimum of 0.00000001.
        assert_eq!(
            hellotrade_rules(&json!({
                "quantity_increment": "0.00000001",
                "min_quantity": "0.00000001",
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(1e8),
                min_notional: None,
                min_quantity: Some(0.00000001),
            }
        );
        // Recorded before the limits were written.
        for rules in [
            kuru_rules(&json!({"size_precision": "10000000000"})).unwrap(),
            crystal_rules(&json!({"quote_decimals": 6})).unwrap(),
            hellotrade_rules(&json!({})).unwrap(),
        ] {
            assert_eq!(rules.min_notional.or(rules.min_quantity), None);
        }
        assert!(hellotrade_rules(&json!({"quantity_increment": "0.3"})).is_err());
        // When quantity_increment is absent, falls back to 10^quantity_precision.
        assert_eq!(
            hellotrade_rules(&json!({"quantity_precision": 8, "min_quantity": "0.001"})).unwrap(),
            RecordedSizeRules {
                size_units: Some(1e8),
                min_notional: None,
                min_quantity: Some(0.001),
            }
        );
    }

    #[test]
    fn a_hyperliquid_definition_gives_its_size_grid() {
        assert_eq!(
            hyperliquid_rules(&json!({"sz_decimals": 5})).unwrap(),
            RecordedSizeRules {
                size_units: Some(1e5),
                min_notional: None,
                min_quantity: None,
            }
        );
        assert_eq!(
            hyperliquid_rules(&json!({"coin": "BTC"})).unwrap(),
            RecordedSizeRules::default()
        );
        // Recorders write `sz_decimals` into each segment's header.
        let root = scratch("hyperliquid_size_rules");
        write_segment(
            &root.join("hyperliquid/events/BTC/2026/10/26/1_2.avro"),
            &json!({
                "schema_version": 1,
                "instrument": "HYPERLIQUID.BTCUSDCP",
                "coin": "BTC",
                "kind": "perp",
                "dex": null,
                "base": "BTC",
                "quote": "USDC",
                "sz_decimals": 5,
                "max_price_decimals": 1,
            }),
        );
        assert_eq!(
            recorded_size_rules(&root, "HYPERLIQUID.BTCUSDCP").unwrap(),
            Some(RecordedSizeRules {
                size_units: Some(1e5),
                min_notional: None,
                min_quantity: None,
            })
        );
        let _ = fs::remove_dir_all(&root);
        // A sidecar, from before Hyperliquid definitions, names only the coin.
        let root = scratch("hyperliquid_legacy_size_rules");
        write_legacy_market(
            &root.join("hyperliquid/events/BTC"),
            "hyperliquid",
            "HYPERLIQUID.BTCUSDCP",
            json!({"coin": "BTC", "symbol": "BTCUSDCP"}),
            json!({}),
        );
        assert_eq!(
            recorded_size_rules(&root, "HYPERLIQUID.BTCUSDCP").unwrap(),
            Some(RecordedSizeRules::default())
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_atlas_definition_gives_its_lot_and_minimums() {
        assert_eq!(
            atlas_rules(&json!({"lot_size": "0.00001", "min_order_size": "0.00001",
                                "min_order_notional": "10"}))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(100_000.0),
                min_notional: Some(10.0),
                min_quantity: Some(0.00001),
            }
        );
        assert!(atlas_rules(&json!({})).is_err());
    }

    #[test]
    fn a_lighter_definition_gives_its_size_grid_and_minimums() {
        // MON: tenths of a MON, at least 250 MON and 10 USDC.
        assert_eq!(
            lighter_rules(&json!({
                "size_decimals": 1,
                "min_base_amount": "250.0",
                "min_quote_amount": "10.000000",
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(10.0),
                min_notional: Some(10.0),
                min_quantity: Some(250.0),
            }
        );
        // Schema 1 carried no minimums; a sidecar carries nothing.
        assert_eq!(
            lighter_rules(&json!({"size_decimals": 5})).unwrap(),
            RecordedSizeRules {
                size_units: Some(1e5),
                min_notional: None,
                min_quantity: None,
            }
        );
        assert_eq!(
            lighter_rules(&json!({"market_index": 91})).unwrap(),
            RecordedSizeRules::default()
        );
        assert!(lighter_rules(&json!({"min_base_amount": "x"})).is_err());
    }

    /// Every checked-in recording of these venues reads, though it predates
    /// their limits.
    #[test]
    fn checked_in_kuru_crystal_and_hellotrade_recordings_read() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/market_data");
        for instrument in [
            "KURU1.MONUSDC",
            "CRYSTAL.MONUSDC",
            "HELLOTRADE.BTCUSDCP",
            "LIGHTER.MONUSDCP",
        ] {
            let rules = recorded_size_rules(&root, instrument).unwrap();
            eprintln!("{instrument}: {rules:?}");
            assert!(rules.is_some(), "{instrument} has no recording");
        }
    }

    #[test]
    fn a_perpl_sidecar_gives_its_lot_size() {
        let root = scratch("perpl_size_rules");
        let stream = root.join("perpl/order_events");
        write_legacy_market(
            &stream.join("10"),
            "perpl",
            "PERPL.MONAUSDP",
            json!({"id": 10, "price_decimals": 6, "size_decimals": 0, "symbol": "MONAUSDP"}),
            json!({}),
        );
        write_legacy_market(
            &stream.join("1"),
            "perpl",
            "PERPL.BTCAUSDP",
            json!({"id": 1, "price_decimals": 1, "size_decimals": 5, "symbol": "BTCAUSDP"}),
            json!({}),
        );
        let rules = |instrument| recorded_size_rules(&root, instrument).unwrap();
        assert_eq!(
            rules("PERPL.MONAUSDP"),
            Some(RecordedSizeRules {
                size_units: Some(1.0),
                min_notional: None,
                min_quantity: None,
            })
        );
        assert_eq!(rules("PERPL.BTCAUSDP").unwrap().size_units, Some(1e5));
        // No recording, or a venue whose recordings carry no rules.
        assert_eq!(rules("PERPL.SOLAUSDP"), None);
        assert_eq!(rules("KRAKEN.BTCUSD"), None);
    }

    #[test]
    fn a_coinbase_definition_gives_its_size_grid_and_minimums() {
        assert_eq!(
            coinbase_rules(&json!({
                "base_increment": "0.00000001",
                "base_min_size": "0.00000001",
                "quote_min_size": "1",
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(1e8),
                min_notional: Some(1.0),
                min_quantity: Some(1e-8),
            }
        );
        assert_eq!(
            coinbase_rules(&json!({"product_id": "BTC-USD"})).unwrap(),
            RecordedSizeRules::default()
        );
    }

    #[test]
    fn an_okx_definition_gives_its_size_grid_and_minimum() {
        // BTC-USDT-SWAP: ctVal=0.01, lotSz=0.01, minSz=0.01 => step=0.0001, size_units=10000
        let btc_swap = okx_rules(&json!({
            "lot_size": "0.01",
            "min_size": "0.01",
            "contract_value": "0.01",
        }))
        .unwrap();
        assert!((btc_swap.size_units.unwrap() - 10_000.0).abs() < 1e-6);
        assert!((btc_swap.min_quantity.unwrap() - 0.0001).abs() < 1e-12);

        // MON-USDT-SWAP: ctVal=10, lotSz=1, minSz=1 => step=10, size_units=0.1, min_quantity=10
        let mon_swap = okx_rules(&json!({
            "lot_size": "1",
            "min_size": "1",
            "contract_value": "10",
        }))
        .unwrap();
        assert!((mon_swap.size_units.unwrap() - 0.1).abs() < 1e-12);
        assert_eq!(mon_swap.min_quantity, Some(10.0));

        // BTC-USDT spot: no contract_value, lotSz=0.00000001, minSz=0.00001
        let btc_spot = okx_rules(&json!({
            "lot_size": "0.00000001",
            "min_size": "0.00001",
        }))
        .unwrap();
        assert!((btc_spot.size_units.unwrap() - 1e8).abs() < 1e-3);
        assert_eq!(btc_spot.min_quantity, Some(0.00001));
    }

    #[test]
    fn bybit_rules_read_qty_step_and_minimums() {
        assert_eq!(
            bybit_rules(&json!({
                "qty_step": "0.001",
                "min_order_qty": "0.001",
                "min_notional": "5"
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(1000.0),
                min_notional: Some(5.0),
                min_quantity: Some(0.001),
            }
        );
        // Schema v1 definition without min_order_qty / min_notional still reads qty_step.
        assert_eq!(
            bybit_rules(&json!({"qty_step": "0.1"})).unwrap(),
            RecordedSizeRules {
                size_units: Some(10.0),
                min_notional: None,
                min_quantity: None,
            }
        );
    }

    #[test]
    fn bitget_rules_read_qty_step_and_minimums() {
        assert_eq!(
            bitget_rules(&json!({
                "qty_step": "0.0001",
                "min_size": "0.0001",
                "min_notional": "5"
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(10_000.0),
                min_notional: Some(5.0),
                min_quantity: Some(0.0001),
            }
        );
        // Spot definition without min_size still reads qty_step and min_notional.
        assert_eq!(
            bitget_rules(&json!({"qty_step": "0.000001", "min_notional": "1"})).unwrap(),
            RecordedSizeRules {
                size_units: Some(1_000_000.0),
                min_notional: Some(1.0),
                min_quantity: None,
            }
        );
    }

    #[test]
    fn afperps_rules_read_lot_size_and_decimals() {
        assert_eq!(
            afperps_rules(&json!({
                "size_decimals": 9,
                "lot_size": 100_000
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(10_000.0),
                min_notional: None,
                min_quantity: Some(0.0001),
            }
        );
        // A lot step >= 1 (not 1/N for integer N) yields size_units: None.
        assert_eq!(
            afperps_rules(&json!({
                "size_decimals": 9,
                "lot_size": 10_000_000_000u64
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: None,
                min_notional: None,
                min_quantity: Some(10.0),
            }
        );
    }

    #[test]
    fn extended_rules_read_size_step_and_min_order_size() {
        assert_eq!(
            extended_rules(&json!({
                "size_step": "0.00001",
                "min_order_size": "0.0001"
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(100_000.0),
                min_notional: None,
                min_quantity: Some(0.0001),
            }
        );
        assert_eq!(
            extended_rules(&json!({
                "size_step": "10",
                "min_order_size": "10"
            }))
            .unwrap(),
            RecordedSizeRules {
                size_units: Some(0.1),
                min_notional: None,
                min_quantity: Some(10.0),
            }
        );
    }

    #[test]
    fn polymarket_rules_read_fixed_size_step_and_min_order_size() {
        assert_eq!(
            polymarket_rules(&json!({ "min_order_size": "5" })).unwrap(),
            RecordedSizeRules {
                size_units: Some(100.0),
                min_notional: None,
                min_quantity: Some(5.0),
            }
        );
        assert_eq!(
            polymarket_rules(&json!({})).unwrap(),
            RecordedSizeRules {
                size_units: Some(100.0),
                min_notional: None,
                min_quantity: None,
            }
        );
        assert!(polymarket_rules(&json!({ "min_order_size": "0" })).is_err());
        assert!(polymarket_rules(&json!({ "min_order_size": "-1" })).is_err());
    }
}
