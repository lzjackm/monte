use monte_core::venue_capabilities::venue_capabilities;
use monte_core::{InstrumentId, SignalId, StrategyId};
use serde::{Deserialize, Deserializer, de};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub mod aftermath_perps;
mod actor_config;
mod atlas;
mod component_config;
mod iteration_validation;
mod price_collar;
mod trading_hours;
mod validation;
mod venues;

pub use aftermath_perps::{
    AftermathBuilderCodeConfig, AftermathCapabilityRole, AftermathFeedMode, AftermathIocOrderType,
    AftermathPerpsVenueConfig, DEFAULT_AFPERPS_MAX_GAS_BUDGET_MIST,
};
pub use actor_config::{
    ActorConfig, ActorFields, AggressorConfig, IterationConfig, PriceChangeMode, QuoterConfig,
};
pub use atlas::AtlasVenueConfig;
pub use component_config::{
    FeedConfig, GlobalPositionProjectorConfig, LookaheadConfig, PnlMonitorParams, SamplerConfig,
    SignalConfig,
};
pub use trading_hours::{TradingHours, TradingHoursError, TradingHoursStatus};
pub use venues::*;

use price_collar::validate_max_order_price_deviation_bps;
pub use validation::{ConfigError, ValidationError, ValidationRegistry};
use validation::{
    finish_validation, validate_actors, validate_feed_settings, validate_feeds,
    validate_global_position_projectors, validate_lookaheads, validate_max_feed_silence,
    validate_optional_non_negative_number, validate_output_format, validate_output_signals,
    validate_pnl_mark_signal, validate_pnl_monitor_params, validate_post_trade, validate_samplers,
    validate_signals, validate_strategy_id, validate_strategy_venue_compatibility, validate_venues,
};

/// A live strategy's runtime config. It trades one venue per instrument its
/// actors trade: `"venue": {...}` for one, or `"venues": [...]` for several.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawRuntimeConfig")]
pub struct RuntimeConfig {
    pub strategy_id: Option<StrategyId>,
    /// Each venue traded, at least one. Every actor's instrument is exactly
    /// one venue's.
    pub venues: Vec<VenueConfig>,
    pub strategy: StrategyConfig,
    pub post_trade: Option<PostTradeConfig>,
    /// Which blocks the live stream of an on-chain venue's feeds follows.
    /// Off-chain feeds are unaffected.
    pub onchain_blocks: OnchainBlocks,
    /// Live only: how many seconds a feed may go without an envelope before
    /// the runtime marks it stale, for feeds that should not use the default.
    /// See docs/architecture/feed-validity.md.
    pub max_feed_silence_seconds: BTreeMap<InstrumentId, f64>,
    /// Whether the file listed its venues (`venues`) rather than naming one
    /// (`venue`); validation errors name a venue the way the file did.
    listed_venues: bool,
}

/// `runtime.json` as written: one `venue` or a `venues` list.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRuntimeConfig {
    #[serde(default)]
    strategy_id: Option<StrategyId>,
    #[serde(default)]
    venue: Option<VenueConfig>,
    #[serde(default)]
    venues: Option<Vec<VenueConfig>>,
    #[serde(deserialize_with = "deserialize_strategy")]
    strategy: StrategyConfig,
    #[serde(default)]
    post_trade: Option<PostTradeConfig>,
    #[serde(default)]
    onchain_blocks: OnchainBlocks,
    #[serde(default)]
    max_feed_silence_seconds: BTreeMap<InstrumentId, f64>,
}

impl TryFrom<RawRuntimeConfig> for RuntimeConfig {
    type Error = String;

    fn try_from(raw: RawRuntimeConfig) -> Result<Self, Self::Error> {
        let (venues, listed_venues) = match (raw.venue, raw.venues) {
            (Some(venue), None) => (vec![venue], false),
            (None, Some(venues)) => (venues, true),
            (Some(_), Some(_)) => return Err("set venue or venues, not both".to_owned()),
            (None, None) => return Err("missing field `venue` (or `venues`)".to_owned()),
        };
        Ok(Self {
            strategy_id: raw.strategy_id,
            venues,
            strategy: raw.strategy,
            post_trade: raw.post_trade,
            onchain_blocks: raw.onchain_blocks,
            max_feed_silence_seconds: raw.max_feed_silence_seconds,
            listed_venues,
        })
    }
}

/// Which blocks a live strategy's on-chain feeds follow, as
/// `"onchain_blocks"` in `runtime.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnchainBlocks {
    /// Finalized blocks, on the live stream's `default` channel: what replay
    /// and simulation see.
    #[default]
    Finalized,
    /// Proposed blocks, on the `proposed` channel: about 0.55 s sooner, but a
    /// proposal that is abandoned (about once every 2.4 days on mainnet) has
    /// already shown its trades, and its book is replaced by a re-seed.
    Proposed,
}

impl OnchainBlocks {
    /// The live stream channel an on-chain feed subscribes to.
    pub fn channel(self) -> &'static str {
        match self {
            Self::Finalized => "default",
            Self::Proposed => "proposed",
        }
    }
}

impl RuntimeConfig {
    pub fn from_json(input: &str) -> Result<Self, ConfigError> {
        Self::from_json_with_registry(input, &ValidationRegistry::default())
    }

    pub fn from_json_with_registry(
        input: &str,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        let config = serde_json::from_str(input)?;
        Self::validate_and_return(config, registry)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_with_registry(&ValidationRegistry::default())
    }

    pub fn validate_with_registry(&self, registry: &ValidationRegistry) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        validate_strategy_id(self.strategy_id.as_ref(), &mut errors);
        if let Err(ConfigError::Validation(mut strategy_errors)) =
            self.strategy.validate_with_registry(registry)
        {
            errors.append(&mut strategy_errors);
        }
        validate_venues(&self.venues, self.listed_venues, &mut errors);
        validate_post_trade(self.post_trade.as_ref(), &mut errors);
        validate_max_feed_silence(
            &self.max_feed_silence_seconds,
            &self.strategy.feeds,
            &mut errors,
        );
        validate_strategy_venue_compatibility(
            &self.strategy,
            &self.venues,
            self.listed_venues,
            &mut errors,
        );
        finish_validation(errors)
    }

    /// The venue that trades `instrument`, if any.
    pub fn venue_for(&self, instrument: &InstrumentId) -> Option<&VenueConfig> {
        self.venues
            .iter()
            .find(|venue| venue.instrument() == Some(instrument))
    }

    /// The config path of venue `index`, as the file names it: `venue` or
    /// `venues[index]`.
    pub fn venue_path(&self, index: usize) -> String {
        validation::venue_path(self.listed_venues, index)
    }

    fn validate_and_return(
        config: Self,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        config.validate_with_registry(registry)?;
        Ok(config)
    }
}

/// The environment variable a venue's signing key is read from when its
/// config sets no `private_key_env`.
pub const DEFAULT_PRIVATE_KEY_ENV: &str = "STRATEGY_PRIVATE_KEY";

/// How a venue uses its signing key, which decides what else may sign with
/// the same key.
mod key_use;
pub use key_use::KeyUse;

#[derive(Clone, Debug, PartialEq)]
pub enum VenueConfig {
    AftermathPerps(AftermathPerpsVenueConfig),
    /// An ATLAS perp, traded with an instruction key bound to the account.
    Atlas(AtlasVenueConfig),
    /// Kuru's second-generation spot protocol. Besides the market, it takes
    /// `order_entry` (`relay`, the default, or `direct`) and `account_id`, the
    /// AccountCore account to trade: required for `relay`; for `direct` it
    /// defaults to the signer's own root account.
    Kuru2(KuruVenueConfig),
    Crystal(CrystalVenueConfig),
    Extended(ExtendedVenueConfig),
    HelloTrade(HelloTradeVenueConfig),
    Hyperliquid(HyperliquidVenueConfig),
    Kraken(KrakenVenueConfig),
    Lighter(LighterVenueConfig),
    Okx(OkxVenueConfig),
    Coinbase(CoinbaseVenueConfig),
    Perpl(PerplVenueConfig),
    Binance(BinanceVenueConfig),
    Bybit(BybitVenueConfig),
    Travix(TravixVenueConfig),
    Polymarket(PolymarketVenueConfig),
    Univ3(Univ3VenueConfig),
    Univ4(Univ4VenueConfig),
}

impl<'de> Deserialize<'de> for VenueConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut value = Value::deserialize(deserializer)?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| de::Error::custom("venue must be an object"))?;
        let venue_type = object
            .remove("type")
            .ok_or_else(|| de::Error::custom("venue.type: missing string field"))?;
        let venue_type = venue_type
            .as_str()
            .ok_or_else(|| de::Error::custom("venue.type: must be a string"))?;
        reject_fee_fields(venue_type, object).map_err(de::Error::custom)?;
        let body = Value::Object(object.clone());
        match venue_type {
            "AftermathPerps" => serde_json::from_value(body).map(Self::AftermathPerps),
            "Atlas" => serde_json::from_value(body).map(Self::Atlas),
            "Kuru2" => serde_json::from_value(body).map(Self::Kuru2),
            "Crystal" => serde_json::from_value(body).map(Self::Crystal),
            "Extended" => serde_json::from_value(body).map(Self::Extended),
            "HelloTrade" => serde_json::from_value(body).map(Self::HelloTrade),
            "Hyperliquid" => serde_json::from_value(body).map(Self::Hyperliquid),
            "Kraken" => serde_json::from_value(body).map(Self::Kraken),
            "Lighter" => serde_json::from_value(body).map(Self::Lighter),
            "Okx" => serde_json::from_value(body).map(Self::Okx),
            "Coinbase" => serde_json::from_value(body).map(Self::Coinbase),
            "Perpl" => serde_json::from_value(body).map(Self::Perpl),
            "Binance" => serde_json::from_value(body).map(Self::Binance),
            "Bybit" => serde_json::from_value(body).map(Self::Bybit),
            "Travix" => serde_json::from_value(body).map(Self::Travix),
            "Polymarket" => serde_json::from_value(body).map(Self::Polymarket),
            "Univ3" => serde_json::from_value(body).map(Self::Univ3),
            "Univ4" => serde_json::from_value(body).map(Self::Univ4),
            other => return Err(de::Error::custom(format!("unknown venue type {other}"))),
        }
        .map_err(de::Error::custom)
    }
}

/// Fee settings a venue config may not hold. A live config sets fees only
/// on a venue whose fills do not report them (`fills_report_fees` in
/// `monte_core::venue_capabilities`); elsewhere a fee setting would change
/// nothing, and whoever set it would think it did. HelloTrade's fees were
/// once fractions of notional and are now bps, so an old name is refused
/// rather than read 10,000 times too small.
fn reject_fee_fields(venue_type: &str, venue: &Map<String, Value>) -> Result<(), String> {
    let set = [
        "maker_fee_bps",
        "taker_fee_bps",
        "maker_fee_rate",
        "taker_fee_rate",
    ]
    .into_iter()
    .find(|field| venue.contains_key(*field));
    let Some(field) = set else {
        return Ok(());
    };
    // A venue type is its venue ID in another case: `Kuru2` trades `KURU2`
    // (except `AftermathPerps`, whose venue ID is `AFPERPS`).
    let venue_id = match venue_type {
        "AftermathPerps" => "AFPERPS",
        other => other,
    };
    if venue_capabilities(&venue_id.to_ascii_uppercase()).fills_report_fees {
        return Err(format!(
            "venue.{field}: {venue_type} fills report their own fee, so it is not configurable"
        ));
    }
    match field.strip_suffix("_rate") {
        Some(side) => Err(format!(
            "venue.{field}: renamed {side}_bps, in bps (0.0002 is 2)"
        )),
        None => Ok(()),
    }
}

impl VenueConfig {
    pub fn venue_type(&self) -> &'static str {
        match self {
            Self::AftermathPerps(_) => "AftermathPerps",
            Self::Atlas(_) => "Atlas",
            Self::Kuru2(_) => "Kuru2",
            Self::Crystal(_) => "Crystal",
            Self::Extended(_) => "Extended",
            Self::HelloTrade(_) => "HelloTrade",
            Self::Hyperliquid(_) => "Hyperliquid",
            Self::Kraken(_) => "Kraken",
            Self::Lighter(_) => "Lighter",
            Self::Okx(_) => "Okx",
            Self::Coinbase(_) => "Coinbase",
            Self::Perpl(_) => "Perpl",
            Self::Binance(_) => "Binance",
            Self::Bybit(_) => "Bybit",
            Self::Travix(_) => "Travix",
            Self::Polymarket(_) => "Polymarket",
            Self::Univ3(_) => "Univ3",
            Self::Univ4(_) => "Univ4",
        }
    }

    pub fn instrument(&self) -> Option<&InstrumentId> {
        match self {
            Self::AftermathPerps(config) => config.instrument.as_ref(),
            Self::Atlas(config) => config.instrument.as_ref(),
            Self::Kuru2(config) => config.instrument.as_ref(),
            Self::Crystal(config) => config.instrument.as_ref(),
            Self::Extended(config) => config.instrument.as_ref(),
            Self::HelloTrade(config) => config.instrument.as_ref(),
            Self::Hyperliquid(config) => config.instrument.as_ref(),
            Self::Kraken(config) => config.instrument.as_ref(),
            Self::Lighter(config) => config.instrument.as_ref(),
            Self::Okx(config) => config.instrument.as_ref(),
            Self::Coinbase(config) => config.instrument.as_ref(),
            Self::Perpl(config) => config.instrument.as_ref(),
            Self::Binance(config) => config.instrument.as_ref(),
            Self::Bybit(config) => config.instrument.as_ref(),
            Self::Travix(config) => config.instrument.as_ref(),
            Self::Polymarket(config) => config.instrument.as_ref(),
            Self::Univ3(config) => config.instrument.as_ref(),
            Self::Univ4(config) => config.instrument.as_ref(),
        }
    }

    /// The price tick the strategy engine rounds quotes to.
    /// The spot venue's `target_base_quantity`; `None` on a perpetual or
    /// when unset.
    pub fn target_base_quantity(&self) -> Option<f64> {
        match self {
            Self::Kuru2(venue) => venue.target_base_quantity,
            Self::Crystal(venue) => venue.target_base_quantity,
            Self::Extended(venue) => venue.target_base_quantity,
            Self::Kraken(venue) => venue.target_base_quantity,
            Self::Okx(venue) => venue.target_base_quantity,
            Self::Binance(venue) => venue.target_base_quantity,
            Self::Bybit(venue) if venue.category == Some(BybitCategoryConfig::Spot) => {
                venue.target_base_quantity
            }
            Self::Coinbase(venue) => venue.target_base_quantity,
            Self::Polymarket(venue) => venue.target_base_quantity,
            Self::Univ3(venue) => venue.target_base_quantity,
            Self::Univ4(venue) => venue.target_base_quantity,
            Self::AftermathPerps(_)
            | Self::Atlas(_)
            | Self::Bybit(_)
            | Self::HelloTrade(_)
            | Self::Hyperliquid(_)
            | Self::Lighter(_)
            | Self::Perpl(_)
            | Self::Travix(_) => None,
        }
    }

    /// The environment variable holding the key this venue signs with:
    /// `private_key_env`, or `STRATEGY_PRIVATE_KEY` when unset. Venues of one
    /// strategy share a key only where their nonces cannot collide (see
    /// [`KeyUse::can_share`]).
    pub fn private_key_env(&self) -> &str {
        self.configured_private_key_env()
            .unwrap_or(DEFAULT_PRIVATE_KEY_ENV)
    }

    /// Whether the venue signs with `private_key_env` (`STRATEGY_PRIVATE_KEY`):
    /// a Perpl venue whose orders are forwarded, or an OKX, Binance, or Bybit
    /// venue (which sign with API keys and secrets), holds none.
    pub fn signs_with_key(&self) -> bool {
        !matches!(self, Self::Okx(_) | Self::Binance(_) | Self::Bybit(_))
            && !matches!(self, Self::Perpl(config) if config.forwarded())
    }

    /// How the venue uses its signing key; see [`KeyUse`].
    pub fn key_use(&self) -> KeyUse {
        match self {
            Self::Kuru2(config) => match config.params.get("order_entry").and_then(Value::as_str) {
                Some("direct") => KeyUse::AccountNonce,
                _ => KeyUse::RelayIntents,
            },
            Self::Crystal(_) | Self::Perpl(_) | Self::Univ3(_) | Self::Univ4(_) => {
                KeyUse::AccountNonce
            }
            Self::AftermathPerps(_)
            | Self::Atlas(_)
            | Self::Extended(_)
            | Self::HelloTrade(_)
            | Self::Hyperliquid(_)
            | Self::Kraken(_)
            | Self::Lighter(_)
            | Self::Okx(_)
            | Self::Binance(_)
            | Self::Bybit(_)
            | Self::Coinbase(_)
            | Self::Travix(_)
            | Self::Polymarket(_) => KeyUse::Unshared,
        }
    }

    /// `private_key_env` as configured, `None` when it is left to default.
    pub fn configured_private_key_env(&self) -> Option<&str> {
        match self {
            Self::AftermathPerps(config) => config.private_key_env.as_deref(),
            Self::Atlas(config) => config.private_key_env.as_deref(),
            Self::Kuru2(config) => config.private_key_env.as_deref(),
            Self::Crystal(config) => config.private_key_env.as_deref(),
            Self::Extended(config) => config.private_key_env.as_deref(),
            Self::HelloTrade(config) => config.private_key_env.as_deref(),
            Self::Hyperliquid(config) => config.private_key_env.as_deref(),
            Self::Kraken(config) => config.private_key_env.as_deref(),
            Self::Lighter(config) => config.private_key_env.as_deref(),
            Self::Okx(_) | Self::Binance(_) | Self::Bybit(_) => None,
            Self::Coinbase(config) => config.private_key_env.as_deref(),
            Self::Perpl(config) => config.private_key_env.as_deref(),
            Self::Travix(config) => config.private_key_env.as_deref(),
            Self::Polymarket(config) => config.private_key_env.as_deref(),
            Self::Univ3(config) => config.private_key_env.as_deref(),
            Self::Univ4(config) => config.private_key_env.as_deref(),
        }
    }

    pub fn tick_size(&self) -> Option<f64> {
        match self {
            Self::AftermathPerps(config) => config.tick_size,
            Self::Atlas(config) => config.tick_size,
            Self::Kuru2(config) => config.tick_size,
            Self::Crystal(config) => config.tick_size,
            Self::Extended(config) => config.tick_size,
            Self::HelloTrade(config) => config.tick_size,
            Self::Hyperliquid(config) => config.tick_size,
            Self::Kraken(config) => config.tick_size,
            Self::Lighter(config) => config.tick_size,
            Self::Okx(config) => config.tick_size,
            Self::Coinbase(config) => config.tick_size,
            Self::Perpl(config) => config.tick_size,
            Self::Binance(config) => config.tick_size,
            Self::Bybit(config) => config.tick_size,
            Self::Travix(config) => config.tick_size,
            Self::Polymarket(config) => config.tick_size,
            Self::Univ3(config) => config.tick_size,
            Self::Univ4(config) => config.tick_size,
        }
    }

    pub fn as_kuru2(&self) -> Option<&KuruVenueConfig> {
        match self {
            Self::Kuru2(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_atlas(&self) -> Option<&AtlasVenueConfig> {
        match self {
            Self::Atlas(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_crystal(&self) -> Option<&CrystalVenueConfig> {
        match self {
            Self::Crystal(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_extended(&self) -> Option<&ExtendedVenueConfig> {
        match self {
            Self::Extended(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_polymarket(&self) -> Option<&PolymarketVenueConfig> {
        match self {
            Self::Polymarket(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_perpl(&self) -> Option<&PerplVenueConfig> {
        match self {
            Self::Perpl(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_hellotrade(&self) -> Option<&HelloTradeVenueConfig> {
        match self {
            Self::HelloTrade(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_lighter(&self) -> Option<&LighterVenueConfig> {
        match self {
            Self::Lighter(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_okx(&self) -> Option<&OkxVenueConfig> {
        match self {
            Self::Okx(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_coinbase(&self) -> Option<&CoinbaseVenueConfig> {
        match self {
            Self::Coinbase(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_hyperliquid(&self) -> Option<&HyperliquidVenueConfig> {
        match self {
            Self::Hyperliquid(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_kraken(&self) -> Option<&KrakenVenueConfig> {
        match self {
            Self::Kraken(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_binance(&self) -> Option<&BinanceVenueConfig> {
        match self {
            Self::Binance(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_bybit(&self) -> Option<&BybitVenueConfig> {
        match self {
            Self::Bybit(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_travix(&self) -> Option<&TravixVenueConfig> {
        match self {
            Self::Travix(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_univ3(&self) -> Option<&Univ3VenueConfig> {
        match self {
            Self::Univ3(config) => Some(config),
            _ => None,
        }
    }

    pub fn as_univ4(&self) -> Option<&Univ4VenueConfig> {
        match self {
            Self::Univ4(config) => Some(config),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct PostTradeConfig {
    #[serde(default)]
    pub async_queue_capacity: Option<usize>,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyConfig {
    #[serde(default, deserialize_with = "actor_config::deserialize_actors")]
    pub actors: Vec<ActorConfig>,
    #[serde(default)]
    pub signals: Vec<SignalConfig>,
    #[serde(default)]
    pub feeds: Vec<FeedConfig>,
    #[serde(default)]
    pub global_position_projectors: Vec<GlobalPositionProjectorConfig>,
    /// Removed fields, read only so strategy files that still set them to 0
    /// keep loading until they are rewritten; any other value is rejected. A
    /// live run starts from the account, and a simulation from its spec.
    #[serde(default, rename = "starting_position")]
    removed_starting_position: Option<f64>,
    #[serde(default, rename = "starting_positions")]
    removed_starting_positions: BTreeMap<InstrumentId, f64>,
    #[serde(default)]
    pub max_short_position: Option<f64>,
    /// Optional per-instrument price collar in basis points. When set for an
    /// instrument, `SubmitLimit`, `SubmitIoc`, and `ModifyLimit` intents whose
    /// price deviates further than this from the instrument's own book
    /// (excluding own resting orders) are blocked (`ModifyLimit` becomes a
    /// `Cancel`).
    #[serde(default)]
    pub max_order_price_deviation_bps: BTreeMap<InstrumentId, f64>,
    #[serde(default)]
    pub feed_settings: BTreeMap<InstrumentId, FeedSettings>,
    /// Written `pnl_valuation` before the glossary rename; strategy files on
    /// hosts may still say so, and both are read until they are rewritten.
    #[serde(default, alias = "pnl_valuation")]
    pub pnl_mark_signal: Option<PnlMarkSignalConfig>,
    #[serde(deserialize_with = "deserialize_pnl_monitor_params")]
    pub pnl_monitor_params: PnlMonitorParams,
    /// When the strategy may place orders. Outside them it only cancels;
    /// without them it may at any time.
    #[serde(default)]
    pub trading_hours: Option<TradingHours>,
}

/// The runtime config embeds the strategy file, so errors in it say so.
fn deserialize_strategy<'de, D>(deserializer: D) -> Result<StrategyConfig, D::Error>
where
    D: Deserializer<'de>,
{
    actor_config::from_value_at("strategy", Value::deserialize(deserializer)?)
}

fn deserialize_pnl_monitor_params<'de, D>(deserializer: D) -> Result<PnlMonitorParams, D::Error>
where
    D: Deserializer<'de>,
{
    actor_config::from_value_at("pnl_monitor_params", Value::deserialize(deserializer)?)
}

/// What a feed does with its market data, beyond subscribing to it. Keyed by
/// instrument so the feeds themselves stay generated.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedSettings {
    /// How far from the midpoint a level venue's feed keeps book levels, in
    /// basis points. `0` keeps every level. Order-by-order venues keep every
    /// level whatever this says.
    #[serde(default)]
    pub max_book_depth_bps: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PnlMarkSignalConfig {
    Single(SignalId),
    ByInstrument(BTreeMap<InstrumentId, SignalId>),
}

impl PnlMarkSignalConfig {
    pub fn single(signal_id: impl Into<SignalId>) -> Self {
        Self::Single(signal_id.into())
    }

    pub fn signal_ids(&self) -> Vec<(Option<&InstrumentId>, &SignalId)> {
        match self {
            Self::Single(signal_id) => vec![(None, signal_id)],
            Self::ByInstrument(signals) => signals
                .iter()
                .map(|(instrument, signal_id)| (Some(instrument), signal_id))
                .collect(),
        }
    }
}

impl<'de> Deserialize<'de> for PnlMarkSignalConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawPnlMarkSignalConfig {
            Single(SignalId),
            ByInstrument(BTreeMap<InstrumentId, SignalId>),
        }

        match RawPnlMarkSignalConfig::deserialize(deserializer)? {
            RawPnlMarkSignalConfig::Single(signal_id) => Ok(Self::Single(signal_id)),
            RawPnlMarkSignalConfig::ByInstrument(signals) => Ok(Self::ByInstrument(signals)),
        }
    }
}

impl StrategyConfig {
    /// Whether the file still names `starting_position` or
    /// `starting_positions`. Validation has already rejected any value but 0;
    /// the field only needs deleting.
    pub fn names_removed_starting_position(&self) -> bool {
        self.removed_starting_position.is_some() || !self.removed_starting_positions.is_empty()
    }

    pub fn from_json(input: &str) -> Result<Self, ConfigError> {
        Self::from_json_with_registry(input, &ValidationRegistry::default())
    }

    pub fn from_json_with_registry(
        input: &str,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        let config = serde_json::from_str(input)?;
        Self::validate_and_return(config, registry)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_with_registry(&ValidationRegistry::default())
    }

    pub fn validate_with_registry(&self, registry: &ValidationRegistry) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        let signal_graph = validate_signals(&self.signals, registry, &mut errors);
        let global_projectors =
            validate_global_position_projectors(&self.global_position_projectors, &mut errors);
        validate_actors(
            &self.actors,
            &signal_graph.signal_ids,
            &global_projectors,
            &mut errors,
        );
        validate_feeds(&self.feeds, &mut errors);
        validate_feed_settings(&self.feed_settings, &self.feeds, &mut errors);
        validate_removed_starting_positions(
            self.removed_starting_position,
            &self.removed_starting_positions,
            &mut errors,
        );
        validate_optional_non_negative_number(
            self.max_short_position,
            "max_short_position",
            &mut errors,
        );
        validate_max_order_price_deviation_bps(
            &self.max_order_price_deviation_bps,
            &self.actors,
            &self.feeds,
            &mut errors,
        );
        validate_pnl_mark_signal(
            self.pnl_mark_signal.as_ref(),
            self,
            "pnl_mark_signal",
            &mut errors,
        );
        validate_pnl_monitor_params(&self.pnl_monitor_params, &mut errors);
        finish_validation(errors)
    }

    fn validate_and_return(
        config: Self,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        config.validate_with_registry(registry)?;
        Ok(config)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StrategyRunConfig {
    pub strategy: StrategyConfig,
    #[serde(default)]
    pub init_ts: Option<Value>,
    pub start_ts: Value,
    pub end_ts: Value,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

impl StrategyRunConfig {
    pub fn from_json(input: &str) -> Result<Self, ConfigError> {
        Self::from_json_with_registry(input, &ValidationRegistry::default())
    }

    pub fn from_json_with_registry(
        input: &str,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        let config = serde_json::from_str(input)?;
        Self::validate_and_return(config, registry)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_with_registry(&ValidationRegistry::default())
    }

    pub fn validate_with_registry(&self, registry: &ValidationRegistry) -> Result<(), ConfigError> {
        self.strategy.validate_with_registry(registry)
    }

    fn validate_and_return(
        config: Self,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        config.validate_with_registry(registry)?;
        Ok(config)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SignalSamplingConfig {
    #[serde(default)]
    pub samplers: Vec<SamplerConfig>,
    #[serde(default)]
    pub signals: Vec<SignalConfig>,
    pub output_signals: Vec<SignalId>,
    #[serde(default)]
    pub lookaheads: Vec<LookaheadConfig>,
    #[serde(default)]
    pub feeds: Vec<FeedConfig>,
    #[serde(default)]
    pub feed_settings: BTreeMap<InstrumentId, FeedSettings>,
    #[serde(default)]
    pub init_ts: Option<Value>,
    #[serde(default)]
    pub start_ts: Option<Value>,
    #[serde(default)]
    pub end_ts: Option<Value>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub output_path: Option<String>,
    #[serde(default)]
    pub output_format: Option<String>,
}

impl SignalSamplingConfig {
    pub fn from_json(input: &str) -> Result<Self, ConfigError> {
        Self::from_json_with_registry(input, &ValidationRegistry::default())
    }

    pub fn from_json_with_registry(
        input: &str,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        let config = serde_json::from_str(input)?;
        Self::validate_and_return(config, registry)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_with_registry(&ValidationRegistry::default())
    }

    pub fn validate_with_registry(&self, registry: &ValidationRegistry) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        let signal_graph = validate_signals(&self.signals, registry, &mut errors);
        validate_output_signals(&self.output_signals, &signal_graph.signal_ids, &mut errors);
        validate_lookaheads(&self.lookaheads, &signal_graph.signal_ids, &mut errors);
        validate_samplers(
            &self.samplers,
            registry,
            &signal_graph.signal_ids,
            &mut errors,
        );
        validate_feeds(&self.feeds, &mut errors);
        validate_feed_settings(&self.feed_settings, &self.feeds, &mut errors);
        validate_output_format(self.output_format.as_deref(), &mut errors);
        finish_validation(errors)
    }

    fn validate_and_return(
        config: Self,
        registry: &ValidationRegistry,
    ) -> Result<Self, ConfigError> {
        config.validate_with_registry(registry)?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests;

/// A strategy config no longer sets where a run starts: live, the account
/// knows (a perpetual's position, a spot account's base balance against the
/// venue's `target_base_quantity`), and a simulation sets `starting_positions`
/// in its spec. Files that still say 0 load, so prod strategies keep
/// restarting until they are rewritten.
fn validate_removed_starting_positions(
    starting_position: Option<f64>,
    starting_positions: &BTreeMap<InstrumentId, f64>,
    errors: &mut Vec<ValidationError>,
) {
    const MOVED: &str = "was removed from the strategy config: a live run starts from the \
                         account, and a simulation sets starting_positions in its spec";
    if starting_position.is_some_and(|position| position != 0.0) {
        errors.push(ValidationError::new("starting_position", MOVED));
    }
    for (instrument, position) in starting_positions {
        if *position != 0.0 {
            errors.push(ValidationError::new(
                format!("starting_positions.{instrument}"),
                MOVED,
            ));
        }
    }
}
