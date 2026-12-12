//! Queue position on a venue that sends aggregate levels rather than orders.
//!
//! Such a venue never says which order left a level, so an order of ours
//! keeps an estimate of the real quantity ahead of it instead of a place
//! behind a named order. See
//! `docs/concepts/simulator-fill-model/level-venues.md`.

use super::{CrossedRealLiquidity, LevelKey};
use crate::util::QTY_EPSILON;
use monte_core::{Side, Timestamp};
use monte_engine::{BookSnapshot, SourceExchange};
use monte_feed::{BookUpdate, CrossingEvidence, FeedBookLevel, evidence_crosses_itself};
use std::{collections::BTreeMap, ops::Bound};

/// How the simulator places an order of ours in a level's queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueueModel {
    /// Behind the venue's last named order at the price.
    OrderByOrder,
    /// Behind the level's quantity, which shrinks by trades and by a share of
    /// each cancel.
    Levels(LevelFeed),
    /// Concentrated-liquidity AMM pool (Uniswap v3 / v4): IOC swaps walk the
    /// drawn tick levels (de-grossing the level's fee so `fee_quote` is not
    /// double-charged), and resting range orders fill pro-rata / on crossing
    /// with no FIFO queue ahead of them.
    Clmm,
}

impl QueueModel {
    /// The model for a venue's instrument, or `None` where neither fits. A
    /// level venue is enabled here once it is known how its trades are
    /// ordered against the book messages that show them; see
    /// `docs/concepts/simulator-fill-model/level-venue-measurements.md`.
    pub(super) fn for_instrument(instrument: &monte_core::InstrumentId) -> Option<Self> {
        let levels = |images, book_lead_ns| {
            Some(Self::Levels(LevelFeed {
                images,
                book_lead_ns,
                crossing_spares_canceling: false,
            }))
        };
        match SourceExchange::from_instrument(instrument) {
            SourceExchange::AftermathPerps
            | SourceExchange::Kuru
            | SourceExchange::Kuru2
            | SourceExchange::Perpl
            | SourceExchange::Crystal => Some(Self::OrderByOrder),
            // Binance recordings from its 20-level partial stream are images;
            // its diff-depth recordings send changes, and `apply_changes`
            // reads the feed as one once the first arrives.
            SourceExchange::HelloTrade | SourceExchange::Binance => levels(true, 0),
            SourceExchange::Hyperliquid => levels(true, HYPERLIQUID_BOOK_LEAD_NS),
            // Measured 2026-12-11 on live BTC-USD (7-min recording, 9 seeded trades):
            // 7/9 trades arrived 5.6-13.2 ms before the 10 ms BBO update, while 2/9
            // arrived 0.7-3.2 ms after the BBO update that already reflected them.
            SourceExchange::Extended => levels(false, 5_000_000),
            SourceExchange::Coinbase => levels(false, COINBASE_BOOK_LEAD_NS),
            SourceExchange::Gate => levels(false, GATE_BOOK_LEAD_NS),
            // Measured 2026-12-11 (123 & 376 trades): book leads 90–95% of trades (p50 21.6 ms, p90 39.5 ms).
            SourceExchange::Polymarket => levels(false, 50_000_000),
            SourceExchange::Bitget
            | SourceExchange::Bybit
            | SourceExchange::Kraken
            | SourceExchange::Okx => levels(false, 0),
            SourceExchange::Lighter => Some(Self::Levels(LevelFeed {
                images: false,
                book_lead_ns: 0,
                crossing_spares_canceling: true,
            })),
            SourceExchange::Univ3 | SourceExchange::Univ4 => Some(Self::Clmm),
            // ATLAS, CDC, KuCoin, Travix, and Upbit have no simulator queue model
            // until their multi-hour level-queue measurements are established.
            SourceExchange::Atlas
            | SourceExchange::Cdc
            | SourceExchange::Kucoin
            | SourceExchange::Travix
            | SourceExchange::Upbit
            | SourceExchange::DatabentoMbo(_)
            | SourceExchange::Other(_) => None,
        }
    }
}

/// Hyperliquid sends a block's book image about a tenth of a millisecond
/// before that block's trades, so 5 ms covers the lead with room to spare.
const HYPERLIQUID_BOOK_LEAD_NS: Timestamp = 5 * NS_PER_MS;
/// Coinbase's book shows most trades before the trade arrives: by 14 ms at the
/// median, and under 90 ms for 99 in 100.
const COINBASE_BOOK_LEAD_NS: Timestamp = 100 * NS_PER_MS;
/// Gate's OBU stream stays at ~47 ms delay while its trade stream lags in
/// bursts, so 28-49% of trades arrive after the OBU update that showed them
/// (p95 book lead 120-162 ms across spot and USDT perpetuals). Capped at 200 ms
/// rather than the 380-645 ms perp trade-lag tail so a 20 ms book does not
/// misclassify genuine cancels as shown trades.
const GATE_BOOK_LEAD_NS: Timestamp = 200 * NS_PER_MS;
/// How long a trade on a venue that sends level changes stands in for the
/// change that will show it. Changes follow their trades within 150 ms on
/// Bybit, OKX and Lighter, 4 ms on Kraken, and 600 ms on Coinbase. One that never comes was
/// a trade the book had already shown.
const TRADE_SHOWN_WITHIN_NS: Timestamp = 1_000 * NS_PER_MS;
const NS_PER_MS: Timestamp = 1_000_000;

/// How a level venue's feed shows its levels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LevelFeed {
    /// Each book message is an image of every level the venue shows, rather
    /// than changes to the levels that moved.
    pub(super) images: bool,
    /// How long a level's drop can come before the trades it shows. Zero on
    /// a venue whose trades come before the book message that shows them.
    pub(super) book_lead_ns: Timestamp,
    /// Whether a book message showing the other side at or through an order
    /// of ours leaves it unfilled while a cancel or modify of it is in
    /// flight. On Lighter, makers moving their quotes onto ours as the book
    /// slides, with no trade printing, are post-only: a post-only order pays
    /// no speed bump there, where any other waits 300 ms on a Standard
    /// account. We were racing that order, and the venue would have refused
    /// it on meeting ours.
    pub(super) crossing_spares_canceling: bool,
}

/// The share of a level's canceled quantity that was ahead of an order of
/// ours with `ahead_share` of the level in front of it: `ahead_share ^
/// exponent`. Above 1 this is below `ahead_share` everywhere, so cancels
/// come more from the back of the queue, where the newest orders are.
pub(super) fn cancel_share_ahead(ahead_share: f64, exponent: f64) -> f64 {
    libm::pow(ahead_share.clamp(0.0, 1.0), exponent)
}

/// Where an order of ours stands in its level's queue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LevelQueuePosition {
    /// The order rests beyond the deepest level the venue has shown since it
    /// joined, so nothing is known yet about the quantity ahead of it.
    OutOfView,
    InView {
        /// Real quantity ahead of the order.
        ahead: f64,
        /// The level's real quantity as last shown, less the trades at its
        /// price since. The next image's quantity below this is canceled.
        level_quantity: f64,
        /// On a venue whose book can show a trade before the trade arrives,
        /// the drops counted as cancels lately, in case a trade turns out to
        /// explain them.
        recent_cancels: RecentCancels,
        /// The latest rises of the level since the order joined: orders
        /// that joined behind it.
        joins_behind: JoinsBehind,
    },
}

/// How many of the latest joins behind an order of ours are remembered.
const REMEMBERED_JOINS: usize = 8;
/// How close a drop must come to a join behind us, as a share of the join,
/// to be taken as that order leaving again. A level's change nets every
/// order that moved since the last message, so a requote can come back a
/// little off its size.
const JOIN_MATCH_SHARE: f64 = 0.01;

/// The sizes of the latest orders to join a level behind an order of ours.
///
/// A market maker requoting between two prices leaves a level and comes back
/// again and again, each time at the back of the queue. Its first exit may
/// have been from ahead of ours, but every later one is from behind, and a
/// drop the size of a join behind us is taken as that order leaving again.
/// Without it, each exit would take a share of the queue ahead of ours, and
/// a few round trips would move ours to the front.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct JoinsBehind {
    sizes: [f64; REMEMBERED_JOINS],
    len: usize,
}

impl JoinsBehind {
    fn push(&mut self, size: f64) {
        if self.len == REMEMBERED_JOINS {
            self.sizes.copy_within(1.., 0);
            self.len -= 1;
        }
        self.sizes[self.len] = size;
        self.len += 1;
    }

    fn remove(&mut self, index: usize) {
        self.sizes.copy_within(index + 1..self.len, index);
        self.len -= 1;
    }

    /// Takes the latest join whose size `canceled` matches, if any.
    fn take_match(&mut self, canceled: f64) -> bool {
        let found = (0..self.len).rev().find(|&index| {
            (self.sizes[index] - canceled).abs() <= self.sizes[index] * JOIN_MATCH_SHARE
        });
        if let Some(index) = found {
            self.remove(index);
        }
        found.is_some()
    }

    /// Forgets the oldest joins until they fit in the quantity `behind`: the
    /// rest left, or were never all behind us.
    fn fit(&mut self, behind: f64) {
        while self.len > 0 && self.sizes[..self.len].iter().sum::<f64>() > behind + QTY_EPSILON {
            self.remove(0);
        }
    }
}

/// Drops of a level counted as cancels within a venue's book lead, and how
/// much of them was taken from ahead of an order of ours.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct RecentCancels {
    /// When the latest of them was shown.
    at: Timestamp,
    canceled: f64,
    ahead: f64,
}

impl LevelQueuePosition {
    /// An order joining the back of a level that shows `quantity`, or one out
    /// of view.
    pub(super) fn joining(quantity: Option<f64>) -> Self {
        match quantity {
            Some(quantity) => Self::in_view(quantity, quantity),
            None => Self::OutOfView,
        }
    }

    /// The order's level was traded through, so the taker took everything
    /// real on it on the way to the price it printed at.
    pub(super) fn cleared() -> Self {
        Self::in_view(0.0, 0.0)
    }

    fn in_view(ahead: f64, level_quantity: f64) -> Self {
        Self::InView {
            ahead,
            level_quantity,
            recent_cancels: RecentCancels::default(),
            joins_behind: JoinsBehind::default(),
        }
    }

    /// A trade of `quantity` at the order's price that the book has not
    /// shown yet. It takes the quantity ahead first; returns how much of it
    /// reached the order.
    pub(super) fn on_trade(&mut self, quantity: f64) -> f64 {
        let Self::InView {
            ahead,
            level_quantity,
            ..
        } = self
        else {
            return 0.0;
        };
        let reached = (quantity - *ahead).max(0.0);
        *ahead = (*ahead - quantity).max(0.0);
        *level_quantity = (*level_quantity - quantity).max(0.0);
        reached
    }

    /// A trade of `quantity` at the order's price that the book already
    /// showed, as a drop counted as a cancel. Where that drop came after the
    /// order joined, the trade took it from the front of the queue instead:
    /// the share of it counted as ahead goes back, and the trade takes the
    /// quantity ahead first. Returns how much of it reached the order. A drop
    /// from before the order joined was never behind it, so it moves nothing.
    pub(super) fn on_shown_trade(
        &mut self,
        quantity: f64,
        timestamp: Timestamp,
        book_lead_ns: Timestamp,
    ) -> f64 {
        let Self::InView {
            ahead,
            recent_cancels,
            ..
        } = self
        else {
            return 0.0;
        };
        if recent_cancels.canceled <= QTY_EPSILON
            || timestamp.saturating_sub(recent_cancels.at) > book_lead_ns
        {
            return 0.0;
        }
        let traded = quantity.min(recent_cancels.canceled);
        let restored = recent_cancels.ahead * traded / recent_cancels.canceled;
        recent_cancels.canceled -= traded;
        recent_cancels.ahead -= restored;
        let before = *ahead + restored;
        *ahead = (before - traded).max(0.0);
        (traded - before).max(0.0)
    }

    /// The level now shows `quantity`. A drop the trades since did not
    /// explain was canceled. One the size of an order that joined behind us
    /// is that order leaving again, from behind. Otherwise
    /// `cancel_share_ahead` of it was ahead of us, within what the queue
    /// allows: no more than was ahead, and at least what was more than the
    /// quantity behind. A rise is orders joining behind us. Where the book
    /// can lead its trades by `book_lead_ns`, the cancel is kept for
    /// `on_shown_trade` for that long.
    pub(super) fn on_level(
        &mut self,
        quantity: f64,
        exponent: f64,
        timestamp: Timestamp,
        book_lead_ns: Timestamp,
    ) {
        let (ahead, level_quantity, mut recent_cancels, mut joins_behind) = match *self {
            Self::OutOfView => {
                *self = Self::joining(Some(quantity));
                return;
            }
            Self::InView {
                ahead,
                level_quantity,
                recent_cancels,
                joins_behind,
            } => (ahead, level_quantity, recent_cancels, joins_behind),
        };
        let canceled = level_quantity - quantity;
        let mut next_ahead = ahead;
        if canceled > QTY_EPSILON {
            if !joins_behind.take_match(canceled) {
                let behind = (level_quantity - ahead).max(0.0);
                let share = cancel_share_ahead(ahead / level_quantity, exponent);
                let most = canceled.min(ahead);
                // `canceled - behind` is `ahead - quantity`, which rounding can
                // put a hair above `ahead`.
                let least = (canceled - behind).clamp(0.0, most);
                next_ahead -= (share * canceled).clamp(least, most);
            }
        } else if -canceled > QTY_EPSILON {
            joins_behind.push(-canceled);
        }
        next_ahead = next_ahead.clamp(0.0, quantity);
        joins_behind.fit(quantity - next_ahead);
        if book_lead_ns > 0 && canceled > QTY_EPSILON {
            if timestamp.saturating_sub(recent_cancels.at) > book_lead_ns {
                recent_cancels = RecentCancels::default();
            }
            recent_cancels.at = timestamp;
            recent_cancels.canceled += canceled;
            recent_cancels.ahead += ahead - next_ahead;
        }
        *self = Self::InView {
            ahead: next_ahead,
            level_quantity: quantity,
            recent_cancels,
            joins_behind,
        };
    }

    #[cfg(test)]
    pub(crate) fn ahead(self) -> Option<f64> {
        match self {
            Self::OutOfView => None,
            Self::InView { ahead, .. } => Some(ahead),
        }
    }
}

/// The venue's levels as its book messages showed them, what trades took
/// from them since, and what our own aggressive orders took.
#[derive(Clone, Debug)]
pub(super) struct LevelBook {
    feed: LevelFeed,
    quantities: BTreeMap<LevelKey, f64>,
    /// On a venue that sends images, each side's deepest price in the last
    /// one, or `None` for a side it showed empty. A price beyond it is out of
    /// view, not empty. A venue that sends changes has no such edge but the
    /// deepest level it has shown.
    deepest_bid: Option<f64>,
    deepest_ask: Option<f64>,
    /// Upper bound on the highest bid price in `quantities`; `None` only if
    /// there are no bids.
    best_bid_bound: Option<f64>,
    /// Lower bound on the lowest ask price in `quantities`; `None` only if
    /// there are no asks.
    best_ask_bound: Option<f64>,
    /// Quantity trades took from each level since the book last showed it,
    /// infinite for a level a trade printed through, and when.
    traded: BTreeMap<LevelKey, (Timestamp, f64)>,
    /// Lower bound on the oldest timestamp in `traded`, so `expire` skips
    /// scanning `traded` when no entry can have expired yet.
    earliest_traded_ts: Option<Timestamp>,
    /// On a venue whose book can lead its trades, each level's drops that no
    /// trade has explained yet, and when the latest was shown.
    shown_drops: BTreeMap<LevelKey, (Timestamp, f64)>,
    /// Lower bound on the oldest timestamp in `shown_drops`.
    earliest_drop_ts: Option<Timestamp>,
    /// Quantity our aggressive orders took from each level. The venue's
    /// images do not know about our orders, so it is taken off what they show
    /// until a level shrinks below it.
    aggressed: BTreeMap<LevelKey, f64>,
}

impl LevelBook {
    pub(super) fn new(feed: LevelFeed) -> Self {
        Self {
            feed,
            quantities: BTreeMap::new(),
            deepest_bid: None,
            deepest_ask: None,
            best_bid_bound: None,
            best_ask_bound: None,
            traded: BTreeMap::new(),
            earliest_traded_ts: None,
            shown_drops: BTreeMap::new(),
            earliest_drop_ts: None,
            aggressed: BTreeMap::new(),
        }
    }

    pub(super) fn feed(&self) -> LevelFeed {
        self.feed
    }

    pub(super) fn apply_image(&mut self, snapshot: &BookSnapshot) {
        let mut shown = BTreeMap::new();
        let deepest_bid = insert_side(&mut shown, Side::Buy, &snapshot.bids);
        let deepest_ask = insert_side(&mut shown, Side::Sell, &snapshot.asks);
        // An image reaches only so deep, so a price past its edge is out of
        // view rather than empty: that level keeps what it last showed, less
        // what trades took from it since, until an image reaches it again. A
        // venue that sends changes has no such edge: its snapshot is the
        // whole book, so every level it holds is covered.
        let images = self.feed.images;
        let past_the_edge =
            move |key: &LevelKey| images && !image_reaches(*key, deepest_bid, deepest_ask);
        if self.feed.book_lead_ns > 0 {
            // Only a level the image covers can have dropped, and each of
            // them once: a price new to the image had nothing to lose.
            // `record_drop` would borrow all of `self` while `quantities` is
            // iterated, so this passes it the fields it needs instead.
            let book_lead_ns = self.feed.book_lead_ns;
            let mut record_covered_drop = |key: LevelKey, held: f64| {
                let traded = self.traded.get(&key).map_or(0.0, |(_, traded)| *traded);
                record_drop_into(
                    &mut self.shown_drops,
                    &mut self.earliest_drop_ts,
                    book_lead_ns,
                    snapshot.timestamp,
                    key,
                    remaining(held, traded).unwrap_or(0.0),
                    shown.get(&key).copied().unwrap_or(0.0),
                );
            };
            if images {
                for side in [Side::Buy, Side::Sell] {
                    let deepest = match side {
                        Side::Buy => deepest_bid,
                        Side::Sell => deepest_ask,
                    };
                    for (&key, &qty) in self.quantities.range(covered_side_range(side, deepest)) {
                        record_covered_drop(key, qty);
                    }
                }
            } else {
                for (&key, &qty) in &self.quantities {
                    record_covered_drop(key, qty);
                }
            }
        }
        if !images {
            self.quantities = shown;
        } else if self.quantities.len() <= shown.len().saturating_mul(2) {
            if let Some(deepest) = deepest_bid {
                for (&key, &qty) in self.quantities.range(LevelKey::range(
                    Side::Buy,
                    (Bound::Unbounded, Bound::Excluded(deepest)),
                )) {
                    shown.insert(key, qty);
                }
            }
            if let Some(deepest) = deepest_ask {
                for (&key, &qty) in self.quantities.range(LevelKey::range(
                    Side::Sell,
                    (Bound::Excluded(deepest), Bound::Unbounded),
                )) {
                    shown.insert(key, qty);
                }
            }
            self.quantities = shown;
        } else {
            let covered = covered_keys(&self.quantities, Some((deepest_bid, deepest_ask)));
            for key in &covered {
                self.quantities.remove(key);
            }
            self.quantities.extend(&shown);
        }
        self.deepest_bid = deepest_bid;
        self.deepest_ask = deepest_ask;
        self.best_bid_bound = self
            .quantities
            .range(LevelKey::range(
                Side::Buy,
                (Bound::Unbounded, Bound::Unbounded),
            ))
            .next_back()
            .map(|(k, _)| k.price());
        self.best_ask_bound = self
            .quantities
            .range(LevelKey::range(
                Side::Sell,
                (Bound::Unbounded, Bound::Unbounded),
            ))
            .next()
            .map(|(k, _)| k.price());
        if !self.traded.is_empty() {
            if images {
                self.traded.retain(|key, _| past_the_edge(key));
                self.earliest_traded_ts = self.traded.values().map(|(at, _)| *at).min();
            } else {
                self.traded.clear();
                self.earliest_traded_ts = None;
            }
        }
        let quantities = &self.quantities;
        self.aggressed.retain(|key, aggressed| {
            *aggressed = aggressed.min(quantities.get(key).copied().unwrap_or(0.0));
            *aggressed > QTY_EPSILON
        });
        self.debug_check_bounds();
    }

    /// A venue message changing `changes`' levels to the quantities they
    /// give. A level a change leaves resting proves that nothing on the other
    /// side rests through it, so those levels go, as the strategy's feed
    /// drops them (`Feed::apply_multi_level_book_update_uncrossed`).
    pub(super) fn apply_changes(&mut self, timestamp: Timestamp, changes: &[BookUpdate]) {
        // A feed that sends changes is not one of images, whatever its venue
        // sent before: a Binance diff-depth recording's book messages are
        // changes and an image of its whole book every minute, which has no
        // edge past which a level is out of view.
        self.feed.images = false;
        self.expire(timestamp);
        for change in changes {
            let key = LevelKey::new(change.side, change.price);
            if self.feed.book_lead_ns > 0 {
                self.record_drop(timestamp, key, change.qty_after);
            }
            if !self.traded.is_empty() {
                self.traded.remove(&key);
                if self.traded.is_empty() {
                    self.earliest_traded_ts = None;
                }
            }
            if change.qty_after > QTY_EPSILON {
                self.quantities.insert(key, change.qty_after);
                match change.side {
                    Side::Buy => {
                        self.best_bid_bound = Some(
                            self.best_bid_bound
                                .map_or(change.price, |b| b.max(change.price)),
                        );
                    }
                    Side::Sell => {
                        self.best_ask_bound = Some(
                            self.best_ask_bound
                                .map_or(change.price, |a| a.min(change.price)),
                        );
                    }
                }
            } else {
                self.quantities.remove(&key);
            }
            if let Some(aggressed) = self.aggressed.get_mut(&key) {
                *aggressed = aggressed.min(change.qty_after);
                if *aggressed <= QTY_EPSILON {
                    self.aggressed.remove(&key);
                }
            }
        }
        let evidence = changes
            .iter()
            .filter(|change| {
                self.quantities
                    .contains_key(&LevelKey::new(change.side, change.price))
            })
            .map(|change| CrossingEvidence::RestingOrder {
                side: change.side,
                price: change.price,
            })
            .collect::<Vec<_>>();
        // A message whose own levels cross says both sides at once, and so
        // nothing about which is stale. The feed leaves it crossed too.
        if evidence_crosses_itself(&evidence) {
            self.debug_check_bounds();
            return;
        }
        for evidence in evidence {
            for side in [Side::Buy, Side::Sell] {
                let Some(prices) = evidence.crossed_prices(side) else {
                    continue;
                };
                let stale = self
                    .quantities
                    .range(LevelKey::range(side, prices))
                    .map(|(key, _)| *key)
                    .collect::<Vec<_>>();
                for key in stale {
                    self.quantities.remove(&key);
                    self.traded.remove(&key);
                    // The level is gone, so what our orders took from it is
                    // too, as it is when a change or an image empties one.
                    self.aggressed.remove(&key);
                }
                if self.traded.is_empty() {
                    self.earliest_traded_ts = None;
                }
            }
        }
        self.debug_check_bounds();
    }

    /// How much of a trade of `quantity` at `key` the book already showed,
    /// as a drop no trade has explained yet. Always zero on a venue whose
    /// trades lead its book.
    pub(super) fn take_shown_drop(
        &mut self,
        timestamp: Timestamp,
        key: LevelKey,
        quantity: f64,
    ) -> f64 {
        let Some((at, dropped)) = self.shown_drops.get_mut(&key) else {
            return 0.0;
        };
        if timestamp.saturating_sub(*at) > self.feed.book_lead_ns {
            self.shown_drops.remove(&key);
            return 0.0;
        }
        let shown = quantity.min(*dropped);
        *dropped -= shown;
        if *dropped <= QTY_EPSILON {
            self.shown_drops.remove(&key);
        }
        shown
    }

    /// A trade of `quantity` on `resting_side` at `price` that the book has
    /// not shown yet. It took the levels priced better than it and `quantity`
    /// of its own, which the next book message will show, so they are gone
    /// until then: a new order of ours joins behind what is left, and a
    /// post-only order is not rejected against liquidity already traded.
    pub(super) fn apply_trade(
        &mut self,
        timestamp: Timestamp,
        resting_side: Side,
        price: f64,
        quantity: f64,
    ) {
        self.expire(timestamp);
        if quantity <= QTY_EPSILON {
            return;
        }
        let mut inserted_traded = false;
        let may_have_better = match resting_side {
            Side::Buy => self.best_bid_bound.is_some_and(|b| b > price),
            Side::Sell => self.best_ask_bound.is_some_and(|a| a < price),
        };
        if may_have_better {
            let better = match resting_side {
                Side::Buy => (Bound::Excluded(price), Bound::Unbounded),
                Side::Sell => (Bound::Unbounded, Bound::Excluded(price)),
            };
            let mut found_better = false;
            for (&key, _) in self.quantities.range(LevelKey::range(resting_side, better)) {
                self.traded.insert(key, (timestamp, f64::INFINITY));
                inserted_traded = true;
                found_better = true;
            }
            if !found_better {
                match resting_side {
                    Side::Buy => self.best_bid_bound = Some(price),
                    Side::Sell => self.best_ask_bound = Some(price),
                }
            }
        }
        let key = LevelKey::new(resting_side, price);
        if self.quantities.contains_key(&key) {
            let traded = self.traded.entry(key).or_insert((timestamp, 0.0));
            *traded = (timestamp, traded.1 + quantity);
            inserted_traded = true;
        }
        if inserted_traded {
            self.earliest_traded_ts = Some(
                self.earliest_traded_ts
                    .map_or(timestamp, |t| t.min(timestamp)),
            );
        }
        self.debug_check_bounds();
    }

    /// The level's real quantity, zero for an empty level in view, or `None`
    /// for a price beyond the deepest level shown.
    pub(super) fn visible_quantity(&self, key: LevelKey) -> Option<f64> {
        if let Some(quantity) = self.level(key) {
            return Some(quantity);
        }
        let price = key.price();
        let (deepest_bid, deepest_ask) = if self.feed.images {
            (self.deepest_bid, self.deepest_ask)
        } else {
            (self.deepest(Side::Buy), self.deepest(Side::Sell))
        };
        let in_view = match key.side() {
            Side::Buy => deepest_bid.is_none_or(|deepest| price > deepest),
            Side::Sell => deepest_ask.is_none_or(|deepest| price < deepest),
        };
        in_view.then_some(0.0)
    }

    /// The level's quantity less what trades took from it since the book
    /// last showed it, or `None` where nothing is left.
    fn level(&self, key: LevelKey) -> Option<f64> {
        remaining(*self.quantities.get(&key)?, self.traded_at(key))
    }

    fn traded_at(&self, key: LevelKey) -> f64 {
        self.traded.get(&key).map_or(0.0, |(_, traded)| *traded)
    }

    /// The deepest price shown on `side`.
    fn deepest(&self, side: Side) -> Option<f64> {
        let mut levels = self
            .quantities
            .range(LevelKey::range(side, (Bound::Unbounded, Bound::Unbounded)))
            .map(|(key, _)| key.price());
        match side {
            Side::Buy => levels.next(),
            Side::Sell => levels.next_back(),
        }
    }

    /// The level at `key` now shows `quantity`. On a venue whose book can
    /// lead its trades, a drop below what it showed less the trades since may
    /// be a trade still to arrive.
    fn record_drop(&mut self, timestamp: Timestamp, key: LevelKey, quantity: f64) {
        let before = self.level(key).unwrap_or(0.0);
        record_drop_into(
            &mut self.shown_drops,
            &mut self.earliest_drop_ts,
            self.feed.book_lead_ns,
            timestamp,
            key,
            before,
            quantity,
        );
    }

    /// In debug builds, that the cached bounds still bound what they cache:
    /// `best_bid_bound` at or above every bid, `best_ask_bound` at or below
    /// every ask, and each earliest timestamp at or before every entry.
    fn debug_check_bounds(&self) {
        if !cfg!(debug_assertions) {
            return;
        }
        let best = |side| {
            let mut levels = self
                .quantities
                .range(LevelKey::range(side, (Bound::Unbounded, Bound::Unbounded)))
                .map(|(key, _)| key.price());
            match side {
                Side::Buy => levels.next_back(),
                Side::Sell => levels.next(),
            }
        };
        if let Some(bid) = best(Side::Buy) {
            debug_assert!(
                self.best_bid_bound.is_some_and(|bound| bound >= bid),
                "best_bid_bound {:?} below best bid {bid}",
                self.best_bid_bound
            );
        }
        if let Some(ask) = best(Side::Sell) {
            debug_assert!(
                self.best_ask_bound.is_some_and(|bound| bound <= ask),
                "best_ask_bound {:?} above best ask {ask}",
                self.best_ask_bound
            );
        }
        let earliest = |entries: &BTreeMap<LevelKey, (Timestamp, f64)>| {
            entries.values().map(|(at, _)| *at).min()
        };
        if let Some(oldest) = earliest(&self.traded) {
            debug_assert!(
                self.earliest_traded_ts.is_some_and(|at| at <= oldest),
                "earliest_traded_ts {:?} after oldest trade {oldest}",
                self.earliest_traded_ts
            );
        }
        if let Some(oldest) = earliest(&self.shown_drops) {
            debug_assert!(
                self.earliest_drop_ts.is_some_and(|at| at <= oldest),
                "earliest_drop_ts {:?} after oldest drop {oldest}",
                self.earliest_drop_ts
            );
        }
    }

    /// Trades a venue that sends changes has not shown within
    /// `TRADE_SHOWN_WITHIN_NS` were already in the book, so the levels stand
    /// as it shows them. Drops no trade explained within the venue's book
    /// lead were cancels.
    fn expire(&mut self, timestamp: Timestamp) {
        if !self.feed.images
            && self
                .earliest_traded_ts
                .is_some_and(|earliest| timestamp.saturating_sub(earliest) > TRADE_SHOWN_WITHIN_NS)
        {
            self.traded
                .retain(|_, (at, _)| timestamp.saturating_sub(*at) <= TRADE_SHOWN_WITHIN_NS);
            self.earliest_traded_ts = self.traded.values().map(|(at, _)| *at).min();
        }
        let book_lead_ns = self.feed.book_lead_ns;
        if self
            .earliest_drop_ts
            .is_some_and(|earliest| timestamp.saturating_sub(earliest) > book_lead_ns)
        {
            self.shown_drops
                .retain(|_, (at, _)| timestamp.saturating_sub(*at) <= book_lead_ns);
            self.earliest_drop_ts = self.shown_drops.values().map(|(at, _)| *at).min();
        }
    }

    /// The best level `taker_side` at `limit_price` crosses that still has
    /// quantity our orders have not taken, and that quantity.
    pub(super) fn next_crossed_level(
        &self,
        taker_side: Side,
        limit_price: f64,
    ) -> Option<(LevelKey, f64)> {
        self.crossed_levels(taker_side, limit_price)
            .map(|(key, quantity)| (key, quantity - self.aggressed_at(key)))
            .find(|(_, available)| *available > QTY_EPSILON)
    }

    /// The level crossing an order of ours resting on `side` at `price` that
    /// is nearest its price and still has quantity our orders have not
    /// taken, and that quantity.
    pub(super) fn nearest_level_crossing(&self, side: Side, price: f64) -> Option<(LevelKey, f64)> {
        self.crossed_levels(side, price)
            .map(|(key, quantity)| (key, quantity - self.aggressed_at(key)))
            .filter(|(_, available)| *available > QTY_EPSILON)
            .last()
    }

    /// Whether the venue's own best bid is at or above its best ask.
    pub(super) fn crosses_itself(&self) -> bool {
        let best_bid = self
            .quantities
            .range(LevelKey::range(
                Side::Buy,
                (Bound::Unbounded, Bound::Unbounded),
            ))
            .rev()
            .find(|(key, _)| self.level(**key).is_some());
        best_bid
            .is_some_and(|(key, _)| self.crossed_levels(Side::Buy, key.price()).next().is_some())
    }

    pub(super) fn crossed_liquidity(
        &self,
        taker_side: Side,
        limit_price: f64,
    ) -> Option<CrossedRealLiquidity> {
        let mut simulated_only = false;
        for (key, quantity) in self.crossed_levels(taker_side, limit_price) {
            if quantity - self.aggressed_at(key) > QTY_EPSILON {
                return Some(CrossedRealLiquidity::MarketData);
            }
            simulated_only |= quantity > QTY_EPSILON;
        }
        simulated_only.then_some(CrossedRealLiquidity::SimulatedOnly)
    }

    pub(super) fn aggress(&mut self, key: LevelKey, quantity: f64) {
        *self.aggressed.entry(key).or_default() += quantity;
    }

    fn aggressed_at(&self, key: LevelKey) -> f64 {
        self.aggressed.get(&key).copied().unwrap_or(0.0)
    }

    /// The resting levels `taker_side` at `limit_price` crosses, best first,
    /// with what trades have left of them.
    fn crossed_levels(
        &self,
        taker_side: Side,
        limit_price: f64,
    ) -> Box<dyn Iterator<Item = (LevelKey, f64)> + '_> {
        let levels = |side, prices| {
            self.quantities
                .range(LevelKey::range(side, prices))
                .filter_map(|(key, _)| self.level(*key).map(|quantity| (*key, quantity)))
        };
        match taker_side {
            Side::Buy => Box::new(levels(
                Side::Sell,
                (Bound::Unbounded, Bound::Included(limit_price)),
            )),
            Side::Sell => {
                Box::new(levels(Side::Buy, (Bound::Included(limit_price), Bound::Unbounded)).rev())
            }
        }
    }
}

/// Insert one side's levels; returns its deepest price.
fn insert_side(
    quantities: &mut BTreeMap<LevelKey, f64>,
    side: Side,
    levels: &[FeedBookLevel],
) -> Option<f64> {
    let mut deepest: Option<f64> = None;
    for level in levels {
        let quantity = level.quantity();
        if quantity > QTY_EPSILON {
            quantities.insert(LevelKey::new(side, level.price), quantity);
        }
        deepest = Some(match (side, deepest) {
            (_, None) => level.price,
            (Side::Buy, Some(deepest)) => deepest.min(level.price),
            (Side::Sell, Some(deepest)) => deepest.max(level.price),
        });
    }
    deepest
}

/// Whether an image whose sides reach `deepest_bid` and `deepest_ask` covers
/// `key`'s price. A side it showed empty covers every price on it.
fn image_reaches(key: LevelKey, deepest_bid: Option<f64>, deepest_ask: Option<f64>) -> bool {
    match key.side() {
        Side::Buy => deepest_bid.is_none_or(|deepest| key.price() >= deepest),
        Side::Sell => deepest_ask.is_none_or(|deepest| key.price() <= deepest),
    }
}

/// What is left of a level that held `quantity` once trades took `traded`,
/// or `None` where nothing is.
fn remaining(quantity: f64, traded: f64) -> Option<f64> {
    let left = quantity - traded;
    (left > QTY_EPSILON).then_some(left)
}

/// A level that held `before`, less the trades since, now shows `quantity`.
/// On a venue whose book can lead its trades, a drop below it may be a trade
/// still to arrive, so it is kept for `book_lead_ns`.
fn record_drop_into(
    shown_drops: &mut BTreeMap<LevelKey, (Timestamp, f64)>,
    earliest_drop_ts: &mut Option<Timestamp>,
    book_lead_ns: Timestamp,
    timestamp: Timestamp,
    key: LevelKey,
    before: f64,
    quantity: f64,
) {
    if before - quantity <= QTY_EPSILON {
        return;
    }
    let drop = shown_drops.entry(key).or_insert((timestamp, 0.0));
    if timestamp.saturating_sub(drop.0) > book_lead_ns {
        drop.1 = 0.0;
    }
    *drop = (timestamp, drop.1 + before - quantity);
    *earliest_drop_ts = Some(earliest_drop_ts.map_or(timestamp, |at| at.min(timestamp)));
}

fn covered_side_range(side: Side, deepest: Option<f64>) -> (Bound<LevelKey>, Bound<LevelKey>) {
    let prices = match (side, deepest) {
        (_, None) => (Bound::Unbounded, Bound::Unbounded),
        (Side::Buy, Some(deepest)) => (Bound::Included(deepest), Bound::Unbounded),
        (Side::Sell, Some(deepest)) => (Bound::Unbounded, Bound::Included(deepest)),
    };
    LevelKey::range(side, prices)
}

/// The levels `image_reaches` covers, as one range a side rather than a walk
/// of a book that can hold far more than an image shows. Every level, for a
/// snapshot that is the whole book rather than an image.
fn covered_keys(
    quantities: &BTreeMap<LevelKey, f64>,
    edges: Option<(Option<f64>, Option<f64>)>,
) -> Vec<LevelKey> {
    let Some((deepest_bid, deepest_ask)) = edges else {
        return quantities.keys().copied().collect();
    };
    quantities
        .range(covered_side_range(Side::Buy, deepest_bid))
        .chain(quantities.range(covered_side_range(Side::Sell, deepest_ask)))
        .map(|(key, _)| *key)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPONENT: f64 = 2.0;

    const IMAGES: LevelFeed = LevelFeed {
        images: true,
        book_lead_ns: 0,
        crossing_spares_canceling: false,
    };

    /// Images from a venue whose book can lead its trades, as Hyperliquid's
    /// does.
    const LEADING_IMAGES: LevelFeed = LevelFeed {
        images: true,
        book_lead_ns: 5 * NS_PER_MS,
        crossing_spares_canceling: false,
    };

    /// Changes from a venue whose trades lead its book, as Bybit's do.
    const CHANGES: LevelFeed = LevelFeed {
        images: false,
        book_lead_ns: 0,
        crossing_spares_canceling: false,
    };

    fn in_view(ahead: f64, level_quantity: f64) -> LevelQueuePosition {
        LevelQueuePosition::in_view(ahead, level_quantity)
    }

    #[test]
    fn cancel_share_ahead_is_sublinear_above_exponent_one() {
        assert!((cancel_share_ahead(0.1, 2.0) - 0.01).abs() < 1e-12);
        assert!((cancel_share_ahead(0.5, 2.0) - 0.25).abs() < 1e-12);
        assert!((cancel_share_ahead(0.9, 2.0) - 0.81).abs() < 1e-12);
        assert!((cancel_share_ahead(0.3, 1.0) - 0.3).abs() < 1e-12);
        assert_eq!(cancel_share_ahead(1.5, 2.0), 1.0);
    }

    /// Nothing has joined behind a new order, so every cancel was ahead of
    /// it, whatever the exponent says.
    #[test]
    fn a_cancel_with_nothing_behind_is_all_ahead() {
        let mut position = LevelQueuePosition::joining(Some(100.0));
        position.on_level(90.0, EXPONENT, 0, 0);
        assert_eq!(position, in_view(90.0, 90.0));
    }

    #[test]
    fn a_cancel_splits_by_the_share_ahead() {
        let mut position = LevelQueuePosition::joining(Some(100.0));
        position.on_level(150.0, EXPONENT, 0, 0);
        assert_eq!(position.ahead(), Some(100.0));
        // 100 of 150 ahead: (2/3)^2 = 4/9 of the 30 canceled was ahead.
        position.on_level(120.0, EXPONENT, 0, 0);
        let ahead = position.ahead().unwrap();
        assert!((ahead - (100.0 - 30.0 * 4.0 / 9.0)).abs() < 1e-9, "{ahead}");
    }

    /// A cancel larger than the quantity behind took the rest from ahead.
    #[test]
    fn a_cancel_larger_than_the_quantity_behind_takes_the_rest_from_ahead() {
        let mut position = in_view(100.0, 110.0);
        position.on_level(50.0, EXPONENT, 0, 0);
        assert_eq!(position, in_view(50.0, 50.0));
    }

    /// The image after a trade shows the trade too; only the rest is a cancel.
    #[test]
    fn a_trade_is_not_counted_again_as_a_cancel() {
        let mut position = in_view(40.0, 100.0);
        assert_eq!(position.on_trade(10.0), 0.0);
        assert_eq!(position, in_view(30.0, 90.0));
        position.on_level(90.0, EXPONENT, 0, 0);
        assert_eq!(position, in_view(30.0, 90.0));
    }

    /// A market maker requoting between two prices: its first exit was from
    /// ahead of ours, but it comes back behind us, so each later exit of the
    /// same size leaves the queue ahead as it was. The level's change nets
    /// other orders too, so the size need only come within 1%.
    #[test]
    fn an_order_that_joined_behind_us_leaves_from_behind() {
        let mut position = LevelQueuePosition::joining(Some(360_000.0));
        position.on_level(114_000.0, EXPONENT, 0, 0);
        assert_eq!(position.ahead(), Some(114_000.0));
        for _ in 0..4 {
            position.on_level(359_800.0, EXPONENT, 0, 0);
            position.on_level(114_100.0, EXPONENT, 0, 0);
            assert_eq!(position.ahead(), Some(114_000.0));
        }
        // A drop no join behind us explains still splits by the share ahead.
        position.on_level(359_800.0, EXPONENT, 0, 0);
        position.on_level(300_000.0, EXPONENT, 0, 0);
        let ahead = position.ahead().unwrap();
        assert!(ahead < 114_000.0 && ahead > 100_000.0, "{ahead}");
    }

    /// Joins are forgotten once the level holds less behind us than they
    /// add up to: they cannot all still be there.
    #[test]
    fn joins_behind_fit_in_the_quantity_behind() {
        let mut position = LevelQueuePosition::joining(Some(100.0));
        position.on_level(150.0, EXPONENT, 0, 0);
        position.on_level(180.0, EXPONENT, 0, 0);
        // 80 behind, of joins of 50 and 30; then everything behind leaves.
        position.on_level(100.0, 1e9, 0, 0);
        assert_eq!(position.ahead(), Some(100.0));
        // No join behind is left to take a drop of 30, so it is from ahead.
        position.on_level(70.0, EXPONENT, 0, 0);
        assert_eq!(position.ahead(), Some(70.0));
    }

    #[test]
    fn a_trade_past_the_quantity_ahead_reaches_the_order() {
        let mut position = in_view(3.0, 10.0);
        assert_eq!(position.on_trade(5.0), 2.0);
        assert_eq!(position, in_view(0.0, 5.0));
    }

    /// `level - (level - ahead)` rounds above `ahead` here; the bounds on the
    /// share canceled ahead must still hold.
    #[test]
    fn an_emptied_level_survives_rounding_in_the_quantity_behind() {
        let mut position = in_view(7e-5, 0.0020300000000000006);
        position.on_level(0.0, EXPONENT, 0, 0);
        assert_eq!(position, in_view(0.0, 0.0));
    }

    #[test]
    fn an_order_out_of_view_joins_the_back_once_its_level_is_shown() {
        let mut position = LevelQueuePosition::joining(None);
        assert_eq!(position.on_trade(5.0), 0.0);
        position.on_level(20.0, EXPONENT, 0, 0);
        assert_eq!(position, in_view(20.0, 20.0));
    }

    fn image(bids: &[(f64, f64)], asks: &[(f64, f64)]) -> BookSnapshot {
        let levels = |levels: &[(f64, f64)]| {
            levels
                .iter()
                .map(|(price, quantity)| FeedBookLevel::aggregate(*price, *quantity))
                .collect::<Vec<_>>()
        };
        BookSnapshot::new(0, "HELLOTRADE.BTCUSDCP", levels(bids), levels(asks))
    }

    #[test]
    fn a_price_past_the_deepest_level_is_out_of_view() {
        let mut book = LevelBook::new(IMAGES);
        book.apply_image(&image(&[(100.0, 1.0), (98.0, 2.0)], &[(101.0, 3.0)]));
        let bid = |price| book.visible_quantity(LevelKey::new(Side::Buy, price));
        let ask = |price| book.visible_quantity(LevelKey::new(Side::Sell, price));
        assert_eq!(bid(100.0), Some(1.0));
        assert_eq!(bid(99.0), Some(0.0));
        assert_eq!(bid(100.5), Some(0.0));
        assert_eq!(bid(97.0), None);
        assert_eq!(ask(101.0), Some(3.0));
        assert_eq!(ask(102.0), None);
    }

    #[test]
    fn aggressed_quantity_stays_taken_until_the_level_shrinks_below_it() {
        let mut book = LevelBook::new(IMAGES);
        book.apply_image(&image(&[], &[(101.0, 3.0), (102.0, 5.0)]));
        book.aggress(LevelKey::new(Side::Sell, 101.0), 3.0);
        assert_eq!(
            book.next_crossed_level(Side::Buy, 102.0),
            Some((LevelKey::new(Side::Sell, 102.0), 5.0))
        );
        assert_eq!(
            book.crossed_liquidity(Side::Buy, 101.0),
            Some(CrossedRealLiquidity::SimulatedOnly)
        );
        // The venue's level shrank to 1: only that much of ours is left to
        // take off it, and none of it is available.
        book.apply_image(&image(&[], &[(101.0, 1.0)]));
        assert_eq!(book.next_crossed_level(Side::Buy, 101.0), None);
        // It grew back: the new quantity is real.
        book.apply_image(&image(&[], &[(101.0, 4.0)]));
        assert_eq!(
            book.next_crossed_level(Side::Buy, 101.0),
            Some((LevelKey::new(Side::Sell, 101.0), 3.0))
        );
    }

    #[test]
    fn a_trade_takes_the_levels_it_printed_through_until_the_next_image() {
        let mut book = LevelBook::new(IMAGES);
        book.apply_image(&image(
            &[(99.0, 1.0)],
            &[(101.0, 0.5), (102.0, 2.0), (103.0, 4.0)],
        ));
        book.apply_trade(0, Side::Sell, 102.0, 0.5);
        let ask = |book: &LevelBook, price| book.visible_quantity(LevelKey::new(Side::Sell, price));
        assert_eq!(ask(&book, 101.0), Some(0.0));
        assert_eq!(ask(&book, 102.0), Some(1.5));
        assert_eq!(ask(&book, 103.0), Some(4.0));
        assert_eq!(book.crossed_liquidity(Side::Buy, 101.5), None);
        book.apply_trade(0, Side::Sell, 102.0, 1.5);
        assert_eq!(ask(&book, 102.0), Some(0.0));
        book.apply_image(&image(&[(99.0, 1.0)], &[(101.0, 0.5)]));
        assert_eq!(ask(&book, 101.0), Some(0.5));
    }

    /// An image reaches only so deep, so a level it no longer covers did not
    /// empty: it is out of view, and holds what it last showed less the
    /// trades since. One the image still covers and leaves out did empty.
    #[test]
    fn a_level_past_the_edge_of_an_image_keeps_what_it_held() {
        let mut book = LevelBook::new(IMAGES);
        book.apply_image(&image(
            &[(99.0, 1.0), (98.0, 2.0)],
            &[(101.0, 3.0), (102.0, 4.0)],
        ));
        book.apply_trade(0, Side::Sell, 102.0, 1.0);
        // The touch moves up, taking 98 and 101 past the image's edges.
        book.apply_image(&image(&[(100.0, 5.0), (99.0, 1.0)], &[(102.0, 3.0)]));
        let bid = |book: &LevelBook, price| book.visible_quantity(LevelKey::new(Side::Buy, price));
        let ask = |book: &LevelBook, price| book.visible_quantity(LevelKey::new(Side::Sell, price));
        assert_eq!(bid(&book, 98.0), Some(2.0), "past the edge, so still 2");
        assert_eq!(ask(&book, 102.0), Some(3.0), "covered, so the image wins");
        // 103 was never shown, so it stays out of view rather than empty.
        assert_eq!(ask(&book, 103.0), None);
        // The level comes back into view empty: the image covers it now.
        book.apply_image(&image(&[(99.0, 1.0), (97.0, 6.0)], &[(102.0, 3.0)]));
        assert_eq!(bid(&book, 98.0), Some(0.0));
    }

    /// Nor is a level past the edge a drop on a venue whose book leads its
    /// trades. Counted as one, a trade there would read as already shown and
    /// move neither the levels it printed through nor an order of ours.
    #[test]
    fn a_level_past_the_edge_of_an_image_is_not_a_drop() {
        let mut book = LevelBook::new(LEADING_IMAGES);
        let bids = |bids: &[(f64, f64)]| {
            BookSnapshot::new(
                NS_PER_MS,
                "HYPERLIQUID.BTCUSDCP",
                bids.iter()
                    .map(|(price, quantity)| FeedBookLevel::aggregate(*price, *quantity))
                    .collect::<Vec<_>>(),
                vec![FeedBookLevel::aggregate(105.0, 1.0)],
            )
        };
        book.apply_image(&bids(&[(100.0, 5.0), (99.0, 7.0)]));
        // The touch moves up, so 99 leaves the image untouched.
        book.apply_image(&bids(&[(101.0, 3.0), (100.0, 5.0)]));
        let key = LevelKey::new(Side::Buy, 99.0);
        assert_eq!(book.take_shown_drop(NS_PER_MS, key, 7.0), 0.0);
    }

    /// What a trade took from a level stays taken while the level is out of
    /// view: an image that no longer reaches it has not shown it refilled.
    #[test]
    fn a_trade_through_a_level_holds_past_the_edge_of_a_later_image() {
        let mut book = LevelBook::new(IMAGES);
        book.apply_image(&image(&[], &[(101.0, 3.0), (102.0, 4.0), (103.0, 5.0)]));
        book.apply_trade(0, Side::Sell, 102.0, 4.0);
        book.apply_image(&image(&[], &[(100.0, 1.0)]));
        let ask = |price| book.visible_quantity(LevelKey::new(Side::Sell, price));
        assert_eq!(ask(101.0), None, "printed through, and out of view");
        assert_eq!(ask(102.0), None, "traded out, and out of view");
        assert_eq!(ask(103.0), Some(5.0), "untouched past the edge");
    }

    /// A level in both the last image and the new one dropped once, however
    /// many of them hold it. Counted twice, a trade of 10 would read as all
    /// drop, and the 4 of it the book has not shown would move nothing.
    #[test]
    fn a_drop_between_two_images_is_counted_once() {
        let mut book = LevelBook::new(LEADING_IMAGES);
        let bid_image = |timestamp, quantity| {
            BookSnapshot::new(
                timestamp,
                "HYPERLIQUID.BTCUSDCP",
                vec![FeedBookLevel::aggregate(100.0, quantity)],
                vec![FeedBookLevel::aggregate(101.0, 1.0)],
            )
        };
        book.apply_image(&bid_image(0, 12.0));
        book.apply_image(&bid_image(NS_PER_MS, 6.0));
        let key = LevelKey::new(Side::Buy, 100.0);
        assert_eq!(book.take_shown_drop(NS_PER_MS, key, 10.0), 6.0);
    }

    /// A level a crossing change proves stale takes what our orders took
    /// from it with it, as a level a change empties does.
    #[test]
    fn a_stale_level_takes_the_quantity_our_orders_aggressed() {
        let change = |side, price, quantity| BookUpdate::new(0, side, price, 0.0, quantity);
        let mut book = LevelBook::new(CHANGES);
        book.apply_changes(0, &[change(Side::Sell, 101.0, 2.0)]);
        book.aggress(LevelKey::new(Side::Sell, 101.0), 0.5);
        assert_eq!(
            book.next_crossed_level(Side::Buy, 101.0),
            Some((LevelKey::new(Side::Sell, 101.0), 1.5))
        );
        // A bid resting above the ask proves the ask is gone.
        book.apply_changes(NS_PER_MS, &[change(Side::Buy, 101.5, 1.0)]);
        assert_eq!(book.next_crossed_level(Side::Buy, 101.0), None);
        // It comes back: the new quantity is real, none of it ours.
        book.apply_changes(2 * NS_PER_MS, &[change(Side::Sell, 101.0, 2.0)]);
        assert_eq!(
            book.next_crossed_level(Side::Buy, 101.0),
            Some((LevelKey::new(Side::Sell, 101.0), 2.0))
        );
    }

    /// A Binance diff-depth recording sends changes and a whole-book image
    /// each minute. Once a change has come, a trade no change showed within
    /// `TRADE_SHOWN_WITHIN_NS` was already in the book, and an image is the
    /// whole book: a level it leaves out is empty, not past its edge.
    #[test]
    fn an_image_feed_that_sends_changes_reads_as_changes() {
        let change = |side, price, quantity| BookUpdate::new(0, side, price, 0.0, quantity);
        let mut book = LevelBook::new(IMAGES);
        book.apply_image(&image(&[], &[(101.0, 3.0), (102.0, 4.0), (103.0, 5.0)]));
        book.apply_changes(0, &[change(Side::Sell, 101.0, 2.0)]);
        assert!(!book.feed().images);
        book.apply_trade(NS_PER_MS, Side::Sell, 102.0, 1.0);
        let ask = |book: &LevelBook, price| book.visible_quantity(LevelKey::new(Side::Sell, price));
        assert_eq!(ask(&book, 102.0), Some(3.0));
        book.apply_changes(
            NS_PER_MS + TRADE_SHOWN_WITHIN_NS + 1,
            &[change(Side::Buy, 100.0, 1.0)],
        );
        assert_eq!(ask(&book, 102.0), Some(4.0), "no change showed the trade");
        book.apply_image(&image(&[(100.0, 1.0)], &[(101.0, 2.0)]));
        assert_eq!(ask(&book, 102.0), None);
        assert_eq!(ask(&book, 103.0), None, "left out of a whole-book image");
    }

    #[test]
    fn a_seller_crosses_the_highest_bid_first() {
        let mut book = LevelBook::new(IMAGES);
        book.apply_image(&image(&[(100.0, 1.0), (99.0, 2.0)], &[]));
        assert_eq!(
            book.next_crossed_level(Side::Sell, 99.0),
            Some((LevelKey::new(Side::Buy, 100.0), 1.0))
        );
        assert_eq!(book.crossed_liquidity(Side::Sell, 100.5), None);
    }
}
