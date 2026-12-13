//! The ATLAS order-entry venue's config and its validation.

use crate::validation::{
    ValidationError, validate_nonzero_options, validate_order_caps, validate_positive_option,
    validate_venue_instrument,
};
use monte_core::InstrumentId;
use serde::Deserialize;

/// An ATLAS perp, traded with orders an instruction key signs and sent over
/// ATLAS's trading websocket. The market's units and minimums are read from
/// `atlas.getSymbols` at startup. The key is the instruction key's private
/// key (32 bytes of hex), from `private_key_env`; the account's owner binds
/// it with `setInstructionKey` (Full scope, increasing nonces) beforehand,
/// and this venue never holds the owner key.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtlasVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to: a whole number of the market's.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// The market's `marketId`, e.g. 4294967297 for the BTC perp. Required.
    #[serde(default)]
    pub market_id: Option<u64>,
    /// The account traded, `0x` and 40 hex digits. Required.
    #[serde(default)]
    pub account: Option<String>,
    /// The nonce channel this venue signs on, 0 to 3; defaults to 0. Each
    /// writer on one instruction key needs its own channel. Startup and
    /// shutdown cancels take only orders placed on this channel.
    #[serde(default)]
    pub nonce_channel: Option<u8>,
    /// Defaults to `https://api.atlas.layerzero.network`.
    #[serde(default)]
    pub api_url: Option<String>,
    /// Defaults to `wss://ws.atlas.layerzero.network`.
    #[serde(default)]
    pub websocket_url: Option<String>,
    /// How long graceful shutdown waits for cancels to be confirmed.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_order_quantity: Option<f64>,
    #[serde(default)]
    pub max_order_quote_notional: Option<f64>,
    /// The environment variable holding the instruction key; defaults to
    /// `STRATEGY_PRIVATE_KEY`.
    #[serde(default)]
    pub private_key_env: Option<String>,
}

pub(crate) fn validate_atlas_venue(venue: &AtlasVenueConfig, errors: &mut Vec<ValidationError>) {
    validate_venue_instrument(venue.instrument.as_ref(), "ATLAS.", "Atlas", errors);
    if let Some(instrument) = venue.instrument.as_ref()
        && let Some(symbol) = instrument.as_str().strip_prefix("ATLAS.")
        && !monte_core::is_perp_symbol(symbol)
    {
        errors.push(ValidationError::new(
            "venue.instrument",
            "Atlas order entry supports perpetual instruments only (e.g. ATLAS.BTCUSDTP)",
        ));
    }
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    match venue.market_id {
        None => errors.push(ValidationError::new(
            "venue.market_id",
            "missing integer field",
        )),
        // A perp's marketId is 2^32 plus its ID; order entry trades perps.
        Some(id) if id >> 32 != 1 => errors.push(ValidationError::new(
            "venue.market_id",
            "must be a perp's marketId, such as 4294967297",
        )),
        Some(_) => {}
    }
    match venue.account.as_deref() {
        None => errors.push(ValidationError::new(
            "venue.account",
            "missing string field",
        )),
        Some(account)
            if !(account.len() == 42
                && account.starts_with("0x")
                && account[2..].bytes().all(|byte| byte.is_ascii_hexdigit())) =>
        {
            errors.push(ValidationError::new(
                "venue.account",
                "must be an address: 0x and 40 hex digits",
            ))
        }
        Some(_) => {}
    }
    if venue.nonce_channel.is_some_and(|channel| channel > 3) {
        errors.push(ValidationError::new(
            "venue.nonce_channel",
            "must be from 0 to 3",
        ));
    }
    if let Some(url) = venue.api_url.as_deref()
        && !(url.starts_with("https://") || url.starts_with("http://"))
    {
        errors.push(ValidationError::new(
            "venue.api_url",
            "must be an http:// or https:// URL",
        ));
    }
    if let Some(url) = venue.websocket_url.as_deref()
        && !(url.starts_with("wss://") || url.starts_with("ws://"))
    {
        errors.push(ValidationError::new(
            "venue.websocket_url",
            "must be a ws:// or wss:// URL",
        ));
    }
    validate_nonzero_options(
        &[(venue.shutdown_grace_secs, "venue.shutdown_grace_secs")],
        errors,
    );
    validate_order_caps(
        venue.max_order_quantity,
        venue.max_order_quote_notional,
        errors,
    );
}
