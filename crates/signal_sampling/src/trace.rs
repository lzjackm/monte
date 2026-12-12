use crate::{
    formatting::{format_signal_value, signal_labels_from_config, timestamp_iso},
    util::{feed_instruments_from_config, init_ns_from_config, required_timestamp_ns},
};
use monte_config::SignalSamplingConfig;
use monte_core::{BookEvent, BookLevel, InstrumentId, SignalId, Timestamp};
use monte_engine::{
    ClockTick, EventLoopClockConfig, EventLoopHandler, MarketDataEngine, MarketDataEngineCycle,
    MarketDataPacket, MarketDataUpdate, SourceExchange, VenueEventLoop,
};
use monte_market_data::replay::{HistoricalMarketDataReader, HistoricalReplayRun};
use monte_signals::{SignalNotification, SignalRegistry, SignalSnapshot, SignalValue};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value as JsonValue, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub(crate) struct HistoricalSignalTraceRun {
    replay: HistoricalReplayRun,
    event_loop: VenueEventLoop,
    market_data: MarketDataEngine,
    start_ns: Timestamp,
    end_ns: Timestamp,
    viewer_instruments: Vec<InstrumentId>,
    signal_ids: Vec<SignalId>,
    signal_labels: BTreeMap<SignalId, String>,
}

#[derive(Serialize)]
struct SignalTraceOutput {
    schema_version: u8,
    viewer_instrument: String,
    viewer_instruments: Vec<String>,
    start_ns: Timestamp,
    end_ns: Timestamp,
    start: String,
    end: String,
    book_depth: usize,
    book_depths: BTreeMap<String, usize>,
    signals: Vec<TraceSignal>,
    frames: Vec<TraceFrame>,
}

#[derive(Serialize)]
struct TraceSignal {
    id: String,
    label: String,
}

#[derive(Serialize)]
struct TraceFrame {
    index: usize,
    kind: &'static str,
    packet_index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    packet_update_index: Option<usize>,
    packet_update_count: usize,
    timestamp_ns: Timestamp,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    update: Option<TraceUpdate>,
    book: TraceBook,
    books: Vec<TraceBook>,
    signals: BTreeMap<String, TraceSignalSnapshot>,
    notifications: Vec<TraceNotification>,
}

#[derive(Serialize)]
pub(crate) struct TraceBookLevelUpdate {
    pub(crate) side: &'static str,
    pub(crate) price: f64,
    pub(crate) qty_before: f64,
    pub(crate) qty_after: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) level: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct TraceUpdate {
    pub(crate) update_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) instrument: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_event_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) packet_exchanges: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) packet_instruments: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) updates: Option<Vec<TraceBookLevelUpdate>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) side: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) qty_before: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) qty_after: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) level: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) order_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) order_qty_after: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) trade_side: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) trade_price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) trade_quantity: Option<f64>,
}

#[derive(Clone, Serialize)]
struct TraceBook {
    instrument: String,
    bids: Vec<TraceBookLevel>,
    asks: Vec<TraceBookLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    best_bid: Option<TraceBookLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    best_ask: Option<TraceBookLevel>,
}

#[derive(Clone, Serialize)]
struct TraceBookLevel {
    price: f64,
    quantity: f64,
}

#[derive(Serialize)]
struct TraceSignalSnapshot {
    is_valid: bool,
    formatted: String,
    value: JsonValue,
}

#[derive(Serialize)]
struct TraceNotification {
    id: String,
    value_dirty: bool,
    validity_changed: bool,
}

impl HistoricalSignalTraceRun {
    pub(crate) fn new_with_registry(
        config: SignalSamplingConfig,
        market_data_root: Option<PathBuf>,
        viewer_instruments: Vec<InstrumentId>,
        registry: &SignalRegistry,
    ) -> Result<Self> {
        let start_ns = required_timestamp_ns(config.start_ts.as_ref(), "start_ts")?;
        let end_ns = required_timestamp_ns(config.end_ts.as_ref(), "end_ts")?;
        let init_ns = init_ns_from_config(&config, start_ns)?;
        if init_ns > start_ns {
            bail!("init_ts must be <= start_ts");
        }
        if start_ns >= end_ns {
            bail!("start_ts must be < end_ts");
        }

        let mut instruments = feed_instruments_from_config(&config)?;
        let viewer_instruments = if viewer_instruments.is_empty() {
            instruments.iter().cloned().collect::<Vec<_>>()
        } else {
            viewer_instruments
        };
        if viewer_instruments.is_empty() {
            bail!("--viewer-instrument is required when the spec has no feeds");
        }
        for instrument in &viewer_instruments {
            instruments.insert(instrument.clone());
        }
        let signal_labels = signal_labels_from_config(&config);
        let signal_ids = config.output_signals.clone();
        let event_loop = VenueEventLoop::new(
            init_ns,
            end_ns,
            EventLoopClockConfig::from_signal_configs(&config.signals)?,
        )?;
        let market_data =
            MarketDataEngine::from_signal_configs(&config.signals, instruments.clone(), registry)?;
        let replay = HistoricalReplayRun::new(
            HistoricalMarketDataReader::new(market_data_root)?,
            instruments,
            init_ns,
            end_ns,
        )?;

        Ok(Self {
            replay,
            event_loop,
            market_data,
            start_ns,
            end_ns,
            viewer_instruments,
            signal_ids,
            signal_labels,
        })
    }

    pub(crate) fn run_json(
        &mut self,
        book_depth: usize,
        viewer_instrument_depths: BTreeMap<InstrumentId, usize>,
    ) -> Result<String> {
        let book_depths = self.viewer_book_depths(book_depth, viewer_instrument_depths);
        let packets = self.replay.load_packet_stream()?;
        let packet_count = packets.packet_count();
        let mut frames = Vec::new();
        let mut frame_index = 0usize;
        let mut event_loop = self.event_loop.clone();
        {
            let mut handler = SignalTraceReplayHandler {
                run: self,
                frames: &mut frames,
                frame_index: &mut frame_index,
                next_packet_index: 0,
                next_synthetic_packet_index: packet_count,
                book_depth,
                book_depths: &book_depths,
            };
            event_loop.run_replay(packets, &mut handler)?;
        }

        let output = SignalTraceOutput {
            schema_version: 1,
            viewer_instrument: self.viewer_instruments[0].to_string(),
            viewer_instruments: self
                .viewer_instruments
                .iter()
                .map(ToString::to_string)
                .collect(),
            start_ns: self.start_ns,
            end_ns: self.end_ns,
            start: timestamp_iso(self.start_ns),
            end: timestamp_iso(self.end_ns),
            book_depth,
            book_depths: book_depths
                .iter()
                .map(|(instrument, depth)| (instrument.to_string(), *depth))
                .collect(),
            signals: self.trace_signals(),
            frames,
        };
        serde_json::to_string_pretty(&output).context("failed to serialize signal trace")
    }

    fn viewer_book_depths(
        &self,
        default_depth: usize,
        viewer_instrument_depths: BTreeMap<InstrumentId, usize>,
    ) -> BTreeMap<InstrumentId, usize> {
        self.viewer_instruments
            .iter()
            .map(|instrument| {
                (
                    instrument.clone(),
                    viewer_instrument_depths
                        .get(instrument)
                        .copied()
                        .unwrap_or(default_depth),
                )
            })
            .collect()
    }

    fn apply_packet_to_trace(
        &mut self,
        packet_index: usize,
        packet: MarketDataPacket,
        frames: &mut Vec<TraceFrame>,
        frame_index: &mut usize,
        book_depth: usize,
        book_depths: &BTreeMap<InstrumentId, usize>,
    ) {
        let packet_timestamp = packet.timestamp();
        let packet_update_count = packet.len();
        let packet_exchanges = packet_exchanges(&packet);
        let packet_instruments = packet_instruments(&packet);
        let packet_in_range = packet_timestamp >= self.start_ns && packet_timestamp < self.end_ns;

        let mut cycles = Vec::with_capacity(2);
        for (packet_update_index, update) in packet.into_updates().into_iter().enumerate() {
            cycles.clear();
            let timestamp_ns = update.timestamp();
            let update_in_range = timestamp_ns >= self.start_ns && timestamp_ns < self.end_ns;
            let trace_update = trace_update(&update, &self.market_data);
            self.market_data.on_update_into(update, &mut cycles);
            let notifications = trace_cycle_notifications(&cycles);
            if update_in_range {
                frames.push(self.trace_frame(
                    *frame_index,
                    "market_update",
                    packet_index,
                    Some(packet_update_index),
                    packet_update_count,
                    timestamp_ns,
                    Some(trace_update),
                    notifications,
                    book_depth,
                    book_depths,
                ));
                *frame_index += 1;
            }
        }

        let notifications = trace_notifications(&self.market_data.on_before_end_of_packet());
        if packet_in_range {
            frames.push(self.trace_frame(
                *frame_index,
                "end_of_packet",
                packet_index,
                None,
                packet_update_count,
                packet_timestamp,
                Some(trace_end_of_packet_update(
                    packet_exchanges,
                    packet_instruments,
                )),
                notifications,
                book_depth,
                book_depths,
            ));
            *frame_index += 1;
        }
        self.market_data.on_after_packet();
    }

    fn apply_time_clock_to_trace(
        &mut self,
        tick: &ClockTick,
        packet_index: usize,
        frames: &mut Vec<TraceFrame>,
        frame_index: &mut usize,
        book_depth: usize,
        book_depths: &BTreeMap<InstrumentId, usize>,
    ) {
        let timestamp_ns = tick.timestamp_ns;
        let mut notifications = trace_notifications(
            &self
                .market_data
                .on_time_clock(timestamp_ns, &tick.time_clock_intervals_ns),
        );
        notifications.extend(trace_notifications(
            &self.market_data.on_before_end_of_packet(),
        ));
        if timestamp_ns >= self.start_ns && timestamp_ns < self.end_ns {
            frames.push(self.trace_frame(
                *frame_index,
                "end_of_packet",
                packet_index,
                None,
                0,
                timestamp_ns,
                Some(trace_time_clock_update()),
                notifications,
                book_depth,
                book_depths,
            ));
            *frame_index += 1;
        }

        let mut cleanup_notifications = self.market_data.on_time_clock_cleanup();
        cleanup_notifications.extend(self.market_data.on_after_packet());
        drop(cleanup_notifications);
    }

    fn trace_frame(
        &self,
        index: usize,
        kind: &'static str,
        packet_index: usize,
        packet_update_index: Option<usize>,
        packet_update_count: usize,
        timestamp_ns: Timestamp,
        update: Option<TraceUpdate>,
        notifications: Vec<TraceNotification>,
        book_depth: usize,
        book_depths: &BTreeMap<InstrumentId, usize>,
    ) -> TraceFrame {
        let books = self.trace_books(book_depth, book_depths);
        let book = books[0].clone();
        TraceFrame {
            index,
            kind,
            packet_index,
            packet_update_index,
            packet_update_count,
            timestamp_ns,
            timestamp: timestamp_iso(timestamp_ns),
            update,
            book,
            books,
            signals: trace_signal_snapshots(&self.market_data, &self.signal_ids),
            notifications,
        }
    }

    fn trace_books(
        &self,
        default_depth: usize,
        book_depths: &BTreeMap<InstrumentId, usize>,
    ) -> Vec<TraceBook> {
        let mut books_by_instrument = self.market_data.aggregate_books();
        self.viewer_instruments
            .iter()
            .map(|instrument| match books_by_instrument.remove(instrument) {
                Some(book) => trace_book_event(
                    book,
                    book_depths
                        .get(instrument)
                        .copied()
                        .unwrap_or(default_depth),
                ),
                None => empty_trace_book(instrument),
            })
            .collect()
    }

    fn trace_signals(&self) -> Vec<TraceSignal> {
        self.signal_ids
            .iter()
            .map(|id| TraceSignal {
                id: id.to_string(),
                label: self
                    .signal_labels
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| id.to_string()),
            })
            .collect()
    }
}

struct SignalTraceReplayHandler<'a> {
    run: &'a mut HistoricalSignalTraceRun,
    frames: &'a mut Vec<TraceFrame>,
    frame_index: &'a mut usize,
    next_packet_index: usize,
    next_synthetic_packet_index: usize,
    book_depth: usize,
    book_depths: &'a BTreeMap<InstrumentId, usize>,
}

impl EventLoopHandler for SignalTraceReplayHandler<'_> {
    type Error = anyhow::Error;

    fn on_clock_tick(&mut self, tick: ClockTick) -> Result<()> {
        if tick.has_time_clock() {
            self.run.apply_time_clock_to_trace(
                &tick,
                self.next_synthetic_packet_index,
                self.frames,
                self.frame_index,
                self.book_depth,
                self.book_depths,
            );
            self.next_synthetic_packet_index = self.next_synthetic_packet_index.saturating_add(1);
        }
        Ok(())
    }

    fn on_market_data_packet(&mut self, packet: MarketDataPacket) -> Result<()> {
        let packet_index = self.next_packet_index;
        self.next_packet_index = self.next_packet_index.saturating_add(1);
        self.run.apply_packet_to_trace(
            packet_index,
            packet,
            self.frames,
            self.frame_index,
            self.book_depth,
            self.book_depths,
        );
        Ok(())
    }
}
fn trace_update(update: &MarketDataUpdate, market_data: &MarketDataEngine) -> TraceUpdate {
    let book_update = update.as_book_update();
    let multi_level_book_update = update.as_multi_level_book_update();
    let order_update = update.as_order_book_update();
    let trade_update = update.as_trade_update();
    let instrument = update.instrument();
    let update_type = if update.as_book_snapshot().is_some() {
        "book_snapshot"
    } else if multi_level_book_update.is_some() {
        "multi_level_book"
    } else if trade_update.is_some() && book_update.is_some() {
        "trade_order"
    } else if trade_update.is_some() {
        "trade"
    } else if order_update.is_some() {
        "order_book"
    } else if book_update.is_some() {
        "book"
    } else {
        "other"
    };

    let multi_level_updates = multi_level_book_update.map(|update| {
        let mut prior_qty_in_batch: BTreeMap<(&'static str, u64), f64> = BTreeMap::new();
        update
            .updates
            .iter()
            .map(|item| {
                let side = item.side.as_str();
                let price_key = (side, item.price.to_bits());
                let qty_before = prior_qty_in_batch
                    .get(&price_key)
                    .copied()
                    .unwrap_or_else(|| market_data.book_quantity_at(instrument, item.side, item.price));
                prior_qty_in_batch.insert(price_key, item.qty_after);
                TraceBookLevelUpdate {
                    side,
                    price: item.price,
                    qty_before,
                    qty_after: item.qty_after,
                    level: item.level,
                }
            })
            .collect()
    });

    TraceUpdate {
        update_type: update_type.to_owned(),
        instrument: Some(instrument.to_string()),
        source_event_type: Some(format!("{:?}", update.header.source_event_type)),
        packet_exchanges: None,
        packet_instruments: None,
        update_count: multi_level_book_update.map(|update| update.updates.len()),
        updates: multi_level_updates,
        side: book_update.map(|update| update.side.as_str()),
        price: book_update.map(|update| update.price),
        qty_before: book_update.map(|update| update.qty_before),
        qty_after: book_update.map(|update| update.qty_after),
        level: book_update.and_then(|update| update.level),
        order_id: order_update.map(|update| update.order_id.to_string()),
        order_qty_after: order_update.map(|update| update.order_qty_after),
        trade_side: trade_update.map(|update| update.side.as_str()),
        trade_price: trade_update.map(|update| update.price),
        trade_quantity: trade_update.map(|update| update.size),
    }
}

pub(crate) fn trace_end_of_packet_update(
    packet_exchanges: Vec<String>,
    packet_instruments: Vec<String>,
) -> TraceUpdate {
    TraceUpdate {
        update_type: "end_of_packet".to_owned(),
        instrument: None,
        source_event_type: None,
        packet_exchanges: Some(packet_exchanges),
        packet_instruments: Some(packet_instruments),
        update_count: None,
        updates: None,
        side: None,
        price: None,
        qty_before: None,
        qty_after: None,
        level: None,
        order_id: None,
        order_qty_after: None,
        trade_side: None,
        trade_price: None,
        trade_quantity: None,
    }
}

fn trace_time_clock_update() -> TraceUpdate {
    TraceUpdate {
        update_type: "time_clock".to_owned(),
        instrument: None,
        source_event_type: None,
        packet_exchanges: None,
        packet_instruments: None,
        update_count: None,
        updates: None,
        side: None,
        price: None,
        qty_before: None,
        qty_after: None,
        level: None,
        order_id: None,
        order_qty_after: None,
        trade_side: None,
        trade_price: None,
        trade_quantity: None,
    }
}

pub(crate) fn packet_exchanges(packet: &MarketDataPacket) -> Vec<String> {
    packet
        .updates()
        .iter()
        .map(|update| trace_source_exchange(&update.header.source_exchange))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) fn packet_instruments(packet: &MarketDataPacket) -> Vec<String> {
    packet
        .updates()
        .iter()
        .map(|update| update.instrument().to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn trace_source_exchange(exchange: &SourceExchange) -> String {
    match exchange {
        SourceExchange::AftermathPerps => "AFPERPS".to_owned(),
        SourceExchange::Atlas => "ATLAS".to_owned(),
        SourceExchange::Binance => "BINANCE".to_owned(),
        SourceExchange::Bitget => "BITGET".to_owned(),
        SourceExchange::Bybit => "BYBIT".to_owned(),
        SourceExchange::Cdc => "CDC".to_owned(),
        SourceExchange::Coinbase => "COINBASE".to_owned(),
        SourceExchange::Extended => "EXTENDED".to_owned(),
        SourceExchange::Gate => "GATE".to_owned(),
        SourceExchange::Hyperliquid => "HYPERLIQUID".to_owned(),
        SourceExchange::Kraken => "KRAKEN".to_owned(),
        SourceExchange::Kucoin => "KUCOIN".to_owned(),
        SourceExchange::Kuru => "KURU1".to_owned(),
        SourceExchange::Kuru2 => "KURU2".to_owned(),
        SourceExchange::Lighter => "LIGHTER".to_owned(),
        SourceExchange::Okx => "OKX".to_owned(),
        SourceExchange::Perpl => "PERPL".to_owned(),
        SourceExchange::Polymarket => "POLYMARKET".to_owned(),
        SourceExchange::Travix => "TRAVIX".to_owned(),
        SourceExchange::Crystal => "CRYSTAL".to_owned(),
        SourceExchange::HelloTrade => "HELLOTRADE".to_owned(),
        SourceExchange::Univ3 => "UNIV3".to_owned(),
        SourceExchange::Univ4 => "UNIV4".to_owned(),
        SourceExchange::Upbit => "UPBIT".to_owned(),
        SourceExchange::DatabentoMbo(venue) => venue.clone(),
        SourceExchange::Other(value) if value.is_empty() => "UNKNOWN".to_owned(),
        SourceExchange::Other(value) => value.clone(),
    }
}

fn empty_trace_book(instrument: &InstrumentId) -> TraceBook {
    TraceBook {
        instrument: instrument.to_string(),
        bids: Vec::new(),
        asks: Vec::new(),
        best_bid: None,
        best_ask: None,
    }
}

fn trace_book_event(book: BookEvent, depth: usize) -> TraceBook {
    let bids = book
        .bids
        .iter()
        .take(depth)
        .map(trace_book_level)
        .collect::<Vec<_>>();
    let asks = book
        .asks
        .iter()
        .take(depth)
        .map(trace_book_level)
        .collect::<Vec<_>>();
    TraceBook {
        instrument: book.instrument.to_string(),
        best_bid: bids.first().cloned(),
        best_ask: asks.first().cloned(),
        bids,
        asks,
    }
}

fn trace_book_level(level: &BookLevel) -> TraceBookLevel {
    TraceBookLevel {
        price: level.price,
        quantity: level.quantity,
    }
}

fn trace_signal_snapshots(
    engine: &MarketDataEngine,
    signal_ids: &[SignalId],
) -> BTreeMap<String, TraceSignalSnapshot> {
    signal_ids
        .iter()
        .map(|id| {
            (
                id.to_string(),
                trace_signal_snapshot(engine.signal_snapshot(id)),
            )
        })
        .collect()
}

fn trace_signal_snapshot(snapshot: Option<SignalSnapshot>) -> TraceSignalSnapshot {
    match snapshot {
        Some(snapshot) if snapshot.is_valid => TraceSignalSnapshot {
            is_valid: true,
            formatted: format_signal_value(&snapshot.value),
            value: signal_value_json(&snapshot.value),
        },
        Some(_) | None => TraceSignalSnapshot {
            is_valid: false,
            formatted: String::new(),
            value: JsonValue::Null,
        },
    }
}

fn signal_value_json(value: &SignalValue) -> JsonValue {
    match value {
        SignalValue::Number(value) => json!(value),
        SignalValue::Integer(value) => json!(value.to_string()),
        SignalValue::Text(value) => json!(value),
    }
}

fn trace_cycle_notifications(cycles: &[MarketDataEngineCycle]) -> Vec<TraceNotification> {
    cycles
        .iter()
        .flat_map(MarketDataEngineCycle::signal_notifications)
        .map(trace_notification)
        .collect()
}

fn trace_notifications(notifications: &[SignalNotification]) -> Vec<TraceNotification> {
    notifications.iter().map(trace_notification).collect()
}

fn trace_notification(notification: &SignalNotification) -> TraceNotification {
    TraceNotification {
        id: notification.id.to_string(),
        value_dirty: notification.update.value_dirty,
        validity_changed: notification.update.validity_changed,
    }
}
