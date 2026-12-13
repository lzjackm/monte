//! The market data a simulator on venue time matches, restamped onto venue
//! time. See "Venue Time" in
//! `docs/concepts/execution-and-simulator-semantics.md`.

use monte_core::{InstrumentId, Timestamp, is_perp_symbol};
use monte_engine::{MarketDataPacket, MarketDataUpdate, SourceExchange};
use std::collections::BTreeMap;

/// Whether a simulator on `instrument` can match on venue time
/// (`SimulatorClock::Venue`): only where it is useful. Venue time adds to
/// receive time only where the delay from the venue to the recorder varies;
/// a steady delay is a latency receive time already models. Hyperliquid,
/// Binance perps, Bitget, Bybit, and OKX stamp their book and trades on one clock, and
/// their recent recordings show a steady delay that grows in bursts.
///
/// Not the others:
/// - **ATLAS:** stamps frames with its own time, not yet checked against
///   multi-hour recordings.
/// - **Binance spot:** its 20-level partial book carries no venue time.
/// - **CDC:** deferred until multi-hour recordings characterize clock stability.
/// - **Coinbase:** its book's venue time is a steady delay before receipt,
///   and its trades' match times come before the book messages that show
///   them, which an instrument's venue time never steps back to. It would
///   match as on receive time.
/// - **Extended:** deferred until multi-hour recordings characterize clock
///   stability across its 100 ms full-book, 10 ms BBO, and trade streams.
/// - **Gate:** its OBU book's venue time stays at a steady ~47 ms delay while
///   trades lag in bursts with earlier match times, so monotonic clamping
///   pushes late trades forward to the book message before them, matching as
///   on receive time.
/// - **Kraken:** its recordings' delay runs negative and drifts by tens of
///   milliseconds within an hour, so its venue time disagrees with our clock.
/// - **KuCoin:** ~9.9% of futures trades arrive after an OBU book message
///   carrying a newer matching-engine timestamp (`d.M`), so monotonic clamping
///   pushes late trades forward to the book message before them, matching as
///   on receive time (and KuCoin is not yet a simulation venue).
/// - **Lighter:** some trades' venue time is seconds before they arrive, not
///   when they matched.
/// - **Polymarket:** book updates (`price_change` and post-trade `book`) lead
///   `last_trade_price` whose `timestamp` reflects its later publish time (~24 ms
///   after match), so receive time is the common clock.
/// - **On chain and HelloTrade:** replay carries no venue time.
/// - **Pyth Pro:** a price feed, not a venue to trade on; its venue time is
///   when publishers last moved the price, which lags its tick time by the
///   whole carry-forward while a market is closed.
/// - **Travix:** `v1_orderbook` snapshots and deltas carry no venue timestamp
///   (only `v1_trades` carries a `timestamp`), so receive time is the only
///   common clock across book and trades.
///
/// See "Venue Time" in `docs/concepts/execution-and-simulator-semantics.md`.
pub fn supports_venue_time(instrument: &InstrumentId) -> bool {
    match SourceExchange::from_instrument(instrument) {
        SourceExchange::Hyperliquid
        | SourceExchange::Bitget
        | SourceExchange::Bybit
        | SourceExchange::Okx => true,
        SourceExchange::Binance => instrument
            .as_str()
            .split_once('.')
            .is_some_and(|(_, symbol)| is_perp_symbol(symbol)),
        // ATLAS stamps frames with its own time, not yet checked against
        // recorded fills.
        SourceExchange::AftermathPerps
        | SourceExchange::Atlas
        | SourceExchange::Cdc
        | SourceExchange::Coinbase
        | SourceExchange::Extended
        | SourceExchange::Gate
        | SourceExchange::Kraken
        | SourceExchange::Kucoin
        | SourceExchange::Lighter
        | SourceExchange::Kuru
        | SourceExchange::Kuru2
        | SourceExchange::Perpl
        | SourceExchange::Polymarket
        | SourceExchange::Crystal
        | SourceExchange::Univ3
        | SourceExchange::Univ4
        | SourceExchange::HelloTrade
        | SourceExchange::Travix
        | SourceExchange::Upbit
        | SourceExchange::DatabentoMbo(_)
        | SourceExchange::Other(_) => false,
    }
}

/// The updates of `packets` (replay's packets, on receive time and in replay
/// order) for each instrument `on_venue_time` accepts, each restamped onto
/// venue time as its own packet, in venue-time order.
///
/// - **An instrument keeps its replay order.** Each update is stamped no
///   earlier than the one before it on its instrument, so a venue clock that
///   steps back, or a trade stamped before the book message that showed it,
///   never reorders the instrument's stream. The level queue model was
///   measured on that order.
/// - **An update with no venue time takes the one before it,** as a
///   recorder's minute image shows the book as of the update before it.
///   Updates before an instrument's first venue time take that first one,
///   or their receive time if it is earlier. An instrument with no venue
///   time at all stays on receive time.
pub fn venue_time_packets(
    packets: &[MarketDataPacket],
    on_venue_time: impl Fn(&InstrumentId) -> bool,
) -> Vec<MarketDataPacket> {
    let mut by_instrument: BTreeMap<&InstrumentId, Vec<(usize, &MarketDataUpdate)>> =
        BTreeMap::new();
    let mut order = 0;
    for update in packets.iter().flat_map(MarketDataPacket::updates) {
        if on_venue_time(update.instrument()) {
            by_instrument
                .entry(update.instrument())
                .or_default()
                .push((order, update));
            order += 1;
        }
    }

    let mut stamped = Vec::with_capacity(order);
    for updates in by_instrument.into_values() {
        let first_venue_ns = updates
            .iter()
            .find_map(|(_, update)| update.header.venue_timestamp_ns);
        let mut floor: Option<Timestamp> = None;
        for (order, update) in updates {
            let venue_ns = match (update.header.venue_timestamp_ns, floor, first_venue_ns) {
                (Some(venue_ns), _, _) => venue_ns,
                (None, _, None) => update.timestamp(),
                (None, Some(floor), Some(_)) => floor,
                (None, None, Some(first)) => first.min(update.timestamp()),
            };
            let venue_ns = floor.map_or(venue_ns, |floor| venue_ns.max(floor));
            floor = Some(venue_ns);
            let mut update = update.clone();
            update.set_timestamp(venue_ns);
            stamped.push((venue_ns, order, update));
        }
    }
    stamped.sort_unstable_by_key(|(venue_ns, order, _)| (*venue_ns, *order));
    stamped
        .into_iter()
        .map(|(_, _, update)| MarketDataPacket::single(update))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_core::Side;
    use monte_engine::BookSnapshot;
    use monte_feed::{FeedBookLevel, TradeUpdate};

    #[test]
    fn venue_time_is_supported_only_where_it_is_useful() {
        let supported = |instrument: &str| supports_venue_time(&InstrumentId::from(instrument));
        for instrument in [
            "HYPERLIQUID.BTCUSDCP",
            "BINANCE.BTCUSDTP",
            "BITGET.BTCUSDTP",
            "BITGET.BTCUSDT",
            "BYBIT.BTCUSDTP",
            "BYBIT.BTCUSDT",
            "OKX.BTCUSDTP",
            "OKX.BTCUSDT",
        ] {
            assert!(supported(instrument), "{instrument}");
        }
        for instrument in [
            "BINANCE.BTCUSDT",
            // Spot, though its symbol ends in `P`.
            "BINANCE.BTCGBP",
            "CDC.BTCUSD",
            "CDC.BTCUSDP",
            "COINBASE.BTCUSD",
            "EXTENDED.BTCUSDCP",
            "EXTENDED.BTCUSDC",
            "GATE.BTCUSDT",
            "GATE.BTCUSDTP",
            "KRAKEN.BTCUSD",
            "LIGHTER.BTCUSDCP",
            "TRAVIX.BTCUSDCP",
            "HELLOTRADE.BTCUSDCP",
            "AFPERPS.BTCUSDCP",
            "PERPL.MONAUSDP",
            "POLYMARKET.FED-JAN-2027_YES_01234567",
            "KURU2.MONUSDC",
            "CRYSTAL.MONUSDC",
            "UNIV4.ETHUSDC",
        ] {
            assert!(!supported(instrument), "{instrument}");
        }
    }

    const A: &str = "BYBIT.BTCUSDTP";
    const B: &str = "OKX.BTCUSDTP";

    fn trade(
        instrument: &str,
        received_ns: Timestamp,
        venue_ns: Option<Timestamp>,
    ) -> MarketDataUpdate {
        let mut update = MarketDataUpdate::trade_update(
            instrument,
            TradeUpdate::new(received_ns, Side::Buy, 100.0, received_ns as f64),
        );
        update.header.venue_timestamp_ns = venue_ns;
        update
    }

    fn image(instrument: &str, received_ns: Timestamp) -> MarketDataUpdate {
        MarketDataUpdate::book_snapshot(BookSnapshot::new(
            received_ns,
            InstrumentId::from(instrument),
            Vec::<FeedBookLevel>::new(),
            Vec::<FeedBookLevel>::new(),
        ))
    }

    /// Each restamped update as (instrument, venue time, receive time), the
    /// receive time read back from the trade's quantity.
    fn stamps(packets: &[MarketDataPacket]) -> Vec<(String, Timestamp, Option<Timestamp>)> {
        packets
            .iter()
            .map(|packet| {
                assert_eq!(packet.len(), 1);
                let update = &packet.updates()[0];
                (
                    update.instrument().to_string(),
                    update.timestamp(),
                    update
                        .as_trade_update()
                        .map(|trade| trade.size as Timestamp),
                )
            })
            .collect()
    }

    #[test]
    fn updates_match_on_venue_time_across_instruments() {
        // B's trade happened first at the venue but arrived last.
        let packets = [
            MarketDataPacket::single(trade(A, 100, Some(60))),
            MarketDataPacket::single(trade(A, 110, Some(70))),
            MarketDataPacket::single(trade(B, 120, Some(50))),
        ];
        assert_eq!(
            stamps(&venue_time_packets(&packets, |_| true)),
            vec![
                (B.to_string(), 50, Some(120)),
                (A.to_string(), 60, Some(100)),
                (A.to_string(), 70, Some(110)),
            ]
        );
    }

    #[test]
    fn an_instrument_never_steps_back_in_venue_time() {
        let packets = [
            MarketDataPacket::single(trade(A, 100, Some(60))),
            MarketDataPacket::single(trade(A, 110, Some(55))),
            MarketDataPacket::single(trade(A, 120, Some(80))),
        ];
        assert_eq!(
            stamps(&venue_time_packets(&packets, |_| true)),
            vec![
                (A.to_string(), 60, Some(100)),
                (A.to_string(), 60, Some(110)),
                (A.to_string(), 80, Some(120)),
            ]
        );
    }

    #[test]
    fn an_update_without_venue_time_takes_the_one_before_it() {
        let packets = [
            MarketDataPacket::single(image(A, 90)),
            MarketDataPacket::single(trade(A, 100, Some(60))),
            MarketDataPacket::single(image(A, 105)),
            MarketDataPacket::single(trade(A, 110, Some(70))),
        ];
        let stamped = stamps(&venue_time_packets(&packets, |_| true));
        assert_eq!(
            stamped,
            vec![
                (A.to_string(), 60, None),
                (A.to_string(), 60, Some(100)),
                (A.to_string(), 60, None),
                (A.to_string(), 70, Some(110)),
            ]
        );
    }

    #[test]
    fn an_update_before_the_first_venue_time_keeps_an_earlier_receive_time() {
        let packets = [
            MarketDataPacket::single(image(A, 40)),
            MarketDataPacket::single(trade(A, 100, Some(60))),
        ];
        assert_eq!(
            stamps(&venue_time_packets(&packets, |_| true)),
            vec![(A.to_string(), 40, None), (A.to_string(), 60, Some(100))]
        );
    }

    #[test]
    fn an_instrument_without_venue_time_stays_on_receive_time() {
        let packets = [
            MarketDataPacket::single(trade(A, 100, None)),
            MarketDataPacket::single(trade(A, 110, None)),
        ];
        assert_eq!(
            stamps(&venue_time_packets(&packets, |_| true)),
            vec![
                (A.to_string(), 100, Some(100)),
                (A.to_string(), 110, Some(110))
            ]
        );
    }

    #[test]
    fn only_the_instruments_on_venue_time_are_kept() {
        let packets = [MarketDataPacket::new(vec![
            trade(A, 100, Some(60)),
            trade(B, 100, Some(50)),
        ])];
        let on_venue_time = |instrument: &InstrumentId| instrument.as_str() == A;
        assert_eq!(
            stamps(&venue_time_packets(&packets, on_venue_time)),
            vec![(A.to_string(), 60, Some(100))]
        );
    }
}
