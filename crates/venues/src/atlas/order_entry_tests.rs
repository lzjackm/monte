use super::live::{AtlasLiveConfig, RecoveryLimits, spawn_live_venue_with};
use super::orders::{AtlasOrders, CancelAction, OrdersFrame, Reply, Unanswered, reject_reason};
use super::signing::tests::{TEST_KEY, bytes};
use super::signing::{InstructionKey, MAINNET_CHAIN_ID, nonce_millis};
use super::tests::btc;
use super::typed::handshake_digest;
use super::units::tests::btc_units;
use crate::worker::VenueEvent;
use monte_core::{ActorId, InstrumentId, OrderType, Side, TimeInForce, Timestamp};
use monte_execution::{
    CancelOrderRequest, ExecutionVenue, FillLiquidity, OrderEvent, RejectKind, RejectReason,
    SubmitOrderRequest,
};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const ACCOUNT: &str = "0x1111111111111111111111111111111111111111";
const KEY_ADDRESS: &str = "0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266";
const MARKET_ID: u64 = 4_294_967_297;
const CHANNEL: u8 = 2;
/// 2026-09-21.
const NOW: Timestamp = 1_790_000_000_000_000_000;

fn instrument() -> InstrumentId {
    InstrumentId::from("ATLAS.BTCUSDTP")
}

fn orders() -> AtlasOrders {
    AtlasOrders::new(
        instrument(),
        btc_units(),
        InstructionKey::new(TEST_KEY).unwrap(),
        MAINNET_CHAIN_ID,
        bytes(ACCOUNT),
        CHANNEL,
        NOW,
    )
    .unwrap()
}

fn ioc(id: &str, side: Side, price: f64, quantity: f64) -> SubmitOrderRequest {
    SubmitOrderRequest {
        timestamp: NOW,
        internal_order_id: id.into(),
        actor_id: ActorId::from("Aggressor:a"),
        instrument: instrument(),
        side,
        order_type: OrderType::Limit,
        time_in_force: TimeInForce::Ioc,
        price,
        quantity,
        post_only: false,
        reference_price: None,
    }
}

fn gtc(id: &str, side: Side, price: f64, quantity: f64) -> SubmitOrderRequest {
    SubmitOrderRequest {
        time_in_force: TimeInForce::Gtc,
        post_only: true,
        ..ioc(id, side, price, quantity)
    }
}

fn cancel(id: &str) -> CancelOrderRequest {
    CancelOrderRequest {
        timestamp: NOW,
        internal_order_id: id.into(),
        venue_order_id: None,
        actor_id: ActorId::from("Aggressor:a"),
        instrument: instrument(),
        side: Side::Buy,
    }
}

/// A placement's fields, read back from its envelope's bytes.
#[derive(Debug, PartialEq)]
struct Placed {
    nonce: u64,
    account: String,
    market: Vec<u8>,
    client_order_id: String,
    side: u8,
    quantity: i64,
    price: i64,
    post_only: u8,
    time_in_force: u8,
    reduce_only: u8,
}

fn envelope_of(request: &Value) -> Vec<u8> {
    assert_eq!(request["method"], "atlas.sendRawTransaction");
    let hex = request["params"][0].as_str().unwrap();
    assert!(hex.starts_with("0x") && hex[2..].bytes().all(|b| !b.is_ascii_uppercase()));
    crate::evm::hex::decode_hex_data(hex).unwrap()
}

/// The bytes of an Opaque envelope: type, scheme, the transaction, then a
/// 65-byte proof.
fn command_bytes(envelope: &[u8]) -> &[u8] {
    assert_eq!(&envelope[..2], &[0x00, 0x01]);
    assert_eq!(&envelope[6..26], &bytes::<20>(ACCOUNT));
    assert_eq!(&envelope[26..46], &bytes::<20>(KEY_ADDRESS));
    assert_eq!(envelope[46], 1, "an increasing nonce");
    assert_eq!(envelope[envelope.len() - 66], 0x41);
    &envelope[55..envelope.len() - 66]
}

fn nonce_of(envelope: &[u8]) -> u64 {
    u64::from_be_bytes(envelope[47..55].try_into().unwrap())
}

fn placed(request: &Value) -> Placed {
    let envelope = envelope_of(request);
    let command = command_bytes(&envelope);
    assert_eq!(&command[..2], &[0x61, 0xcd]);
    let i64_at = |at: usize| i64::from_be_bytes(command[at..at + 8].try_into().unwrap());
    assert_eq!(command[107 - 55], 0, "limit");
    Placed {
        nonce: nonce_of(&envelope),
        account: crate::evm::hex::hex_data(&command[2..22]),
        market: command[22..27].to_vec(),
        client_order_id: crate::evm::hex::hex_data(&command[27..43]),
        side: command[43],
        quantity: i64_at(44),
        price: i64_at(53),
        post_only: command[61],
        time_in_force: command[62],
        reduce_only: command[64],
    }
}

/// A cancel's target client order ID.
fn cancel_target(request: &Value) -> String {
    let envelope = envelope_of(request);
    let command = command_bytes(&envelope);
    assert_eq!(&command[..2], &[0x65, 0x5f]);
    assert_eq!(command[43], 1, "by client order ID");
    crate::evm::hex::hex_data(&command[44..60])
}

fn ack(client_order_id: &str, size: &str, filled: &str, leaves: &str, seq: u64) -> Value {
    json!({"type": "placeOrderAccepted", "txId": "0xabc", "accountAddress": ACCOUNT,
           "clOrdId": client_order_id, "marketId": MARKET_ID, "side": "buy",
           "orderType": "limit", "price": "70300", "size": size, "filledSize": filled,
           "avgFillPrice": "70280", "leavesQty": leaves, "orderId": format!("perp:1:{seq}"),
           "seq": seq, "immediateOutcome": "partial",
           "iocRemainder": {"kind": "expired", "expiredSize": "0"}})
}

fn fill(trade: &str, client_order_id: &str, side: &str, size: &str) -> Value {
    json!({"tradeId": trade, "orderId": "perp:1:48213", "clOrdId": client_order_id,
           "txId": "0xabc", "marketId": MARKET_ID, "seq": 48213, "accountAddress": ACCOUNT,
           "side": side, "price": "70280", "size": size, "fee": "3.514", "liquidity": "taker",
           "realizedPnl": "0", "liquidation": false, "timestamp": 1_790_000_000_400u64})
}

/// A `stream.orders` notification's params.
struct Stream {
    seq: u64,
    report_no: u64,
}

impl Stream {
    fn new() -> Self {
        Self {
            seq: 0,
            report_no: 100,
        }
    }

    fn frame(&mut self, mut data: Value) -> Value {
        self.seq += 1;
        if matches!(data["type"].as_str(), Some("fill" | "order")) {
            self.report_no += 1;
            data["reportNo"] = json!(self.report_no.to_string());
        }
        json!({"subscriptionId": "sub_1", "seq": self.seq.to_string(), "snapshot": false,
               "accountAddress": ACCOUNT, "data": data})
    }

    fn fill(&mut self, fill: Value) -> Value {
        self.frame(json!({"type": "fill", "gk": {"height": "1", "ordinal": 1},
                          "logTime": 1, "fill": fill}))
    }

    fn order(&mut self, order: Value) -> Value {
        self.frame(json!({"type": "order", "gk": {"height": "1", "ordinal": 1},
                          "logTime": 1, "order": order}))
    }
}

fn frame_events(orders: &mut AtlasOrders, params: Value) -> Vec<OrderEvent> {
    match orders.on_orders_frame(&params, NOW).unwrap() {
        OrdersFrame::Events(events) => plain(events),
        OrdersFrame::Resubscribe(reason) => panic!("resubscribe: {reason}"),
    }
}

fn plain(events: Vec<VenueEvent>) -> Vec<OrderEvent> {
    events.into_iter().map(|event| event.event).collect()
}

/// Submit and send one order: its JSON-RPC id and placement.
fn send_one(orders: &mut AtlasOrders, request: SubmitOrderRequest) -> (u64, Placed) {
    orders.submit(&request, NOW).unwrap();
    let mut sends = orders.take_sends(NOW);
    assert_eq!(sends.len(), 1);
    let send = sends.remove(0);
    assert_eq!(send.requests, vec![request.internal_order_id.clone()]);
    let parsed: Value = serde_json::from_str(&send.text).unwrap();
    assert_eq!(parsed["id"], send.id);
    (send.id, placed(&parsed))
}

/// An IOC buy is one placeOrder: our account and market, a client order ID
/// with this writer's tag and channel, the size and price as mantissas,
/// IOC, cross, not reduce-only, under the channel's next nonce. Its answer
/// says 0.3 of 0.5 filled and nothing rests: the order is accepted, and
/// once the 0.3 fill arrives with its fee, the rest expires.
#[test]
fn an_ioc_fills_then_expires_its_remainder() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
    assert_eq!(order.account, ACCOUNT);
    assert_eq!(order.market, vec![1, 0, 0, 0, 1]);
    assert!(order.client_order_id.starts_with("0x4d4e544502000000"));
    assert_eq!(
        (order.side, order.quantity, order.price),
        (0, 50_000_000, 703_000_000_000_000)
    );
    assert_eq!(
        (order.post_only, order.time_in_force, order.reduce_only),
        (0, 0, 0)
    );
    assert_eq!(order.nonce & 0b11, u64::from(CHANNEL));
    assert_eq!(nonce_millis(order.nonce), NOW / 1_000_000);

    let events = plain(
        orders
            .on_reply(
                id,
                Reply::Result(ack(&order.client_order_id, "0.5", "0.3", "0", 48213)),
                NOW,
            )
            .unwrap(),
    );
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Accepted { venue_order_id, transaction_hash, .. }]
            if venue_order_id.as_str() == "perp:1:48213"
                && transaction_hash.as_deref().is_some_and(|hash| hash.len() == 66)
    ));
    assert!(orders.awaiting_fills());
    let mut stream = Stream::new();
    let events = orders
        .on_orders_frame(
            &stream.fill(fill("t1", &order.client_order_id, "buy", "0.3")),
            NOW,
        )
        .unwrap();
    let OrdersFrame::Events(events) = events else {
        panic!()
    };
    assert!(matches!(
        events.as_slice(),
        [
            VenueEvent { event: OrderEvent::Filled { quantity, price, fee_quote, liquidity: FillLiquidity::Aggressive, left_book: false, .. }, venue_ts: Some(ts), .. },
            VenueEvent { event: OrderEvent::Expired { .. }, .. },
        ] if *quantity == 0.3 && *price == 70_280.0 && *fee_quote == 3.514
            && *ts == 1_790_000_000_400_000_000
    ));
    assert!(!orders.awaiting_fills());
    assert!(!orders.has_open_orders());
    assert_eq!(orders.position(), 30_000_000);
    assert_eq!(orders.cursor().resume_after(), Some(101));
}

/// Fills that come before the answer wait for it, so `Accepted` comes
/// first; the fill that completes the order says it left the book.
#[test]
fn fills_before_the_answer_wait_for_it() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, ioc("o1", Side::Sell, 70_300.0, 0.5));
    let mut stream = Stream::new();
    let cl = &order.client_order_id;
    assert!(frame_events(&mut orders, stream.fill(fill("t1", cl, "sell", "0.2"))).is_empty());
    assert!(frame_events(&mut orders, stream.fill(fill("t2", cl, "sell", "0.3"))).is_empty());
    let events = plain(
        orders
            .on_reply(id, Reply::Result(ack(cl, "0.5", "0.5", "0", 7)), NOW)
            .unwrap(),
    );
    assert!(matches!(
        events.as_slice(),
        [
            OrderEvent::Accepted { .. },
            OrderEvent::Filled {
                left_book: false,
                ..
            },
            OrderEvent::Filled {
                left_book: true,
                ..
            },
        ]
    ));
    assert!(!orders.has_open_orders());
    assert_eq!(orders.position(), -50_000_000);
    // A fill replayed after a reconnect is not counted twice.
    assert!(frame_events(&mut orders, stream.fill(fill("t2", cl, "sell", "0.3"))).is_empty());
}

#[test]
fn an_ioc_that_fills_nothing_expires_at_its_answer() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
    let events = plain(
        orders
            .on_reply(
                id,
                Reply::Result(ack(&order.client_order_id, "0.5", "0", "0", 7)),
                NOW,
            )
            .unwrap(),
    );
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Accepted { .. }, OrderEvent::Expired { .. }]
    ));
    assert!(!orders.has_open_orders());
}

/// A maker fill reports its rebate as a negative fee and its liquidity as
/// passive, so the strategy calibrates its fee model on both sides.
#[test]
fn a_maker_fill_carries_its_rebate_and_liquidity() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, gtc("q1", Side::Buy, 70_000.0, 0.5));
    orders
        .on_reply(
            id,
            Reply::Result(ack(&order.client_order_id, "0.5", "0", "0.5", 9)),
            NOW,
        )
        .unwrap();
    let mut maker = fill("t1", &order.client_order_id, "buy", "0.5");
    maker["liquidity"] = json!("maker");
    maker["fee"] = json!("-0.000351");
    let mut stream = Stream::new();
    let events = frame_events(&mut orders, stream.fill(maker));
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Filled { liquidity: FillLiquidity::Passive, fee_quote, left_book: true, .. }]
            if *fee_quote == -0.000351
    ));
}

/// Every refusal the venue can give a placement gets its reason, and the
/// collar (55) reads as a price the venue will not take.
#[test]
fn refusals_map_to_reasons() {
    let cases = [
        (40, RejectKind::LocalCheck, "invalid_price"),
        (55, RejectKind::LocalCheck, "invalid_price"),
        (176, RejectKind::LocalCheck, "invalid_price"),
        (42, RejectKind::LocalCheck, "invalid_size"),
        (43, RejectKind::LocalCheck, "invalid_size"),
        (59, RejectKind::Expected, "post_only_would_cross"),
        (65, RejectKind::Expected, "no_free_slot"),
        (-20001, RejectKind::Unexpected, "rate_limited"),
        (-20015, RejectKind::UnknownOutcome, "not_sent"),
        (33, RejectKind::LocalCheck, "invalid_order"),
        (-10022, RejectKind::LocalCheck, "invalid_order"),
        (61, RejectKind::Unexpected, "venue_error"),
        (21, RejectKind::Unexpected, "venue_error"),
    ];
    for (code, kind, name) in cases {
        let reason = reject_reason(code, "text");
        assert_eq!((reason.kind(), reason.code()), (kind, name), "{code}");
        assert_eq!(reason.message(), format!("ATLAS {code}: text"));
    }

    let mut orders = orders();
    let (id, _) = send_one(&mut orders, ioc("o1", Side::Buy, 79_000.0, 0.5));
    let events = plain(
        orders
            .on_reply(
                id,
                Reply::Error {
                    code: 55,
                    message: "Price collar exceeded".to_owned(),
                },
                NOW,
            )
            .unwrap(),
    );
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Rejected { reason: RejectReason::InvalidPrice(text), .. }]
            if text == "ATLAS 55: Price collar exceeded"
    ));
    assert!(!orders.has_open_orders());
}

/// A write whose outcome the venue does not know cannot be settled from its
/// answer.
#[test]
fn an_unknown_outcome_is_not_a_refusal() {
    let mut orders = orders();
    let (id, _) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
    let error = orders
        .on_reply(
            id,
            Reply::Error {
                code: -10010,
                message: "Trading write timeout".to_owned(),
            },
            NOW,
        )
        .unwrap_err();
    assert!(error.message().contains("outcome unknown"), "{error}");
}

/// Only the codes the venue documents as refusals settle a placement as
/// rejected. Any other code, one it has added since or a missing one, may
/// have applied, so it goes through the venue's record like a timeout.
#[test]
fn an_unrecognised_error_code_leaves_the_outcome_unknown() {
    for code in [12345, -32000, 0, 2, 999, -10012] {
        assert!(super::orders::outcome_unknown(code), "{code}");
        let mut orders = orders();
        let (id, _) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
        let error = orders
            .on_reply(
                id,
                Reply::Error {
                    code,
                    message: "something new".to_owned(),
                },
                NOW,
            )
            .unwrap_err();
        assert!(
            error.message().contains("outcome unknown"),
            "{code}: {error}"
        );
        assert!(orders.has_open_orders(), "{code}");
    }
    for code in [-10010, -10011, -32603, -20003] {
        assert!(super::orders::outcome_unknown(code), "{code}");
    }
    for code in [
        40, 55, 176, 42, 43, 44, 59, 65, -20001, -20015, 33, -10022, 61, 21, 290, -32602, -10013,
    ] {
        assert!(!super::orders::outcome_unknown(code), "{code}");
    }
}

#[test]
fn local_checks_refuse_before_sending() {
    let mut orders = orders();
    let refuse = |orders: &mut AtlasOrders, request| orders.submit(&request, NOW).unwrap_err();
    assert!(matches!(
        refuse(&mut orders, ioc("a", Side::Buy, 70_300.5, 0.5)),
        RejectReason::InvalidPrice(_)
    ));
    assert!(matches!(
        refuse(&mut orders, ioc("b", Side::Buy, 70_300.0, 0.000001)),
        RejectReason::InvalidSize(_)
    ));
    assert!(matches!(
        refuse(&mut orders, ioc("c", Side::Buy, 70_300.0, 0.0001)),
        RejectReason::BelowMinimumValue(_)
    ));
    let mut post_only_ioc = ioc("d", Side::Buy, 70_300.0, 0.5);
    post_only_ioc.post_only = true;
    assert!(matches!(
        refuse(&mut orders, post_only_ioc),
        RejectReason::InvalidOrder(_)
    ));
    let mut other = ioc("e", Side::Buy, 70_300.0, 0.5);
    other.instrument = InstrumentId::from("ATLAS.ETHUSDTP");
    assert!(matches!(
        refuse(&mut orders, other),
        RejectReason::InvalidOrder(_)
    ));
    assert!(!orders.has_queued());
}

/// A resting order is cancelled by its client order ID, which needs no
/// answer from the placement first. An order never sent is cancelled here.
#[test]
fn cancels_name_the_order_by_client_order_id() {
    let mut orders = orders();
    orders
        .submit(&gtc("q0", Side::Buy, 70_000.0, 0.5), NOW)
        .unwrap();
    assert_eq!(orders.cancel(&cancel("q0")), CancelAction::CancelledLocally);
    assert!(!orders.has_queued());

    let (id, order) = send_one(&mut orders, gtc("q1", Side::Buy, 70_000.0, 0.5));
    assert_eq!((order.post_only, order.time_in_force), (1, 1));
    assert_eq!(orders.cancel(&cancel("q1")), CancelAction::Queued);
    assert_eq!(orders.cancel(&cancel("q1")), CancelAction::Deferred);
    let sends = orders.take_sends(NOW);
    let request: Value = serde_json::from_str(&sends[0].text).unwrap();
    assert_eq!(cancel_target(&request), order.client_order_id);
    let cancel_nonce = nonce_of(&envelope_of(&request));
    assert!(cancel_nonce > order.nonce);

    let accepted = plain(
        orders
            .on_reply(
                id,
                Reply::Result(ack(&order.client_order_id, "0.5", "0", "0.5", 9)),
                NOW,
            )
            .unwrap(),
    );
    assert!(matches!(accepted.as_slice(), [OrderEvent::Accepted { .. }]));
    assert!(orders.has_open_orders());
    let cancelled = plain(
        orders
            .on_reply(
                sends[0].id,
                Reply::Result(json!({"type": "cancelApplied", "txId": "0xdef",
                                     "origClOrdId": order.client_order_id})),
                NOW,
            )
            .unwrap(),
    );
    assert!(matches!(
        cancelled.as_slice(),
        [OrderEvent::CancelAccepted { .. }]
    ));
    assert!(!orders.has_open_orders());
    // The venue's report of the cancel ends the order without a second event.
    let mut stream = Stream::new();
    let report = json!({"orderId": "perp:1:9", "clOrdId": order.client_order_id,
                        "status": "cancelled", "filledSize": "0", "remainingSize": "0"});
    assert!(frame_events(&mut orders, stream.order(report)).is_empty());
    assert_eq!(
        orders.cancel(&cancel("q1")),
        CancelAction::Refused(RejectReason::OrderNotLive(
            "ATLAS knows no open order q1".to_owned()
        ))
    );
}

/// A resting order the venue cancels unasked (self-trade prevention, the
/// dead-man switch) expires.
#[test]
fn an_order_the_venue_cancels_expires() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, gtc("q1", Side::Buy, 70_000.0, 0.5));
    orders
        .on_reply(
            id,
            Reply::Result(ack(&order.client_order_id, "0.5", "0", "0.5", 9)),
            NOW,
        )
        .unwrap();
    let mut stream = Stream::new();
    let report = json!({"orderId": "perp:1:9", "clOrdId": order.client_order_id,
                        "status": "cancelled", "statusReason": "SELF_TRADE",
                        "filledSize": "0", "remainingSize": "0"});
    let events = frame_events(&mut orders, stream.order(report));
    assert!(matches!(events.as_slice(), [OrderEvent::Expired { .. }]));
}

/// A fill on the market this venue did not place, or a liquidation, means
/// the position is not the strategy's: fatal. Fills on other markets are
/// another writer's.
#[test]
fn fills_the_venue_cannot_explain_are_fatal() {
    let mut orders = orders();
    let mut stream = Stream::new();
    let mut elsewhere = fill("t1", "0x00000000000000000000000000000001", "buy", "1");
    elsewhere["marketId"] = json!(4_294_967_298u64);
    assert!(frame_events(&mut orders, stream.fill(elsewhere)).is_empty());
    let foreign = fill("t2", "0x00000000000000000000000000000001", "buy", "1");
    assert!(orders.on_orders_frame(&stream.fill(foreign), NOW).is_err());

    let mut orders = self::orders();
    let mut stream = Stream::new();
    let (_, order) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
    let mut liquidation = fill("t3", &order.client_order_id, "buy", "0.1");
    liquidation["liquidation"] = json!(true);
    assert!(
        orders
            .on_orders_frame(&stream.fill(liquidation), NOW)
            .is_err()
    );
}

/// A skipped frame resubscribes after the last report; a report already
/// applied is skipped; a gap the venue cannot replay is fatal.
#[test]
fn the_report_stream_resumes_or_fails() {
    let mut orders = orders();
    orders.cursor_mut().subscribed("sub_1".to_owned());
    let mut stream = Stream::new();
    let heartbeat = stream.frame(json!({"type": "heartbeat", "watermark": "1", "logTime": 1,
                                        "scannedThrough": "250"}));
    assert!(frame_events(&mut orders, heartbeat).is_empty());
    assert_eq!(orders.cursor().resume_after(), Some(250));
    stream.seq += 1;
    let skipped = stream.frame(json!({"type": "heartbeat", "watermark": "1", "logTime": 1,
                                      "scannedThrough": "251"}));
    assert!(matches!(
        orders.on_orders_frame(&skipped, NOW).unwrap(),
        OrdersFrame::Resubscribe(_)
    ));
    // A frame of an old subscription is ignored.
    let mut old = skipped.clone();
    old["subscriptionId"] = json!("sub_0");
    assert!(matches!(
        orders.on_orders_frame(&old, NOW).unwrap(),
        OrdersFrame::Events(events) if events.is_empty()
    ));
    orders.cursor_mut().subscribed("sub_1".to_owned());
    let mut stream = Stream::new();
    let gap = stream.frame(json!({"type": "gapNotice", "missing": {"first": "1", "last": "9"}}));
    assert!(orders.on_orders_frame(&gap, NOW).is_err());
}

/// Each send takes the channel's next nonce, and each order a new client
/// order ID.
#[test]
fn nonces_and_client_order_ids_never_repeat() {
    let mut orders = orders();
    for n in 0..3 {
        orders
            .submit(&ioc(&format!("o{n}"), Side::Buy, 70_300.0, 0.5), NOW)
            .unwrap();
    }
    let sends = orders.take_sends(NOW);
    let placed: Vec<Placed> = sends
        .iter()
        .map(|send| placed(&serde_json::from_str(&send.text).unwrap()))
        .collect();
    assert!(
        placed
            .windows(2)
            .all(|pair| pair[1].nonce == pair[0].nonce + 256)
    );
    assert!(
        placed
            .windows(2)
            .all(|pair| pair[1].client_order_id != pair[0].client_order_id)
    );
    assert!(orders.ids().is_ours(&bytes(&placed[0].client_order_id)));
}

// --- The live venue, against local stand-ins for ATLAS. ---

/// What the mock websocket server shows the test.
#[derive(Debug)]
enum Seen {
    Handshake(Value),
    Write(Value),
    Subscribe(Value),
}

enum ToClient {
    Text(Value),
    Close,
}

/// A batch whose send fails part way: the write attempted may have reached
/// the venue and is left for recovery, but the ones after it never went out
/// and are refused as not sent, never resent.
#[test]
fn a_write_never_attempted_is_refused_not_left_for_recovery() {
    let mut orders = orders();
    orders
        .submit(&ioc("o1", Side::Buy, 70_300.0, 0.5), NOW)
        .unwrap();
    orders
        .submit(&ioc("o2", Side::Buy, 70_300.0, 0.5), NOW)
        .unwrap();
    let sends = orders.take_sends(NOW);
    assert_eq!(sends.len(), 2);
    let events = plain(orders.unsent(sends[1].id, NOW));
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Rejected { internal_order_id, reason: RejectReason::NotSent(_), .. }]
            if internal_order_id.as_str() == "o2"
    ));
    let unanswered = orders.unanswered();
    assert!(matches!(
        unanswered.as_slice(),
        [Unanswered::Placement { internal_order_id, .. }] if internal_order_id.as_str() == "o1"
    ));
}

/// A placement whose answer was lost is never offered for a resend: only
/// its client order ID and nonce time, to look it up by. A cancel is
/// offered as its signed bytes.
#[test]
fn only_cancels_are_resent() {
    let mut orders = orders();
    let (_, order) = send_one(&mut orders, gtc("q1", Side::Buy, 70_000.0, 0.5));
    assert_eq!(orders.cancel(&cancel("q1")), CancelAction::Queued);
    let cancel_send = orders.take_sends(NOW).remove(0);
    let unanswered = orders.unanswered();
    assert!(matches!(
        unanswered.as_slice(),
        [
            Unanswered::Placement { client_order_id, signed_ms, .. },
            Unanswered::Cancel { envelope, .. },
        ] if crate::evm::hex::hex_data(client_order_id) == order.client_order_id
            && *signed_ms == NOW / 1_000_000
            && cancel_send.text.contains(envelope.as_str())
    ));
}

/// A report that ends an order without saying how much filled, or a fill
/// without its trade ID, is fatal: never read as nothing filled, nor as one
/// fill with every other ID-less fill.
#[test]
fn a_report_missing_its_quantity_or_trade_id_is_fatal() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, gtc("q1", Side::Buy, 70_000.0, 0.5));
    orders
        .on_reply(
            id,
            Reply::Result(ack(&order.client_order_id, "0.5", "0", "0.5", 9)),
            NOW,
        )
        .unwrap();
    let mut stream = Stream::new();
    let report = json!({"orderId": "perp:1:9", "clOrdId": order.client_order_id,
                        "status": "expired", "remainingSize": "0"});
    let error = orders
        .on_orders_frame(&stream.order(report), NOW)
        .unwrap_err();
    assert!(error.message().contains("filledSize"), "{error}");

    let mut nameless = fill("t1", &order.client_order_id, "buy", "0.1");
    nameless.as_object_mut().unwrap().remove("tradeId");
    let error = orders
        .on_orders_frame(&stream.fill(nameless), NOW)
        .unwrap_err();
    assert!(error.message().contains("tradeId"), "{error}");
    assert!(orders.has_open_orders());
    assert_eq!(orders.position(), 0);
}

/// A report can trail the answer: an order the report ended at 0.1 filled
/// still waits for the 0.3 its answer says, so neither fill is lost.
#[test]
fn the_most_any_source_says_filled_is_awaited() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
    let cl = &order.client_order_id;
    let mut stream = Stream::new();
    let report = json!({"orderId": "perp:1:7", "clOrdId": cl, "status": "expired",
                        "filledSize": "0.1", "remainingSize": "0"});
    assert!(frame_events(&mut orders, stream.order(report)).is_empty());
    let events = plain(
        orders
            .on_reply(id, Reply::Result(ack(cl, "0.5", "0.3", "0", 7)), NOW)
            .unwrap(),
    );
    assert!(matches!(events.as_slice(), [OrderEvent::Accepted { .. }]));
    let events = frame_events(&mut orders, stream.fill(fill("t1", cl, "buy", "0.1")));
    assert!(matches!(events.as_slice(), [OrderEvent::Filled { .. }]));
    assert!(orders.awaiting_fills());
    let events = frame_events(&mut orders, stream.fill(fill("t2", cl, "buy", "0.2")));
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Filled { .. }, OrderEvent::Expired { .. }]
    ));
    assert_eq!(orders.position(), 30_000_000);
}

/// Fills count by trade ID: two fills with distinct IDs both count, a fill
/// replayed after its order ended is skipped by its ID, and a new fill of
/// an order that already ended here is fatal, not taken for a replay. So is
/// a report saying it filled more than was counted.
#[test]
fn fills_count_by_trade_id() {
    let mut orders = orders();
    let (id, order) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
    let cl = &order.client_order_id;
    orders
        .on_reply(id, Reply::Result(ack(cl, "0.5", "0.2", "0", 7)), NOW)
        .unwrap();
    let mut stream = Stream::new();
    let events = frame_events(&mut orders, stream.fill(fill("t1", cl, "buy", "0.1")));
    assert!(matches!(events.as_slice(), [OrderEvent::Filled { .. }]));
    let events = frame_events(&mut orders, stream.fill(fill("t2", cl, "buy", "0.1")));
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Filled { .. }, OrderEvent::Expired { .. }]
    ));
    assert_eq!(orders.position(), 20_000_000);
    assert!(frame_events(&mut orders, stream.fill(fill("t1", cl, "buy", "0.1"))).is_empty());
    let report = json!({"orderId": "perp:1:7", "clOrdId": cl, "status": "expired",
                        "filledSize": "0.2", "remainingSize": "0"});
    assert!(frame_events(&mut orders, stream.order(report)).is_empty());
    let more = json!({"orderId": "perp:1:7", "clOrdId": cl, "status": "expired",
                      "filledSize": "0.3", "remainingSize": "0"});
    assert!(orders.on_orders_frame(&stream.order(more), NOW).is_err());
    let error = orders
        .on_orders_frame(&stream.fill(fill("t3", cl, "buy", "0.1")), NOW)
        .unwrap_err();
    assert!(error.message().contains("ended here"), "{error}");
    assert_eq!(orders.position(), 20_000_000);
}

/// A local stand-in for ATLAS's websockets: `/seq/ws` takes the handshake
/// and hands each write to the test, which answers it; `/account/ws`
/// answers the orders subscription and carries the frames the test sends.
struct MockSockets {
    url: String,
    seen: std_mpsc::Receiver<Seen>,
    trading: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<ToClient>>>>,
    account: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<ToClient>>>>,
    stream: Mutex<Stream>,
}

impl MockSockets {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (seen_tx, seen) = std_mpsc::channel();
        let trading = Arc::new(Mutex::new(Vec::new()));
        let account = Arc::new(Mutex::new(Vec::new()));
        let (trading_shared, account_shared) = (trading.clone(), account.clone());
        thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(serve(
                        stream,
                        seen_tx.clone(),
                        trading_shared.clone(),
                        account_shared.clone(),
                    ));
                }
            });
        });
        Self {
            url,
            seen,
            trading,
            account,
            stream: Mutex::new(Stream::new()),
        }
    }

    fn next(&self) -> Seen {
        self.seen
            .recv_timeout(Duration::from_secs(5))
            .expect("nothing reached the mock sockets")
    }

    fn expect_handshake(&self) -> Value {
        loop {
            if let Seen::Handshake(frame) = self.next() {
                return frame;
            }
        }
    }

    fn expect_subscribe(&self) -> Value {
        loop {
            if let Seen::Subscribe(request) = self.next() {
                return request;
            }
        }
    }

    fn expect_write(&self) -> Value {
        loop {
            if let Seen::Write(request) = self.next() {
                return request;
            }
        }
    }

    /// Answer write `request` with `result`.
    fn answer(&self, request: &Value, result: Value) {
        let reply = json!({"jsonrpc": "2.0", "id": request["id"], "result": result,
                           "rateLimits": {"orders": 100, "cancels": 200}});
        let trading = self.trading.lock().unwrap();
        trading.last().unwrap().send(ToClient::Text(reply)).unwrap();
    }

    fn refuse(&self, request: &Value, code: i64, message: &str) {
        let reply = json!({"jsonrpc": "2.0", "id": request["id"],
                           "error": {"code": code, "message": message}});
        let trading = self.trading.lock().unwrap();
        trading.last().unwrap().send(ToClient::Text(reply)).unwrap();
    }

    fn push(&self, params: Value) {
        let frame = json!({"jsonrpc": "2.0", "method": "stream.orders", "params": params});
        let account = self.account.lock().unwrap();
        account.last().unwrap().send(ToClient::Text(frame)).unwrap();
    }

    fn push_fill(&self, fill: Value) {
        let params = self.stream.lock().unwrap().fill(fill);
        self.push(params);
    }

    fn close_trading(&self) {
        let trading = self.trading.lock().unwrap();
        trading.last().unwrap().send(ToClient::Close).unwrap();
    }

    /// A new subscription's frames number from 1 again.
    fn restart_stream(&self) {
        self.stream.lock().unwrap().seq = 0;
    }
}

async fn serve(
    stream: tokio::net::TcpStream,
    seen: std_mpsc::Sender<Seen>,
    trading: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<ToClient>>>>,
    account: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<ToClient>>>>,
) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    let path = Arc::new(Mutex::new(String::new()));
    let seen_path = path.clone();
    let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(
        stream,
        move |request: &Request, response: Response| {
            *seen_path.lock().unwrap() = request.uri().path().to_owned();
            Ok(response)
        },
    )
    .await
    else {
        return;
    };
    let path = path.lock().unwrap().clone();
    let (to_client, mut from_test) = tokio::sync::mpsc::unbounded_channel();
    let is_trading = path == "/seq/ws";
    if is_trading {
        trading.lock().unwrap().push(to_client);
    } else {
        account.lock().unwrap().push(to_client);
    }
    let mut first = true;
    loop {
        tokio::select! {
            frame = socket.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text,
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                    Some(Ok(_)) => continue,
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                if is_trading && first {
                    first = false;
                    let _ = seen.send(Seen::Handshake(message));
                } else if is_trading {
                    let _ = seen.send(Seen::Write(message));
                } else {
                    let reply = json!({"jsonrpc": "2.0", "id": message["id"],
                                       "result": {"subscriptionId": "sub_1", "snapshotSupported": true}});
                    socket.send(Message::Text(reply.to_string().into())).await.unwrap();
                    let _ = seen.send(Seen::Subscribe(message));
                }
            }
            action = from_test.recv() => match action {
                Some(ToClient::Text(message)) => {
                    let _ = socket.send(Message::Text(message.to_string().into())).await;
                }
                Some(ToClient::Close) | None => {
                    let _ = socket.close(None).await;
                    return;
                }
            },
        }
    }
}

/// A JSON-RPC request the mock HTTP API received.
#[derive(Clone, Debug)]
struct Call {
    path: String,
    body: Value,
}

/// A local stand-in for ATLAS's HTTP API: answers each JSON-RPC method with
/// its scripted result (the last repeating); `/seq/tx` answers with its own
/// script. Every request is handed to the test.
struct MockApi {
    url: String,
    results: Arc<Mutex<HashMap<String, VecDeque<Value>>>>,
    calls: std_mpsc::Receiver<Call>,
}

impl MockApi {
    fn start() -> Self {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let results: Arc<Mutex<HashMap<String, VecDeque<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let shared = results.clone();
        let (calls_tx, calls) = std_mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap() <= 2 {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let key = if path == "/seq/tx" {
                    "/seq/tx".to_owned()
                } else {
                    body["method"].as_str().unwrap_or_default().to_owned()
                };
                let scripted = {
                    let mut results = shared.lock().unwrap();
                    results.get_mut(&key).and_then(|queue| {
                        if queue.len() > 1 {
                            queue.pop_front()
                        } else {
                            queue.front().cloned()
                        }
                    })
                };
                let _ = calls_tx.send(Call {
                    path: path.clone(),
                    body: body.clone(),
                });
                let reply = match scripted {
                    // A scripted `/seq/tx` answer is the whole response.
                    Some(reply) if key == "/seq/tx" => {
                        let mut reply = reply;
                        reply["id"] = body["id"].clone();
                        reply
                    }
                    Some(result) => json!({"jsonrpc": "2.0", "id": body["id"], "result": result}),
                    None => json!({"jsonrpc": "2.0", "id": body["id"],
                                   "error": {"code": -32601, "message": format!("no {key}")}}),
                }
                .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        let api = Self {
            url,
            results,
            calls,
        };
        api.result(
            "atlas.getKeys",
            json!({"ownerAddress": ACCOUNT, "ownerKeyNonce": "1", "keys": [
                {"instructionKey": KEY_ADDRESS, "bindings": [
                    {"accountAddress": ACCOUNT, "scope": "INSTRUCTION_KEY_SCOPE_FULL",
                     "builderFeeCap": {"perpBps": "0", "spotBps": "0"}, "nonceMode": "INCREASING"}]}]}),
        );
        api.result(
            "atlas.getOpenOrders",
            json!({"rows": [], "nextCursor": null, "coveredThrough": null}),
        );
        api.result("atlas.getPositions", json!([]));
        api.result("atlas.getOrderByClOrdId", Value::Null);
        api.result(
            "/seq/tx",
            json!({"jsonrpc": "2.0", "result": {"type": "cancelApplied"}}),
        );
        api
    }

    fn result(&self, key: &str, result: Value) {
        self.results(key, vec![result]);
    }

    /// Answer `key` with each of `results` in turn, then the last again.
    fn results(&self, key: &str, results: Vec<Value>) {
        self.results
            .lock()
            .unwrap()
            .insert(key.to_owned(), results.into());
    }

    /// The next call to `key` (a method, or `/seq/tx`), skipping others.
    fn expect(&self, key: &str) -> Call {
        self.try_expect(key, Duration::from_secs(5))
            .unwrap_or_else(|| panic!("no {key} call"))
    }

    fn try_expect(&self, key: &str, limit: Duration) -> Option<Call> {
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let call = self.calls.recv_timeout(left).ok()?;
            if call.path == key || call.body["method"] == key {
                return Some(call);
            }
        }
    }
}

fn live_config(sockets: &MockSockets, api: &MockApi) -> AtlasLiveConfig {
    AtlasLiveConfig {
        instrument: instrument(),
        definition: btc(),
        tick_size: 1.0,
        api_url: api.url.clone(),
        websocket_url: sockets.url.clone(),
        chain_id: MAINNET_CHAIN_ID,
        account: ACCOUNT.to_owned(),
        private_key_hex: TEST_KEY.to_owned(),
        nonce_channel: CHANNEL,
    }
}

fn spawn(
    config: AtlasLiveConfig,
) -> Result<crate::worker::WorkerVenue, monte_execution::ExecutionError> {
    spawn_live_venue_with(
        config,
        InstructionKey::new(TEST_KEY).unwrap(),
        RecoveryLimits {
            reconnect: Duration::from_secs(2),
            settle: Duration::from_millis(500),
            poll: Duration::from_millis(10),
        },
    )
}

fn wait_for(
    venue: &mut impl ExecutionVenue,
    mut done: impl FnMut(&[OrderEvent]) -> bool,
) -> Vec<OrderEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(venue.poll());
        if done(&events) {
            return events;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out; events so far: {events:?}");
}

fn wait_unhealthy(venue: &mut impl ExecutionVenue) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        venue.poll();
        if let Err(error) = venue.check_health() {
            return error.to_string();
        }
        assert!(Instant::now() < deadline, "the venue stayed healthy");
        thread::sleep(Duration::from_millis(2));
    }
}

/// An order of the account at startup, as `getOpenOrders` lists it.
fn resting_order(client_order_id: &str, market_id: u64, seq: u64) -> Value {
    json!({"orderId": format!("perp:1:{seq}"), "seq": seq, "clOrdId": client_order_id,
           "marketId": market_id, "accountAddress": ACCOUNT, "status": "open",
           "side": "buy", "size": "0.1", "filledSize": "0", "remainingSize": "0.1"})
}

/// Startup checks the key's binding, cancels only this writer's resting
/// orders on the market (by order `seq`, over HTTP), reads the position,
/// subscribes to the account's orders and handshakes the trading socket
/// with a signature of the key. An IOC then goes out on the trading socket,
/// is answered, and fills from the account stream, every request timed.
#[test]
fn the_live_venue_starts_and_trades() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    let ours = "0x4d4e5445020000000000000000000001";
    let other_channel = "0x4d4e5445010000000000000000000001";
    api.results(
        "atlas.getOpenOrders",
        vec![
            json!({"rows": [resting_order(ours, MARKET_ID, 11),
                            resting_order(other_channel, 4_294_967_298, 12),
                            resting_order(ours, 4_294_967_298, 13)],
                   "nextCursor": null}),
            json!({"rows": [resting_order(other_channel, 4_294_967_298, 12),
                            resting_order(ours, 4_294_967_298, 13)],
                   "nextCursor": null}),
        ],
    );
    api.result(
        "atlas.getPositions",
        json!([{"marketId": MARKET_ID, "size": "-0.25"}]),
    );
    let mut venue = spawn(live_config(&sockets, &api)).unwrap();
    api.expect("atlas.getKeys");
    let cancel = api.expect("/seq/tx");
    let envelope = envelope_of(&cancel.body);
    let command = command_bytes(&envelope);
    assert_eq!(&command[..2], &[0x65, 0x5f]);
    assert_eq!(command[43], 0, "by order ID");
    assert_eq!(u64::from_be_bytes(command[44..52].try_into().unwrap()), 11);
    assert!(
        api.try_expect("/seq/tx", Duration::from_millis(100))
            .is_none()
    );

    let subscribe = sockets.expect_subscribe();
    assert_eq!(subscribe["params"]["stream"], "orders");
    assert_eq!(subscribe["params"]["accountAddress"], ACCOUNT);
    assert!(subscribe["params"].get("afterReportNo").is_none());
    let handshake = sockets.expect_handshake();
    assert_eq!(handshake["purpose"], "gateway-rest/ws/v2");
    assert_eq!(handshake["chain_id"], "33003");
    let signature: Vec<u8> = handshake["signature"]
        .as_array()
        .unwrap()
        .iter()
        .map(|byte| byte.as_u64().unwrap() as u8)
        .collect();
    let digest = handshake_digest(
        &bytes(ACCOUNT),
        handshake["nonce"].as_u64().unwrap(),
        handshake["ts_ms"].as_u64().unwrap(),
        33_003,
    );
    let key = InstructionKey::new(TEST_KEY).unwrap();
    assert_eq!(signature, key.sign_digest(&digest).to_vec());

    venue.submit(ioc("o1", Side::Buy, 70_300.0, 0.5)).unwrap();
    let write = sockets.expect_write();
    let order = placed(&write);
    assert_eq!(order.quantity, 50_000_000);
    let timings = crate::worker::wait_for_timings(&mut venue, 1);
    assert_eq!(timings, vec![("o1".to_owned(), true)]);
    sockets.answer(
        &write,
        ack(&order.client_order_id, "0.5", "0.5", "0", 48213),
    );
    sockets.push_fill(fill("t1", &order.client_order_id, "buy", "0.5"));
    let events = wait_for(&mut venue, |events| events.len() >= 2);
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Accepted { .. }, OrderEvent::Filled { left_book: true, quantity, .. }]
            if *quantity == 0.5
    ));

    // A refusal comes back as the write's error.
    venue.submit(ioc("o2", Side::Buy, 79_000.0, 0.5)).unwrap();
    let write = sockets.expect_write();
    sockets.refuse(&write, 55, "Price collar exceeded");
    let events = wait_for(&mut venue, |events| !events.is_empty());
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Rejected {
            reason: RejectReason::InvalidPrice(_),
            ..
        }]
    ));
    // A local refusal is timed without a send.
    venue.submit(ioc("o3", Side::Buy, 70_300.5, 0.5)).unwrap();
    let timings = crate::worker::wait_for_timings(&mut venue, 2);
    assert!(timings.contains(&("o3".to_owned(), false)));
    assert!(timings.contains(&("o2".to_owned(), true)));
}

/// A key not bound to the account, or bound with gapless nonces, never
/// starts.
#[test]
fn an_unbound_key_stops_startup() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    api.result("atlas.getKeys", json!({"keys": []}));
    let error = spawn(live_config(&sockets, &api)).err().unwrap();
    assert!(error.to_string().contains("is not bound"), "{error}");

    let api = MockApi::start();
    api.result(
        "atlas.getKeys",
        json!({"keys": [{"instructionKey": KEY_ADDRESS, "bindings": [
            {"accountAddress": ACCOUNT, "scope": "INSTRUCTION_KEY_SCOPE_FULL",
             "nonceMode": "GAPLESS", "lastGaplessNonce": "0"}]}]}),
    );
    let error = spawn(live_config(&sockets, &api)).err().unwrap();
    assert!(error.to_string().contains("not INCREASING"), "{error}");
}

/// A placement whose answer is lost with the connection is never resent,
/// whatever a resend would have met (here a rate limit): it is looked up by
/// its client order ID until the venue's record shows it. The account
/// stream resumes after the last report, and its replay brings the fill.
#[test]
fn a_lost_answer_is_settled_from_the_record_not_resent() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    let mut venue = spawn(live_config(&sockets, &api)).unwrap();
    sockets.expect_handshake();
    // One report applied before the drop, to resume after.
    sockets.push(sockets.stream.lock().unwrap().frame(
        json!({"type": "heartbeat", "watermark": "1", "logTime": 1, "scannedThrough": "100"}),
    ));
    venue.submit(ioc("o1", Side::Buy, 70_300.0, 0.5)).unwrap();
    let write = sockets.expect_write();
    let order = placed(&write);
    api.result(
        "/seq/tx",
        json!({"jsonrpc": "2.0", "error": {"code": -20001, "message": "Rate limited"}}),
    );
    // The account read trails the venue: the record shows on the third read.
    api.results(
        "atlas.getOrderByClOrdId",
        vec![
            Value::Null,
            Value::Null,
            json!({"orderId": "perp:1:77", "seq": 77, "clOrdId": order.client_order_id,
                   "marketId": MARKET_ID, "status": "expired", "statusReason": "IOC_EXPIRED",
                   "size": "0.5", "filledSize": "0.2", "remainingSize": "0", "txId": "0xabc"}),
        ],
    );
    api.result(
        "atlas.getPositions",
        json!([{"marketId": MARKET_ID, "size": "0.2"}]),
    );
    sockets.close_trading();
    // The account stream is replaced too, after report 100.
    let resubscribe = sockets.expect_subscribe();
    assert_eq!(resubscribe["params"]["afterReportNo"], "100");
    sockets.restart_stream();
    sockets.push_fill(fill("t1", &order.client_order_id, "buy", "0.2"));
    let events = wait_for(&mut venue, |events| events.len() >= 3);
    assert!(matches!(
        events.as_slice(),
        [
            OrderEvent::Accepted { .. },
            OrderEvent::Filled { .. },
            OrderEvent::Expired { .. }
        ]
    ));
    assert!(venue.check_health().is_ok());
    assert!(
        api.try_expect("/seq/tx", Duration::from_millis(200))
            .is_none()
    );
}

/// A placement whose answer is lost and which the venue never records is
/// refused as not sent once its nonce is too old to apply. It is never
/// resent: if it never reached the venue, a resend would place it now, at a
/// price chosen for then (here the resend would have filled).
#[test]
fn a_lost_placement_never_recorded_is_refused_not_resent() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    let mut venue = spawn(live_config(&sockets, &api)).unwrap();
    sockets.expect_handshake();
    venue.submit(ioc("o1", Side::Buy, 70_300.0, 0.5)).unwrap();
    let write = sockets.expect_write();
    let order = placed(&write);
    api.result(
        "/seq/tx",
        json!({"jsonrpc": "2.0",
               "result": ack(&order.client_order_id, "0.5", "0.5", "0", 78)}),
    );
    sockets.close_trading();
    sockets.expect_subscribe();
    sockets.restart_stream();
    let events = wait_for(&mut venue, |events| !events.is_empty());
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Rejected {
            reason: RejectReason::NotSent(_),
            ..
        }]
    ));
    api.expect("atlas.getOrderByClOrdId");
    api.expect("atlas.getPositions");
    assert!(venue.check_health().is_ok());
    assert!(
        api.try_expect("/seq/tx", Duration::from_millis(200))
            .is_none()
    );
}

/// After a reconnect, a position the fills do not explain is fatal.
#[test]
fn a_position_the_fills_do_not_explain_is_fatal() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    let mut venue = spawn(live_config(&sockets, &api)).unwrap();
    sockets.expect_handshake();
    api.result(
        "atlas.getPositions",
        json!([{"marketId": MARKET_ID, "size": "1"}]),
    );
    sockets.close_trading();
    let error = wait_unhealthy(&mut venue);
    assert!(error.contains("but the fills add up to 0"), "{error}");
}

/// Dropping the venue with an order resting cancels it by client order ID
/// and sweeps this writer's orders on the market.
#[test]
fn shutdown_cancels_what_rests() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    let mut venue = spawn(live_config(&sockets, &api)).unwrap();
    sockets.expect_handshake();
    venue.submit(gtc("q1", Side::Buy, 70_000.0, 0.5)).unwrap();
    let write = sockets.expect_write();
    let order = placed(&write);
    sockets.answer(&write, ack(&order.client_order_id, "0.5", "0", "0.5", 9));
    wait_for(&mut venue, |events| !events.is_empty());
    drop(venue);
    let cancel = api.expect("/seq/tx");
    assert_eq!(cancel_target(&cancel.body), order.client_order_id);
    api.expect("atlas.getOpenOrders");
}

/// Another writer's resting order on this strategy's market refuses startup
/// (after our own resting orders on the market are cancelled first).
#[test]
fn startup_refuses_another_writers_order_on_same_market() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    let ours = "0x4d4e5445020000000000000000000001";
    let other_channel = "0x4d4e5445010000000000000000000001";
    api.results(
        "atlas.getOpenOrders",
        vec![
            json!({"rows": [resting_order(ours, MARKET_ID, 11),
                            resting_order(other_channel, MARKET_ID, 12)],
                   "nextCursor": null}),
            json!({"rows": [resting_order(other_channel, MARKET_ID, 12)], "nextCursor": null}),
        ],
    );
    let error = spawn(live_config(&sockets, &api)).err().unwrap();
    assert!(
        error.to_string().contains("another writer"),
        "{error}"
    );
    // Our own order (seq 11) was cancelled first; the foreign order (seq 12) was not.
    let cancel = api.expect("/seq/tx");
    let envelope = envelope_of(&cancel.body);
    let command = command_bytes(&envelope);
    assert_eq!(u64::from_be_bytes(command[44..52].try_into().unwrap()), 11);
    assert!(
        api.try_expect("/seq/tx", Duration::from_millis(100))
            .is_none()
    );
}

/// A resting GTC order that fills while disconnected is reconciled from the
/// replayed account stream during recovery's position confirmation.
#[test]
fn recovery_drains_replayed_fill_of_resting_order() {
    let sockets = MockSockets::start();
    let api = MockApi::start();
    let mut venue = spawn(live_config(&sockets, &api)).unwrap();
    sockets.expect_handshake();
    venue.submit(gtc("q1", Side::Buy, 70_000.0, 0.5)).unwrap();
    let write = sockets.expect_write();
    let order = placed(&write);
    sockets.answer(&write, ack(&order.client_order_id, "0.5", "0", "0.5", 9));
    let events = wait_for(&mut venue, |events| !events.is_empty());
    assert!(matches!(events.as_slice(), [OrderEvent::Accepted { .. }]));

    // Disconnect while resting; the order fills while away.
    api.result(
        "atlas.getPositions",
        json!([{"marketId": MARKET_ID, "size": "0.5"}]),
    );
    sockets.close_trading();
    sockets.expect_subscribe();
    sockets.restart_stream();
    sockets.push_fill(fill("t_away", &order.client_order_id, "buy", "0.5"));

    let events = wait_for(&mut venue, |events| !events.is_empty());
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Filled { quantity, left_book: true, .. }] if (*quantity - 0.5).abs() < 1e-9
    ));
    assert!(venue.check_health().is_ok());
}

/// An order that ends while a cancel is in-flight does not leak when the
/// cancel is refused (code 44) and never emits duplicate `Expired`.
#[test]
fn ended_order_with_in_flight_cancel_forgets_and_does_not_duplicate_expired() {
    let mut orders = orders();
    let (place_id, order) = send_one(&mut orders, gtc("q1", Side::Buy, 70_000.0, 0.5));
    let cl = &order.client_order_id;
    orders
        .on_reply(place_id, Reply::Result(ack(cl, "0.5", "0", "0.5", 9)), NOW)
        .unwrap();
    assert_eq!(orders.cancel(&cancel("q1")), CancelAction::Queued);
    let cancel_send = orders.take_sends(NOW).remove(0);

    // Order expires while cancel is still in flight.
    let mut stream = Stream::new();
    let report = json!({"orderId": "perp:1:9", "clOrdId": cl, "status": "expired",
                        "filledSize": "0", "remainingSize": "0"});
    let events = frame_events(&mut orders, stream.order(report.clone()));
    assert!(matches!(events.as_slice(), [OrderEvent::Expired { .. }]));

    // A duplicate report before the cancel reply must not emit a second Expired.
    let dup = frame_events(&mut orders, stream.order(report));
    assert!(dup.is_empty(), "{dup:?}");

    // Cancel fails with 44: order is forgotten cleanly, no duplicate Expired.
    let events = plain(
        orders
            .on_reply(
                cancel_send.id,
                Reply::Error {
                    code: 44,
                    message: "not found".to_owned(),
                },
                NOW,
            )
            .unwrap(),
    );
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::CancelRejected {
            reason: RejectReason::OrderNotLive(_),
            ..
        }]
    ));
    assert!(!orders.has_open_orders());
    assert!(orders.unanswered().is_empty());
}

/// A lost placement whose venue record has status `rejected` is settled as
/// `Rejected`, not `Accepted` + `Expired`.
#[test]
fn a_lost_placement_recorded_rejected_is_settled_rejected() {
    let mut orders = orders();
    let (_, order) = send_one(&mut orders, ioc("o1", Side::Buy, 70_300.0, 0.5));
    let record = json!({"orderId": "perp:1:77", "seq": 77, "clOrdId": order.client_order_id,
                        "marketId": MARKET_ID, "status": "rejected",
                        "size": "0.5", "filledSize": "0", "remainingSize": "0", "txId": "0xabc"});
    let events = plain(
        orders
            .settle_lost_placement(&"o1".into(), Some(&record), NOW)
            .unwrap(),
    );
    assert!(matches!(
        events.as_slice(),
        [OrderEvent::Rejected { .. }]
    ));
    assert!(!orders.has_open_orders());
}

/// A fill carrying our nonce channel with a counter >= next (a concurrent
/// writer on the same channel) is fatal, not ignored as an earlier session.
#[test]
fn a_future_counter_fill_on_our_channel_is_fatal() {
    let mut orders = orders();
    let mut future_id = [0u8; 16];
    future_id[..4].copy_from_slice(b"MNTE");
    future_id[4] = CHANNEL;
    future_id[8..].copy_from_slice(&(NOW + 10_000).to_be_bytes());
    let cl = crate::evm::hex::hex_data(future_id);
    let mut stream = Stream::new();
    let error = orders
        .on_orders_frame(&stream.fill(fill("t_future", &cl, "buy", "0.1")), NOW)
        .unwrap_err();
    assert!(error.message().contains("did not place"), "{error}");
}
