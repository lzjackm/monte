//! One ATLAS market's grid: a price is a whole number of ticks and a size a
//! whole number of lots, as the market definition (`getSymbols`) gives them.
//! On the wire both are mantissas, a price at scale 10 and a size at scale 8,
//! and the venue refuses a digit past the scale, so the strategy's `f64`s
//! are written exactly or refused. The venue's text amounts are read
//! exactly, not through floating point.

use super::MarketDefinition;
use super::signing::{Market, PRICE_DECIMALS, QUANTITY_DECIMALS, mantissa};
use monte_execution::RejectReason;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MarketUnits {
    pub(crate) market: Market,
    pub(crate) market_id: u64,
    /// The venue's symbol, `BTCUSDT-PERP`.
    pub(crate) symbol: String,
    /// The tick as a price mantissa.
    tick: i64,
    /// The lot as a quantity mantissa.
    lot: i64,
    min_size: i64,
    max_size: i64,
    min_notional: f64,
    max_notional: f64,
}

impl MarketUnits {
    pub(crate) fn new(definition: &MarketDefinition) -> Result<Self, String> {
        let price = |text: &str| {
            mantissa(text, PRICE_DECIMALS).map_err(|error| format!("ATLAS tick size {error}"))
        };
        let size = |text: &str| {
            mantissa(text, QUANTITY_DECIMALS).map_err(|error| format!("ATLAS size {error}"))
        };
        let notional = |text: &str| {
            text.parse::<f64>()
                .ok()
                .filter(|value| value.is_finite() && *value >= 0.0)
                .ok_or_else(|| format!("ATLAS order notional {text} is not a number"))
        };
        let units = Self {
            market: Market::from_market_id(definition.market_id)?,
            market_id: definition.market_id,
            symbol: definition.venue_symbol.clone(),
            tick: price(&definition.tick_size)?,
            lot: size(&definition.lot_size)?,
            min_size: size(&definition.min_order_size)?,
            max_size: size(&definition.max_order_size)?,
            min_notional: notional(&definition.min_order_notional)?,
            max_notional: notional(&definition.max_order_notional)?,
        };
        if units.tick <= 0 || units.lot <= 0 {
            return Err(format!(
                "ATLAS {} has a non-positive tick or lot",
                units.symbol
            ));
        }
        Ok(units)
    }

    pub(crate) fn price_tick(&self) -> f64 {
        self.tick as f64 / 10f64.powi(PRICE_DECIMALS as i32)
    }

    pub(crate) fn lot_size(&self) -> f64 {
        self.lot as f64 / 10f64.powi(QUANTITY_DECIMALS as i32)
    }

    /// The strategy's tick must be a whole number of the venue's.
    pub(crate) fn check_tick_size(&self, tick_size: f64) -> Result<(), String> {
        let ticks = tick_size / self.price_tick();
        if !(tick_size > 0.0) || ticks < 0.5 || (ticks - ticks.round()).abs() > 1e-6 {
            return Err(format!(
                "tick_size {tick_size} is not a whole number of ATLAS {}'s price tick {}",
                self.symbol,
                self.price_tick()
            ));
        }
        Ok(())
    }

    /// `value / step` as a whole count, or `None` when off the grid.
    fn steps(value: f64, step: f64) -> Option<i64> {
        let steps = value / step;
        let whole = steps.round();
        let on_grid = (steps - whole).abs() <= (1e-9 * whole.max(1.0)).min(1e-6);
        (value.is_finite() && whole >= 1.0 && whole < (1u64 << 53) as f64 && on_grid)
            .then_some(whole as i64)
    }

    /// `price` as its wire mantissa, refused off the tick.
    pub(crate) fn price(&self, price: f64) -> Result<i64, RejectReason> {
        Self::steps(price, self.price_tick())
            .and_then(|ticks| ticks.checked_mul(self.tick))
            .ok_or_else(|| {
                RejectReason::InvalidPrice(format!(
                    "price {price} is not a positive whole number of ATLAS {}'s tick {}",
                    self.symbol,
                    self.price_tick()
                ))
            })
    }

    /// `quantity` as its wire mantissa: whole lots, within the market's
    /// sizes, and at `price` within its order notional.
    pub(crate) fn quantity(&self, quantity: f64, price: f64) -> Result<i64, RejectReason> {
        let raw = Self::steps(quantity, self.lot_size())
            .and_then(|lots| lots.checked_mul(self.lot))
            .ok_or_else(|| {
                RejectReason::InvalidSize(format!(
                    "size {quantity} is not a positive whole number of ATLAS {}'s lot {}",
                    self.symbol,
                    self.lot_size()
                ))
            })?;
        if raw < self.min_size || raw > self.max_size {
            return Err(RejectReason::InvalidSize(format!(
                "size {quantity} is outside ATLAS {}'s {} to {}",
                self.symbol,
                self.quantity_value(self.min_size),
                self.quantity_value(self.max_size)
            )));
        }
        let notional = quantity * price;
        if notional < self.min_notional {
            return Err(RejectReason::BelowMinimumValue(format!(
                "order worth {notional} is below ATLAS {}'s minimum {}",
                self.symbol, self.min_notional
            )));
        }
        if notional > self.max_notional {
            return Err(RejectReason::InvalidSize(format!(
                "order worth {notional} is above ATLAS {}'s maximum {}",
                self.symbol, self.max_notional
            )));
        }
        Ok(raw)
    }

    pub(crate) fn quantity_value(&self, raw: i64) -> f64 {
        raw as f64 / 10f64.powi(QUANTITY_DECIMALS as i32)
    }

    pub(crate) fn price_value(&self, raw: i64) -> f64 {
        raw as f64 / 10f64.powi(PRICE_DECIMALS as i32)
    }

    /// A venue size, `"0.080000"`, as a quantity mantissa.
    pub(crate) fn reported_quantity(&self, text: &str) -> Result<i64, String> {
        mantissa(text, QUANTITY_DECIMALS)
    }

    /// A venue price as a number.
    pub(crate) fn reported_price(&self, text: &str) -> Result<f64, String> {
        mantissa(text, PRICE_DECIMALS).map(|raw| self.price_value(raw))
    }
}

/// A venue amount (a fee, 12 decimals), as a number.
pub(crate) fn reported_amount(text: &str) -> Result<f64, String> {
    let ok = !text.is_empty()
        && text
            .trim_start_matches('-')
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
    text.parse::<f64>()
        .ok()
        .filter(|value| ok && value.is_finite())
        .ok_or_else(|| format!("ATLAS amount {text} is not a decimal"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn btc_units() -> MarketUnits {
        MarketUnits::new(&super::super::tests::btc()).unwrap()
    }

    #[test]
    fn prices_and_sizes_are_written_exactly_or_refused() {
        let units = btc_units();
        assert_eq!(units.market, Market::Perp(1));
        assert_eq!(units.price(70_300.0).unwrap(), 703_000_000_000_000);
        assert!(matches!(
            units.price(70_300.5),
            Err(RejectReason::InvalidPrice(_))
        ));
        assert!(matches!(
            units.price(0.0),
            Err(RejectReason::InvalidPrice(_))
        ));
        assert_eq!(units.quantity(0.5, 70_300.0).unwrap(), 50_000_000);
        assert_eq!(units.quantity(0.00123, 70_300.0).unwrap(), 123_000);
        assert!(matches!(
            units.quantity(0.000001, 70_300.0),
            Err(RejectReason::InvalidSize(_))
        ));
        // 5.000005 BTC is half a lot off grid at 500_000 lots: must be refused, not rounded.
        assert!(matches!(
            units.quantity(5.000005, 70_300.0),
            Err(RejectReason::InvalidSize(_))
        ));
        // 0.0001 BTC at 70300 is 7.03 USDT, under the 10 USDT minimum.
        assert!(matches!(
            units.quantity(0.0001, 70_300.0),
            Err(RejectReason::BelowMinimumValue(_))
        ));
        assert!(matches!(
            units.quantity(10_000.0, 70_300.0),
            Err(RejectReason::InvalidSize(_))
        ));
    }

    #[test]
    fn the_strategy_tick_is_whole_venue_ticks() {
        let units = btc_units();
        units.check_tick_size(1.0).unwrap();
        units.check_tick_size(5.0).unwrap();
        assert!(units.check_tick_size(0.5).is_err());
    }

    #[test]
    fn venue_amounts_are_read_exactly() {
        let units = btc_units();
        assert_eq!(units.reported_quantity("0.080000").unwrap(), 8_000_000);
        assert_eq!(units.reported_price("70280").unwrap(), 70_280.0);
        assert_eq!(reported_amount("-0.000351").unwrap(), -0.000351);
        assert!(reported_amount("1e3").is_err());
    }
}
