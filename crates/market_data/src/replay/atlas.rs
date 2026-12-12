use super::continuation::ReplayContinuation;
use super::level_archive::{LevelArchive, load_level_packets};
use super::recorded_markets::find_market_dir;
use crate::level_events::ArchivedTradeSide;
use anyhow::Result;
use monte_core::{InstrumentId, Timestamp};
use monte_engine::MarketDataPacket;
use std::path::{Path, PathBuf};

#[cfg(feature = "profiling")]
use super::HistoricalReplayProfile;

const ARCHIVE: LevelArchive = LevelArchive {
    // The `trades` stream's `side` is the aggressor's.
    trade_side: ArchivedTradeSide::Aggressor,
    // ATLAS archives no trade type: every trade printed on the book.
    book_trade_type: None,
    // It snapshots on subscribe, and again only after a gap.
    seeds_from_snapshot: false,
};

pub(crate) struct AtlasHistoricalSource;

impl AtlasHistoricalSource {
    pub(crate) fn load_packets(
        &self,
        market_data_root: &Path,
        instrument: &InstrumentId,
        start_ns: Timestamp,
        end_ns: Timestamp,
        require_end_coverage: bool,
        continuation: Option<&mut ReplayContinuation>,
        #[cfg(feature = "profiling")] profile: Option<&mut HistoricalReplayProfile>,
    ) -> Result<Vec<MarketDataPacket>> {
        load_level_packets(
            &ARCHIVE,
            &self.market_dir(market_data_root, instrument)?,
            instrument,
            start_ns,
            end_ns,
            require_end_coverage,
            continuation,
            #[cfg(feature = "profiling")]
            profile,
        )
    }

    /// The market directory `instrument` is recorded in, named by its newest
    /// segment header.
    fn market_dir(&self, market_data_root: &Path, instrument: &InstrumentId) -> Result<PathBuf> {
        find_market_dir(
            market_data_root,
            "atlas",
            &["perp", "spot"],
            "ATLAS",
            instrument.as_str(),
        )
    }
}
