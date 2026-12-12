//! Each instrument's default fees: what a simulation charges unless its spec
//! overrides them, and what a live venue whose fills do not report their fee
//! (HelloTrade) charges unless its config does.
//!
//! A default is the venue's lowest-volume tier, with no token, referral,
//! staking, or market-maker program discount: what a new account pays. Venues
//! revise their schedules, so each entry says where it came from and when it
//! was read. Where a venue sets fees per market and this cannot tell which
//! market pays what, the default is the common case and the entry says so.
//! A venue with no fee confirmed has no default, so a simulation must give one.

use crate::{
    atlas, binance, bitget, bybit, cdc, coinbase, crystal, extended, gate, hellotrade, hyperliquid,
    kraken, kucoin, kuru, kuru2, lighter, okx, perpl, polymarket, travix, univ3, univ4,
};
use monte_execution::FeeBps;

/// Lighter's default fees by account tier
/// (`docs.lighter.xyz/developers/reference/account-types`, 2026-12):
/// - Premium (no LIT staked): 0.4 bps maker / 2.8 bps taker.
/// - Standard: 0 / 0 bps.
/// - Plus: 1.5 / 1.5 bps (0.015%).
pub const LIGHTER_PREMIUM_FEE_BPS: FeeBps = FeeBps::from_const_bps(0.4, 2.8);
pub const LIGHTER_STANDARD_FEE_BPS: FeeBps = FeeBps::from_const_bps(0.0, 0.0);
pub const LIGHTER_PLUS_FEE_BPS: FeeBps = FeeBps::from_const_bps(1.5, 1.5);

const fn bps(maker: f64, taker: f64) -> Option<FeeBps> {
    Some(FeeBps::from_const_bps(maker, taker))
}

/// `instrument`'s default fees, or `None` where there is no fee to default
/// to: a venue that is not a trading venue (Databento, Pyth), or one this
/// does not know.
pub fn default_fee_bps(instrument: &str) -> Option<FeeBps> {
    let instrument = monte_core::canonical_id(instrument);
    let (venue, symbol) = instrument.split_once('.')?;
    let perp = monte_core::is_perp_symbol(symbol);
    match venue {
        // binance.com/en/fee/schedule (VIP 0) and the USDⓈ-M FAQ, 2026-11.
        binance::VENUE if perp => bps(2.0, 5.0),
        binance::VENUE => bps(10.0, 10.0),
        // Bitget VIP 0 spot and USDT-M perpetual rates (bitget.com/fee), 2026-12.
        bitget::VENUE if perp => bps(2.0, 6.0),
        bitget::VENUE => bps(10.0, 10.0),
        // Bybit's non-VIP spot and USDT perpetual rates, 2026-11.
        bybit::VENUE if perp => bps(2.0, 5.5),
        bybit::VENUE => bps(10.0, 10.0),
        // Crypto.com Exchange Level 1 (no CRO balance) spot (crypto.com/exchange/document/fees-limits)
        // and derivatives rates, 2026-12.
        cdc::VENUE if perp => bps(2.0, 4.0),
        cdc::VENUE => bps(25.0, 50.0),
        // Extended Tier 1 (< $5M 30-day volume, no XTEN stake, no referral;
        // docs.extended.exchange/trading/trading-fees-and-rebates, 2026-12):
        // maker is 0 bps on every market; crypto perps taker is 3.5 bps
        // (RWA perps are 1.5 bps, specify in simulation spec); spot taker is 5.5 bps.
        extended::VENUE if perp => bps(0.0, 3.5),
        extended::VENUE => bps(0.0, 5.5),
        // Gate's VIP 0 spot and USDT perpetual rates (gate.com/fee), 2026-12.
        gate::VENUE if perp => bps(2.0, 5.0),
        gate::VENUE => bps(10.0, 10.0),
        // KuCoin's VIP 0 Class A spot and futures rates (kucoin.com/vip/privilege), 2026-12.
        kucoin::VENUE if perp => bps(2.0, 6.0),
        kucoin::VENUE => bps(10.0, 10.0),
        // OKX's regular-user Lv1 rates, 2026-11.
        okx::VENUE if perp => bps(2.0, 5.0),
        okx::VENUE => bps(8.0, 10.0),
        // Coinbase Advanced's US entry tier from 2026-09-16, as reported;
        // Coinbase's own page could not be read.
        coinbase::VENUE => bps(50.0, 90.0),
        // Kraken Pro tier 1, from 2026-07-09
        // (blog.kraken.com/product/pro/new-kraken-pro-fee-tiers).
        kraken::VENUE => bps(40.0, 80.0),
        // Perp tier 0 (under 2.5M USD over 14 days) and spot tier 0, before
        // any ZRO staking discount or market discount
        // (docs.atlas.layerzero.network, Fees: Trading fees), 2026-12.
        atlas::VENUE if perp => bps(1.5, 4.5),
        atlas::VENUE => bps(4.0, 7.0),
        hyperliquid::VENUE => hyperliquid_fees(symbol, perp),
        // Default to Premium (no LIT staked); Standard and Plus are selected
        // via simulator `account_type` (see LIGHTER_*_FEE_BPS above).
        lighter::VENUE => Some(LIGHTER_PREMIUM_FEE_BPS),
        // Tier 0 (docs.kuru.io/matching-engine/fees), 2026-11. A market may
        // cap fees lower; the account's tier sets them under the cap.
        kuru::definition::CURRENT_VENUE | kuru2::definition::VENUE => bps(1.0, 2.0),
        // Standard pairs, with a 0.5 bps maker rebate
        // (docs.crystal.exchange/spot-trading/fees.md), 2026-11. Stable
        // pairs pay 0 / 1: give those in the simulation spec.
        crystal::definition::VENUE => bps(-0.5, 3.5),
        // Aftermath Perpetuals on Sui: -0.5 bps maker rebate and 4.5 bps taker
        // fee, read from `POST /api/perpetuals/markets` and BTCUSD
        // `ClearingHouse.market_params.fees_params` on Sui mainnet, 2026-12-10.
        // Priority taker fee (10 bps) applies only when `gas_price > epoch_RGP`.
        crate::aftermath_perps::definition::VENUE => bps(-0.5, 4.5),
        // Tier 1, under $5M over 14 days (docs.perpl.xyz/exchange/fees),
        // 2026-11.
        perpl::definition::VENUE => bps(0.45, 3.45),
        // Tier 0, charged on every fill at execution; higher tiers are
        // rebated the next day.
        hellotrade::market::VENUE => bps(0.0, 2.0),
        // Uniswap v3 and v4 pools encode their LP fee in pips as the symbol
        // suffix (`<chain>.<BASE><QUOTE>_<pips>`). Swappers pay the fee; LPs
        // earn it as a negative maker fee (rebate), before any protocol cut.
        univ3::definition::VENUE | univ4::definition::VENUE => clmm_pool_fees(symbol),
        // Travix does not publish a public VIP 0 fee schedule as of 2026-12
        // (travix.gitbook.io/travix-docs/trading/trading-fees.md notes the
        // example rate is illustrative only; actual rates come from
        // authenticated `/api/v1/account/fee-rates/{symbol}`). Simulations
        // must specify fees explicitly until a public schedule is confirmed.
        travix::VENUE => None,
        // Polymarket fees vary per market (0% on many markets; nonlinear
        // price-dependent taker fees `C * p * rate * (p * (1 - p))^exp` with
        // maker rebates on fee-enabled markets, docs.polymarket.com, 2026-12),
        // so there is no single flat bps default.
        polymarket::VENUE => None,
        _ => None,
    }
}

/// Parse the `_<pips>` suffix from a UNIV3/UNIV4 symbol (`143.MONUSDC_500`).
fn clmm_pool_fees(symbol: &str) -> Option<FeeBps> {
    let (_, pips_str) = symbol.rsplit_once('_')?;
    let pips: u32 = pips_str.parse().ok()?;
    if pips >= univ4::PIPS_DENOMINATOR {
        return None;
    }
    let fee_bps = f64::from(pips) / 100.0;
    FeeBps::new(-fee_bps, fee_bps).ok()
}

/// Tier 0 (hyperliquid.gitbook.io/hyperliquid-docs/trading/fees), 2026-11.
/// A builder dex's perps (`XYZ.TSLAUSDCP`) pay twice the main dex's at the
/// standard fee scale; one in growth mode pays a tenth of that, which this
/// cannot tell, so give its fees in the simulation spec.
fn hyperliquid_fees(symbol: &str, perp: bool) -> Option<FeeBps> {
    let builder_dex = symbol.contains('.');
    match (perp, builder_dex) {
        (true, true) => bps(3.0, 9.0),
        (true, false) => bps(1.5, 4.5),
        (false, _) => bps(4.0, 7.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fees(instrument: &str) -> Option<(f64, f64)> {
        default_fee_bps(instrument).map(|fees| (fees.maker_bps(), fees.taker_bps()))
    }

    /// Spot and perps on one venue pay different fees, told apart by
    /// `is_perp_symbol`, GBP-quoted spot included.
    #[test]
    fn spot_and_perps_pay_their_own_venue_s_fees() {
        for (instrument, expected) in [
            ("ATLAS.BTCUSDTP", (1.5, 4.5)),
            ("ATLAS.ZROUSDT", (4.0, 7.0)),
            ("BINANCE.BTCUSDT", (10.0, 10.0)),
            ("BINANCE.BTCUSDTP", (2.0, 5.0)),
            ("BINANCE.BTCGBP", (10.0, 10.0)),
            ("BITGET.BTCUSDT", (10.0, 10.0)),
            ("BITGET.BTCUSDTP", (2.0, 6.0)),
            ("BYBIT.BTCUSDT", (10.0, 10.0)),
            ("CDC.BTCUSD", (25.0, 50.0)),
            ("CDC.BTCUSDP", (2.0, 4.0)),
            ("BYBIT.BTCUSDTP", (2.0, 5.5)),
            ("BYBIT.ETHGBP", (10.0, 10.0)),
            ("EXTENDED.BTCUSDC", (0.0, 5.5)),
            ("EXTENDED.BTCUSDCP", (0.0, 3.5)),
            ("GATE.BTCUSDT", (10.0, 10.0)),
            ("GATE.BTCUSDTP", (2.0, 5.0)),
            ("KUCOIN.BTCUSDT", (10.0, 10.0)),
            ("KUCOIN.BTCUSDTP", (2.0, 6.0)),
            ("OKX.BTCUSDT", (8.0, 10.0)),
            ("OKX.BTCUSDTP", (2.0, 5.0)),
            ("COINBASE.BTCUSD", (50.0, 90.0)),
            ("KRAKEN.BTCUSD", (40.0, 80.0)),
            ("HYPERLIQUID.BTCUSDCP", (1.5, 4.5)),
            ("HYPERLIQUID.HYPEUSDC", (4.0, 7.0)),
            ("HYPERLIQUID.XYZ.TSLAUSDCP", (3.0, 9.0)),
            ("LIGHTER.BTCUSDCP", (0.4, 2.8)),
            ("KURU2.MONUSDC", (1.0, 2.0)),
            ("CRYSTAL.MONUSDC", (-0.5, 3.5)),
            ("AFPERPS.BTCUSDCP", (-0.5, 4.5)),
            ("PERPL.MONAUSDP", (0.45, 3.45)),
            ("HELLOTRADE.BTCUSDCP", (0.0, 2.0)),
            ("UNIV3.143.MONUSDC_3000", (-30.0, 30.0)),
            ("UNIV4.143.MONUSDC_500", (-5.0, 5.0)),
        ] {
            assert_eq!(fees(instrument), Some(expected), "{instrument}");
        }
    }

    /// KURU1 recordings, archived under `KURU`, still simulate.
    #[test]
    fn a_retired_venue_name_reads_as_its_current_one() {
        assert_eq!(fees("KURU.MONUSDC"), Some((1.0, 2.0)));
        assert_eq!(fees("KURU1.MONUSDC"), Some((1.0, 2.0)));
    }

    #[test]
    fn non_trading_and_unknown_venues_have_no_default() {
        for instrument in [
            "DB.EQUSM.AAPL",
            "POLYMARKET.TEST_YES_01234567",
            "PYTH.METAL.XAUUSD",
            "NOWHERE.BTCUSD",
            "BTCUSD",
            "TRAVIX.BTCUSDCP",
            "UNIV3.143.MONUSDC_10000",
        ] {
            assert_eq!(fees(instrument), None, "{instrument}");
        }
    }
}
