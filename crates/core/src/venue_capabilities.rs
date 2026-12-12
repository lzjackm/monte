//! What each venue's order entry supports, in one table.
//!
//! Live config validation, the order manager, the strategy runtime, and the
//! strategy simulation's exchange simulator all read these rules from here,
//! so a strategy that simulates also passes live validation and behaves in
//! simulation as its venue lets it behave live.

use crate::InstrumentId;

/// Whether a Quoter can reprice with a modify (`price_change_mode: modify`):
/// one request that cancels the resting order and rests a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModifySupport {
    /// No native modify. Sent as a cancel and a separate submit, a modify of
    /// an order that has just filled would still rest the new order.
    Unsupported,
    /// Only for a post-only order (KURU2: one in-place `replaceBySlotPacked`).
    PostOnlyOnly,
    Supported,
}

/// Whether a modify can be sent while an earlier modify of the same order is
/// still unanswered, naming the order the earlier one creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModifyPipelining {
    /// The order manager waits for each modify's answer before sending another.
    None,
    /// The venue applies a modify to whichever order holds the named client
    /// order ID when it arrives, but may apply modifies sent together out of
    /// order (Hyperliquid, measured on testnet). With a new client order ID per
    /// order, a modify that overtakes the one it names finds no order and is
    /// refused, rather than leaving an older price resting. The simulator
    /// applies them in the order sent.
    Unordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VenueCapabilities {
    /// Whether the adapter names each order by an ID it assigns before
    /// sending it (a client order ID: Crystal's cloid, HelloTrade's trader
    /// order ID, Hyperliquid's cloid), and the venue takes cancels and modifies
    /// by that ID. Elsewhere orders are named by an ID only the venue's ack
    /// provides. An adapter on a venue marked `true` must set the ID on every
    /// order, since the strategy relies on it:
    ///
    /// - an order can be cancelled before its ack ([`Self::cancels_before_ack`]);
    /// - with [`ModifyPipelining`], a modify can name the new order of an
    ///   unanswered modify, which keeps the same ID
    ///   ([`Self::pipelines_modifies`]).
    ///
    /// KURU2's `bytes32 clientOrderId` does not count: it is one value per
    /// call, for log correlation, and cancels name the book's order ID.
    pub client_order_ids: bool,
    pub modify: ModifySupport,
    /// When a modify's new order is refused (a post-only order that would
    /// cross), whether the old order stays resting. `false` means the venue
    /// cancels the old order anyway.
    pub rejected_modify_keeps_parent: bool,
    pub modify_pipelining: ModifyPipelining,
    /// Whether the venue refuses resting orders that could take liquidity, so
    /// a Quoter must be post-only.
    pub requires_post_only: bool,
    /// Whether each fill reports the fee it paid. Where it does not
    /// (HelloTrade), the adapter charges each fill configured fees, and only
    /// there may a live config set them.
    pub fills_report_fees: bool,
    /// Whether the adapter can cancel every order the account rests on an
    /// instrument with one request the venue applies to whatever rests there
    /// when it arrives (HelloTrade's `cancelAll`). A graceful shutdown then
    /// sends that instead of a cancel per order, so it also catches an order
    /// the strategy does not know of. Each order still ends with its own event.
    ///
    /// Setting this alone changes nothing a venue sends: without the steps
    /// below, `ExecutionVenue::cancel_all` falls back to a cancel per order,
    /// silently. To give a venue a cancel-all:
    ///
    /// - Send it from the adapter. A worker venue handles
    ///   `WorkerCommand::CancelAll` in its session (and its recovery) by
    ///   sending the native request instead of splitting it into cancels;
    ///   any other venue overrides `ExecutionVenue::cancel_all`.
    /// - Mark each order it covers as having a cancel requested in the
    ///   venue's order state (HelloTrade's `cancel_all_of`), so its report
    ///   ends it as `CancelAccepted`, not an unrequested `Expired`. An order
    ///   whose placement is unanswered may need its own cancel, as there.
    /// - End every order with its own event. Where the venue's reply only
    ///   counts what it cancelled, the adapter must produce the per-order
    ///   events itself. Pin the venue's behavior with a live test, as
    ///   HelloTrade's `live_deployment_reports_each_order_a_cancel_all_removes`.
    /// - Make every `ExecutionVenue` wrapper pass `cancel_all` on, as
    ///   `GuardedExecutionVenue` and `KuruLiveSafetyVenue` do; one that does
    ///   not falls back to a cancel per order.
    /// - Scope it to the instrument. A venue whose only cancel-all spans the
    ///   account would also take the account's orders on other instruments.
    pub cancel_all: bool,
}

impl VenueCapabilities {
    /// Whether a Quoter with this `post_only` may use `price_change_mode: modify`.
    pub fn allows_modify(&self, post_only: bool) -> bool {
        match self.modify {
            ModifySupport::Unsupported => false,
            ModifySupport::PostOnlyOnly => post_only,
            ModifySupport::Supported => true,
        }
    }

    /// Whether an order the venue has not acknowledged can be cancelled.
    pub fn cancels_before_ack(&self) -> bool {
        self.client_order_ids
    }

    /// Whether an order whose own modify is unanswered can be modified again:
    /// the venue takes modifies, names orders by client order ID, and applies
    /// a modify to whichever order holds that ID.
    pub fn pipelines_modifies(&self) -> bool {
        self.client_order_ids
            && self.modify != ModifySupport::Unsupported
            && self.modify_pipelining != ModifyPipelining::None
    }
}

/// Venues without an order adapter: no live rule to follow, so the simulator
/// keeps its general behavior.
const NO_ADAPTER: VenueCapabilities = VenueCapabilities {
    client_order_ids: true,
    modify: ModifySupport::Supported,
    rejected_modify_keeps_parent: true,
    modify_pipelining: ModifyPipelining::None,
    requires_post_only: false,
    fills_report_fees: true,
    cancel_all: false,
};

/// The rules of `venue`, a venue ID as instrument IDs spell it (`KURU2`,
/// `HYPERLIQUID`). A renamed venue's old name reads as its new one.
pub fn venue_capabilities(venue: &str) -> VenueCapabilities {
    let venue = crate::RENAMED_VENUES
        .iter()
        .find(|(old, _)| *old == venue)
        .map_or(venue, |(_, new)| new);
    match venue {
        // Kuru's first protocol (retired) cancelled by the book's order ID,
        // and its adapter had no modify.
        "KURU1" => VenueCapabilities {
            client_order_ids: false,
            modify: ModifySupport::Unsupported,
            ..NO_ADAPTER
        },
        // KURU2 cancels by the book's order ID, which only the ack provides. A
        // post-only reprice is one in-place `replaceBySlotPacked` op; when its
        // new order would cross, the op still deletes the old order and rests
        // nothing (pinned by the adapter's
        // `an_in_place_post_only_that_would_cross_still_cancels_the_old_order`).
        // Relay's `wallet.execute_cancel_all` is opt-in per deployment and
        // answers only `BROADCAST`, so no cancel-all: cancels go as packed ops.
        "KURU2" => VenueCapabilities {
            client_order_ids: false,
            modify: ModifySupport::PostOnlyOnly,
            rejected_modify_keeps_parent: false,
            ..NO_ADAPTER
        },
        // `replaceOrder` keeps the parent's cloid, assigned before sending. No
        // cancel-all: `batchOrders` takes a cancel action per order.
        "CRYSTAL" => VenueCapabilities {
            requires_post_only: true,
            ..NO_ADAPTER
        },
        // `Change` names the exchange's order ID, which only the ack provides.
        // No cancel-all: `execOrders` takes a `Cancel` per order.
        "PERPL" => VenueCapabilities {
            client_order_ids: false,
            requires_post_only: true,
            ..NO_ADAPTER
        },
        // The trader order ID is assigned before sending; no modify. A signed
        // `cancelAll` with `targetScope` `Instrument` cancels the instrument,
        // and each order it removes gets its own `Cancelled` report (measured
        // on mainnet by `live_deployment_reports_each_order_a_cancel_all_removes`).
        // Execution reports carry no fee.
        "HELLOTRADE" => VenueCapabilities {
            modify: ModifySupport::Unsupported,
            fills_report_fees: false,
            cancel_all: true,
            ..NO_ADAPTER
        },
        // Orders are named by client order ID (cloid), assigned before
        // sending, and cancelled by it. A modify names the old order by cloid
        // and gives the new one its own, so it finds the order an earlier
        // unanswered modify created; one that overtakes the modify it names is
        // refused rather than misapplied. A post-only replacement that would
        // cross cancels the old order and rests nothing (measured on testnet).
        // No cancel-all: `cancel` and `cancelByCloid` name each order, and
        // `scheduleCancel` is a dead man's switch, not an immediate cancel.
        "HYPERLIQUID" => VenueCapabilities {
            rejected_modify_keeps_parent: false,
            modify_pipelining: ModifyPipelining::Unordered,
            ..NO_ADAPTER
        },
        // Orders are named by client external ID (`id`), assigned before
        // sending, and cancelled (`DELETE /api/v1/user/order?externalId=...`)
        // or replaced (`POST /api/v1/user/order` with `cancelId`) by it
        // (api.docs.extended.exchange, Order management). A matching-engine
        // rejection on an edit cancels both the replacement and the parent
        // order, so `rejected_modify_keeps_parent` is `false`. Modifies are
        // not pipelined until live ordering is verified. Resting orders need
        // not be post-only. Each fill on the account WS (`TRADE`) and REST
        // trades endpoint reports its `fee`. `POST /api/v1/user/order/massCancel`
        // accepts `markets: [market]` scoped to one instrument and reports each
        // cancelled order individually on the account stream.
        "EXTENDED" => VenueCapabilities {
            client_order_ids: true,
            modify: ModifySupport::Supported,
            rejected_modify_keeps_parent: false,
            modify_pipelining: ModifyPipelining::None,
            requires_post_only: false,
            fills_report_fees: true,
            cancel_all: true,
        },
        // Orders are named by client order ID (`clientOrderId`, 16 bytes),
        // assigned before sending; `cancelOrder` takes it as its target, so an
        // order can be cancelled before its answer (ATLAS API docs, Trading).
        // The adapter sends no modify: `replaceOrder` always rests a GTC
        // order and loses queue priority, which a taker does not need.
        // Resting orders need not be post-only. Each fill report on
        // `stream.orders` carries its fee. No cancel-all: `cancelAllOrders`
        // takes every order the account rests on the market, other writers'
        // too, so shutdown cancels each order by client order ID.
        "ATLAS" => VenueCapabilities {
            modify: ModifySupport::Unsupported,
            ..NO_ADAPTER
        },
        // Orders are named by client order index, assigned before sending;
        // cancels take it (docs.lighter.xyz, Signing Transactions: "Cancel
        // and modify accept either your client_order_index or the
        // exchange-assigned order_index"), and the API key's transactions run
        // in nonce order, so a cancel can follow its order before the ack.
        // The adapter sends no modify: `ModifyOrder` keeps the order's index
        // rather than giving the new order its own, and on a Standard account
        // it waits out the same 300 ms as a cancel. Resting orders need not be
        // post-only. Each trade carries its maker or taker fee rate (in
        // millionths), which the adapter charges. `CancelAllOrders` scoped to
        // the market cancels whatever rests there, and Lighter reports each
        // order it removes as `canceled` (pinned on mainnet by
        // `live_venue_reports_each_order_a_cancel_all_removes`).
        "LIGHTER" => VenueCapabilities {
            modify: ModifySupport::Unsupported,
            cancel_all: true,
            ..NO_ADAPTER
        },
        // Orders are named by `cl_ord_id` (32-char hex Short UUID), assigned
        // before sending, and cancelled by it on WS v2 `cancel_order` and REST
        // `CancelOrder` (docs.kraken.com, Spot WebSocket v2). The adapter sends
        // no modify: `amend_order` edits in place under the same order ID and
        // total quantity, while `edit_order` cancels and creates a new order by
        // Kraken's `order_id` only. Resting orders need not be post-only. Each
        // trade on the `executions` channel reports its fee in quote currency
        // (every order sets `fee_preference` to `quote`). No cancel-all:
        // Kraken's `cancel_all` spans the entire account rather than one pair.
        "KRAKEN" => VenueCapabilities {
            modify: ModifySupport::Unsupported,
            ..NO_ADAPTER
        },
        // Orders are named by client order ID (`clOrdId`, up to 32
        // alphanumeric characters), assigned before sending, and cancelled or
        // amended by it. `batch-amend-orders` with `cxlOnFail: false` amends
        // an order in place (keeping its `ordId` and `clOrdId`) and leaves it
        // resting when the amend is refused (OKX v5 API docs). Because
        // `clOrdId` stays the same, modifies are not pipelined. Resting orders
        // need not be post-only. Each fill reports its fee (`fillFee` /
        // `fee`). No cancel-all for spot or swap: `mass-cancel` is options-only
        // and `cancel-all-after` is a dead man's switch, so cancels go as
        // `batch-cancel-orders` in chunks of 20.
        "OKX" => VenueCapabilities {
            client_order_ids: true,
            modify: ModifySupport::Supported,
            rejected_modify_keeps_parent: true,
            modify_pipelining: ModifyPipelining::None,
            requires_post_only: false,
            fills_report_fees: true,
            cancel_all: false,
        },
        // Established from Binance Spot and USD-M Futures API documentation;
        // `rejected_modify_keeps_parent: false` was measured on USD-M testnet,
        // where a crossing `GTX` modify cancels the order (Spot's is from the
        // docs: `STOP_ON_FAILURE` cancels before placing). Orders carry a client
        // order ID (`newClientOrderId`) assigned before sending, and cancels and
        // modifies name it (`origClientOrderId`). Spot modifies via
        // `order.cancelReplace` (`STOP_ON_FAILURE`) and USD-M perps via
        // `order.modify`; on both, a post-only replacement that would cross
        // (`LIMIT_MAKER` / `GTX`) cancels the old order and rests nothing.
        // Resting orders need not be post-only. Every fill reports its
        // commission and commission asset. Both Spot (`openOrders.cancelAll`)
        // and USD-M perps (`DELETE /fapi/v1/allOpenOrders`) cancel every open
        // order on one symbol and emit a cancel report for each.
        "BINANCE" => VenueCapabilities {
            rejected_modify_keeps_parent: false,
            cancel_all: true,
            ..NO_ADAPTER
        },
        // Orders are named by `orderLinkId`, assigned before sending, and
        // cancels take it (bybit-exchange.github.io/docs/v5/order/cancel-order).
        // The adapter sends no modify: `order.amend` mutates the order in
        // place without assigning a new client order ID and answers
        // asynchronously. Resting orders need not be post-only. UTA fills
        // report `execFee` and `feeCurrency`. `POST /v5/order/cancel-all`
        // scoped by `category` and `symbol` cancels everything resting on the
        // market, and the private `order` stream reports each removed order.
        "BYBIT" => VenueCapabilities {
            modify: ModifySupport::Unsupported,
            cancel_all: true,
            ..NO_ADAPTER
        },
        // Established from Coinbase Advanced Trade API docs
        // (docs.cdp.coinbase.com): `POST /api/v3/brokerage/orders/batch_cancel`
        // takes exchange `order_ids`, not `client_order_id`; `orders/edit`
        // mutates in place under the same `order_id` with total-including-filled
        // size so the adapter sends no modify; `limit_limit_gtc` takes
        // `post_only: false` and `sor_limit_ioc` crosses, so resting orders need
        // not be post-only; `user` WebSocket `orders[]` and REST order records
        // report `total_fees` in quote currency; and there is no scoped
        // cancel-all endpoint (`batch_cancel` names each order ID).
        "COINBASE" => VenueCapabilities {
            client_order_ids: false,
            modify: ModifySupport::Unsupported,
            ..NO_ADAPTER
        },
        // Uniswap v3 and v4 on Monad trade through the owner-only
        // `MonteClmmExecutor` contract: each order is assigned a `u64` cloid
        // before sending, resting limit orders are single-sided concentrated-
        // liquidity positions that must sit outside the current tick
        // (`requires_post_only: true`), `replaceLimit` atomically burns and
        // mints (reverting and keeping the parent if the new range crosses),
        // swaps and burns report exact fees/rebates, and `cancelAll` cancels
        // every active position on the pool in one transaction.
        "UNIV3" | "UNIV4" => VenueCapabilities {
            requires_post_only: true,
            cancel_all: true,
            ..NO_ADAPTER
        },
        // Aftermath Perpetuals on Sui (mainnet v2 `clearing_house` Move ABI and
        // `SimulateTransaction` proof, 2026-12-10): on-chain `cancel_orders`
        // and `try_cancel_orders` take the venue's `u128` order IDs only
        // (`client_order_ids: false`), though orders carry a `u64`
        // `client_order_id` echoed in `PostedOrder`/`FilledMakerOrders`. A
        // modify runs `cancel_orders` + `start_session` + `place_limit_order` +
        // `end_session` + `share` in one atomic Sui PTB, so a refused new order
        // reverts the whole transaction and leaves the parent resting
        // (`rejected_modify_keeps_parent: true`). Supports post-only GTC,
        // standard GTC, IOC, FOK, and market orders (`requires_post_only:
        // false`), and every `FilledMakerOrders` / `FilledTakerOrder` event
        // carries its signed 18-decimal fee (`fills_report_fees: true`). No
        // on-chain cancel-all (`cancel_all: false`).
        "AFPERPS" => VenueCapabilities {
            client_order_ids: false,
            modify: ModifySupport::Supported,
            rejected_modify_keeps_parent: true,
            modify_pipelining: ModifyPipelining::None,
            requires_post_only: false,
            fills_report_fees: true,
            cancel_all: false,
        },
        // Established from Travix frontend API client and in-app API docs
        // (`beta.perp.travix.finance/api-management/api-list`, 2026-12):
        // `DELETE /api/v1/order/{order_id}?contract_pair_id={id}` cancels by
        // the venue-assigned `order_id` (not `client_order_id`); the adapter
        // sends no native modify (repricing uses cancel + submit until
        // `/api/v1/order/replace` semantics are verified live); limit orders
        // support GTC (1), IOC (2), FOK (3), and post-only (4) so resting
        // orders need not be post-only; `/api/v1/order/trades` reports
        // `actual_fee`/`actual_rebate`/`fee_balance_delta`; and `cancel_all`
        // stays false until per-order cancel events from `/api/v1/order/cancelAll`
        // are pinned against a live account.
        "TRAVIX" => VenueCapabilities {
            client_order_ids: false,
            modify: ModifySupport::Unsupported,
            ..NO_ADAPTER
        },
        // Established from Polymarket CLOB V2 API docs and `Polymarket/rs-clob-client-v2`
        // (2026-12): `POST /order` returns a CLOB-assigned `orderID` (order hash)
        // and `DELETE /order` cancels by `orderID` (not a client-assigned ID);
        // there is no native modify or cancel-replace endpoint; limit orders
        // support GTC, GTD, FOK, and FAK (IOC) plus optional `postOnly: true`,
        // so resting orders need not be post-only; user WS `trade` events and
        // `GET /data/trades` report `fee_rate_bps` and `trader_side`; and
        // `DELETE /cancel-market-orders` scoped by `market` + `asset_id` cancels
        // all resting orders on one outcome token and returns the `canceled`
        // order IDs alongside user WS `CANCELLATION` events.
        "POLYMARKET" => VenueCapabilities {
            client_order_ids: false,
            modify: ModifySupport::Unsupported,
            cancel_all: true,
            ..NO_ADAPTER
        },
        _ => NO_ADAPTER,
    }
}

/// [`venue_capabilities`] for the venue of `instrument`.
pub fn venue_capabilities_for_instrument(instrument: &InstrumentId) -> VenueCapabilities {
    let venue = instrument
        .as_str()
        .split_once('.')
        .map_or(instrument.as_str(), |(venue, _)| venue);
    venue_capabilities(venue)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins every venue with an order adapter.
    #[test]
    fn each_venue_has_its_rules() {
        let table = [
            (
                "AFPERPS",
                false,
                ModifySupport::Supported,
                true,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "KURU1",
                false,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "KURU2",
                false,
                ModifySupport::PostOnlyOnly,
                false,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "CRYSTAL",
                true,
                ModifySupport::Supported,
                true,
                ModifyPipelining::None,
                true,
                true,
                false,
            ),
            (
                "PERPL",
                false,
                ModifySupport::Supported,
                true,
                ModifyPipelining::None,
                true,
                true,
                false,
            ),
            (
                "HELLOTRADE",
                true,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                false,
                true,
            ),
            (
                "HYPERLIQUID",
                true,
                ModifySupport::Supported,
                false,
                ModifyPipelining::Unordered,
                false,
                true,
                false,
            ),
            (
                "ATLAS",
                true,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "LIGHTER",
                true,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                true,
            ),
            (
                "KRAKEN",
                true,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "OKX",
                true,
                ModifySupport::Supported,
                true,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "BYBIT",
                true,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                true,
            ),
            (
                "COINBASE",
                false,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "BINANCE",
                true,
                ModifySupport::Supported,
                false,
                ModifyPipelining::None,
                false,
                true,
                true,
            ),
            (
                "UNIV3",
                true,
                ModifySupport::Supported,
                true,
                ModifyPipelining::None,
                true,
                true,
                true,
            ),
            (
                "EXTENDED",
                true,
                ModifySupport::Supported,
                false,
                ModifyPipelining::None,
                false,
                true,
                true,
            ),
            (
                "UNIV4",
                true,
                ModifySupport::Supported,
                true,
                ModifyPipelining::None,
                true,
                true,
                true,
            ),
            (
                "TRAVIX",
                false,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                false,
            ),
            (
                "POLYMARKET",
                false,
                ModifySupport::Unsupported,
                true,
                ModifyPipelining::None,
                false,
                true,
                true,
            ),
        ];
        for (
            venue,
            client_order_ids,
            modify,
            keeps_parent,
            pipelining,
            post_only,
            reports_fees,
            cancel_all,
        ) in table
        {
            assert_eq!(
                venue_capabilities(venue),
                VenueCapabilities {
                    client_order_ids,
                    modify,
                    rejected_modify_keeps_parent: keeps_parent,
                    modify_pipelining: pipelining,
                    requires_post_only: post_only,
                    fills_report_fees: reports_fees,
                    cancel_all,
                },
                "{venue}"
            );
        }
    }

    #[test]
    fn reads_an_instrument_and_a_renamed_venue() {
        assert_eq!(
            venue_capabilities_for_instrument(&InstrumentId::from("KURU.MONUSDC")),
            venue_capabilities("KURU1")
        );
        assert_eq!(
            venue_capabilities_for_instrument(&InstrumentId::from("HYPERLIQUID.XYZ.TSLAUSDCP")),
            venue_capabilities("HYPERLIQUID")
        );
    }

    #[test]
    fn modify_and_pipelining_follow_the_venue() {
        assert!(!venue_capabilities("KURU2").allows_modify(false));
        assert!(venue_capabilities("KURU2").allows_modify(true));
        assert!(!venue_capabilities("HELLOTRADE").allows_modify(true));
        assert!(!venue_capabilities("LIGHTER").allows_modify(true));
        assert!(venue_capabilities("LIGHTER").cancels_before_ack());
        assert!(!venue_capabilities("KRAKEN").allows_modify(true));
        assert!(venue_capabilities("KRAKEN").cancels_before_ack());
        assert!(venue_capabilities("HYPERLIQUID").allows_modify(true));
        assert!(venue_capabilities("HYPERLIQUID").pipelines_modifies());
        // Pipelining needs modifies.
        assert!(
            !VenueCapabilities {
                modify: ModifySupport::Unsupported,
                ..venue_capabilities("HYPERLIQUID")
            }
            .pipelines_modifies()
        );
        assert!(!venue_capabilities("CRYSTAL").pipelines_modifies());
    }
}
