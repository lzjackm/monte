//! Conversion from decoded venue quantities to underlying units.
use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path, sync::OnceLock};

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentMetadata {
    /// Applied after the venue's wire-format decimal/lot decoding.
    pub quantity_multiplier: f64,
}

#[derive(Debug)]
pub struct InstrumentMetadataCatalog {
    instruments: BTreeMap<String, InstrumentMetadata>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetadataFile {
    schema_version: u32,
    instruments: BTreeMap<String, InstrumentMetadata>,
}

/// Venues that state every quantity in base units, so their instruments
/// need no entry: Hyperliquid's `sz` is in the coin, for perps and spot
/// alike. Binance spot and USD-M, and Bybit spot and linear, state quantities
/// in the base asset; their resolvers refuse every other kind of market
/// (Binance COIN-M and delivery contracts, Bybit inverse and dated futures),
/// whose sizes are contracts. Coinbase and Kraken record only spot products
/// (Kraken's resolver refuses a pair whose `lot` is not `unit`), Lighter's
/// resolver refuses a market whose size `multiplier` is not 1, and so does
/// ATLAS's, HelloTrade's
/// refuses an instrument carrying a contract size, and Databento's records
/// only US equity datasets, which size in shares. KURU1, KURU2, and Crystal
/// decode a size by the base token's own precision (`size_precision`, a
/// divisor of `10^base_decimals`), and Perpl by the perpetual's lot decimals,
/// which count the asset.
const BASE_UNIT_VENUES: &[&str] = &[
    monte_venues::aftermath_perps::definition::VENUE,
    monte_venues::atlas::VENUE,
    monte_venues::hyperliquid::VENUE,
    monte_venues::binance::VENUE,
    monte_venues::bitget::VENUE,
    monte_venues::bybit::VENUE,
    monte_venues::cdc::VENUE,
    monte_venues::coinbase::VENUE,
    monte_venues::extended::VENUE,
    monte_venues::kraken::VENUE,
    monte_venues::lighter::VENUE,
    monte_venues::hellotrade::market::VENUE,
    monte_venues::kuru::definition::CURRENT_VENUE,
    monte_venues::kuru2::definition::VENUE,
    monte_venues::crystal::definition::VENUE,
    monte_venues::perpl::definition::VENUE,
    monte_venues::polymarket::VENUE,
    monte_venues::univ3::definition::VENUE,
    monte_venues::univ4::definition::VENUE,
    monte_venues::upbit::VENUE,
    // No sizes: each side replays at `pyth::NOMINAL_QUANTITY` base units.
    monte_venues::pyth::VENUE,
    monte_venues::travix::VENUE,
];

/// Venues where an instrument can size in contracts, and which of their
/// instruments do: each of those needs an entry, and a missing one is an
/// error in replay and live consumption alike. Gate USDT perpetuals size in
/// contracts of `quanto_multiplier` base units, KuCoin linear perpetuals in
/// contracts of `unitSize` base units, and OKX swaps in contracts of `ctVal`
/// base units; all three naming rules end a perpetual's symbol, and only a
/// perpetual's, with `P`, while spot sizes in the base.
///
/// A venue in neither list is an error: a new venue has to choose.
const CONTRACT_SIZED_VENUES: &[(&str, fn(&str) -> bool)] = &[
    (
        monte_venues::gate::VENUE,
        monte_venues::gate::sizes_in_contracts,
    ),
    (
        monte_venues::kucoin::VENUE,
        monte_venues::kucoin::sizes_in_contracts,
    ),
    (
        monte_venues::okx::VENUE,
        monte_venues::okx::sizes_in_contracts,
    ),
];

/// How an instrument's quantities are stated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantityUnits {
    /// Always base units: the multiplier is 1 unless an entry says otherwise.
    Base,
    /// Possibly contracts: the instrument needs an entry.
    Contracts,
}

/// How `instrument`'s venue states its quantities, or an error for a venue in
/// neither [`BASE_UNIT_VENUES`] nor [`CONTRACT_SIZED_VENUES`].
pub fn quantity_units(instrument: &str) -> Result<QuantityUnits> {
    let instrument = monte_core::canonical_id(instrument);
    let instrument = instrument.as_ref();
    let (venue, symbol) = instrument
        .split_once('.')
        .with_context(|| format!("invalid instrument ID {instrument}"))?;
    if BASE_UNIT_VENUES.contains(&venue) || monte_venues::databento::is_venue(venue) {
        return Ok(QuantityUnits::Base);
    }
    let (_, sizes_in_contracts) = CONTRACT_SIZED_VENUES
        .iter()
        .find(|(listed, _)| *listed == venue)
        .with_context(|| {
            format!(
                "venue {venue} of {instrument} is in neither BASE_UNIT_VENUES nor \
                 CONTRACT_SIZED_VENUES in instrument_metadata.rs: add it to the one that \
                 says how it sizes quantities"
            )
        })?;
    Ok(if sizes_in_contracts(symbol) {
        QuantityUnits::Contracts
    } else {
        QuantityUnits::Base
    })
}

impl InstrumentMetadataCatalog {
    pub fn from_json(raw: &str) -> Result<Self> {
        let file: MetadataFile =
            serde_json::from_str(raw).context("invalid instrument metadata")?;
        ensure!(
            file.schema_version == 1,
            "unsupported instrument metadata schema"
        );
        for (instrument, metadata) in &file.instruments {
            ensure!(
                instrument
                    .split_once('.')
                    .is_some_and(|(e, s)| !e.is_empty() && !s.is_empty()),
                "invalid metadata instrument {instrument}"
            );
            ensure!(
                metadata.quantity_multiplier.is_finite() && metadata.quantity_multiplier > 0.0,
                "quantity_multiplier must be finite and positive: {instrument}"
            );
        }
        Ok(Self {
            instruments: file.instruments,
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::from_json(
            &fs::read_to_string(path)
                .with_context(|| format!("read instrument metadata {}", path.display()))?,
        )
    }

    /// Overrides contain the full catalog, not a patch. Loaded once per process.
    pub fn configured() -> Result<&'static Self> {
        static CATALOG: OnceLock<std::result::Result<InstrumentMetadataCatalog, String>> =
            OnceLock::new();
        CATALOG
            .get_or_init(|| {
                let result = match std::env::var_os("INSTRUMENT_METADATA_PATH") {
                    Some(path) => Self::load(Path::new(&path)),
                    None => Self::from_json(include_str!("../config/instrument-metadata.json")),
                };
                result.map_err(|e| format!("{e:#}"))
            })
            .as_ref()
            .map_err(|e| anyhow!("{e}"))
    }

    pub fn instruments(&self) -> impl Iterator<Item = &str> {
        self.instruments.keys().map(String::as_str)
    }

    pub fn get(&self, instrument: &str) -> Result<InstrumentMetadata> {
        self.instruments.get(instrument).copied().with_context(|| {
            format!(
                "missing instrument metadata for {instrument}: add its quantity_multiplier \
                 to crates/market_data/config/instrument-metadata.json"
            )
        })
    }

    /// What one decoded unit of `instrument`'s quantities is in base units:
    /// the catalog entry, or 1 for an instrument whose venue always states
    /// base units, which needs no entry. An instrument that can size in
    /// contracts without an entry is an error, as is one whose venue says
    /// neither (see [`quantity_units`]).
    pub fn quantity_multiplier(&self, instrument: &str) -> Result<f64> {
        let instrument = monte_core::canonical_id(instrument);
        let instrument = instrument.as_ref();
        if let Some(metadata) = self.instruments.get(instrument) {
            return Ok(metadata.quantity_multiplier);
        }
        match quantity_units(instrument)? {
            QuantityUnits::Base => Ok(1.0),
            QuantityUnits::Contracts => Ok(self.get(instrument)?.quantity_multiplier),
        }
    }

    /// Refuse to record a contract-sized market whose entry is missing, or
    /// differs from `venue_multiplier`, the base units per contract the venue
    /// reports for it now. Replay and live consumers read only this catalog,
    /// so a recorder that went ahead would publish quantities they cannot
    /// scale, or scale wrongly.
    pub fn check_contract_multiplier(&self, instrument: &str, venue_multiplier: f64) -> Result<()> {
        let entry = self.instruments.get(instrument).with_context(|| {
            format!(
                "{instrument} sizes in contracts of {venue_multiplier} base units and \
                 instrument-metadata.json has no entry for it: add \
                 \"{instrument}\": {{\"quantity_multiplier\": {venue_multiplier}}} to \
                 crates/market_data/config/instrument-metadata.json"
            )
        })?;
        ensure!(
            entry.quantity_multiplier == venue_multiplier,
            "{instrument} sizes in contracts of {venue_multiplier} base units but \
             instrument-metadata.json says {}: fix its quantity_multiplier in \
             crates/market_data/config/instrument-metadata.json, and recompute what the old \
             value fed (see docs/reference/instrument-metadata.md)",
            entry.quantity_multiplier
        );
        Ok(())
    }

    /// Refuse to record a market whose sizes the venue does not confirm are
    /// base units unless the catalog has an entry for it.
    pub fn check_listed(&self, instrument: &str) -> Result<()> {
        self.get(instrument).map(|_| ())
    }
}

#[cfg(test)]
mod tests;
