//! Assembling the ATLAS live venue from runtime config and the environment.
//!
//! The market's units and order minimums come from ATLAS's `getSymbols`; the
//! config names the instrument, its `marketId`, its tick, the account, and
//! the nonce channel. The only secret is the instruction key's private key,
//! from `private_key_env` (by default `STRATEGY_PRIVATE_KEY`) in the
//! `--secrets-env` file: it signs every order, cancel and the trading
//! socket's handshake. The account's owner binds the key beforehand
//! (`atlas_bind_key`), so the owner key never reaches the strategy. Startup
//! refuses a key channel or an account market another live strategy holds.

use crate::RuntimeBuildError;
use crate::worker_venue::{WorkerLiveExecutionVenue, guard};
use monte_config::{AtlasVenueConfig, VenueConfig};
use monte_strategy::OrderSizeRules;
use monte_venues::atlas::{
    AtlasLiveConfig, DEFAULT_API_URL, DEFAULT_WEBSOCKET_URL, MAINNET_CHAIN_ID, MarketDefinition,
    connect_atlas_live_venue, fetch_definition_blocking,
};
use monte_venues::strategy_key;
use std::time::Duration;

pub fn atlas_venue_config(venue: &VenueConfig) -> Result<&AtlasVenueConfig, RuntimeBuildError> {
    match venue {
        VenueConfig::Atlas(venue) => Ok(venue),
        other => Err(RuntimeBuildError::UnsupportedVenue(
            other.venue_type().to_owned(),
        )),
    }
}

pub fn atlas_shutdown_grace(venue: &AtlasVenueConfig) -> Duration {
    crate::worker_venue::offchain_shutdown_grace(venue.shutdown_grace_secs)
}

pub fn atlas_api_url(venue: &AtlasVenueConfig) -> &str {
    venue.api_url.as_deref().unwrap_or(DEFAULT_API_URL)
}

/// The account traded, lowercase, as the wallet telemetry and locks name it.
pub fn atlas_account(venue: &AtlasVenueConfig) -> Result<String, String> {
    venue
        .account
        .as_deref()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "venue.account is required".to_owned())
}

/// The market's order size rules: whole lots, at least `min_order_size`,
/// and worth at least `min_order_notional`, as the venue checks them. A
/// simulation reads the same limits from the recording's definition.
pub fn atlas_order_rules(definition: &MarketDefinition) -> Result<OrderSizeRules, String> {
    let parse_non_negative = |field: &str, text: &str| -> Result<f64, String> {
        text.parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or_else(|| format!("invalid ATLAS {field}: {text:?}"))
    };
    let lot = parse_non_negative("lot_size", &definition.lot_size)?;
    if lot <= 0.0 {
        return Err(format!("non-positive ATLAS lot_size: {:?}", definition.lot_size));
    }
    Ok(OrderSizeRules {
        size_units: Some(monte_market_data::replay::units_per_step(lot).unwrap_or(1.0 / lot)),
        min_notional: parse_non_negative("min_order_notional", &definition.min_order_notional)?,
        min_quantity: parse_non_negative("min_order_size", &definition.min_order_size)?,
    })
}

/// Connect to ATLAS and start the venue. Startup checks the market, tick and
/// key binding, cancels this writer's resting orders, and subscribes to the
/// account's orders; it places no order.
pub fn build_atlas_live_venue(
    venue_config: &VenueConfig,
) -> Result<(WorkerLiveExecutionVenue, OrderSizeRules), RuntimeBuildError> {
    let venue = atlas_venue_config(venue_config)?;
    let instrument = venue
        .instrument
        .clone()
        .ok_or(RuntimeBuildError::MissingField("venue.instrument"))?;
    let tick_size = venue
        .tick_size
        .ok_or(RuntimeBuildError::MissingField("venue.tick_size"))?;
    let market_id = venue
        .market_id
        .ok_or(RuntimeBuildError::MissingField("venue.market_id"))?;
    let account = atlas_account(venue).map_err(venue_error)?;
    let nonce_channel = venue.nonce_channel.unwrap_or(0);
    let private_key_hex =
        strategy_key::from_env_named(venue_config.private_key_env()).map_err(venue_error)?;
    let key_address = strategy_key::address(&private_key_hex).map_err(venue_error)?;
    // A channel's nonces are one writer's, and a market's position on an
    // account is one strategy's.
    crate::wallet_lock::claim_atlas_key_channel(&key_address, nonce_channel)?;
    crate::wallet_lock::claim_atlas_account_market(&account, market_id)?;
    let api_url = atlas_api_url(venue);
    let definition = fetch_definition_blocking(api_url, market_id).map_err(venue_error)?;
    let order_rules = atlas_order_rules(&definition).map_err(venue_error)?;
    let live = connect_atlas_live_venue(AtlasLiveConfig {
        instrument,
        definition,
        tick_size,
        api_url: api_url.to_owned(),
        websocket_url: venue
            .websocket_url
            .clone()
            .unwrap_or_else(|| DEFAULT_WEBSOCKET_URL.to_owned()),
        chain_id: MAINNET_CHAIN_ID,
        account,
        private_key_hex,
        nonce_channel,
    })
    .map_err(|error| venue_error(error.to_string()))?;
    Ok((
        guard(
            live,
            venue.max_order_quantity,
            venue.max_order_quote_notional,
        ),
        order_rules,
    ))
}

fn venue_error(message: String) -> RuntimeBuildError {
    RuntimeBuildError::Venue(format!("ATLAS: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_venues::atlas::MarketKind;

    #[test]
    fn order_rules_come_from_the_market_definition() {
        let definition = MarketDefinition {
            schema_version: 1,
            instrument: "ATLAS.BTCUSDTP".to_owned(),
            market_id: 4294967297,
            kind: MarketKind::Perp,
            venue_symbol: "BTCUSDT-PERP".to_owned(),
            base: "BTC".to_owned(),
            quote: "USDT".to_owned(),
            tick_size: "1".to_owned(),
            lot_size: "0.00001".to_owned(),
            min_order_size: "0.00001".to_owned(),
            max_order_size: "100".to_owned(),
            min_order_notional: "10".to_owned(),
            max_order_notional: "500000".to_owned(),
            multiplier: "1".to_owned(),
            aggressive_collar_bps: 125,
        };
        let rules = atlas_order_rules(&definition).unwrap();
        assert_eq!(rules.size_units, Some(100_000.0));
        assert_eq!(rules.min_quantity, 0.00001);
        assert_eq!(rules.min_notional, 10.0);
        assert!(!rules.meets_minimum(0.0001, 70_000.0));
        assert!(rules.meets_minimum(0.001, 70_000.0));

        let mut large_lot = definition;
        large_lot.lot_size = "100".to_owned();
        let rules = atlas_order_rules(&large_lot).unwrap();
        assert_eq!(rules.size_units, Some(0.01));
        assert!(rules.is_on_grid(300.0));
        assert!(!rules.is_on_grid(150.0));
    }
}
