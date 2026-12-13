//! ATLAS order state for one market: what the strategy asked for, what went
//! out, and what the venue said, turned into order events. No I/O: the live
//! session feeds it replies and stream reports, and sends what it signs.
//!
//! An order is one `placeOrder`, limit and cross-margined, signed Opaque by
//! the instruction key under the next nonce of the configured channel. Its
//! client order ID is the channel's tag ([`ClientOrderIds`]) and a counter,
//! so startup and shutdown cancels touch only this writer's orders.
//!
//! The venue answers a placement with `placeOrderAccepted` after matching it
//! on arrival: how much filled, and how much rests (`leavesQty`; always 0 for
//! an IOC, whose remainder expired). The answer carries no fee or fill price,
//! so the fills come from `stream.orders`, and an order ends only once its
//! fills add up to what the venue says filled: an IOC is `Accepted`, then
//! `Filled` once per fill, then `Expired` for any remainder. Fills that
//! arrive before the answer wait for it, so `Accepted` always comes first.
//!
//! A refusal is a JSON-RPC error with a code the venue documents as one,
//! mapped to a [`RejectReason`] ([`reject_reason`]). Any other error code
//! leaves the write's outcome unknown ([`outcome_unknown`]), settled from the
//! venue's record of it. A cancel names the order by its client order ID, so
//! it can go out before the placement's answer.
//!
//! A report that leaves out how much filled, or a fill without its trade ID,
//! is fatal rather than read as nothing. Where the answer and the reports
//! disagree on how much filled, the order waits for the most any of them
//! says. Orders that ended, and the fills they counted, stay in a ledger
//! for a while, so a report of one that arrives later is checked against
//! it.

mod client_ids;
mod ledger;
mod reports;

use super::signing::{
    CancelOrder, ClientOrderId, Command, InstructionKey, Nonce, NonceChannel, OrderKind,
    OrderTarget, PlaceOrder, Side as AtlasSide, SignedTransaction, TimeInForce as AtlasTif,
    nonce_millis,
};
use super::units::MarketUnits;
use crate::worker::VenueEvent;
pub(crate) use client_ids::{ClientOrderIds, client_order_id_hex, parse_client_order_id};
use ledger::Ledger;
use monte_core::{InstrumentId, InternalOrderId, OrderType, Side, TimeInForce, Timestamp};
use monte_execution::{
    CancelOrderRequest, ExecutionError, OrderEvent, RejectReason, SubmitOrderRequest,
};
pub(crate) use reports::{OrdersFrame, ReportCursor};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Where an order's placement is.
#[derive(Clone, Debug)]
enum Placement {
    /// Waiting to be signed and sent.
    Queued,
    /// Sent; the answer is due. `signed_ms` is its nonce's Unix millisecond,
    /// which bounds how long the venue may still apply it.
    Sent {
        signed: SignedTransaction,
        signed_ms: u64,
    },
    /// The venue placed it as `order_id` (`perp:1:48213`).
    Placed,
}

/// How an order ended, once the venue says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    /// All of it filled.
    Filled,
    /// The rest expired (an IOC's remainder), or the venue cancelled it
    /// unasked (self-trade prevention, the dead-man switch).
    Expired,
    /// Our cancel removed the rest; `CancelAccepted` already went out.
    Cancelled,
}

#[derive(Clone, Debug)]
enum CancelState {
    None,
    Queued,
    Sent { signed: SignedTransaction },
}

#[derive(Clone, Debug)]
struct Order {
    internal_order_id: InternalOrderId,
    client_order_id: ClientOrderId,
    side: Side,
    command: PlaceOrder,
    placement: Placement,
    cancel: CancelState,
    /// What the venue says filled, once it says the order ended.
    ending: Option<(Ending, i64)>,
    /// The ending is the venue's word (an answer, a report, or the last
    /// fill), not only our cancel's: no fill can come after it.
    ending_confirmed: bool,
    /// Whether `OrderEvent::Expired` has already been emitted for this order.
    expired_emitted: bool,
    /// Fills applied, by trade ID, and their total.
    fill_ids: HashSet<String>,
    filled: i64,
    /// Fills seen before the placement's answer, emitted after it.
    early_fills: Vec<VenueEvent>,
    venue_order_id: Option<String>,
}

/// What the session should do for a cancel.
#[derive(Debug, PartialEq)]
pub(crate) enum CancelAction {
    /// Queued to send.
    Queued,
    /// Already queued or in flight.
    Deferred,
    /// The order never went out: cancelled here.
    CancelledLocally,
    Refused(RejectReason),
}

/// A write whose answer never came, as recovery settles it.
#[derive(Debug)]
pub(crate) enum Unanswered {
    /// A cancel, resent as it is: one that already ran is refused, and one
    /// that runs late cancels nothing it was not meant to.
    Cancel {
        rpc_id: u64,
        internal_order_id: InternalOrderId,
        envelope: String,
    },
    /// A placement, never resent: it may not have reached the venue, and a
    /// resend would place it now, at a price chosen for then. The venue's
    /// record of it settles it.
    Placement {
        rpc_id: u64,
        internal_order_id: InternalOrderId,
        client_order_id: ClientOrderId,
        signed_ms: u64,
    },
}

/// One signed request to send: its JSON-RPC text, and the requests it
/// carries for timing.
#[derive(Debug)]
pub(crate) struct Outgoing {
    pub id: u64,
    pub text: String,
    pub requests: Vec<InternalOrderId>,
}

/// A JSON-RPC answer to one of our writes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Reply {
    Result(Value),
    Error { code: i64, message: String },
}

impl Reply {
    /// The answer in a JSON-RPC response frame, or `None` if it has neither
    /// `result` nor `error`.
    pub(crate) fn from_response(response: &Value) -> Option<Self> {
        if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
            return Some(Self::Error {
                code: error["code"].as_i64().unwrap_or_default(),
                message: error["message"].as_str().unwrap_or_default().to_owned(),
            });
        }
        response
            .get("result")
            .map(|result| Self::Result(result.clone()))
    }
}

/// Codes after which a write's outcome is unknown: it may have applied.
/// That is every code the venue does not document as a definite refusal
/// ([`known_refusal`]): `-10010`, `-10011`, `-32603` and `-20003` by name,
/// and any code it has not told us about, which the venue spec says to
/// treat the same way. A missing or non-integer code reads as 0, so it is
/// unknown too.
pub(crate) fn outcome_unknown(code: i64) -> bool {
    !known_refusal(code)
}

/// The codes the venue documents as refusing a write with nothing applied:
/// refused (fix and re-sign), nonce refusals, not submitted (retry after a
/// wait), market closed, and the gateway's own refusals.
fn known_refusal(code: i64) -> bool {
    matches!(
        code,
        // Refused: fix and re-sign with the same nonce.
        -32602 | -20009 | -10003 | 1 | 18 | 24 | 28 | 30 | 32 | 33 | 34 | 38 | 40 | 42 | 43
            | 44 | 45 | 46 | 47 | 49 | 50 | 55 | 59 | 60 | 61 | 62 | 176 | 203 | 218 | 219
            | 246 | 288 | 318 | 326 | 328 | 329
            // Nonce: malformed, stale, too old, too far ahead, not next.
            | 20 | 21 | 22 | 23 | 290
            // Not submitted: retry after a wait.
            | -10006 | -10007 | -10008 | -10009 | -20001 | -20015 | 65 | -11018 | -11030
            | -11031 | -11049 | -11195 | 227
            // Market closed.
            | -10022
            // Gateway: unsupported, disabled, duplicate id, handshake.
            | -10013 | -10015 | -10017 | -10018 | -10019
    )
}

/// The reason a placement or cancel refused with `code` gives the strategy.
pub(crate) fn reject_reason(code: i64, message: &str) -> RejectReason {
    let text = format!("ATLAS {code}: {message}");
    match code {
        // Off the grid, or outside the collar around the mark (55) or the
        // bankruptcy bound of a closing order (176).
        40 | 55 | 176 => RejectReason::InvalidPrice(text),
        42 | 43 => RejectReason::InvalidSize(text),
        59 => RejectReason::PostOnlyWouldCross(text),
        65 => RejectReason::NoFreeSlot(text),
        -20001 => RejectReason::RateLimited(text),
        // Refused before it reached the book, nothing applied: wait.
        -10006 | -10007 | -10008 | -10009 | -20015 | -11018 | -11030 | -11031 | -11049 | -11195
        | 227 => RejectReason::NotSent(text),
        32 | 33 | 34 | 38 | 45 | 46 | 47 | 49 | 50 | -32602 | -10022 | -10013 | -10015 => {
            RejectReason::InvalidOrder(text)
        }
        _ => RejectReason::VenueError(text),
    }
}

/// Everything about the orders of one market.
pub(crate) struct AtlasOrders {
    instrument: InstrumentId,
    units: MarketUnits,
    key: InstructionKey,
    chain_id: u32,
    account: [u8; 20],
    nonces: NonceChannel,
    ids: ClientOrderIds,
    orders: BTreeMap<InternalOrderId, Order>,
    by_client_order_id: HashMap<ClientOrderId, InternalOrderId>,
    /// Placements and cancels in send order.
    queue: Vec<(InternalOrderId, bool)>,
    /// Requests sent and not answered: id to (order, is cancel).
    in_flight: HashMap<u64, (InternalOrderId, bool)>,
    next_rpc_id: u64,
    /// The position, in quantity mantissas, signed.
    position: i64,
    cursor: ReportCursor,
    /// Orders that ended here, with how much they counted as filled.
    ended: Ledger<ClientOrderId, i64>,
    /// The trade IDs of the fills those orders counted.
    counted_fills: Ledger<String, ()>,
}

impl AtlasOrders {
    pub(crate) fn new(
        instrument: InstrumentId,
        units: MarketUnits,
        key: InstructionKey,
        chain_id: u32,
        account: [u8; 20],
        channel: u8,
        start: Timestamp,
    ) -> Result<Self, String> {
        Ok(Self {
            instrument,
            units,
            key,
            chain_id,
            account,
            nonces: NonceChannel::new(channel)?,
            ids: ClientOrderIds::new(channel, start),
            orders: BTreeMap::new(),
            by_client_order_id: HashMap::new(),
            queue: Vec::new(),
            in_flight: HashMap::new(),
            next_rpc_id: 1,
            position: 0,
            cursor: ReportCursor::default(),
            ended: Ledger::default(),
            counted_fills: Ledger::default(),
        })
    }

    pub(crate) fn units(&self) -> &MarketUnits {
        &self.units
    }

    pub(crate) fn key(&self) -> &InstructionKey {
        &self.key
    }

    pub(crate) fn account(&self) -> &[u8; 20] {
        &self.account
    }

    pub(crate) fn ids(&self) -> &ClientOrderIds {
        &self.ids
    }

    pub(crate) fn cursor(&self) -> &ReportCursor {
        &self.cursor
    }

    pub(crate) fn cursor_mut(&mut self) -> &mut ReportCursor {
        &mut self.cursor
    }

    pub(crate) fn position(&self) -> i64 {
        self.position
    }

    pub(crate) fn set_position(&mut self, position: i64) {
        self.position = position;
    }

    pub(crate) fn position_text(&self, position: i64) -> String {
        super::signing::decimal_text(position, super::signing::QUANTITY_DECIMALS)
    }

    /// The next nonce on the channel at `now`.
    pub(crate) fn next_nonce(&mut self, now: Timestamp) -> Nonce {
        Nonce::Increasing(self.nonces.next(now / 1_000_000))
    }

    /// A fresh client order ID, for a request that names no order of ours.
    pub(crate) fn issue_client_order_id(&mut self) -> ClientOrderId {
        self.ids.issue()
    }

    pub(crate) fn chain_id(&self) -> u32 {
        self.chain_id
    }

    /// Take a placement. Refuses what the venue would refuse for certain.
    pub(crate) fn submit(
        &mut self,
        request: &SubmitOrderRequest,
        _now: Timestamp,
    ) -> Result<(), RejectReason> {
        if request.instrument != self.instrument {
            return Err(RejectReason::InvalidOrder(format!(
                "ATLAS venue trades {}, not {}",
                self.instrument, request.instrument
            )));
        }
        if self.orders.contains_key(&request.internal_order_id) {
            return Err(RejectReason::InvalidOrder(format!(
                "duplicate internal order ID {}",
                request.internal_order_id
            )));
        }
        let time_in_force = match (request.order_type, request.time_in_force, request.post_only) {
            (OrderType::Limit, TimeInForce::Gtc, _) => AtlasTif::Gtc,
            (_, TimeInForce::Ioc, false) | (OrderType::Ioc, _, false) => AtlasTif::Ioc,
            (_, _, true) => {
                return Err(RejectReason::InvalidOrder(
                    "ATLAS post-only orders must rest (GTC)".to_owned(),
                ));
            }
        };
        let price = self.units.price(request.price)?;
        let quantity = self.units.quantity(request.quantity, request.price)?;
        let client_order_id = self.ids.issue();
        let command = PlaceOrder {
            account: self.account,
            market: self.units.market,
            client_order_id,
            side: match request.side {
                Side::Buy => AtlasSide::Buy,
                Side::Sell => AtlasSide::Sell,
            },
            quantity,
            kind: OrderKind::Limit {
                price,
                post_only: request.post_only,
            },
            time_in_force,
            reduce_only: false,
            builder_fee: None,
        };
        let id = request.internal_order_id.clone();
        self.by_client_order_id.insert(client_order_id, id.clone());
        self.orders.insert(
            id.clone(),
            Order {
                internal_order_id: id.clone(),
                client_order_id,
                side: request.side,
                command,
                placement: Placement::Queued,
                cancel: CancelState::None,
                ending: None,
                ending_confirmed: false,
                expired_emitted: false,
                fill_ids: HashSet::new(),
                filled: 0,
                early_fills: Vec::new(),
                venue_order_id: None,
            },
        );
        self.queue.push((id, false));
        Ok(())
    }

    pub(crate) fn cancel(&mut self, request: &CancelOrderRequest) -> CancelAction {
        let Some(order) = self.orders.get_mut(&request.internal_order_id) else {
            return CancelAction::Refused(RejectReason::OrderNotLive(format!(
                "ATLAS knows no open order {}",
                request.internal_order_id
            )));
        };
        if let Some((ending, _)) = order.ending {
            return CancelAction::Refused(match ending {
                Ending::Filled => RejectReason::OrderAlreadyFilled,
                _ => RejectReason::OrderNotLive("the order already left the book".to_owned()),
            });
        }
        if !matches!(order.cancel, CancelState::None) {
            return CancelAction::Deferred;
        }
        if matches!(order.placement, Placement::Queued) {
            let id = request.internal_order_id.clone();
            self.queue.retain(|(queued, _)| *queued != id);
            self.forget(&id);
            return CancelAction::CancelledLocally;
        }
        order.cancel = CancelState::Queued;
        self.queue.push((request.internal_order_id.clone(), true));
        CancelAction::Queued
    }

    /// A graceful shutdown's cancels: each order's own, by client order ID.
    /// The venue's `cancelAllOrders` would also take orders other writers
    /// rest on the market.
    pub(crate) fn cancel_all(
        &mut self,
        cancels: &[CancelOrderRequest],
        now: Timestamp,
    ) -> Vec<OrderEvent> {
        let mut events = Vec::new();
        for cancel in cancels {
            match self.cancel(cancel) {
                CancelAction::Queued | CancelAction::Deferred => {}
                CancelAction::CancelledLocally => events.push(OrderEvent::CancelAccepted {
                    timestamp: now,
                    internal_order_id: cancel.internal_order_id.clone(),
                    transaction_hash: None,
                }),
                CancelAction::Refused(reason) => events.push(OrderEvent::CancelRejected {
                    timestamp: now,
                    internal_order_id: cancel.internal_order_id.clone(),
                    reason,
                    transaction_hash: None,
                }),
            }
        }
        events
    }

    pub(crate) fn has_queued(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Whether `internal_order_id` still waits to be sent.
    pub(crate) fn is_queued(&self, internal_order_id: &InternalOrderId) -> bool {
        self.queue.iter().any(|(id, _)| id == internal_order_id)
    }

    pub(crate) fn has_in_flight(&self) -> bool {
        !self.in_flight.is_empty()
    }

    pub(crate) fn is_in_flight(&self, id: u64) -> bool {
        self.in_flight.contains_key(&id)
    }

    /// Orders the venue may still hold: anything sent that has not ended.
    pub(crate) fn has_open_orders(&self) -> bool {
        self.orders
            .values()
            .any(|order| !matches!(order.placement, Placement::Queued) && order.ending.is_none())
    }

    /// Orders whose ending is known but whose fills have not all come.
    pub(crate) fn awaiting_fills(&self) -> bool {
        self.orders.values().any(|order| {
            order.ending_confirmed
                && matches!(order.ending, Some((_, filled)) if order.filled < filled)
        })
    }

    /// Sign everything queued, in order, as JSON-RPC requests.
    pub(crate) fn take_sends(&mut self, now: Timestamp) -> Vec<Outgoing> {
        let queue = std::mem::take(&mut self.queue);
        let mut sends = Vec::with_capacity(queue.len());
        for (internal_order_id, is_cancel) in queue {
            let nonce = self.next_nonce(now);
            let signed_ms = match nonce {
                Nonce::Increasing(nonce) => nonce_millis(nonce),
                Nonce::Gapless { .. } => now / 1_000_000,
            };
            let rpc_id = self.next_rpc_id;
            let Some(order) = self.orders.get_mut(&internal_order_id) else {
                continue;
            };
            let command = if is_cancel {
                Command::CancelOrder(CancelOrder {
                    account: self.account,
                    client_order_id: self.ids.issue(),
                    market: self.units.market,
                    target: OrderTarget::ClientOrderId(order.client_order_id),
                })
            } else {
                Command::PlaceOrder(order.command.clone())
            };
            let signed = self
                .key
                .sign_opaque(self.chain_id, &self.account, nonce, &command);
            let text = send_raw_transaction(rpc_id, &signed);
            if is_cancel {
                order.cancel = CancelState::Sent { signed };
            } else {
                order.placement = Placement::Sent { signed, signed_ms };
            }
            self.next_rpc_id += 1;
            self.in_flight
                .insert(rpc_id, (internal_order_id.clone(), is_cancel));
            sends.push(Outgoing {
                id: rpc_id,
                text,
                requests: vec![internal_order_id],
            });
        }
        sends
    }

    /// A request [`Self::take_sends`] gave that was never written, because
    /// an earlier write in its batch failed: refused as not sent, since the
    /// venue never saw it.
    pub(crate) fn unsent(&mut self, rpc_id: u64, now: Timestamp) -> Vec<VenueEvent> {
        let Some((internal_order_id, is_cancel)) = self.in_flight.remove(&rpc_id) else {
            return Vec::new();
        };
        let Some(order) = self.orders.get_mut(&internal_order_id) else {
            return Vec::new();
        };
        let reason = RejectReason::NotSent("ATLAS connection lost before the send".to_owned());
        if is_cancel {
            order.cancel = CancelState::None;
            let mut events = vec![VenueEvent::local(OrderEvent::CancelRejected {
                timestamp: now,
                internal_order_id: internal_order_id.clone(),
                reason,
                transaction_hash: None,
            })];
            events.extend(self.finish(&internal_order_id, now));
            return events;
        }
        self.forget(&internal_order_id);
        vec![VenueEvent::local(OrderEvent::Rejected {
            timestamp: now,
            internal_order_id,
            reason,
            transaction_hash: None,
        })]
    }

    /// Every request written whose answer never came, in send order.
    pub(crate) fn unanswered(&self) -> Vec<Unanswered> {
        let mut unanswered: Vec<_> = self
            .in_flight
            .iter()
            .filter_map(|(&rpc_id, (internal_order_id, is_cancel))| {
                let order = self.orders.get(internal_order_id)?;
                let internal_order_id = internal_order_id.clone();
                match (is_cancel, &order.placement, &order.cancel) {
                    (false, Placement::Sent { signed_ms, .. }, _) => Some(Unanswered::Placement {
                        rpc_id,
                        internal_order_id,
                        client_order_id: order.client_order_id,
                        signed_ms: *signed_ms,
                    }),
                    (true, _, CancelState::Sent { signed }) => Some(Unanswered::Cancel {
                        rpc_id,
                        internal_order_id,
                        envelope: signed.envelope_hex(),
                    }),
                    _ => None,
                }
            })
            .collect();
        unanswered.sort_by_key(|entry| match entry {
            Unanswered::Cancel { rpc_id, .. } | Unanswered::Placement { rpc_id, .. } => *rpc_id,
        });
        unanswered
    }

    /// The answer to request `rpc_id`.
    pub(crate) fn on_reply(
        &mut self,
        rpc_id: u64,
        reply: Reply,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let Some((internal_order_id, is_cancel)) = self.in_flight.remove(&rpc_id) else {
            return Ok(Vec::new());
        };
        if is_cancel {
            self.on_cancel_reply(&internal_order_id, reply, now)
        } else {
            self.on_place_reply(&internal_order_id, reply, now)
        }
    }

    fn on_place_reply(
        &mut self,
        internal_order_id: &InternalOrderId,
        reply: Reply,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let Some(order) = self.orders.get_mut(internal_order_id) else {
            return Ok(Vec::new());
        };
        let tx_id = match &order.placement {
            Placement::Sent { signed, .. } => Some(signed.tx_id_hex()),
            _ => None,
        };
        match reply {
            Reply::Error { code, message } if outcome_unknown(code) => Err(ExecutionError::new(
                format!("ATLAS placement {internal_order_id}: outcome unknown ({code} {message})"),
            )),
            Reply::Error { code, message } => {
                let event = OrderEvent::Rejected {
                    timestamp: now,
                    internal_order_id: internal_order_id.clone(),
                    reason: reject_reason(code, &message),
                    transaction_hash: tx_id,
                };
                let early = std::mem::take(&mut order.early_fills);
                if !early.is_empty() {
                    return Err(ExecutionError::new(format!(
                        "ATLAS refused {internal_order_id} ({code} {message}) after it filled"
                    )));
                }
                self.forget(internal_order_id);
                Ok(vec![VenueEvent::local(event)])
            }
            Reply::Result(result) => {
                if result["type"] != "placeOrderAccepted" {
                    return Err(ExecutionError::new(format!(
                        "ATLAS answered placement {internal_order_id} with {result}"
                    )));
                }
                let accepted = Accepted::read(&result, &self.units)?;
                self.place_accepted(internal_order_id, accepted, tx_id, now)
            }
        }
    }

    /// The venue placed the order: `Accepted`, the fills that waited for
    /// it, and the ending if it already ended.
    fn place_accepted(
        &mut self,
        internal_order_id: &InternalOrderId,
        accepted: Accepted,
        tx_id: Option<String>,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let Some(order) = self.orders.get_mut(internal_order_id) else {
            return Ok(Vec::new());
        };
        if matches!(order.placement, Placement::Placed) {
            return Ok(Vec::new());
        }
        order.placement = Placement::Placed;
        order.venue_order_id = Some(accepted.order_id.clone());
        let mut events = vec![VenueEvent::local(OrderEvent::Accepted {
            timestamp: now,
            internal_order_id: internal_order_id.clone(),
            venue_order_id: accepted.order_id.as_str().into(),
            transaction_hash: tx_id,
        })];
        events.append(&mut order.early_fills);
        if accepted.leaves == 0 {
            // An earlier report may have ended it already: the answer can
            // still say more filled.
            confirm_ending(internal_order_id, order, Ending::Expired, accepted.filled)?;
        }
        events.extend(self.finish(internal_order_id, now));
        Ok(events)
    }

    fn on_cancel_reply(
        &mut self,
        internal_order_id: &InternalOrderId,
        reply: Reply,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let ending = {
            let Some(order) = self.orders.get_mut(internal_order_id) else {
                return Ok(Vec::new());
            };
            order.cancel = CancelState::None;
            order.ending
        };
        let mut rejected = |reason| {
            let mut events = vec![VenueEvent::local(OrderEvent::CancelRejected {
                timestamp: now,
                internal_order_id: internal_order_id.clone(),
                reason,
                transaction_hash: None,
            })];
            events.extend(self.finish(internal_order_id, now));
            Ok(events)
        };
        match reply {
            Reply::Result(result) if result["type"] == "cancelApplied" => {
                // The fills so far are what filled: the venue's order report
                // may say more, which the order still waits for.
                if let Some(order) = self.orders.get_mut(internal_order_id)
                    && order.ending.is_none()
                {
                    order.ending = Some((Ending::Cancelled, order.filled));
                }
                let mut events = vec![VenueEvent::local(OrderEvent::CancelAccepted {
                    timestamp: now,
                    internal_order_id: internal_order_id.clone(),
                    transaction_hash: result["txId"].as_str().map(str::to_owned),
                })];
                events.extend(self.finish(internal_order_id, now));
                Ok(events)
            }
            Reply::Result(result) => Err(ExecutionError::new(format!(
                "ATLAS answered the cancel of {internal_order_id} with {result}"
            ))),
            Reply::Error { code, message } if outcome_unknown(code) => Err(ExecutionError::new(
                format!("ATLAS cancel of {internal_order_id}: outcome unknown ({code} {message})"),
            )),
            // The order is no longer resting: it filled, expired, or the
            // placement never applied. Its own reports say which.
            Reply::Error { code: 44, message } => match ending {
                Some((Ending::Filled, _)) => rejected(RejectReason::OrderAlreadyFilled),
                _ => rejected(RejectReason::OrderNotLive(format!("ATLAS 44: {message}"))),
            },
            Reply::Error { code, message } => rejected(reject_reason(code, &message)),
        }
    }

    /// End the order once its fills add up to its ending: `Expired` for a
    /// remainder, nothing more for a fill or our cancel, which already said.
    fn finish(&mut self, internal_order_id: &InternalOrderId, now: Timestamp) -> Vec<VenueEvent> {
        let Some(order) = self.orders.get_mut(internal_order_id) else {
            return Vec::new();
        };
        let Some((ending, filled)) = order.ending else {
            return Vec::new();
        };
        if order.filled < filled
            || !order.ending_confirmed
            || !matches!(order.placement, Placement::Placed)
        {
            return Vec::new();
        }
        let mut events = Vec::new();
        if ending == Ending::Expired
            && order.filled < order.command.quantity
            && !order.expired_emitted
        {
            order.expired_emitted = true;
            events.push(VenueEvent::local(OrderEvent::Expired {
                timestamp: now,
                internal_order_id: internal_order_id.clone(),
                transaction_hash: None,
            }));
        }
        if matches!(order.cancel, CancelState::None) {
            let id = internal_order_id.clone();
            self.forget(&id);
        }
        events
    }

    fn forget(&mut self, internal_order_id: &InternalOrderId) {
        if let Some(order) = self.orders.remove(internal_order_id) {
            self.by_client_order_id.remove(&order.client_order_id);
            self.ended.insert(order.client_order_id, order.filled);
            for trade_id in order.fill_ids {
                self.counted_fills.insert(trade_id, ());
            }
        }
    }

    /// Our order with client order ID `id`, if any.
    fn order_for(&self, id: &ClientOrderId) -> Option<InternalOrderId> {
        self.by_client_order_id.get(id).cloned()
    }

    /// The client order IDs of every order sent and not ended, with the
    /// order's ID.
    pub(crate) fn open_client_order_ids(&self) -> Vec<(InternalOrderId, ClientOrderId)> {
        self.orders
            .values()
            .filter(|order| !matches!(order.placement, Placement::Queued) && order.ending.is_none())
            .map(|order| (order.internal_order_id.clone(), order.client_order_id))
            .collect()
    }

    /// Resolve a placement whose answer was lost from the venue's record of
    /// it (`getOrderByClOrdId`): placed, or never placed.
    pub(crate) fn settle_lost_placement(
        &mut self,
        internal_order_id: &InternalOrderId,
        record: Option<&Value>,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        self.in_flight
            .retain(|_, (id, is_cancel)| id != internal_order_id || *is_cancel);
        match record {
            Some(order) if order["status"].as_str() == Some("rejected") => {
                if self
                    .orders
                    .get(internal_order_id)
                    .is_some_and(|state| !state.early_fills.is_empty())
                {
                    return Err(ExecutionError::new(format!(
                        "ATLAS reports {internal_order_id} rejected after it filled: {order}"
                    )));
                }
                let tx_id = order["txId"].as_str().map(str::to_owned);
                self.forget(internal_order_id);
                Ok(vec![VenueEvent::local(OrderEvent::Rejected {
                    timestamp: now,
                    internal_order_id: internal_order_id.clone(),
                    reason: RejectReason::VenueError(format!(
                        "ATLAS rejected placement after a lost answer: {order}"
                    )),
                    transaction_hash: tx_id,
                })])
            }
            Some(order) => {
                let accepted = Accepted::from_order(order, &self.units)?;
                let tx_id = order["txId"].as_str().map(str::to_owned);
                let mut events = self.place_accepted(internal_order_id, accepted, tx_id, now)?;
                events.extend(self.on_order_report(order, now)?);
                Ok(events)
            }
            None => {
                if self
                    .orders
                    .get(internal_order_id)
                    .is_some_and(|order| !order.early_fills.is_empty())
                {
                    return Err(ExecutionError::new(format!(
                        "ATLAS has no record of {internal_order_id}, which filled"
                    )));
                }
                self.forget(internal_order_id);
                Ok(vec![VenueEvent::local(OrderEvent::Rejected {
                    timestamp: now,
                    internal_order_id: internal_order_id.clone(),
                    reason: RejectReason::NotSent(
                        "ATLAS has no record of the placement after a lost answer".to_owned(),
                    ),
                    transaction_hash: None,
                })])
            }
        }
    }

    /// Resolve a cancel whose answer was lost: the order's own reports and
    /// record settle the order, so the cancel is refused as not known to have
    /// run unless the order ended.
    pub(crate) fn settle_lost_cancel(
        &mut self,
        internal_order_id: &InternalOrderId,
        now: Timestamp,
    ) -> Vec<VenueEvent> {
        self.in_flight
            .retain(|_, (id, is_cancel)| id != internal_order_id || !*is_cancel);
        let Some(order) = self.orders.get_mut(internal_order_id) else {
            return Vec::new();
        };
        order.cancel = CancelState::None;
        let mut events = vec![VenueEvent::local(OrderEvent::CancelRejected {
            timestamp: now,
            internal_order_id: internal_order_id.clone(),
            reason: RejectReason::NotSent("ATLAS cancel's answer was lost".to_owned()),
            transaction_hash: None,
        })];
        events.extend(self.finish(internal_order_id, now));
        events
    }

    /// A report of `stream.orders` or a read, for an `Order` object: how it
    /// stands.
    pub(crate) fn on_order_report(
        &mut self,
        order: &Value,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let Some(client_order_id) = order["clOrdId"].as_str().and_then(parse_client_order_id)
        else {
            return Ok(Vec::new());
        };
        let status = order["status"].as_str().unwrap_or_default();
        let terminal = matches!(status, "filled" | "expired" | "cancelled");
        let Some(internal_order_id) = self.order_for(&client_order_id) else {
            // An order that ended here: the report must not say more filled
            // than it counted.
            if let Some(&counted) = self.ended.get(&client_order_id)
                && terminal
                && Accepted::size(order, "filledSize", &self.units)? > counted
            {
                return Err(ExecutionError::new(format!(
                    "ATLAS reports more filled than was counted when the order ended: {order}"
                )));
            }
            return Ok(Vec::new());
        };
        if !terminal {
            return Ok(Vec::new());
        }
        let filled = Accepted::size(order, "filledSize", &self.units)?;
        let Some(state) = self.orders.get_mut(&internal_order_id) else {
            return Ok(Vec::new());
        };
        let ending = match status {
            "filled" => Ending::Filled,
            "expired" => Ending::Expired,
            // Our cancel, or the venue's own (self-trade prevention, the
            // dead-man switch): either way the rest is gone.
            "cancelled" if !matches!(state.cancel, CancelState::None) => Ending::Cancelled,
            "cancelled" => match state.ending {
                Some((Ending::Cancelled, _)) => Ending::Cancelled,
                _ => Ending::Expired,
            },
            _ => return Ok(Vec::new()),
        };
        // The report counts every fill, so it replaces an ending our cancel
        // reply guessed from the fills seen then.
        confirm_ending(&internal_order_id, state, ending, filled)?;
        if !matches!(state.placement, Placement::Placed) {
            return Ok(Vec::new());
        }
        Ok(self.finish(&internal_order_id, now))
    }

    /// A fill report: our order's, or fatal.
    pub(crate) fn on_fill(
        &mut self,
        fill: &Value,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let market_id = fill["marketId"].as_u64();
        if market_id != Some(self.units.market_id) {
            // Another market of the account: not this venue's.
            return Ok(Vec::new());
        }
        let trade_id = fill["tradeId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ExecutionError::new(format!("ATLAS fill without tradeId: {fill}")))?
            .to_owned();
        if fill["liquidation"].as_bool() == Some(true) || fill["kind"].is_string() {
            return Err(ExecutionError::new(format!(
                "ATLAS reports a liquidation or assignment fill on {}: {fill}",
                self.units.symbol
            )));
        }
        let client_order_id = fill["clOrdId"].as_str().and_then(parse_client_order_id);
        let internal_order_id = client_order_id.and_then(|id| self.order_for(&id));
        let Some(internal_order_id) = internal_order_id else {
            if self.counted_fills.contains(&trade_id) {
                // A fill already counted, replayed after a reconnect.
                return Ok(Vec::new());
            }
            if client_order_id.is_some_and(|id| self.ids.issued_here(&id)) {
                return Err(ExecutionError::new(format!(
                    "ATLAS reports a fill on {} of an order that ended here without it: {fill}",
                    self.units.symbol
                )));
            }
            if client_order_id.is_some_and(|id| self.ids.is_earlier_session(&id)) {
                // An order of an earlier session, which startup cancelled
                // before the stream opened: its fills were in the position
                // read then.
                eprintln!("ATLAS: ignoring a fill of an earlier session's order: {fill}");
                return Ok(Vec::new());
            }
            return Err(ExecutionError::new(format!(
                "ATLAS reports a fill on {} of an order this venue did not place: {fill}",
                self.units.symbol
            )));
        };
        let read = |field: &str| {
            fill[field]
                .as_str()
                .ok_or_else(|| ExecutionError::new(format!("ATLAS fill without {field}: {fill}")))
        };
        let size = self
            .units
            .reported_quantity(read("size")?)
            .map_err(ExecutionError::new)?;
        if size <= 0 {
            return Err(ExecutionError::new(format!(
                "ATLAS fill has non-positive size: {fill}"
            )));
        }
        let price = self
            .units
            .reported_price(read("price")?)
            .map_err(ExecutionError::new)?;
        let fee = super::units::reported_amount(read("fee")?).map_err(ExecutionError::new)?;
        let side = match read("side")? {
            "buy" => Side::Buy,
            "sell" => Side::Sell,
            other => {
                return Err(ExecutionError::new(format!("ATLAS fill side {other}")));
            }
        };
        let liquidity = match fill["liquidity"].as_str() {
            Some("maker") => monte_execution::FillLiquidity::Passive,
            Some("taker") => monte_execution::FillLiquidity::Aggressive,
            _ => monte_execution::FillLiquidity::Unknown,
        };
        let stamp = crate::worker::Stamp::from_ms(fill["timestamp"].as_u64(), now);
        let Some(order) = self.orders.get_mut(&internal_order_id) else {
            return Ok(Vec::new());
        };
        if side != order.side {
            return Err(ExecutionError::new(format!(
                "ATLAS fill side {side:?} is not order {internal_order_id}'s"
            )));
        }
        if !order.fill_ids.insert(trade_id.clone()) {
            return Ok(Vec::new());
        }
        order.filled += size;
        if order.filled > order.command.quantity {
            return Err(ExecutionError::new(format!(
                "ATLAS fills of {internal_order_id} exceed its size"
            )));
        }
        self.position += match side {
            Side::Buy => size,
            Side::Sell => -size,
        };
        let left_book = order.filled == order.command.quantity;
        let event = stamp.event(OrderEvent::Filled {
            timestamp: stamp.timestamp(),
            internal_order_id: internal_order_id.clone(),
            fill_id: trade_id,
            liquidity,
            side,
            price,
            quantity: self.units.quantity_value(size),
            fee_quote: fee,
            transaction_hash: fill["txId"].as_str().map(str::to_owned),
            left_book,
        });
        if left_book {
            order.ending = Some((Ending::Filled, order.filled));
            order.ending_confirmed = true;
        }
        if !matches!(order.placement, Placement::Placed) {
            order.early_fills.push(event);
            return Ok(Vec::new());
        }
        let mut events = vec![event];
        events.extend(self.finish(&internal_order_id, now));
        Ok(events)
    }
}

/// The venue's word that `order` ended, `filled` of it filled. Where the
/// answer and the reports disagree, the order waits for the most any of
/// them says; more than its size is fatal.
fn confirm_ending(
    internal_order_id: &InternalOrderId,
    order: &mut Order,
    ending: Ending,
    filled: i64,
) -> Result<(), ExecutionError> {
    if filled > order.command.quantity {
        return Err(ExecutionError::new(format!(
            "ATLAS says more of {internal_order_id} filled than its size"
        )));
    }
    let before = order.ending.filter(|_| order.ending_confirmed);
    if let Some((_, said)) = before
        && said != filled
    {
        eprintln!(
            "ATLAS: sources disagree on how much of {internal_order_id} filled ({said} and \
             {filled} mantissas); waiting for the larger"
        );
    }
    let filled = filled.max(order.ending.map_or(0, |(_, said)| said));
    let ending = match (order.ending, ending) {
        _ if filled >= order.command.quantity => Ending::Filled,
        // Our cancel already said; the rest is gone either way.
        (Some((Ending::Cancelled, _)), Ending::Expired) => Ending::Cancelled,
        (_, ending) => ending,
    };
    order.ending = Some((ending, filled));
    order.ending_confirmed = true;
    Ok(())
}

/// What a placement's answer, or the venue's record of the order, says.
struct Accepted {
    order_id: String,
    filled: i64,
    leaves: i64,
}

impl Accepted {
    fn size(value: &Value, field: &str, units: &MarketUnits) -> Result<i64, ExecutionError> {
        let text = value[field]
            .as_str()
            .ok_or_else(|| ExecutionError::new(format!("ATLAS order without {field}: {value}")))?;
        let size = units.reported_quantity(text).map_err(ExecutionError::new)?;
        if size < 0 {
            return Err(ExecutionError::new(format!(
                "ATLAS order has negative {field} {text}: {value}"
            )));
        }
        Ok(size)
    }

    /// `placeOrderAccepted`.
    fn read(result: &Value, units: &MarketUnits) -> Result<Self, ExecutionError> {
        Ok(Self {
            order_id: result["orderId"]
                .as_str()
                .ok_or_else(|| ExecutionError::new(format!("ATLAS ack without orderId: {result}")))?
                .to_owned(),
            filled: Self::size(result, "filledSize", units)?,
            leaves: Self::size(result, "leavesQty", units)?,
        })
    }

    /// An `Order` object.
    fn from_order(order: &Value, units: &MarketUnits) -> Result<Self, ExecutionError> {
        let terminal = matches!(
            order["status"].as_str(),
            Some("filled" | "expired" | "cancelled")
        );
        Ok(Self {
            order_id: order["orderId"]
                .as_str()
                .ok_or_else(|| {
                    ExecutionError::new(format!("ATLAS order without orderId: {order}"))
                })?
                .to_owned(),
            filled: Self::size(order, "filledSize", units)?,
            leaves: if terminal {
                0
            } else {
                Self::size(order, "remainingSize", units)?
            },
        })
    }
}

/// `atlas.sendRawTransaction` of `signed` as request `id`.
pub(crate) fn send_raw_transaction(id: u64, signed: &SignedTransaction) -> String {
    let mut text = String::with_capacity(96 + signed.envelope.len() * 2);
    text.push_str(r#"{"jsonrpc":"2.0","id":"#);
    text.push_str(&id.to_string());
    text.push_str(r#","method":"atlas.sendRawTransaction","params":[""#);
    crate::evm::hex::push_hex_prefixed(&mut text, &signed.envelope);
    text.push_str(r#""]}"#);
    text
}

/// An `atlas.sendRawTransaction` of an envelope already in hex.
pub(crate) fn send_raw_hex(id: u64, envelope_hex: &str) -> String {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "atlas.sendRawTransaction",
                       "params": [envelope_hex]})
    .to_string()
}

/// A cancel of order `seq` on the market, signed now: startup's and the
/// shutdown sweep's.
pub(crate) fn sign_cancel_by_seq(
    orders: &mut AtlasOrders,
    seq: u64,
    now: Timestamp,
) -> SignedTransaction {
    let nonce = orders.next_nonce(now);
    let command = Command::CancelOrder(CancelOrder {
        account: orders.account,
        client_order_id: orders.ids.issue(),
        market: orders.units.market,
        target: OrderTarget::OrderId(seq),
    });
    orders
        .key
        .sign_opaque(orders.chain_id, &orders.account, nonce, &command)
}
