//! Historical market data replay readers.
//!
//! This module turns persisted exchange Avro files into `MarketDataPacket`s.
//! Signal sampling and historical strategy simulations should use this shared path
//! so exchange parsing and book reconstruction stay consistent.

mod atlas;
mod binance;
pub(crate) mod binance_book;
mod bitget;
mod bybit;
mod cdc;
mod coinbase;
pub(crate) mod continuation;
mod databento;
mod extended;
mod gate;
pub(crate) mod hellotrade;
pub(crate) mod hyperliquid;
mod kraken;
mod kucoin;
mod kuru;
pub(crate) mod level_archive;
mod lighter;
mod okx;
pub(crate) mod onchain;
mod polymarket;
#[cfg(feature = "profiling")]
mod profile;
mod pyth;
mod receive_time;
pub(crate) mod recorded_markets;
pub(crate) mod segments;
mod size_rules;
mod travix;
mod upbit;

#[cfg(feature = "profiling")]
pub(crate) use profile::{HistoricalReplayProfile, record_replay_avro_read, replay_profile_start};

/// For the Binance recorder's replay-seeding test.
#[cfg(test)]
pub(crate) use binance::load_test_packets as load_binance_test_packets;
/// For the Binance recorder's own round-trip test.
#[cfg(test)]
pub(crate) use binance::replay_archive_file as replay_binance_archive_file;
/// For the Bybit recorder's replay-seeding test.
#[cfg(test)]
pub(crate) use bybit::load_test_packets as load_bybit_test_packets;
/// For the Kraken recorder's archive test.
#[cfg(test)]
pub(crate) use kraken::load_test_packets as load_kraken_test_packets;

pub use size_rules::{RecordedSizeRules, recorded_base_asset, recorded_size_rules, units_per_step};

use crate::aftermath_perps::replay::AftermathPerpsHistoricalSource;
use crate::crystal::replay::CrystalHistoricalSource;
use crate::kuru2::replay::Kuru2HistoricalSource;
use crate::perpl::replay::PerplHistoricalSource;
use crate::recorder_common::env_var_any;
use monte_core::{InstrumentId, Side, Timestamp};
use monte_engine::{MarketDataPacket, MarketDataUpdate, SourceExchange};
use monte_feed::BlockchainAttrs;
use anyhow::{Result, anyhow, bail};
use atlas::AtlasHistoricalSource;
use binance::BinanceHistoricalSource;
use bitget::BitgetHistoricalSource;
use bybit::BybitHistoricalSource;
use cdc::CdcHistoricalSource;
use coinbase::CoinbaseHistoricalSource;
use continuation::ReplayContinuation;
use databento::DatabentoHistoricalSource;
use extended::ExtendedHistoricalSource;
use gate::GateHistoricalSource;
use hellotrade::HelloTradeHistoricalSource;
use hyperliquid::HyperliquidHistoricalSource;
use kraken::KrakenHistoricalSource;
use kucoin::KucoinHistoricalSource;
use kuru::KuruHistoricalSource;
use lighter::LighterHistoricalSource;
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use okx::OkxHistoricalSource;
use polymarket::PolymarketHistoricalSource;
use pyth::PythHistoricalSource;
use receive_time::ReceiveClock;
use travix::TravixHistoricalSource;
use upbit::UpbitHistoricalSource;
#[cfg(feature = "profiling")]
use std::cell::RefCell;
#[cfg(feature = "profiling")]
use std::time::Instant;
use std::{path::PathBuf, sync::mpsc, thread};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ChainPosition {
    pub(crate) block_number: u64,
    pub(crate) log_index: u64,
}

impl ChainPosition {
    pub(crate) fn from_attrs(attrs: &BlockchainAttrs) -> Self {
        Self {
            block_number: attrs.block_number,
            log_index: attrs.log_index,
        }
    }

    fn is_after(self, other: Self) -> bool {
        (self.block_number, self.log_index) > (other.block_number, other.log_index)
    }
}

const SNAPSHOT_INCREMENTAL_LOOKBACK_NS: i64 = 10 * 1_000_000_000;

/// The window a continuous replay reads at a time. Signal sampling and
/// strategy simulation share it: within a window a feed replays in file order,
/// so where an archive is out of order the window size shows in the output.
pub const CONTINUOUS_REPLAY_WINDOW_NS: Timestamp = 60 * 1_000_000_000;

#[derive(Clone)]
pub struct HistoricalMarketDataReader {
    market_data_root: PathBuf,
}

struct InstrumentReplayLoad {
    packets: Vec<MarketDataPacket>,
    #[cfg(feature = "profiling")]
    profile: HistoricalReplayProfile,
}

struct PacketStreamCursor {
    stream_index: usize,
    head: Option<MarketDataPacket>,
    tail: std::vec::IntoIter<MarketDataPacket>,
}

impl PacketStreamCursor {
    fn new(stream_index: usize, packets: Vec<MarketDataPacket>) -> Self {
        let mut tail = packets.into_iter();
        let head = tail.next();
        Self {
            stream_index,
            head,
            tail,
        }
    }

    fn timestamp(&self) -> Option<Timestamp> {
        self.head.as_ref().map(MarketDataPacket::timestamp)
    }

    fn pop(&mut self) -> Option<MarketDataPacket> {
        let packet = self.head.take()?;
        self.head = self.tail.next();
        Some(packet)
    }
}

/// Lazily merge already-loaded per-feed packet streams by packet timestamp.
///
/// The exchange readers preserve feed order within each stream. This iterator picks the lowest
/// timestamp currently available across streams, using the original feed order as a deterministic
/// tie-breaker, without materializing one combined packet vector.
pub struct HistoricalReplayPacketStream {
    cursors: Vec<PacketStreamCursor>,
    packet_count: usize,
    update_count: usize,
}

impl HistoricalReplayPacketStream {
    fn new(streams: Vec<Vec<MarketDataPacket>>) -> Self {
        let packet_count = streams.iter().map(Vec::len).sum();
        let update_count = streams
            .iter()
            .flat_map(|stream| stream.iter())
            .map(MarketDataPacket::len)
            .sum();
        let cursors = streams
            .into_iter()
            .enumerate()
            .map(|(stream_index, packets)| PacketStreamCursor::new(stream_index, packets))
            .collect();
        Self {
            cursors,
            packet_count,
            update_count,
        }
    }

    pub fn packet_count(&self) -> usize {
        self.packet_count
    }

    pub fn update_count(&self) -> usize {
        self.update_count
    }
}

impl Iterator for HistoricalReplayPacketStream {
    type Item = MarketDataPacket;

    fn next(&mut self) -> Option<Self::Item> {
        let stream_index = self
            .cursors
            .iter()
            .filter_map(|cursor| {
                cursor
                    .timestamp()
                    .map(|timestamp| (cursor.stream_index, timestamp))
            })
            .min_by_key(|(stream_index, timestamp)| (*timestamp, *stream_index))
            .map(|(stream_index, _)| stream_index)?;

        self.cursors[stream_index].pop()
    }
}

/// How many windows each feed's reader may load ahead of the consumer: enough
/// to keep loading off the consumer's path while it works on the current
/// window, so memory stays a few windows per feed.
const WINDOWS_READ_AHEAD: usize = 2;

/// The windows a continuous replay reads, in order: `chunk_ns` long from
/// `init_ns`, the last one cut at `end_ns`.
fn replay_windows(
    init_ns: Timestamp,
    end_ns: Timestamp,
    chunk_ns: Timestamp,
) -> impl Iterator<Item = (Timestamp, Timestamp)> {
    let mut next_start_ns = init_ns;
    std::iter::from_fn(move || {
        let start_ns = next_start_ns;
        let window_end_ns = start_ns.saturating_add(chunk_ns).min(end_ns);
        if window_end_ns <= start_ns {
            return None;
        }
        next_start_ns = window_end_ns;
        Some((start_ns, window_end_ns))
    })
}

/// One thread per feed, reading a continuous replay's windows in order ahead
/// of the consumer. Each carries its feed's continuation from one window to the
/// next, exactly as reading every feed afresh for each window would, so each
/// window's packets are the same; loading just overlaps the consumer's work on
/// earlier windows instead of stopping it.
struct WindowReaders {
    feeds: Vec<mpsc::Receiver<Result<InstrumentReplayLoad>>>,
}

impl WindowReaders {
    fn spawn(replay: &HistoricalReplayRun, chunk_ns: Timestamp) -> Result<Self> {
        #[cfg(feature = "profiling")]
        let profiling_enabled = replay.profile.borrow().enabled();
        let mut feeds = Vec::with_capacity(replay.instruments.len());
        for instrument in &replay.instruments {
            let (sender, receiver) = mpsc::sync_channel(WINDOWS_READ_AHEAD);
            let reader = replay.reader.clone();
            let instrument = instrument.clone();
            let (init_ns, end_ns) = (replay.init_ns, replay.end_ns);
            let require_end_coverage = replay.require_end_coverage;
            thread::Builder::new()
                .name(format!("replay {instrument}"))
                .spawn(move || {
                    let mut continuation = ReplayContinuation::default();
                    for (start_ns, window_end_ns) in replay_windows(init_ns, end_ns, chunk_ns) {
                        let load = load_instrument_replay_stream(
                            reader.clone(),
                            instrument.clone(),
                            start_ns,
                            window_end_ns,
                            require_end_coverage && window_end_ns == end_ns,
                            Some(&mut continuation),
                            #[cfg(feature = "profiling")]
                            profiling_enabled,
                        );
                        let failed = load.is_err();
                        // A dropped consumer stops the reader.
                        if sender.send(load).is_err() || failed {
                            return;
                        }
                    }
                })
                .map_err(|error| anyhow!("failed to start historical replay reader: {error}"))?;
            feeds.push(receiver);
        }
        Ok(Self { feeds })
    }

    /// Every feed's load of the next window, in feed order.
    fn next_window(&self) -> Result<Vec<InstrumentReplayLoad>> {
        self.feeds
            .iter()
            .map(|feed| {
                feed.recv()
                    .map_err(|_| anyhow!("historical replay reader stopped"))?
            })
            .collect()
    }
}

/// A continuous replay's packets, window by window.
pub struct HistoricalReplayChunkedPacketStream<'a> {
    /// Collects each window's load profile.
    #[cfg_attr(not(feature = "profiling"), allow(dead_code))]
    replay: &'a HistoricalReplayRun,
    windows: Box<dyn Iterator<Item = (Timestamp, Timestamp)>>,
    first_chunk: bool,
    current_chunk: std::vec::IntoIter<MarketDataPacket>,
    packet_count: usize,
    update_count: usize,
    error: Option<anyhow::Error>,
    readers: WindowReaders,
}

impl<'a> HistoricalReplayChunkedPacketStream<'a> {
    fn new(replay: &'a HistoricalReplayRun, chunk_ns: Timestamp) -> Result<Self> {
        if chunk_ns == 0 {
            bail!("historical replay chunk_ns must be positive");
        }
        Ok(Self {
            replay,
            windows: Box::new(replay_windows(replay.init_ns, replay.end_ns, chunk_ns)),
            first_chunk: true,
            current_chunk: Vec::new().into_iter(),
            packet_count: 0,
            update_count: 0,
            error: None,
            readers: WindowReaders::spawn(replay, chunk_ns)?,
        })
    }

    pub fn packet_count(&self) -> usize {
        self.packet_count
    }

    pub fn update_count(&self) -> usize {
        self.update_count
    }

    pub fn take_error(&mut self) -> Result<()> {
        if let Some(error) = self.error.take() {
            Err(error)
        } else {
            Ok(())
        }
    }

    fn load_next_chunk(&mut self) -> Result<bool> {
        for (chunk_start_ns, chunk_end_ns) in self.windows.by_ref() {
            let first_chunk = self.first_chunk;
            self.first_chunk = false;
            let mut streams = Vec::with_capacity(self.readers.feeds.len());
            for load in self.readers.next_window()? {
                #[cfg(feature = "profiling")]
                self.replay.profile.borrow_mut().merge_from(load.profile);
                streams.push(load.packets);
            }
            let stream = HistoricalReplayPacketStream::new(streams);
            let packets = stream
                .filter(|packet| {
                    let timestamp = packet.timestamp();
                    (first_chunk || timestamp >= chunk_start_ns) && timestamp < chunk_end_ns
                })
                .collect::<Vec<_>>();
            if packets.is_empty() {
                continue;
            }
            self.packet_count += packets.len();
            self.update_count += packets.iter().map(MarketDataPacket::len).sum::<usize>();
            self.current_chunk = packets.into_iter();
            return Ok(true);
        }
        Ok(false)
    }
}

impl Iterator for HistoricalReplayChunkedPacketStream<'_> {
    type Item = MarketDataPacket;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(packet) = self.current_chunk.next() {
                return Some(packet);
            }
            match self.load_next_chunk() {
                Ok(true) => {}
                Ok(false) => return None,
                Err(error) => {
                    self.error = Some(error);
                    return None;
                }
            }
        }
    }
}

fn load_instrument_replay_stream(
    reader: HistoricalMarketDataReader,
    instrument: InstrumentId,
    init_ns: Timestamp,
    end_ns: Timestamp,
    require_end_coverage: bool,
    mut continuation: Option<&mut ReplayContinuation>,
    #[cfg(feature = "profiling")] profiling_enabled: bool,
) -> Result<InstrumentReplayLoad> {
    #[cfg(feature = "profiling")]
    let instrument_start = profiling_enabled.then(Instant::now);
    #[cfg(feature = "profiling")]
    let mut profile = HistoricalReplayProfile::default();
    #[cfg(feature = "profiling")]
    profile.set_enabled(profiling_enabled);

    let packets = reader.load_packets_with_profile(
        &instrument,
        init_ns,
        end_ns,
        require_end_coverage,
        continuation.as_deref_mut(),
        #[cfg(feature = "profiling")]
        Some(&mut profile),
    )?;

    if let Some(state) = continuation {
        state.initialized = true;
    }
    #[cfg(feature = "profiling")]
    {
        if let Some(instrument_start) = instrument_start {
            profile.record_instrument_load(instrument_start.elapsed(), &packets);
        }
        Ok(InstrumentReplayLoad { packets, profile })
    }
    #[cfg(not(feature = "profiling"))]
    {
        Ok(InstrumentReplayLoad { packets })
    }
}

impl HistoricalMarketDataReader {
    /// A reader of the archive under `market_data_root`, else `MARKET_DATA_ROOT`
    /// or `DATA_DIR`, else `data`. Each instrument's market directory and
    /// definition come from the archive itself: segment headers, else
    /// sidecars (`recorded_markets`).
    pub fn new(market_data_root: Option<PathBuf>) -> Result<Self> {
        let market_data_root = market_data_root
            .or_else(|| env_var_any(&["MARKET_DATA_ROOT", "DATA_DIR"]).map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("data"));
        Ok(Self { market_data_root })
    }

    /// Load packets for one instrument in the order persisted in the underlying Avro files.
    ///
    /// This deliberately does not sort records. Multi-feed historical runs should use
    /// `HistoricalReplayRun`, which lazily merges per-feed packet streams at the run boundary.
    pub fn load_packets(
        &self,
        instrument: &InstrumentId,
        start_ns: Timestamp,
        end_ns: Timestamp,
    ) -> Result<Vec<MarketDataPacket>> {
        self.load_packets_with_profile(
            instrument,
            start_ns,
            end_ns,
            false,
            None,
            #[cfg(feature = "profiling")]
            None,
        )
    }

    fn load_packets_with_profile(
        &self,
        instrument: &InstrumentId,
        start_ns: Timestamp,
        end_ns: Timestamp,
        require_end_coverage: bool,
        continuation: Option<&mut ReplayContinuation>,
        #[cfg(feature = "profiling")] mut profile: Option<&mut HistoricalReplayProfile>,
    ) -> Result<Vec<MarketDataPacket>> {
        let (exchange, _) = instrument
            .as_str()
            .split_once('.')
            .ok_or_else(|| anyhow!("instrument must have exchange prefix: {instrument}"))?;
        let mut continuation = continuation;
        macro_rules! load {
            ($source:expr) => {
                $source.load_packets(
                    &self.market_data_root,
                    instrument,
                    start_ns,
                    end_ns,
                    require_end_coverage,
                    continuation.as_deref_mut(),
                    #[cfg(feature = "profiling")]
                    profile.as_deref_mut(),
                )
            };
        }
        let packets = match exchange {
            "KURU1" => load!(KuruHistoricalSource),
            "EXTENDED" => load!(ExtendedHistoricalSource),
            "ATLAS" => load!(AtlasHistoricalSource),
            "LIGHTER" => load!(LighterHistoricalSource),
            "HELLOTRADE" => load!(HelloTradeHistoricalSource),
            "TRAVIX" => TravixHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "HYPERLIQUID" => HyperliquidHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "COINBASE" => CoinbaseHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            monte_venues::pyth::VENUE => PythHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            venue if monte_venues::databento::is_venue(venue) => DatabentoHistoricalSource
                .load_packets(
                    &self.market_data_root,
                    instrument,
                    start_ns,
                    end_ns,
                    require_end_coverage,
                    continuation.as_deref_mut(),
                    #[cfg(feature = "profiling")]
                    profile.as_deref_mut(),
                ),
            "BYBIT" => BybitHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "BINANCE" => BinanceHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "BITGET" => BitgetHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "CDC" => CdcHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "GATE" => GateHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "KRAKEN" => KrakenHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "KUCOIN" => KucoinHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "OKX" => OkxHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "POLYMARKET" => PolymarketHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "UPBIT" => UpbitHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "PERPL" => PerplHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "AFPERPS" => AftermathPerpsHistoricalSource.load_packets(
                &self.market_data_root, instrument, start_ns, end_ns, require_end_coverage,
                continuation.as_deref_mut(), #[cfg(feature = "profiling")] profile.as_deref_mut(),
            ),
            "CRYSTAL" => CrystalHistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            "KURU2" => Kuru2HistoricalSource.load_packets(
                &self.market_data_root,
                instrument,
                start_ns,
                end_ns,
                require_end_coverage,
                continuation.as_deref_mut(),
                #[cfg(feature = "profiling")]
                profile.as_deref_mut(),
            ),
            monte_venues::univ3::definition::VENUE => {
                crate::clmm::replay::load_pool_packets::<crate::univ3::Univ3>(
                    &self.market_data_root,
                    instrument,
                    start_ns,
                    end_ns,
                    require_end_coverage,
                    continuation.as_deref_mut(),
                )
            }
            monte_venues::univ4::definition::VENUE => {
                crate::clmm::replay::load_pool_packets::<crate::univ4::Univ4>(
                    &self.market_data_root,
                    instrument,
                    start_ns,
                    end_ns,
                    require_end_coverage,
                    continuation.as_deref_mut(),
                )
            }
            other => bail!("unsupported historical market data exchange {other}"),
        }?;
        // Archives hold decoded venue quantities; convert once per instrument load.
        // Read only from the catalog, as live consumers do: a segment's
        // definition is not consulted, so replay and live scale alike.
        let multiplier = crate::instrument_metadata::InstrumentMetadataCatalog::configured()?
            .quantity_multiplier(instrument.as_str())?;
        let packets = packets
            .into_iter()
            .map(|packet| crate::quantity_scaling::scale_packet(packet, multiplier))
            .collect();
        if !SourceExchange::from_instrument(instrument).is_onchain() {
            return Ok(packets);
        }
        let mut local = ReceiveClock::default();
        let (clock, defer) = match continuation {
            Some(carried) => (&mut carried.receive_clock, true),
            None => (&mut local, false),
        };
        Ok(receive_time::restamp(packets, clock, end_ns, defer))
    }
}

pub struct HistoricalReplayRun {
    reader: HistoricalMarketDataReader,
    instruments: Vec<InstrumentId>,
    init_ns: Timestamp,
    end_ns: Timestamp,
    require_end_coverage: bool,
    #[cfg(feature = "profiling")]
    profile: RefCell<HistoricalReplayProfile>,
}

impl HistoricalReplayRun {
    pub fn new(
        reader: HistoricalMarketDataReader,
        instruments: impl IntoIterator<Item = InstrumentId>,
        init_ns: Timestamp,
        end_ns: Timestamp,
    ) -> Result<Self> {
        let instruments = instruments.into_iter().collect::<Vec<_>>();
        if instruments.is_empty() {
            bail!("historical replay requires at least one feed instrument");
        }
        if init_ns >= end_ns {
            bail!("historical replay init_ts must be < end_ts");
        }
        Ok(Self {
            reader,
            instruments,
            init_ns,
            end_ns,
            require_end_coverage: false,
            #[cfg(feature = "profiling")]
            profile: RefCell::new(HistoricalReplayProfile::default()),
        })
    }

    pub fn from_paths(
        market_data_root: Option<PathBuf>,
        instruments: impl IntoIterator<Item = InstrumentId>,
        init_ns: Timestamp,
        end_ns: Timestamp,
    ) -> Result<Self> {
        Self::new(
            HistoricalMarketDataReader::new(market_data_root)?,
            instruments,
            init_ns,
            end_ns,
        )
    }

    pub fn with_end_coverage_required(mut self) -> Self {
        self.require_end_coverage = true;
        self
    }

    #[cfg(feature = "profiling")]
    pub fn set_profiling_enabled(&mut self, enabled: bool) {
        self.profile.get_mut().set_enabled(enabled);
    }

    #[cfg(feature = "profiling")]
    pub fn profiling_summary(&self) -> String {
        self.profile.borrow().summary()
    }

    pub fn load_packet_stream(&self) -> Result<HistoricalReplayPacketStream> {
        self.load_packet_stream_for_range(
            self.init_ns,
            self.end_ns,
            self.require_end_coverage,
            #[cfg(feature = "profiling")]
            true,
        )
    }

    /// Read bounded windows while preserving each feed's parser and book state,
    /// so later windows never reapply bootstrap snapshots.
    pub fn load_continuous_packet_stream(
        &self,
        chunk_ns: Timestamp,
    ) -> Result<HistoricalReplayChunkedPacketStream<'_>> {
        if self.require_end_coverage {
            // Only the last window checks that every feed's data reaches the
            // end, which would surface a short archive after the whole run.
            // Read that window once up front, the way a single-window replay
            // checks before it starts, and drop what it loads. Its profile is
            // dropped too: the run replays that window again, and counting
            // both would report it twice.
            let last_window_start_ns = self.end_ns.saturating_sub(chunk_ns).max(self.init_ns);
            self.load_packet_stream_for_range(
                last_window_start_ns,
                self.end_ns,
                true,
                #[cfg(feature = "profiling")]
                false,
            )?;
        }
        HistoricalReplayChunkedPacketStream::new(self, chunk_ns)
    }

    /// Load per-feed packet streams and return a lazy k-way timestamp merge iterator.
    ///
    /// Exchange readers preserve Avro order within a feed. The returned iterator picks the
    /// lowest-timestamp stream head each time, using the configured feed order for ties, while
    /// never reordering packets within one feed.
    fn load_packet_stream_for_range(
        &self,
        init_ns: Timestamp,
        end_ns: Timestamp,
        require_end_coverage: bool,
        #[cfg(feature = "profiling")] record_profile: bool,
    ) -> Result<HistoricalReplayPacketStream> {
        #[cfg(feature = "profiling")]
        let profiling_enabled = record_profile && self.profile.borrow().enabled();

        let streams = thread::scope(|scope| {
            let mut handles = Vec::with_capacity(self.instruments.len());
            for instrument in &self.instruments {
                let reader = self.reader.clone();
                let instrument = instrument.clone();
                handles.push(scope.spawn(move || {
                    load_instrument_replay_stream(
                        reader,
                        instrument,
                        init_ns,
                        end_ns,
                        require_end_coverage,
                        None,
                        #[cfg(feature = "profiling")]
                        profiling_enabled,
                    )
                }));
            }

            let mut streams = Vec::with_capacity(handles.len());
            #[cfg(feature = "profiling")]
            let mut profile = HistoricalReplayProfile::default();
            for handle in handles {
                let load = handle
                    .join()
                    .map_err(|_| anyhow!("historical replay worker panicked"))??;
                #[cfg(feature = "profiling")]
                {
                    profile.merge_from(load.profile);
                }
                streams.push(load.packets);
            }
            #[cfg(feature = "profiling")]
            {
                self.profile.borrow_mut().merge_from(profile);
            }
            Ok::<_, anyhow::Error>(streams)
        })?;

        Ok(HistoricalReplayPacketStream::new(streams))
    }

    pub fn load_packets(&self) -> Result<Vec<MarketDataPacket>> {
        let packet_stream = self.load_packet_stream()?;
        #[cfg(feature = "profiling")]
        let merge_start = self.profile.borrow().enabled().then(Instant::now);
        let packets = packet_stream.collect();
        #[cfg(feature = "profiling")]
        if let Some(merge_start) = merge_start {
            self.profile
                .borrow_mut()
                .record_packet_merge(merge_start.elapsed());
        }
        Ok(packets)
    }

    pub fn for_each_packet(
        &self,
        mut on_packet: impl FnMut(MarketDataPacket) -> Result<()>,
    ) -> Result<()> {
        for packet in self.load_packet_stream()? {
            on_packet(packet)?;
        }
        Ok(())
    }
}

/// Group raw exchange events into [`MarketDataPacket`]s by shared timestamp.
///
/// Walks `events` with one-step lookahead so all events that report the same `timestamp_of` value
/// are bundled into a single packet. `apply` mutates per-feed book state for one raw event and
/// returns the resulting normalized updates; emitted updates from same-timestamp events are merged
/// into one packet. Events whose application yields no updates do not produce a packet, but they
/// still anchor the timestamp window for any subsequent same-timestamp events.
///
/// Iteration stops after processing the first packet whose timestamp reaches or exceeds `end_ns`,
/// matching the way each exchange reader trims its tail.
pub(crate) fn collect_packets<E, T, F>(
    events: Vec<E>,
    timestamp_of: T,
    end_ns: i64,
    mut apply: F,
    #[cfg(feature = "profiling")] mut profile: Option<&mut HistoricalReplayProfile>,
) -> Result<Vec<MarketDataPacket>>
where
    T: Fn(&E) -> i64,
    F: FnMut(E) -> Result<Vec<MarketDataUpdate>>,
{
    #[cfg(feature = "profiling")]
    let normalize_start = replay_profile_start(profile.as_deref());
    let mut packets = Vec::new();
    let mut iter = events.into_iter().peekable();
    while let Some(event) = iter.next() {
        let timestamp_ns = timestamp_of(&event);
        let mut updates = apply(event)?;
        while iter
            .peek()
            .is_some_and(|next| timestamp_of(next) == timestamp_ns)
        {
            let next = iter.next().expect("peeked event is present");
            updates.extend(apply(next)?);
        }
        if !updates.is_empty() {
            packets.push(MarketDataPacket::new(updates));
        }
        if timestamp_ns >= end_ns {
            break;
        }
    }
    #[cfg(feature = "profiling")]
    if let (Some(profile), Some(normalize_start)) = (profile.as_deref_mut(), normalize_start) {
        profile.record_packet_normalize(normalize_start.elapsed());
    }
    Ok(packets)
}

/// The venue's own time on an archived off-chain row, or `None` where the
/// row has none: a recorder writes its receive time as the venue time when
/// the venue sent none, as on its own minute book images, and a venue's
/// clock never lands on our receive time to the nanosecond.
pub(crate) fn venue_time(timestamp_ns: i64, received_timestamp_ns: i64) -> Option<i64> {
    (timestamp_ns != received_timestamp_ns).then_some(timestamp_ns)
}

/// Note on `updates` the venue's own time for the event they came from, for
/// a simulator on venue time.
pub(crate) fn mark_venue_time(updates: &mut [MarketDataUpdate], venue_timestamp_ns: Option<i64>) {
    let Some(venue) = venue_timestamp_ns.and_then(|ns| Timestamp::try_from(ns).ok()) else {
        return;
    };
    for update in updates {
        update.header.venue_timestamp_ns = Some(venue);
    }
}

/// Note on `updates` when the recorder received the block they came from, for
/// [`receive_time`] to restamp them with. `None` leaves them on block time.
pub(crate) fn mark_received(updates: &mut [MarketDataUpdate], received_timestamp_ns: Option<i64>) {
    let Some(received) = received_timestamp_ns.and_then(|ns| Timestamp::try_from(ns).ok()) else {
        return;
    };
    for update in updates {
        update.header.source_received_timestamp_ns = Some(received);
    }
}

pub(crate) fn is_after_seed_position(
    seed_position: Option<ChainPosition>,
    attrs: Option<&BlockchainAttrs>,
) -> bool {
    let Some(seed_position) = seed_position else {
        return true;
    };
    attrs
        .map(ChainPosition::from_attrs)
        .map(|event_position| event_position.is_after(seed_position))
        .unwrap_or(true)
}

pub(crate) fn replay_incremental_start_ns(
    seed_position: Option<ChainPosition>,
    snapshot_start_ns: i64,
) -> i64 {
    if seed_position.is_some() {
        snapshot_start_ns
            .saturating_sub(SNAPSHOT_INCREMENTAL_LOOKBACK_NS)
            .max(0)
    } else {
        snapshot_start_ns
    }
}

pub(crate) fn scaled_decimal_to_f64(value: &BigInt, scale: i32) -> Result<f64> {
    let value = value
        .to_f64()
        .ok_or_else(|| anyhow!("decimal value does not fit in f64"))?;
    Ok(value / 10_f64.powi(scale))
}

/// A side as the archive schemas spell it. Any other symbol, such as
/// `Reserved0`, fails to decode.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub(crate) enum ArchivedSide {
    Buy,
    Sell,
}

impl From<ArchivedSide> for Side {
    fn from(side: ArchivedSide) -> Self {
        match side {
            ArchivedSide::Buy => Side::Buy,
            ArchivedSide::Sell => Side::Sell,
        }
    }
}

/// Read an archived `Buy`/`Sell` enum as a `Side`.
pub(crate) fn archived_side<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Side, D::Error> {
    <ArchivedSide as serde::Deserialize>::deserialize(deserializer).map(Side::from)
}

/// Read an archived side that may be null or `Unknown` as an optional `Side`.
pub(crate) fn archived_optional_side<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Side>, D::Error> {
    #[derive(serde::Deserialize)]
    enum MaybeSide {
        Buy,
        Sell,
        Unknown,
    }
    Ok(
        match <Option<MaybeSide> as serde::Deserialize>::deserialize(deserializer)? {
            Some(MaybeSide::Buy) => Some(Side::Buy),
            Some(MaybeSide::Sell) => Some(Side::Sell),
            Some(MaybeSide::Unknown) | None => None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_feed::TradeUpdate;

    #[test]
    fn collect_packets_groups_same_timestamp_events() {
        struct RawEvent {
            ts: i64,
            price: f64,
        }
        let events = vec![
            RawEvent { ts: 10, price: 1.0 },
            RawEvent { ts: 10, price: 2.0 },
            RawEvent { ts: 20, price: 3.0 },
            RawEvent { ts: 30, price: 4.0 },
            RawEvent { ts: 30, price: 5.0 },
            RawEvent { ts: 30, price: 6.0 },
        ];

        let packets = collect_packets(
            events,
            |event| event.ts,
            i64::MAX,
            |event| {
                Ok(vec![MarketDataUpdate::trade_update(
                    "EX.A",
                    TradeUpdate::new(event.ts as u64, Side::Buy, event.price, 1.0),
                )])
            },
            #[cfg(feature = "profiling")]
            None,
        )
        .unwrap();

        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0].len(), 2);
        assert_eq!(packets[1].len(), 1);
        assert_eq!(packets[2].len(), 3);
        assert_eq!(
            packets
                .iter()
                .map(MarketDataPacket::timestamp)
                .collect::<Vec<_>>(),
            vec![10, 20, 30]
        );
    }

    #[test]
    fn collect_packets_skips_events_that_produce_no_updates() {
        struct RawEvent {
            ts: i64,
            emit: bool,
        }
        let events = vec![
            RawEvent { ts: 5, emit: false },
            RawEvent { ts: 5, emit: true },
            RawEvent { ts: 7, emit: false },
            RawEvent { ts: 9, emit: true },
        ];

        let packets = collect_packets(
            events,
            |event| event.ts,
            i64::MAX,
            |event| {
                Ok(if event.emit {
                    vec![MarketDataUpdate::trade_update(
                        "EX.A",
                        TradeUpdate::new(event.ts as u64, Side::Buy, 1.0, 1.0),
                    )]
                } else {
                    Vec::new()
                })
            },
            #[cfg(feature = "profiling")]
            None,
        )
        .unwrap();

        assert_eq!(
            packets
                .iter()
                .map(MarketDataPacket::timestamp)
                .collect::<Vec<_>>(),
            vec![5, 9]
        );
    }

    #[test]
    fn collect_packets_stops_after_first_packet_at_or_past_end_ns() {
        struct RawEvent {
            ts: i64,
        }
        let events = vec![
            RawEvent { ts: 1 },
            RawEvent { ts: 5 },
            RawEvent { ts: 12 },
            RawEvent { ts: 18 },
        ];

        let packets = collect_packets(
            events,
            |event| event.ts,
            10,
            |event| {
                Ok(vec![MarketDataUpdate::trade_update(
                    "EX.A",
                    TradeUpdate::new(event.ts as u64, Side::Buy, 1.0, 1.0),
                )])
            },
            #[cfg(feature = "profiling")]
            None,
        )
        .unwrap();

        assert_eq!(
            packets
                .iter()
                .map(MarketDataPacket::timestamp)
                .collect::<Vec<_>>(),
            vec![1, 5, 12]
        );
    }

    #[test]
    fn seed_position_filters_included_blockchain_events() {
        let seed = Some(ChainPosition {
            block_number: 10,
            log_index: 7,
        });

        let before = BlockchainAttrs::new(10, 1, 6);
        let same = BlockchainAttrs::new(10, 2, 7);
        let after_same_timestamp = BlockchainAttrs::new(10, 2, 8);
        let later_block = BlockchainAttrs::new(11, 0, 0);

        assert!(!is_after_seed_position(seed, Some(&before)));
        assert!(!is_after_seed_position(seed, Some(&same)));
        assert!(is_after_seed_position(seed, Some(&after_same_timestamp)));
        assert!(is_after_seed_position(seed, Some(&later_block)));
    }

    #[test]
    fn chain_seed_replays_incrementals_before_snapshot_timestamp() {
        let seed = Some(ChainPosition {
            block_number: 10,
            log_index: 7,
        });

        assert_eq!(
            replay_incremental_start_ns(seed, 12_000_000_000),
            2_000_000_000
        );
        assert_eq!(replay_incremental_start_ns(seed, 5), 0);
        assert_eq!(replay_incremental_start_ns(None, 123), 123);
    }

    #[test]
    fn packet_stream_orders_heads_without_reordering_a_stream() {
        let packet_stream = HistoricalReplayPacketStream::new(vec![
            vec![
                MarketDataPacket::trade_update(
                    InstrumentId::from("EX.A"),
                    TradeUpdate::new(30, Side::Buy, 100.0, 1.0),
                ),
                MarketDataPacket::trade_update(
                    InstrumentId::from("EX.A"),
                    TradeUpdate::new(5, Side::Buy, 101.0, 1.0),
                ),
            ],
            vec![MarketDataPacket::trade_update(
                InstrumentId::from("EX.B"),
                TradeUpdate::new(10, Side::Buy, 101.0, 1.0),
            )],
            vec![MarketDataPacket::trade_update(
                InstrumentId::from("EX.C"),
                TradeUpdate::new(10, Side::Buy, 102.0, 1.0),
            )],
        ]);
        assert_eq!(packet_stream.packet_count(), 4);
        assert_eq!(packet_stream.update_count(), 4);
        let packets = packet_stream.collect::<Vec<_>>();

        assert_eq!(
            packets
                .iter()
                .map(MarketDataPacket::instrument)
                .map(InstrumentId::as_str)
                .collect::<Vec<_>>(),
            vec!["EX.B", "EX.C", "EX.A", "EX.A"]
        );
        assert_eq!(
            packets
                .iter()
                .map(MarketDataPacket::timestamp)
                .collect::<Vec<_>>(),
            vec![10, 10, 30, 5]
        );
    }
}
