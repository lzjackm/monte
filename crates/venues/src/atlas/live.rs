//! ATLAS order entry for one perp, on a worker thread.
//!
//! Startup checks that the configured instrument and tick fit the market's
//! definition and that the instruction key is bound to the account with the
//! Full scope and increasing nonces (`atlas.getKeys`). It cancels the orders
//! this writer rests on the market (see [`crate::resting_at_startup`]; only
//! orders whose client order ID carries this writer's tag and nonce channel,
//! so other writers on the account are left alone), and reads the position.
//! It then subscribes to the account's `stream.orders` on `/account/ws` and
//! opens the trading websocket `/seq/ws` with a handshake the key signs.
//!
//! From then on, the worker signs each placement and cancel Opaque under the
//! next nonce of its channel and sends it on `/seq/ws`, whose answers come
//! back by JSON-RPC `id`. Writes on one connection reach the venue in send
//! order. Fills, with their fees, and order reports come from
//! `stream.orders` (see [`super::orders`]).
//!
//! A lost or silent connection, an answer that never came, or fills that do
//! not arrive are recovered (see [`recovery`]). Anything the order state
//! cannot account for is fatal, and so is a recovery that fails. On a fatal,
//! and when the strategy drops the venue with orders open, the worker
//! cancels them by client order ID and sweeps this writer's orders on the
//! market over HTTP.
//!
//! Self-trade prevention is ATLAS's, wallet-wide and always on: an incoming
//! order is never cancelled, and an order of the same account (or wallet,
//! with `setStpLevel wallet`) resting against it is. Nothing per order can
//! keep an order from matching another wallet's.

mod recovery;
mod rest;

use super::orders::parse_client_order_id;
use super::orders::{AtlasOrders, CancelAction, OrdersFrame, Reply, sign_cancel_by_seq};
use super::signing::InstructionKey;
use super::typed::{HANDSHAKE_PURPOSE, handshake_digest};
use super::units::MarketUnits;
use super::{MarketDefinition, MarketKind};
pub(crate) use crate::live_session::RecoveryLimits;
use crate::live_session::{
    SessionEnd, Socket, connect, disconnected, next_json, read_frame, send_json, send_text,
    spawn_session, within,
};
use crate::resting_at_startup::{RestingAtStartup, RestingOrders, cancel_resting_at_startup};
use crate::worker::{
    COMMAND_CAPACITY, UntimedRequests, WorkerCommand, WorkerOutput, WorkerVenue, now_timestamp_ns,
};
use futures_util::{SinkExt, StreamExt};
use monte_core::InstrumentId;
use monte_execution::{ExecutionError, OrderEvent, RejectReason};
pub(crate) use rest::Rest;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

const VENUE: &str = "ATLAS";

/// Bounds each request and each step of the handshake.
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long startup may take in all before the venue gives up.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
/// How often both sockets are pinged and checked for silence.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// The account stream sends a heartbeat at least every second: this long
/// without a frame means it is dead.
const ACCOUNT_SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// The trading socket pushes nothing; our pings' pongs keep it heard.
const TRADING_SILENCE_LIMIT: Duration = Duration::from_secs(30);
/// Bounds waiting for a write's answer before recovering.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds waiting for the fills an answer or report said happened.
const FILL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a failed handshake has to say so before trading starts.
const HANDSHAKE_GRACE: Duration = Duration::from_millis(500);
/// How long shutdown waits for its cancels' answers.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Everything the venue needs to trade one ATLAS perp.
#[derive(Clone)]
pub struct AtlasLiveConfig {
    pub instrument: InstrumentId,
    /// The market, as `getSymbols` describes it (see
    /// [`super::fetch_definitions`]).
    pub definition: MarketDefinition,
    pub tick_size: f64,
    /// The HTTP root, e.g. `https://api.atlas.layerzero.network`.
    pub api_url: String,
    /// The websocket root, e.g. `wss://ws.atlas.layerzero.network`.
    pub websocket_url: String,
    /// The ATLAS chain ID every transaction signs: 33003 on mainnet.
    pub chain_id: u32,
    /// The account traded, `0x` and 40 hex digits.
    pub account: String,
    /// The instruction key's private key, 32 bytes of hex.
    pub private_key_hex: String,
    /// The nonce channel, 0 to 3: one per writer on the key.
    pub nonce_channel: u8,
}

/// Check the account, open the session, and start the venue. Sends no order.
pub fn connect_atlas_live_venue(config: AtlasLiveConfig) -> Result<WorkerVenue, ExecutionError> {
    let key = InstructionKey::new(&config.private_key_hex).map_err(ExecutionError::new)?;
    spawn_live_venue_with(config, key, RecoveryLimits::default())
}

/// Start the worker and wait for its session to open.
pub(crate) fn spawn_live_venue_with(
    config: AtlasLiveConfig,
    key: InstructionKey,
    limits: RecoveryLimits,
) -> Result<WorkerVenue, ExecutionError> {
    let (commands, command_rx) = mpsc::channel(COMMAND_CAPACITY);
    spawn_session(
        VENUE,
        "atlas-oe",
        commands,
        STARTUP_TIMEOUT,
        move |runtime, output| {
            start(runtime, config, key, limits, command_rx, output).map(Session::run)
        },
    )
}

/// The market's units, after checking that `config` names it as the venue
/// does and its tick fits.
fn market_units(config: &AtlasLiveConfig) -> Result<MarketUnits, String> {
    let definition = &config.definition;
    if definition.kind != MarketKind::Perp {
        return Err(format!(
            "ATLAS market {} is not a perp; order entry trades only perps",
            definition.market_id
        ));
    }
    if definition.instrument != config.instrument.as_str() {
        return Err(format!(
            "ATLAS names market {} {}, not {}",
            definition.market_id, definition.instrument, config.instrument
        ));
    }
    let units = MarketUnits::new(definition)?;
    units.check_tick_size(config.tick_size)?;
    Ok(units)
}

/// Everything before the session trades. See the module docs.
fn start(
    runtime: &tokio::runtime::Runtime,
    config: AtlasLiveConfig,
    key: InstructionKey,
    limits: RecoveryLimits,
    commands: mpsc::Receiver<WorkerCommand>,
    output: WorkerOutput,
) -> Result<Session, String> {
    let units = market_units(&config)?;
    let account = super::bind::parse_address(&config.account)?;
    let account_hex = crate::evm::hex::hex_data(account);
    let rest = Rest::new(&config.api_url, account_hex.clone())?;
    let key_hex = key.address_hex();
    let mut orders = AtlasOrders::new(
        config.instrument.clone(),
        units,
        key,
        config.chain_id,
        account,
        config.nonce_channel,
        now_timestamp_ns(),
    )?;
    runtime.block_on(rest.check_key(&key_hex))?;
    eprintln!(
        "ATLAS: trading {} (market {}) for account {account_hex} with key {key_hex} on nonce \
         channel {}",
        config.instrument, config.definition.market_id, config.nonce_channel
    );
    cancel_resting_at_startup(
        &mut RestingAtlasOrders {
            runtime,
            rest: &rest,
            orders: &mut orders,
        },
        VENUE,
    )
    .map_err(|error| error.message().to_owned())?;
    let (account_socket, trading_socket) = runtime.block_on(async {
        // Nothing of ours rests, so nothing can move the position before
        // the stream opens: it reports every fill after its snapshot.
        let account_socket =
            open_account_stream(&config.websocket_url, &mut orders, &account_hex).await?;
        let position = rest.position(orders.units().market_id).await?;
        let position = orders.units().reported_quantity(&position)?;
        orders.set_position(position);
        eprintln!("ATLAS: position {}", orders.position_text(position));
        let trading_socket = open_trading_socket(&config.websocket_url, &orders).await?;
        Ok::<_, String>((account_socket, trading_socket))
    })?;
    Ok(Session {
        websocket_url: config.websocket_url,
        rest,
        limits,
        orders,
        account_socket,
        trading_socket,
        commands,
        output,
        untimed: UntimedRequests::default(),
        sent_at: BTreeMap::new(),
        awaiting_fills_since: None,
        account_heard: Instant::now(),
        trading_heard: Instant::now(),
    })
}

/// Subscribe to the account's order and fill reports on `/account/ws`,
/// after the cursor's last report, and read the subscription's answer.
async fn open_account_stream(
    websocket_url: &str,
    orders: &mut AtlasOrders,
    account: &str,
) -> Result<Socket, String> {
    let url = format!("{}/account/ws", websocket_url.trim_end_matches('/'));
    let mut socket = connect(&url).await?;
    let mut params = json!({"stream": "orders", "accountAddress": account,
                            "types": ["order", "fill", "reject"]});
    if let Some(after) = orders.cursor().resume_after() {
        params["afterReportNo"] = json!(after.to_string());
    }
    send_json(
        &mut socket,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "atlas.subscribe", "params": params}),
    )
    .await?;
    let id = within(HANDSHAKE_TIMEOUT, "the orders subscription", async {
        loop {
            let message = next_json(&mut socket, VENUE).await?;
            if message["id"] == 1 {
                if let Some(error) = message.get("error").filter(|error| !error.is_null()) {
                    return Err(format!("ATLAS refused the orders subscription: {error}"));
                }
                return message["result"]["subscriptionId"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("ATLAS orders subscription answered {message}"));
            }
        }
    })
    .await?;
    orders.cursor_mut().subscribed(id);
    Ok(socket)
}

/// Open `/seq/ws` with the handshake frame the key signs. Success has no
/// answer; a refusal is one error frame and a close.
async fn open_trading_socket(websocket_url: &str, orders: &AtlasOrders) -> Result<Socket, String> {
    let url = format!("{}/seq/ws", websocket_url.trim_end_matches('/'));
    let mut socket = connect(&url).await?;
    let ts_ms = now_timestamp_ns() / 1_000_000;
    // Any u64; the venue keeps no replay cache of them.
    let nonce = ts_ms;
    let chain_id = u64::from(orders.chain_id());
    let digest = handshake_digest(orders.account(), nonce, ts_ms, chain_id);
    let signature = orders.key().sign_digest(&digest);
    let handshake = json!({
        "purpose": HANDSHAKE_PURPOSE,
        "account_address": crate::evm::hex::hex_data(orders.account()),
        "nonce": nonce,
        "ts_ms": ts_ms,
        "chain_id": chain_id.to_string(),
        "signature": signature.to_vec(),
    });
    send_json(&mut socket, &handshake).await?;
    match tokio::time::timeout(HANDSHAKE_GRACE, next_json(&mut socket, VENUE)).await {
        Err(_) => Ok(socket),
        Ok(Ok(message)) if message.get("error").is_some() => Err(format!(
            "ATLAS refused the trading handshake: {}",
            message["error"]
        )),
        Ok(Ok(message)) => Err(format!(
            "ATLAS answered the trading handshake with {message}"
        )),
        Ok(Err(error)) => Err(format!("ATLAS trading handshake: {error}")),
    }
}

struct Session {
    websocket_url: String,
    rest: Rest,
    limits: RecoveryLimits,
    orders: AtlasOrders,
    account_socket: Socket,
    trading_socket: Socket,
    commands: mpsc::Receiver<WorkerCommand>,
    output: WorkerOutput,
    /// Requests taken but not yet timed.
    untimed: UntimedRequests,
    /// When each unanswered write went out, by JSON-RPC id.
    sent_at: BTreeMap<u64, Instant>,
    /// Since when an order has waited for fills its ending promised.
    awaiting_fills_since: Option<Instant>,
    account_heard: Instant,
    trading_heard: Instant,
}

impl Session {
    async fn run(mut self) {
        let mut end = self.trade().await;
        while let SessionEnd::Disconnected(reason) = end {
            end = match self.recover(reason).await {
                Ok(()) => self.trade().await,
                Err(end) => end,
            };
        }
        match end {
            SessionEnd::Disconnected(_) => unreachable!("recovered above"),
            SessionEnd::Shutdown => {
                if self.orders.has_open_orders() {
                    self.cancel_everything(true).await;
                }
                let _ = self.trading_socket.close(None).await;
                let _ = self.account_socket.close(None).await;
            }
            SessionEnd::Fatal { error, connected } => {
                eprintln!("ATLAS venue stopping: {error}");
                self.output.stop(error);
                self.untimed.drain(&self.output);
                self.cancel_everything(connected).await;
                crate::live_session::drain_commands_after_fatal(&mut self.commands, &self.output)
                    .await;
            }
        }
    }

    async fn trade(&mut self) -> SessionEnd {
        let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
        loop {
            if let Err(end) = self.flush().await {
                return end;
            }
            let orders = &self.orders;
            self.untimed.settle(&self.output, |internal_order_id| {
                orders.is_queued(internal_order_id)
            });
            if self.orders.awaiting_fills() {
                self.awaiting_fills_since.get_or_insert_with(Instant::now);
            } else {
                self.awaiting_fills_since = None;
            }
            let reply_due = self.sent_at.values().min().map(|at| *at + REPLY_TIMEOUT);
            let fills_due = self.awaiting_fills_since.map(|at| at + FILL_TIMEOUT);
            let due = match (reply_due, fills_due) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            tokio::select! {
                biased;
                command = self.commands.recv() => match command {
                    Some(command) => {
                        self.on_command(command);
                        while let Ok(command) = self.commands.try_recv() {
                            self.on_command(command);
                        }
                    }
                    None => {
                        self.drain_on_shutdown().await;
                        return SessionEnd::Shutdown;
                    }
                },
                frame = self.trading_socket.next() => {
                    if let Err(end) = self.on_trading_frame(frame).await {
                        return end;
                    }
                }
                frame = self.account_socket.next() => {
                    if let Err(end) = self.on_account_frame(frame).await {
                        return end;
                    }
                }
                _ = async {
                    match due {
                        Some(due) => tokio::time::sleep_until(due).await,
                        None => std::future::pending().await,
                    }
                } => {
                    return disconnected(if reply_due.is_some_and(|due| due <= Instant::now()) {
                        "ATLAS write answer timed out".to_owned()
                    } else {
                        "ATLAS fills did not arrive".to_owned()
                    });
                }
                _ = heartbeat.tick() => {
                    if let Err(end) = self.heartbeat().await {
                        return end;
                    }
                }
            }
        }
    }

    async fn heartbeat(&mut self) -> Result<(), SessionEnd> {
        if self.account_heard.elapsed() > ACCOUNT_SILENCE_LIMIT {
            return Err(disconnected("ATLAS account stream went silent".to_owned()));
        }
        if self.trading_heard.elapsed() > TRADING_SILENCE_LIMIT {
            return Err(disconnected("ATLAS trading socket went silent".to_owned()));
        }
        for socket in [&mut self.trading_socket, &mut self.account_socket] {
            if let Err(error) = socket.send(Message::Ping(Vec::new().into())).await {
                return Err(disconnected(format!("ATLAS ping failed: {error}")));
            }
        }
        Ok(())
    }

    /// Flush queued cancels and wait briefly for answers before returning to
    /// `run()`, which then cancels whatever is left.
    async fn drain_on_shutdown(&mut self) {
        if let Err(error) = self.flush().await {
            eprintln!("ATLAS shutdown flush failed: {error:?}");
        }
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        while self.orders.has_in_flight() {
            tokio::select! {
                frame = self.trading_socket.next() => {
                    if self.on_trading_frame(frame).await.is_err() {
                        break;
                    }
                }
                frame = self.account_socket.next() => {
                    if self.on_account_frame(frame).await.is_err() {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => break,
            }
        }
        self.untimed.drain(&self.output);
    }

    fn on_command(&mut self, command: WorkerCommand) {
        let now = now_timestamp_ns();
        self.untimed.take(&command);
        match &command {
            WorkerCommand::Submit(request) => {
                if let Err(reason) = self.orders.submit(request, now) {
                    self.output.emit_all(command.rejected(now, reason));
                }
            }
            WorkerCommand::Cancel(request) => match self.orders.cancel(request) {
                CancelAction::Queued | CancelAction::Deferred => {}
                CancelAction::CancelledLocally => {
                    self.output.emit(OrderEvent::CancelAccepted {
                        timestamp: now,
                        internal_order_id: request.internal_order_id.clone(),
                        transaction_hash: None,
                    });
                }
                CancelAction::Refused(reason) => {
                    self.output.emit_all(command.rejected(now, reason));
                }
            },
            // The capability table gives ATLAS no modify.
            WorkerCommand::Replace(_) => self.output.emit_all(command.rejected(
                now,
                RejectReason::InvalidOrder("ATLAS order entry does not modify orders".to_owned()),
            )),
            WorkerCommand::CancelAll(cancels) => {
                let events = self.orders.cancel_all(cancels, now);
                if !events.is_empty() {
                    self.output.emit_all(events);
                }
            }
        }
    }

    /// Sign and send what is queued, on the trading socket.
    async fn flush(&mut self) -> Result<(), SessionEnd> {
        if !self.orders.has_queued() {
            return Ok(());
        }
        let mut sends = self.orders.take_sends(now_timestamp_ns()).into_iter();
        while let Some(send) = sends.next() {
            let started = now_timestamp_ns();
            let sent = send_text(&mut self.trading_socket, send.text).await;
            let done = sent.is_ok().then(now_timestamp_ns);
            self.untimed
                .sent(&self.output, &send.requests, started, done);
            // Unanswered even if the write failed: it may have reached the
            // venue, and recovery settles it.
            self.sent_at.insert(send.id, Instant::now());
            if let Err(error) = sent {
                // The rest of the batch was never written: nothing to settle.
                let now = now_timestamp_ns();
                for unsent in sends {
                    for internal_order_id in &unsent.requests {
                        self.untimed.not_sent(&self.output, internal_order_id);
                    }
                    let events = self.orders.unsent(unsent.id, now);
                    self.output.emit_all(events);
                }
                return Err(disconnected(format!("ATLAS send failed: {error}")));
            }
        }
        Ok(())
    }

    async fn on_trading_frame(
        &mut self,
        frame: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    ) -> Result<(), SessionEnd> {
        self.trading_heard = Instant::now();
        let Some(text) = read_frame(&mut self.trading_socket, frame, VENUE)
            .await
            .map_err(disconnected)?
        else {
            return Ok(());
        };
        let message: Value = serde_json::from_str(&text).map_err(|error| SessionEnd::Fatal {
            error: ExecutionError::new(format!("ATLAS sent invalid JSON ({error}): {text}")),
            connected: true,
        })?;
        let id = message["id"].as_u64();
        let reply = Reply::from_response(&message);
        match (id, reply) {
            (Some(id), Some(reply)) if self.orders.is_in_flight(id) => {
                self.sent_at.remove(&id);
                if let Reply::Error { code, .. } = &reply
                    && super::orders::outcome_unknown(*code)
                {
                    return Err(disconnected(format!(
                        "ATLAS write {id} outcome unknown: {text}"
                    )));
                }
                let events = self
                    .orders
                    .on_reply(id, reply, now_timestamp_ns())
                    .map_err(|error| SessionEnd::Fatal {
                        error,
                        connected: true,
                    })?;
                self.output.emit_all(events);
                Ok(())
            }
            // A connection-level error (`id` null) ends the connection.
            (None, Some(Reply::Error { .. })) => {
                Err(disconnected(format!("ATLAS trading socket error: {text}")))
            }
            _ => Ok(()),
        }
    }

    async fn on_account_frame(
        &mut self,
        frame: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    ) -> Result<(), SessionEnd> {
        self.account_heard = Instant::now();
        let Some(text) = read_frame(&mut self.account_socket, frame, VENUE)
            .await
            .map_err(disconnected)?
        else {
            return Ok(());
        };
        let message: Value = serde_json::from_str(&text).map_err(|error| SessionEnd::Fatal {
            error: ExecutionError::new(format!("ATLAS sent invalid JSON ({error}): {text}")),
            connected: true,
        })?;
        match message["method"].as_str() {
            Some("stream.orders") => {
                match self
                    .orders
                    .on_orders_frame(&message["params"], now_timestamp_ns())
                    .map_err(|error| SessionEnd::Fatal {
                        error,
                        connected: true,
                    })? {
                    OrdersFrame::Events(events) => {
                        if !events.is_empty() {
                            self.output.emit_all(events);
                        }
                        Ok(())
                    }
                    OrdersFrame::Resubscribe(reason) => Err(disconnected(reason)),
                }
            }
            Some("stream.closed") => Err(disconnected(format!(
                "ATLAS closed the orders stream: {}",
                message["params"]
            ))),
            _ => Ok(()),
        }
    }

    /// Cancel everything of ours on the market before the venue stops: each
    /// open order by client order ID, then whatever this writer still rests,
    /// over HTTP, which a lost socket does not stop.
    async fn cancel_everything(&mut self, _connected: bool) {
        for (internal_order_id, client_order_id) in self.orders.open_client_order_ids() {
            let now = now_timestamp_ns();
            let nonce = self.orders.next_nonce(now);
            let command = super::signing::Command::CancelOrder(super::signing::CancelOrder {
                account: *self.orders.account(),
                client_order_id: self.orders.issue_client_order_id(),
                market: self.orders.units().market,
                target: super::signing::OrderTarget::ClientOrderId(client_order_id),
            });
            let signed = self.orders.key().sign_opaque(
                self.orders.chain_id(),
                self.orders.account(),
                nonce,
                &command,
            );
            match self.rest.send_tx(&signed.envelope_hex()).await {
                Ok(Reply::Result(_)) | Ok(Reply::Error { code: 44, .. }) => {}
                Ok(reply) => {
                    eprintln!("ATLAS refused the cancel of {internal_order_id}: {reply:?}")
                }
                Err(error) => eprintln!("ATLAS cancel of {internal_order_id} failed: {error}"),
            }
        }
        let sweep = RestingAtlasSweep {
            rest: &self.rest,
            orders: &mut self.orders,
        };
        if let Err(error) = sweep.sweep().await {
            eprintln!(
                "ATLAS could not sweep this writer's resting orders ({error}); check the \
                 account by hand"
            );
        }
    }
}

/// This writer's orders on the market among `orders` (every order of the
/// account): by market and client order ID tag.
fn ours<'a>(orders: &'a AtlasOrders, resting: &'a [Value]) -> impl Iterator<Item = &'a Value> {
    resting.iter().filter(|order| {
        order["marketId"].as_u64() == Some(orders.units().market_id)
            && order["clOrdId"]
                .as_str()
                .and_then(parse_client_order_id)
                .is_some_and(|id| orders.ids().is_ours(&id))
    })
}

/// The `seq` of an `Order` object, which a cancel by order ID names.
fn order_seq(order: &Value) -> Option<u64> {
    order["seq"].as_u64().or_else(|| {
        order["orderId"]
            .as_str()
            .and_then(|id| id.rsplit(':').next())
            .and_then(|seq| seq.parse().ok())
    })
}

/// Cancel `resting` by order `seq` over HTTP.
async fn cancel_by_seq(
    rest: &Rest,
    orders: &mut AtlasOrders,
    resting: &[Value],
) -> Result<(), String> {
    for order in resting {
        let Some(seq) = order_seq(order) else {
            return Err(format!("ATLAS order without seq: {order}"));
        };
        let signed = sign_cancel_by_seq(orders, seq, now_timestamp_ns());
        match rest.send_tx(&signed.envelope_hex()).await? {
            // Gone already: the next read shows what is left.
            Reply::Result(_) | Reply::Error { code: 44, .. } => {}
            Reply::Error { code, message } => {
                return Err(format!("ATLAS refused a cancel ({code}): {message}"));
            }
        }
    }
    Ok(())
}

/// One order the account rests, as `getOpenOrders` lists it; only printed.
#[derive(Debug)]
#[allow(dead_code)]
struct RestingAtlasOrder(Value);

/// This writer's orders at startup: listed by `getOpenOrders`, and cancelled
/// by order `seq`. Orders of other writers on other markets are logged and
/// left; orders of another writer on this strategy's market refuse startup
/// after our own orders are cancelled.
struct RestingAtlasOrders<'a> {
    runtime: &'a tokio::runtime::Runtime,
    rest: &'a Rest,
    orders: &'a mut AtlasOrders,
}

impl RestingAtStartup for RestingAtlasOrders<'_> {
    type Order = RestingAtlasOrder;

    fn resting_orders(&mut self) -> Result<RestingOrders<RestingAtlasOrder>, ExecutionError> {
        let resting = self
            .runtime
            .block_on(self.rest.open_orders())
            .map_err(ExecutionError::new)?;
        let market_id = self.orders.units().market_id;
        let mine: Vec<Value> = ours(self.orders, &resting).cloned().collect();
        let same_market_foreign: Vec<&Value> = resting
            .iter()
            .filter(|order| {
                order["marketId"].as_u64() == Some(market_id)
                    && !order["clOrdId"]
                        .as_str()
                        .and_then(parse_client_order_id)
                        .is_some_and(|id| self.orders.ids().is_ours(&id))
            })
            .collect();
        let other_markets = resting.len() - mine.len() - same_market_foreign.len();
        if other_markets > 0 {
            eprintln!(
                "ATLAS: account {} rests {other_markets} orders on other markets; leaving them",
                self.rest.account
            );
        }
        let foreign_error = (!same_market_foreign.is_empty()).then(|| {
            ExecutionError::new(format!(
                "ATLAS account {} rests {} order(s) of another writer on {} (market {market_id})",
                self.rest.account,
                same_market_foreign.len(),
                self.orders.units().symbol
            ))
        });
        Ok(RestingOrders::with_other_market(
            mine.into_iter().map(RestingAtlasOrder).collect(),
            foreign_error,
        ))
    }

    fn cancel(&mut self, resting: &[RestingAtlasOrder]) -> Result<(), ExecutionError> {
        let resting: Vec<Value> = resting.iter().map(|order| order.0.clone()).collect();
        self.runtime
            .block_on(cancel_by_seq(self.rest, self.orders, &resting))
            .map_err(ExecutionError::new)
    }
}

/// The shutdown sweep: [`RestingAtlasOrders`] from inside the runtime.
struct RestingAtlasSweep<'a> {
    rest: &'a Rest,
    orders: &'a mut AtlasOrders,
}

impl RestingAtlasSweep<'_> {
    async fn sweep(self) -> Result<(), String> {
        for _ in 0..3 {
            let resting = self.rest.open_orders().await?;
            let mine: Vec<Value> = ours(self.orders, &resting).cloned().collect();
            if mine.is_empty() {
                return Ok(());
            }
            eprintln!("ATLAS: cancelling {} orders at shutdown", mine.len());
            cancel_by_seq(self.rest, self.orders, &mine).await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let resting = self.rest.open_orders().await?;
        if ours(self.orders, &resting).next().is_none() {
            return Ok(());
        }
        Err("orders still rest after 3 rounds of shutdown cancels".to_owned())
    }
}
