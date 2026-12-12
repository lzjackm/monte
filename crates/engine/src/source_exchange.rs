use monte_core::InstrumentId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceExchange {
    AftermathPerps,
    /// ATLAS: absolute level changes from its `order_book` stream after a
    /// snapshot on subscribe, and trades.
    Atlas,
    Binance,
    Bitget,
    Bybit,
    Cdc,
    Coinbase,
    Extended,
    Gate,
    Hyperliquid,
    Kraken,
    Kucoin,
    Kuru,
    /// Kuru's second-generation spot protocol (AccountCore custody, packed
    /// book and trade events). Separate from [`Self::Kuru`]: different
    /// contracts, events, and archive.
    Kuru2,
    Lighter,
    Okx,
    Perpl,
    Polymarket,
    Crystal,
    HelloTrade,
    Travix,
    /// Uniswap v3 pools, drawn as a book of one-tick levels.
    Univ3,
    /// Uniswap v4 pools, drawn as a book of one-tick levels.
    Univ4,
    Upbit,
    /// Databento order-by-order subscriptions (`XNAS.DBMBO.*`, `ARCX.DBMBO.*`,
    /// `BATS.DBMBO.*`, `XNYS.DBMBO.*`, `EDGX.DBMBO.*`), carrying the exchange
    /// venue prefix.
    DatabentoMbo(String),
    Other(String),
}

fn is_databento_mbo_instrument(venue: &str, rest: &str) -> bool {
    matches!(venue, "XNAS" | "ARCX" | "BATS" | "XNYS" | "EDGX")
        && rest
            .split_once('.')
            .is_some_and(|(ns, sym)| ns == "DBMBO" && !sym.is_empty())
}

impl SourceExchange {
    /// Whether `instrument` names an order-by-order venue, read off its venue
    /// prefix without allocating; the same answer as
    /// `SourceExchange::from_instrument(instrument).is_order_by_order()`.
    pub fn instrument_is_order_by_order(instrument: &InstrumentId) -> bool {
        match instrument.as_str().split_once('.') {
            Some(("AFPERPS" | "KURU1" | "KURU2" | "PERPL" | "CRYSTAL", _)) => true,
            Some((venue, rest)) if is_databento_mbo_instrument(venue, rest) => true,
            _ => false,
        }
    }

    pub fn from_instrument(instrument: &InstrumentId) -> Self {
        match instrument.as_str().split_once('.') {
            Some(("AFPERPS", _)) => Self::AftermathPerps,
            Some(("ATLAS", _)) => Self::Atlas,
            Some(("BINANCE", _)) => Self::Binance,
            Some(("BITGET", _)) => Self::Bitget,
            Some(("BYBIT", _)) => Self::Bybit,
            Some(("CDC", _)) => Self::Cdc,
            Some(("COINBASE", _)) => Self::Coinbase,
            Some(("EXTENDED", _)) => Self::Extended,
            Some(("GATE", _)) => Self::Gate,
            Some(("HYPERLIQUID", _)) => Self::Hyperliquid,
            Some(("KRAKEN", _)) => Self::Kraken,
            Some(("KUCOIN", _)) => Self::Kucoin,
            Some(("KURU1", _)) => Self::Kuru,
            Some(("KURU2", _)) => Self::Kuru2,
            Some(("LIGHTER", _)) => Self::Lighter,
            Some(("OKX", _)) => Self::Okx,
            Some(("PERPL", _)) => Self::Perpl,
            Some(("POLYMARKET", _)) => Self::Polymarket,
            Some(("CRYSTAL", _)) => Self::Crystal,
            Some(("HELLOTRADE", _)) => Self::HelloTrade,
            Some(("TRAVIX", _)) => Self::Travix,
            Some(("UNIV3", _)) => Self::Univ3,
            Some(("UNIV4", _)) => Self::Univ4,
            Some(("UPBIT", _)) => Self::Upbit,
            Some((venue, rest)) if is_databento_mbo_instrument(venue, rest) => {
                Self::DatabentoMbo(venue.to_owned())
            }
            Some((other, _)) => Self::Other(other.to_owned()),
            None => Self::Other(String::new()),
        }
    }

    /// Whether this venue's events are chain events. Those are timestamped by
    /// the block or checkpoint that contains them; everywhere else the honest
    /// clock is when the feed was received, which is what a live strategy
    /// actually had.
    pub fn is_onchain(&self) -> bool {
        match self {
            Self::AftermathPerps
            | Self::Kuru
            | Self::Kuru2
            | Self::Perpl
            | Self::Crystal
            | Self::Univ3
            | Self::Univ4 => true,
            Self::Atlas
            | Self::Binance
            | Self::Bitget
            | Self::Bybit
            | Self::Cdc
            | Self::Coinbase
            | Self::Extended
            | Self::Gate
            | Self::Hyperliquid
            | Self::Kraken
            | Self::Kucoin
            | Self::Lighter
            | Self::Okx
            | Self::Polymarket
            | Self::HelloTrade
            | Self::Travix
            | Self::Upbit
            | Self::DatabentoMbo(_)
            | Self::Other(_) => false,
        }
    }

    /// Whether this venue's book is keyed by order. Only such a book can say
    /// which orders a trade or a newly resting order proves stale; see
    /// `Feed::remove_stale_orders`, and only such a book has the ids the
    /// simulator queues an order of ours behind.
    pub fn is_order_by_order(&self) -> bool {
        match self {
            Self::AftermathPerps
            | Self::Kuru
            | Self::Kuru2
            | Self::Perpl
            | Self::Crystal
            | Self::DatabentoMbo(_) => true,
            Self::Atlas
            | Self::Binance
            | Self::Bitget
            | Self::Bybit
            | Self::Cdc
            | Self::Coinbase
            | Self::Extended
            | Self::Gate
            | Self::Hyperliquid
            | Self::Kraken
            | Self::Kucoin
            | Self::Lighter
            | Self::Okx
            | Self::Polymarket
            | Self::HelloTrade
            | Self::Travix
            | Self::Univ3
            | Self::Univ4
            | Self::Upbit
            | Self::Other(_) => false,
        }
    }

    /// Whether this venue streams absolute level quantities for a book deep
    /// enough that a feed of it is worth capping, rather than the shallow
    /// image Hyperliquid sends on every message. A Coinbase ETH-USD book runs
    /// to about 19,500 levels, and a Binance BTCUSDT perp book from the
    /// diff-depth recorder to thousands, and a UNIV3 or UNIV4 pool's drawn
    /// book to 501 levels a side. See `max_book_depth_bps` in
    /// `docs/concepts/strategies/README.md`.
    ///
    /// A Binance recording from the 20-level partial stream takes the cap too,
    /// but `MIN_RETAINED_LEVELS` never cuts it, so it does nothing there.
    pub fn caps_book_depth(&self) -> bool {
        match self {
            Self::Atlas
            | Self::Binance
            | Self::Bitget
            | Self::Bybit
            | Self::Cdc
            | Self::Coinbase
            | Self::Extended
            | Self::Gate
            | Self::Kraken
            | Self::Kucoin
            | Self::Lighter
            | Self::Okx
            | Self::Travix
            | Self::Univ3
            | Self::Univ4 => true,
            Self::AftermathPerps
            | Self::Hyperliquid
            | Self::Kuru
            | Self::Kuru2
            | Self::Perpl
            | Self::Polymarket
            | Self::Crystal
            | Self::HelloTrade
            | Self::Upbit
            | Self::DatabentoMbo(_)
            | Self::Other(_) => false,
        }
    }

    /// Whether a feed of this venue has a whole book coming without asking,
    /// so it waits for that rather than seeding from `LEVEL_UPDATES_TO_SEED`
    /// level updates, which would price against only the levels that moved
    /// since the consumer connected. A venue that snapshots on subscribe
    /// alone (Coinbase, Lighter, OKX) has nothing to wait for, so its level
    /// updates still seed. So do Bybit's: its recorder has archived and
    /// published an image of its merged book every minute since 2026-10-29,
    /// but a replay of an older recording would wait for one that never
    /// comes.
    ///
    /// This asks what the feed can count on arriving, not who sends it or how
    /// it is tagged: Hyperliquid, HelloTrade, and Upbit send a whole book as
    /// every book message, Binance's diff-depth recorder, Bitget's recorder,
    /// CDC's book recorder, Extended's recorder (1-minute merged-book snapshots),
    /// Gate's OBU recorder, KuCoin's OBU recorder, the Kraken recorder,
    /// Polymarket's recorder, and the Travix recorder archive an image of their
    /// own book every minute and publish it as a venue snapshot (Bitget's,
    /// CDC's, Extended's, Gate's, KuCoin's, Kraken's, Polymarket's, and
    /// Travix's from their first recording), and the order-keyed recorders and
    /// the UNIV3 and UNIV4 recorders publish one a minute as a recorder
    /// snapshot (`MarketDataUpdate::is_recorder_book_snapshot`). All three
    /// wait. See `Feed::is_valid` and `docs/architecture/feed-validity.md`.
    ///
    /// Only Binance, Bitget, CDC, Extended, Gate, KuCoin, Kraken, Polymarket,
    /// and Travix are held back by this. Every other venue answering true
    /// publishes no level update for the seeding count to reach: the three
    /// above send whole books alone, and an order-keyed venue's updates go
    /// through `Feed::apply_order_book_update`, which never counted. Non-MBO
    /// Databento subscriptions send a whole book as every message, so `Other`
    /// leaves them where they already were; Databento MBO (`XNAS.DBMBO.*`,
    /// `ARCX.DBMBO.*`, `BATS.DBMBO.*`, `XNYS.DBMBO.*`, `EDGX.DBMBO.*`) maps
    /// to `DatabentoMbo` and waits for a snapshot like every other order-keyed
    /// venue.
    pub fn feed_waits_for_a_snapshot(&self) -> bool {
        match self {
            Self::AftermathPerps
            | Self::Binance
            | Self::Bitget
            | Self::Cdc
            | Self::Extended
            | Self::Gate
            | Self::Hyperliquid
            | Self::HelloTrade
            | Self::Kraken
            | Self::Kucoin
            | Self::Kuru
            | Self::Kuru2
            | Self::Perpl
            | Self::Polymarket
            | Self::Crystal
            | Self::Travix
            | Self::Univ3
            | Self::Univ4
            | Self::Upbit
            | Self::DatabentoMbo(_) => true,
            // ATLAS, like Lighter, snapshots only on subscribe.
            Self::Atlas | Self::Bybit | Self::Coinbase | Self::Lighter | Self::Okx => false,
            // An unknown venue keeps the seeding it had before it was named.
            Self::Other(_) => false,
        }
    }

    /// Whether this venue's public trades lead the book update that takes the
    /// liquidity they traded, so a feed applies the trade to its own book
    /// rather than waiting. Measured per venue over recorded data, not a
    /// venue guarantee: see `docs/analysis/leading-trades.md`.
    /// An order-by-order venue needs none of it, since its order events
    /// already carry the book change.
    pub fn trades_lead_the_book(&self) -> bool {
        match self {
            Self::Binance
            | Self::Bitget
            | Self::Bybit
            | Self::Cdc
            | Self::HelloTrade
            | Self::Kraken
            | Self::Lighter
            | Self::Okx => true,
            // Not measured yet for ATLAS.
            Self::AftermathPerps
            | Self::Atlas
            | Self::Coinbase
            | Self::Extended
            | Self::Gate
            | Self::Hyperliquid
            | Self::Kucoin
            | Self::Kuru
            | Self::Kuru2
            | Self::Perpl
            | Self::Polymarket
            | Self::Crystal
            | Self::Travix
            | Self::Univ3
            | Self::Univ4
            | Self::Upbit
            | Self::DatabentoMbo(_)
            | Self::Other(_) => false,
        }
    }
}
