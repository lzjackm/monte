//! The ATLAS recorder: each recorded market's `order_book` (a snapshot on
//! subscribe, then absolute level changes) and `trades` streams from
//! `/market/ws`, archived per market and published to the live stream.
//!
//! The venue numbers each subscription's frames (`seq`, from 1) and each
//! book message (`updateId`, increasing, not contiguous; a delta names the
//! one before it, `prevUpdateId`). A frame `seq` that skips, repeats or steps
//! back, or a delta whose `prevUpdateId` is past the book's `updateId`, means
//! frames were lost: the recorder drops that subscription's frames,
//! unsubscribes and subscribes again, and the venue's new snapshot replaces
//! the book. A delta at or before the book's `updateId` is stale and skipped.
//! A trades snapshot (the last 50 trades, sent on subscribe) is history, not
//! new trades, and is not recorded.
//!
//! The recorder exits with an error when the socket ends or the venue closes
//! a subscription (`stream.closed`), so the service manager restarts it.

use crate::background_avro_writer::BackgroundAvroWriter;
use crate::level_events::{ArchivedTradeSide, Level, LevelChange, LevelPayload, TradeExtra};
use crate::live_publish::{
    BestEffortNatsPublisher, LiveBatcher, LiveEnvelopeHeader, new_publisher_session_id,
};
use crate::recorded_instruments::load_recorded;
use crate::recorder_common::{
    AvroCodecChoice, ShutdownSignal, env_var_any, market_data_root_env, now_timestamp_ns,
    optional_long_value, parse_non_negative_decimal_f64, parse_positive_decimal_f64,
    parse_segment_duration_env, rest_client, run_seconds_env, timestamp_ms_to_ns,
};
use crate::recorder_websocket::{
    DEFAULT_SILENCE_LIMIT, connect_websocket, drain_ready_frames, skip_interval,
};
use crate::rotating_writer::{RotatingAvroWriter, RotatingWriterSpec};
use anyhow::{Context, Result, anyhow, bail, ensure};
use apache_avro::{Codec, Schema, types::Value};
use dotenvy::dotenv;
use futures_util::{Sink, SinkExt, StreamExt};
use monte_core::Side;
use monte_venues::atlas::{self, MarketDefinition, MarketKind};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use tokio::time::{Duration, Instant, interval, sleep_until};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

/// The venue as error messages name it.
const VENUE: &str = "ATLAS";
const DATA_DIR_NAME: &str = "atlas";

pub async fn run_from_env() -> Result<()> {
    dotenv().ok();
    let config = Config::from_env().await?;
    crate::archive_lock::claim(&config.data_dir)?;
    let schema = Box::leak(Box::new(
        Schema::parse_str(include_str!("../schemas/atlas_market_event.avsc"))
            .context("failed to parse ATLAS Avro schema")?,
    ));
    App::from_config(config, schema)?.run().await
}

/// One subscribed stream of one market.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Stream {
    OrderBook,
    Trades,
}

impl Stream {
    fn name(self) -> &'static str {
        match self {
            Self::OrderBook => "order_book",
            Self::Trades => "trades",
        }
    }
}

/// A subscription the venue answered.
struct Subscription {
    market_id: u64,
    stream: Stream,
    /// The last frame `seq`.
    seq: Option<u64>,
}

struct App {
    ws_url: String,
    run_seconds: Option<Duration>,
    markets: HashMap<u64, MarketRuntime>,
    /// Requests sent and not answered: subscribes by id, to what they name.
    pending: HashMap<u64, (u64, Stream)>,
    subscriptions: HashMap<String, Subscription>,
    /// Subscriptions this recorder intentionally dropped after a gap, so a
    /// matching `stream.closed` notification does not exit the recorder.
    unsubscribed: HashSet<String>,
    next_id: u64,
}

impl App {
    fn from_config(config: Config, schema: &'static Schema) -> Result<Self> {
        let recording_start_ns = now_timestamp_ns()?;
        let publisher = BestEffortNatsPublisher::from_env("atlas-market-data-writer");
        let session_id = new_publisher_session_id("atlas");
        let markets = config
            .markets
            .iter()
            .map(|market| {
                Ok((
                    market.market_id,
                    MarketRuntime {
                        live: LiveBatcher::new(
                            publisher.clone(),
                            LiveEnvelopeHeader::for_market(
                                "ATLAS",
                                &market.symbol,
                                Some(market.kind.as_str()),
                                &session_id,
                            ),
                        ),
                        writer: new_background(
                            schema,
                            config.avro_codec.codec(),
                            config.data_dir.clone(),
                            market,
                            recording_start_ns,
                            config.segment_duration,
                        )?,
                        config: market.clone(),
                        book_update_id: None,
                    },
                ))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        ensure!(!markets.is_empty(), "the ATLAS recorder has no markets");
        Ok(Self {
            ws_url: config.ws_url,
            run_seconds: config.run_seconds,
            markets,
            pending: HashMap::new(),
            subscriptions: HashMap::new(),
            unsubscribed: HashSet::new(),
            next_id: 1,
        })
    }

    async fn run(mut self) -> Result<()> {
        let result = self.run_loop().await;
        let flush = self.flush_live();
        let close = self.close_writers();
        result.and(flush).and(close)
    }

    async fn run_loop(&mut self) -> Result<()> {
        let mut shutdown = ShutdownSignal::new()?;
        let url = format!("{}/market/ws", self.ws_url.trim_end_matches('/'));
        let (mut ws, receive_clock) = connect_websocket(url.as_str())
            .await
            .with_context(|| format!("failed to connect {url}"))?;
        let market_ids: Vec<u64> = self.markets.keys().copied().collect();
        for market_id in market_ids {
            for stream in [Stream::OrderBook, Stream::Trades] {
                self.subscribe(&mut ws, market_id, stream).await?;
            }
        }
        let stop_at = self.run_seconds.map(|duration| Instant::now() + duration);
        let mut heartbeat = skip_interval(Duration::from_secs(20));
        let mut rotate_tick = interval(Duration::from_secs(1));
        rotate_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_message = Instant::now();
        loop {
            tokio::select! {
                _ = rotate_tick.tick() => {
                    if last_message.elapsed() > DEFAULT_SILENCE_LIMIT {
                        bail!("ATLAS websocket silent for {}s", DEFAULT_SILENCE_LIMIT.as_secs());
                    }
                    for market in self.markets.values_mut() {
                        market.writer.close_expired(now_timestamp_ns()?)?;
                    }
                }
                _ = shutdown.recv() => break,
                _ = async {
                    match stop_at {
                        Some(stop_at) => sleep_until(stop_at).await,
                        None => std::future::pending::<()>().await,
                    }
                } => break,
                _ = heartbeat.tick() => {
                    ws.send(Message::Ping(Vec::new().into()))
                        .await
                        .context("failed to send ATLAS ping")?;
                }
                message = ws.next() => {
                    last_message = Instant::now();
                    // Every frame ready now goes out as one envelope per market.
                    let mut resubscribe = Vec::new();
                    drain_ready_frames(
                        &mut ws,
                        &receive_clock,
                        message,
                        "ATLAS",
                        |text, received_ns| {
                            if let Some(lost) = self.handle_text(text, received_ns)? {
                                resubscribe.push(lost);
                            }
                            Ok(())
                        },
                    )
                    .await?;
                    for (subscription_id, market_id, stream) in resubscribe {
                        self.resubscribe(&mut ws, &subscription_id, market_id, stream).await?;
                    }
                }
            }
            self.flush_live()?;
        }
        Ok(())
    }

    async fn subscribe<S>(&mut self, ws: &mut S, market_id: u64, stream: Stream) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        let id = self.next_id;
        self.next_id += 1;
        let mut params = json!({"stream": stream.name(), "marketId": market_id});
        if stream == Stream::OrderBook {
            // Every change, not 50 ms conflations.
            params["interval"] = json!("0ms");
        }
        let request = json!({"jsonrpc": "2.0", "id": id, "method": "atlas.subscribe",
                             "params": params});
        ws.send(Message::Text(request.to_string().into()))
            .await
            .with_context(|| format!("failed to subscribe ATLAS {} {market_id}", stream.name()))?;
        self.pending.insert(id, (market_id, stream));
        Ok(())
    }

    /// Drop `subscription_id`, whose frames were lost, and subscribe again:
    /// the venue starts the new one from a snapshot.
    async fn resubscribe<S>(
        &mut self,
        ws: &mut S,
        subscription_id: &str,
        market_id: u64,
        stream: Stream,
    ) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        eprintln!(
            "ATLAS {} {market_id} lost frames; resubscribing",
            stream.name()
        );
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": "atlas.unsubscribe",
                             "params": {"subscriptionId": subscription_id}});
        ws.send(Message::Text(request.to_string().into()))
            .await
            .context("failed to unsubscribe ATLAS")?;
        self.subscribe(ws, market_id, stream).await
    }

    /// One text frame. Returns a subscription that lost frames.
    fn handle_text(
        &mut self,
        text: &str,
        received_ns: i64,
    ) -> Result<Option<(String, u64, Stream)>> {
        let message: JsonValue =
            serde_json::from_str(text).with_context(|| format!("bad ATLAS message {text}"))?;
        if let Some(id) = message["id"].as_u64() {
            return self.on_answer(id, &message).map(|()| None);
        }
        match message["method"].as_str() {
            Some("stream.order_book" | "stream.trades") => {
                self.on_frame(&message["params"], received_ns)
            }
            Some("stream.closed") => {
                if let Some(sub_id) = message["params"]["subscriptionId"].as_str()
                    && self.unsubscribed.remove(sub_id)
                {
                    return Ok(None);
                }
                bail!("ATLAS closed a subscription: {}", message["params"])
            }
            _ => Ok(None),
        }
    }

    fn on_answer(&mut self, id: u64, message: &JsonValue) -> Result<()> {
        let Some((market_id, stream)) = self.pending.remove(&id) else {
            // An unsubscribe's answer.
            return Ok(());
        };
        if let Some(error) = message.get("error").filter(|error| !error.is_null()) {
            bail!(
                "ATLAS refused the {} subscription of {market_id}: {error}",
                stream.name()
            );
        }
        let subscription_id = message["result"]["subscriptionId"]
            .as_str()
            .ok_or_else(|| anyhow!("ATLAS subscription answered {message}"))?;
        self.subscriptions.insert(
            subscription_id.to_owned(),
            Subscription {
                market_id,
                stream,
                seq: None,
            },
        );
        Ok(())
    }

    fn on_frame(
        &mut self,
        params: &JsonValue,
        received_ns: i64,
    ) -> Result<Option<(String, u64, Stream)>> {
        let subscription_id = params["subscriptionId"].as_str().unwrap_or_default();
        // A frame of a subscription already dropped, or not yet answered.
        let (market_id, stream, expected_seq) = match self.subscriptions.get(subscription_id) {
            Some(subscription) => (
                subscription.market_id,
                subscription.stream,
                subscription.seq.map_or(1, |last| last + 1),
            ),
            None => return Ok(None),
        };
        let drop_lost = |app: &mut Self| -> Option<(String, u64, Stream)> {
            app.subscriptions.remove(subscription_id);
            app.unsubscribed.insert(subscription_id.to_owned());
            if stream == Stream::OrderBook
                && let Some(market) = app.markets.get_mut(&market_id)
            {
                market.book_update_id = None;
            }
            Some((subscription_id.to_owned(), market_id, stream))
        };
        let seq = number(&params["seq"]).context("ATLAS frame without seq")?;
        if seq != expected_seq {
            return Ok(drop_lost(self));
        }
        if let Some(subscription) = self.subscriptions.get_mut(subscription_id) {
            subscription.seq = Some(seq);
        }
        let Some(market) = self.markets.get_mut(&market_id) else {
            return Ok(None);
        };
        let snapshot = params["snapshot"].as_bool() == Some(true);
        let data = &params["data"];
        match stream {
            Stream::OrderBook => {
                if market.on_book(data, snapshot, seq, received_ns)? {
                    Ok(None)
                } else {
                    Ok(drop_lost(self))
                }
            }
            Stream::Trades => {
                if !snapshot {
                    for trade in data.as_array().into_iter().flatten() {
                        market.on_trade(trade, seq, received_ns)?;
                    }
                }
                Ok(None)
            }
        }
    }

    /// Publish every market's gathered envelope, then queue the archive rows
    /// held for it.
    fn flush_live(&mut self) -> Result<()> {
        for market in self.markets.values_mut() {
            market.live.flush();
        }
        for market in self.markets.values_mut() {
            market.writer.release()?;
        }
        Ok(())
    }

    fn close_writers(&mut self) -> Result<()> {
        for market in self.markets.values_mut() {
            market.writer.close()?;
        }
        Ok(())
    }
}

/// A JSON number, or a decimal string of one.
fn number(value: &JsonValue) -> Option<u64> {
    match value {
        JsonValue::String(text) => text.parse().ok(),
        other => other.as_u64(),
    }
}

/// A timestamp in milliseconds: absent/null falls back to `received_ns`,
/// integer or decimal string converts to nanoseconds, anything else errors.
fn parse_timestamp_ns(value: &JsonValue, received_ns: i64) -> Result<i64> {
    match value {
        JsonValue::Null => Ok(received_ns),
        JsonValue::String(text) => {
            let ms: i64 = text
                .parse()
                .with_context(|| format!("bad ATLAS timestamp {text:?}"))?;
            timestamp_ms_to_ns(VENUE, ms)
        }
        other => {
            let ms = other
                .as_i64()
                .with_context(|| format!("bad ATLAS timestamp {other}"))?;
            timestamp_ms_to_ns(VENUE, ms)
        }
    }
}

struct MarketRuntime {
    config: MarketConfig,
    live: LiveBatcher,
    writer: BackgroundAvroWriter,
    /// The book's last `updateId`, once a snapshot set it.
    book_update_id: Option<u64>,
}

impl MarketRuntime {
    /// One `order_book` frame. `false` when the book lost messages.
    fn on_book(
        &mut self,
        data: &JsonValue,
        snapshot: bool,
        seq: u64,
        received_ns: i64,
    ) -> Result<bool> {
        let update_id = number(&data["updateId"]).context("ATLAS book without updateId")?;
        let prev_update_id = number(&data["prevUpdateId"]);
        let timestamp_ns = parse_timestamp_ns(&data["timestamp"], received_ns)?;
        let levels = |side: &str, required: bool| -> Result<Vec<Level>> {
            let entries = match &data[side] {
                JsonValue::Array(items) => items.as_slice(),
                JsonValue::Null if !required => &[],
                other => bail!("ATLAS order_book {side} is not an array: {other}"),
            };
            entries
                .iter()
                .map(|pair| {
                    let text = |index: usize| pair[index].as_str().unwrap_or_default();
                    Ok(Level {
                        price: parse_positive_decimal_f64(VENUE, text(0), "book price")?,
                        size: parse_non_negative_decimal_f64(VENUE, text(1), "book size")?,
                    })
                })
                .collect()
        };
        let payload = if snapshot {
            AtlasPayload::Snapshot {
                bids: levels("bids", true)?,
                asks: levels("asks", true)?,
            }
        } else {
            let Some(book) = self.book_update_id else {
                // No snapshot yet: nothing to apply the change to.
                return Ok(false);
            };
            if update_id <= book {
                return Ok(true);
            }
            let Some(prev) = prev_update_id else {
                return Ok(false);
            };
            if prev > book {
                return Ok(false);
            }
            let mut changes = Vec::new();
            for (side, name) in [(Side::Buy, "bids"), (Side::Sell, "asks")] {
                for level in levels(name, false)? {
                    changes.push(LevelChange {
                        side,
                        price: level.price,
                        size: level.size,
                    });
                }
            }
            AtlasPayload::L2Update { changes }
        };
        self.book_update_id = Some(update_id);
        self.append(AtlasEvent {
            timestamp_ns,
            received_timestamp_ns: received_ns,
            kind: self.config.kind,
            symbol: self.config.symbol.clone(),
            market_id: self.config.market_id,
            source_sequence: i64::try_from(update_id).ok(),
            prev_update_id: prev_update_id.and_then(|id| i64::try_from(id).ok()),
            stream_seq: i64::try_from(seq).ok(),
            payload,
        });
        Ok(true)
    }

    fn on_trade(&mut self, trade: &JsonValue, seq: u64, received_ns: i64) -> Result<()> {
        let text = |field: &str| trade[field].as_str().unwrap_or_default();
        let side = match text("side") {
            "buy" => Side::Buy,
            "sell" => Side::Sell,
            other => bail!("ATLAS trade side {other:?}"),
        };
        let timestamp_ns = parse_timestamp_ns(&trade["timestamp"], received_ns)?;
        self.append(AtlasEvent {
            timestamp_ns,
            received_timestamp_ns: received_ns,
            kind: self.config.kind,
            symbol: self.config.symbol.clone(),
            market_id: self.config.market_id,
            source_sequence: None,
            prev_update_id: None,
            stream_seq: i64::try_from(seq).ok(),
            payload: AtlasPayload::Trade {
                side,
                price: parse_positive_decimal_f64(VENUE, text("price"), "trade price")?,
                size: parse_non_negative_decimal_f64(VENUE, text("size"), "trade size")?,
                trade_id: match &trade["tradeId"] {
                    JsonValue::String(id) => id.clone(),
                    other => other.to_string(),
                },
                extra: AtlasTradeExtra {
                    liquidation: trade["liquidation"].as_bool().unwrap_or(false),
                },
            },
        });
        Ok(())
    }

    fn append(&mut self, event: AtlasEvent) {
        let updates = event.payload.live_updates(ArchivedTradeSide::Aggressor);
        let sequence_number = self.live.add(
            event.timestamp_ns,
            event.received_timestamp_ns,
            event.source_sequence,
            updates,
        );
        // Segments are cut on receive time, the clock a live strategy ran on.
        self.writer.hold_with(event.received_timestamp_ns, move || {
            event.to_avro(sequence_number)
        });
    }
}

#[derive(Clone)]
struct Config {
    ws_url: String,
    data_dir: PathBuf,
    run_seconds: Option<Duration>,
    segment_duration: Option<Duration>,
    avro_codec: AvroCodecChoice,
    markets: Vec<MarketConfig>,
}

impl Config {
    async fn from_env() -> Result<Self> {
        crate::avro_files::require_segment_spool()?;
        let market_ids = recorded_market_ids()?;
        let ws_url = env_var_any(&["ATLAS_WS_URL", "WS_URL"])
            .unwrap_or_else(|| atlas::DEFAULT_WEBSOCKET_URL.to_owned());
        let api_url =
            env_var_any(&["ATLAS_API_URL"]).unwrap_or_else(|| atlas::DEFAULT_API_URL.to_owned());
        let http = rest_client("the ATLAS HTTP client")?;
        let markets = atlas::fetch_definitions(&http, &api_url, &market_ids)
            .await
            .map_err(|error| anyhow!(error))
            .context("failed to resolve the recorded ATLAS markets")?
            .into_iter()
            .map(MarketConfig::new)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            ws_url,
            data_dir: market_data_root_env().join(DATA_DIR_NAME),
            run_seconds: run_seconds_env()?,
            segment_duration: parse_segment_duration_env()?,
            avro_codec: AvroCodecChoice::from_env()?,
            markets,
        })
    }
}

/// One entry of the recorded instruments file: an ATLAS `marketId`,
/// `4294967297` for the BTC perp. The instrument ID comes from the naming
/// rule in `monte_venues::atlas`, never from the host.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedMarket {
    market_id: u64,
}

fn recorded_market_ids() -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    for RecordedMarket { market_id } in load_recorded::<RecordedMarket>()? {
        ensure!(
            !ids.contains(&market_id),
            "ATLAS market {market_id} is listed twice"
        );
        ids.push(market_id);
    }
    Ok(ids)
}

#[derive(Clone)]
struct MarketConfig {
    kind: MarketKindName,
    /// The market directory and instrument symbol: `BTCUSDTP`.
    symbol: String,
    market_id: u64,
    definition_json: String,
}

impl MarketConfig {
    fn new(definition: MarketDefinition) -> Result<Self> {
        Ok(Self {
            kind: MarketKindName(definition.kind),
            symbol: definition.market_dir(),
            market_id: definition.market_id,
            definition_json: serde_json::to_string(&definition)
                .context("failed to encode an ATLAS market definition")?,
        })
    }
}

#[derive(Clone, Copy)]
struct MarketKindName(MarketKind);

impl MarketKindName {
    fn as_str(self) -> &'static str {
        match self.0 {
            MarketKind::Perp => "perp",
            MarketKind::Spot => "spot",
        }
    }
}

struct AtlasEvent {
    timestamp_ns: i64,
    received_timestamp_ns: i64,
    kind: MarketKindName,
    symbol: String,
    market_id: u64,
    source_sequence: Option<i64>,
    prev_update_id: Option<i64>,
    stream_seq: Option<i64>,
    payload: AtlasPayload,
}

impl AtlasEvent {
    fn to_avro(self, sequence_number: i64) -> Value {
        let event_type = self.payload.event_type();
        Value::Record(vec![
            ("eventType".to_owned(), event_type),
            ("sequenceNumber".to_owned(), Value::Long(sequence_number)),
            (
                "sourceSequence".to_owned(),
                optional_long_value(self.source_sequence),
            ),
            (
                "prevUpdateId".to_owned(),
                optional_long_value(self.prev_update_id),
            ),
            ("streamSeq".to_owned(), optional_long_value(self.stream_seq)),
            ("timestampNs".to_owned(), Value::Long(self.timestamp_ns)),
            (
                "receivedTimestampNs".to_owned(),
                Value::Long(self.received_timestamp_ns),
            ),
            (
                "marketType".to_owned(),
                Value::String(self.kind.as_str().to_owned()),
            ),
            ("symbol".to_owned(), Value::String(self.symbol)),
            ("marketId".to_owned(), Value::Long(self.market_id as i64)),
            ("payload".to_owned(), self.payload.to_avro()),
        ])
    }
}

type AtlasPayload = LevelPayload<AtlasTradeExtra>;

struct AtlasTradeExtra {
    liquidation: bool,
}

impl TradeExtra for AtlasTradeExtra {
    fn avro_fields(self) -> Vec<(String, Value)> {
        vec![("liquidation".to_owned(), Value::Boolean(self.liquidation))]
    }
}

fn new_background(
    schema: &'static Schema,
    codec: Codec,
    data_dir: PathBuf,
    market: &MarketConfig,
    recording_start_ns: i64,
    segment_duration: Option<Duration>,
) -> Result<BackgroundAvroWriter> {
    RotatingAvroWriter::spawn(
        "atlas-avro-writer",
        RotatingWriterSpec {
            schema,
            codec,
            dataset_dir: data_dir.join(market.kind.as_str()).join("events"),
            market_dir: market.symbol.clone(),
            metadata: vec![
                ("dataset_kind".to_owned(), "events".to_owned()),
                ("exchange".to_owned(), "atlas".to_owned()),
                ("market_type".to_owned(), market.kind.as_str().to_owned()),
                ("symbol".to_owned(), market.symbol.clone()),
                ("market_id".to_owned(), market.market_id.to_string()),
                ("instrument".to_owned(), format!("ATLAS.{}", market.symbol)),
                (
                    "market_definition".to_owned(),
                    market.definition_json.clone(),
                ),
                ("schema_version".to_owned(), "v1".to_owned()),
            ],
            recording_start_ns,
            segment_duration,
            label: "ATLAS",
        },
    )
}

#[cfg(test)]
#[path = "atlas_tests.rs"]
mod tests;
