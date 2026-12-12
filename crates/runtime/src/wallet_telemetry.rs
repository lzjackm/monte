//! Periodic read-only wallet telemetry, independent of order processing.
use monte_config::{HelloTradeNetworkConfig, VenueConfig};
use monte_core::InstrumentId;
use monte_strategy::StrategyEngine;
use monte_venues::{
    evm::fees,
    hellotrade::HelloTradeNetwork,
    wallet_balances::{BalanceReader, BalanceSource, WalletBalance},
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalletSnapshot {
    pub address: String,
    pub balances: Vec<WalletBalance>,
    pub updated_unix_ms: Option<u64>,
    pub error: Option<String>,
    #[serde(default)]
    pub deposit_value: Option<DepositValue>,
    /// MON held directly by the account, for gas; absent on gasless venues.
    #[serde(default)]
    pub native_balance: Option<String>,
    /// The instrument whose venue the account trades, which tells a
    /// multi-venue strategy's wallets apart.
    #[serde(default)]
    pub instrument: Option<String>,
}

/// Value in the quote (spot) or collateral (perpetual) currency, not assumed USD.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DepositValue {
    pub currency: String,
    pub amount: Option<f64>,
}

impl WalletSnapshot {
    fn value_deposits(&mut self, mark: Option<f64>, now_ms: u64) {
        let fresh = self.error.is_none()
            && self
                .updated_unix_ms
                .is_some_and(|sample| now_ms.saturating_sub(sample) <= 90_000);
        let number = |balance: &WalletBalance| {
            balance
                .amount
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite() && *value >= 0.0)
        };
        self.deposit_value = match self.balances.as_slice() {
            [collateral, position]
                if collateral.kind == "deposited collateral" && position.kind == "position" =>
            {
                Some(DepositValue {
                    currency: collateral.asset.clone(),
                    amount: fresh.then(|| number(collateral)).flatten(),
                })
            }
            [base, quote] if base.kind == "deposited" && quote.kind == "deposited" => {
                let amount = if fresh {
                    mark.filter(|price| price.is_finite() && *price > 0.0)
                        .zip(number(base))
                        .zip(number(quote))
                        .map(|((price, base), quote)| base * price + quote)
                        .filter(|value| value.is_finite())
                } else {
                    None
                };
                Some(DepositValue {
                    currency: quote.asset.clone(),
                    amount,
                })
            }
            _ => None,
        };
    }
}

/// The worker owns only a Weak reference; dropping the strategy ends polling.
#[derive(Clone, Debug)]
pub struct WalletMonitor(Arc<Mutex<WalletSnapshot>>, Option<InstrumentId>);

impl WalletMonitor {
    /// Poll `config`'s account; `None` without a signing key, as in shadow runs.
    pub fn start(config: &VenueConfig) -> Option<Self> {
        // Shadow runs without a signing key have no associated wallet.
        let address = crate::venue_position::account_address(config).ok()?;
        let state = Arc::new(Mutex::new(WalletSnapshot {
            address: address.clone(),
            balances: Vec::new(),
            updated_unix_ms: None,
            error: None,
            deposit_value: None,
            native_balance: None,
            instrument: config.instrument().map(ToString::to_string),
        }));
        let weak = Arc::downgrade(&state);
        let instrument = match config {
            VenueConfig::AftermathPerps(v) => v.instrument.clone(),
            VenueConfig::Kuru2(v) => v.instrument.clone(),
            VenueConfig::Crystal(v) => v.instrument.clone(),
            VenueConfig::Extended(v) => v.instrument.clone(),
            VenueConfig::Perpl(v) => v.instrument.clone(),
            VenueConfig::HelloTrade(v) => v.instrument.clone(),
            VenueConfig::Hyperliquid(v) => v.instrument.clone(),
            VenueConfig::Kraken(v) => v.instrument.clone(),
            VenueConfig::Lighter(v) => v.instrument.clone(),
            VenueConfig::Atlas(v) => v.instrument.clone(),
            VenueConfig::Okx(v) => v.instrument.clone(),
            VenueConfig::Binance(v) => v.instrument.clone(),
            VenueConfig::Bybit(v) => v.instrument.clone(),
            VenueConfig::Coinbase(v) => v.instrument.clone(),
            VenueConfig::Travix(v) => v.instrument.clone(),
            VenueConfig::Polymarket(v) => v.instrument.clone(),
            VenueConfig::Univ3(v) => v.instrument.clone(),
            VenueConfig::Univ4(v) => v.instrument.clone(),
        };
        let config = config.clone();
        std::thread::Builder::new()
            .name("wallet-balances".into())
            .spawn(move || {
                // Build and use the blocking client only on this worker thread.
                let reader = balance_reader(&config, address);
                loop {
                    if weak.strong_count() == 0 {
                        break;
                    }
                    let result = reader.as_ref().map_err(Clone::clone).and_then(|reader| {
                        reader
                            .read()
                            .and_then(|balances| Ok((balances, reader.native_balance()?)))
                            .map_err(|e| e.to_string())
                    });
                    let Some(state) = weak.upgrade() else {
                        break;
                    };
                    if let Ok(mut snapshot) = state.lock() {
                        match result {
                            Ok((balances, native_balance)) => {
                                snapshot.balances = balances;
                                snapshot.native_balance = native_balance;
                                snapshot.updated_unix_ms = Some(
                                    SystemTime::now()
                                        .duration_since(UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_millis() as u64,
                                );
                                snapshot.error = None;
                            }
                            Err(_) => {
                                // Keep the last sample and timestamp, but mark it unavailable.
                                // Provider errors can contain sensitive request data.
                                snapshot.error = Some("Balance refresh failed".into());
                            }
                        }
                    }
                    drop(state);
                    std::thread::sleep(Duration::from_secs(30));
                }
            })
            .ok()?;
        Some(Self(state, instrument))
    }

    pub fn snapshot(&self, engine: &StrategyEngine) -> WalletSnapshot {
        let mut snapshot = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mark = if engine.feeds_valid() {
            self.1
                .as_ref()
                .and_then(|instrument| engine.pnl_mark_values()?.get(instrument).copied())
        } else {
            None
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        snapshot.value_deposits(mark, now_ms);
        snapshot
    }
}

pub(crate) fn balance_reader(
    config: &VenueConfig,
    address: String,
) -> Result<BalanceReader, String> {
    let required = |value: &Option<String>| {
        value
            .clone()
            .ok_or_else(|| "Missing market address".to_owned())
    };
    let source = match config {
        VenueConfig::AftermathPerps(v) => {
            BalanceSource::AftermathPerps(monte_venues::aftermath_perps::balances::AftermathBalanceSource {
                api_url: v
                    .api_url
                    .clone()
                    .unwrap_or_else(|| "https://aftermath.finance".to_owned()),
                graphql_url: v
                    .graphql_url
                    .clone()
                    .unwrap_or_else(|| monte_venues::sui::chain::objects::MAINNET_GRAPHQL.to_owned()),
                account_object_id: v
                    .account_id
                    .clone()
                    .ok_or("Missing AftermathPerps account_id")?,
                market_id: v
                    .market_id
                    .clone()
                    .ok_or("Missing AftermathPerps market_id")?,
                instrument: v
                    .instrument
                    .as_ref()
                    .map(ToString::to_string)
                    .ok_or("Missing instrument")?,
            })
        }
        VenueConfig::Kuru2(v) => BalanceSource::Kuru2 {
            market: required(&v.market_address)?,
            account_id: v.params.get("account_id").and_then(|v| v.as_u64()),
        },
        VenueConfig::Crystal(v) => BalanceSource::Crystal {
            market: required(&v.market_address)?,
            router: v
                .router_address
                .clone()
                .unwrap_or_else(|| monte_venues::crystal::DEFAULT_ROUTER.into()),
            deposited: v.deposited_balances.ok_or("Missing balance source")?,
        },
        VenueConfig::Univ3(v) => {
            BalanceSource::Clmm(monte_venues::clmm::balances::ClmmBalanceSource::Univ3 {
                chain_id: v.resolved_chain_id(),
                pool: v
                    .pool_address
                    .clone()
                    .ok_or_else(|| "Missing pool address".to_owned())?,
                executor: v
                    .executor_address
                    .clone()
                    .ok_or_else(|| "Missing executor address".to_owned())?,
            })
        }
        VenueConfig::Univ4(v) => {
            BalanceSource::Clmm(monte_venues::clmm::balances::ClmmBalanceSource::Univ4 {
                chain_id: v.resolved_chain_id(),
                currency0: v
                    .currency0
                    .clone()
                    .ok_or_else(|| "Missing currency0".to_owned())?,
                currency1: v
                    .currency1
                    .clone()
                    .ok_or_else(|| "Missing currency1".to_owned())?,
                executor: v
                    .executor_address
                    .clone()
                    .ok_or_else(|| "Missing executor address".to_owned())?,
            })
        }
        VenueConfig::Perpl(v) => {
            let instrument = v
                .instrument
                .as_ref()
                .ok_or("Missing instrument")?
                .to_string();
            BalanceSource::Perpl {
                exchange: v
                    .exchange_address
                    .clone()
                    .unwrap_or_else(|| monte_venues::perpl::DEFAULT_EXCHANGE.into()),
                market_id: monte_market_data::perpl::market_id(&instrument)
                    .ok_or("Unknown Perpl instrument")?,
                instrument,
            }
        }
        VenueConfig::HelloTrade(v) => BalanceSource::HelloTrade {
            api_url: match v.network.unwrap_or_default() {
                HelloTradeNetworkConfig::Mainnet => HelloTradeNetwork::Mainnet,
                HelloTradeNetworkConfig::Testnet => HelloTradeNetwork::Testnet,
            }
            .api_url()
            .into(),
            native_id: v.native_id.clone().ok_or("Missing HelloTrade instrument")?,
        },
        VenueConfig::Hyperliquid(v) => BalanceSource::Hyperliquid {
            info_url: crate::hyperliquid::hyperliquid_network(v).info_url(),
            coin: v.native_id.clone().ok_or("Missing Hyperliquid coin")?,
        },
        VenueConfig::Kraken(v) => {
            let pair = v.native_id.as_deref().ok_or("Missing Kraken pair")?;
            let (base, quote) = pair
                .split_once('/')
                .ok_or("Invalid Kraken pair (expected BASE/QUOTE)")?;
            let creds = crate::kraken::kraken_credentials(config)?;
            BalanceSource::Kraken {
                rest_url: monte_venues::kraken::DEFAULT_REST_URL.into(),
                base: base.to_owned(),
                quote: quote.to_owned(),
                creds,
            }
        }
        VenueConfig::Extended(v) => {
            let market_name = v
                .market_name
                .clone()
                .ok_or("Missing Extended market_name")?;
            let instrument = v
                .instrument
                .as_ref()
                .map(|i| i.to_string())
                .ok_or("Missing Extended instrument")?;
            let is_perp = instrument
                .split_once('.')
                .is_some_and(|(_, sym)| monte_core::is_perp_symbol(sym));
            let raw_base = market_name.split('-').next().unwrap_or(&market_name);
            let base = if is_perp {
                raw_base.to_owned()
            } else {
                raw_base.strip_suffix("SPOT").unwrap_or(raw_base).to_owned()
            };
            let api_key = monte_venues::strategy_key::from_env_named(v.api_key_env())?;
            BalanceSource::Extended(monte_venues::extended::ExtendedBalanceParams {
                rest_url: crate::extended::extended_network(v).rest_url().into(),
                api_key,
                market_name,
                instrument,
                base,
                is_perp,
            })
        }
        VenueConfig::Atlas(v) => BalanceSource::Atlas {
            api_url: crate::atlas::atlas_api_url(v).into(),
            market_id: v.market_id.ok_or("Missing ATLAS market")?,
            instrument: v
                .instrument
                .as_ref()
                .map(|instrument| instrument.to_string())
                .ok_or("Missing instrument")?,
        },
        VenueConfig::Lighter(v) => BalanceSource::Lighter {
            rest_url: crate::lighter::lighter_network(v).rest_url.into(),
            market_index: v.market_index.ok_or("Missing Lighter market")?,
            instrument: v
                .instrument
                .as_ref()
                .map(|instrument| instrument.to_string())
                .ok_or("Missing instrument")?,
        },
        VenueConfig::Okx(v) => BalanceSource::Okx {
            rest_url: crate::okx::okx_network(v).rest_url().into(),
            inst_id: v.native_id.clone().ok_or("Missing OKX native_id")?,
            credentials: crate::okx::okx_credentials(v)?,
        },
        VenueConfig::Binance(v) => {
            let category = crate::binance::binance_category(v)?;
            let symbol = v.symbol.clone().ok_or("Missing Binance symbol")?;
            let rest_url = crate::binance::binance_network(v)
                .rest_url(category)
                .to_owned();
            let api_key = monte_venues::strategy_key::from_env_named(v.api_key_env())?;
            let api_secret = monte_venues::strategy_key::from_env_named(v.api_secret_env())?;
            let def = monte_venues::binance::fetch_definition_blocking(
                &rest_url, category, &symbol,
            )?;
            BalanceSource::Binance {
                rest_url,
                category,
                symbol,
                base: def.base,
                quote: def.quote,
                api_key,
                api_secret,
            }
        }
        VenueConfig::Bybit(v) => {
            let category = crate::bybit::bybit_category(
                v.category.ok_or("Missing Bybit category")?,
            );
            let symbol = v.symbol.clone().ok_or("Missing Bybit symbol")?;
            let rest_url = crate::bybit::bybit_network(v).rest_url().to_owned();
            let definition =
                monte_venues::bybit::fetch_definition_blocking(&rest_url, category, &symbol)?;
            let api_key = monte_venues::strategy_key::from_env_named(v.api_key_env())?;
            let api_secret = monte_venues::strategy_key::from_env_named(v.api_secret_env())?;
            BalanceSource::Bybit {
                rest_url,
                category,
                symbol,
                base: definition.base,
                quote: definition.quote,
                api_key,
                api_secret,
            }
        }
        VenueConfig::Coinbase(v) => {
            let product_id = v.product_id.as_deref().ok_or("Missing Coinbase product_id")?;
            let (base_currency, quote_currency) = crate::coinbase::coinbase_currencies(product_id)?;
            let signer = crate::coinbase::coinbase_signer(config, v)?;
            BalanceSource::Coinbase {
                rest_url: monte_venues::coinbase::DEFAULT_BROKERAGE_REST_URL.to_owned(),
                base_currency,
                quote_currency,
                signer,
            }
        }
        VenueConfig::Travix(v) => {
            let rest_url = crate::travix::travix_endpoints(v).rest_url;
            let pair_name = v
                .pair_name
                .clone()
                .ok_or("Missing Travix pair_name (contract pair symbol)")?;
            let instrument = v
                .instrument
                .as_ref()
                .map(|instrument| instrument.to_string())
                .ok_or("Missing Travix instrument")?;
            let private_key_hex =
                monte_venues::strategy_key::from_env_named(config.private_key_env())?;
            BalanceSource::Travix {
                rest_url,
                pair_name,
                instrument,
                private_key_hex,
            }
        }
        VenueConfig::Polymarket(v) => {
            let token_id = v
                .token_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or("Missing Polymarket token_id")?;
            let outcome_label = v
                .instrument
                .as_ref()
                .map(|i| i.as_str().to_owned())
                .unwrap_or_else(|| "SHARES".to_owned());
            let private_key_hex =
                monte_venues::strategy_key::from_env_named(config.private_key_env())?;
            let sig_type = crate::polymarket::polymarket_signature_type(v);
            let network = crate::polymarket::polymarket_network(v);
            let signer = monte_venues::polymarket::PolymarketSigner::new(
                &private_key_hex,
                v.funder_address.as_deref(),
                sig_type,
                network.chain_id(),
            )?;
            let credentials = crate::polymarket::polymarket_credentials(v)?;
            BalanceSource::Polymarket(monte_venues::polymarket::PolymarketBalanceParams {
                rest_url: network.default_rest_url().to_owned(),
                token_id,
                outcome_label,
                signer_address: signer.signer_address(),
                signature_type: sig_type,
                credentials,
            })
        }
    };
    let rpc_url = if let BalanceSource::Clmm(clmm) = &source {
        Some(fees::rpc_url_for_chain_from_env(clmm.chain_id()).map_err(|e| e.to_string())?)
    } else if matches!(
        source,
        BalanceSource::Atlas { .. }
            | BalanceSource::HelloTrade { .. }
            | BalanceSource::Hyperliquid { .. }
            | BalanceSource::Extended(_)
            | BalanceSource::Kraken { .. }
            | BalanceSource::Lighter { .. }
            | BalanceSource::Okx { .. }
            | BalanceSource::Binance { .. }
            | BalanceSource::Bybit { .. }
            | BalanceSource::Coinbase { .. }
            | BalanceSource::Travix { .. }
            | BalanceSource::Polymarket(_)
    ) {
        None
    } else {
        Some(fees::rpc_url_from_env().map_err(|e| e.to_string())?)
    };
    BalanceReader::new(source, address, rpc_url).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wallet(perpetual: bool) -> WalletSnapshot {
        let balances = if perpetual {
            [
                ("USDC", "125", "deposited collateral"),
                ("MON", "-1000", "position"),
            ]
        } else {
            [("MON", "1000", "deposited"), ("USDC", "25", "deposited")]
        };
        WalletSnapshot {
            address: String::new(),
            balances: balances
                .into_iter()
                .map(|(asset, amount, kind)| WalletBalance {
                    asset: asset.into(),
                    amount: amount.into(),
                    kind: kind.into(),
                })
                .collect(),
            updated_unix_ms: Some(1000),
            error: None,
            deposit_value: None,
            native_balance: None,
            instrument: None,
        }
    }

    #[test]
    fn deposits_use_current_mark_and_quote_currency() {
        let mut snapshot = wallet(false);
        snapshot.value_deposits(Some(0.026), 2000);
        let value = snapshot.deposit_value.as_ref().unwrap();
        assert_eq!(value.currency, "USDC");
        assert_eq!(value.amount, Some(51.0));
        snapshot.value_deposits(Some(0.027), 2000);
        assert_eq!(snapshot.deposit_value.unwrap().amount, Some(52.0));
    }

    #[test]
    fn invalid_marks_or_balances_cannot_produce_a_value() {
        for mark in [
            None,
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(0.0),
            Some(-1.0),
        ] {
            let mut snapshot = wallet(false);
            snapshot.value_deposits(mark, 2000);
            assert_eq!(snapshot.deposit_value.unwrap().amount, None);
        }
        for amount in ["NaN", "invalid", "-1", "inf"] {
            let mut snapshot = wallet(false);
            snapshot.balances[0].amount = amount.into();
            snapshot.value_deposits(Some(1.0), 2000);
            assert_eq!(snapshot.deposit_value.unwrap().amount, None);
        }
    }

    #[test]
    fn stale_or_failed_reads_do_not_keep_a_value() {
        for perpetual in [false, true] {
            let mut snapshot = wallet(perpetual);
            snapshot.value_deposits(Some(1.0), 91_001);
            assert_eq!(snapshot.deposit_value.as_ref().unwrap().amount, None);
            snapshot.error = Some("Balance refresh failed".into());
            snapshot.value_deposits(Some(1.0), 2000);
            assert_eq!(snapshot.deposit_value.unwrap().amount, None);
        }
    }

    #[test]
    fn perpetual_value_excludes_position_notional_and_needs_no_mark() {
        let mut snapshot = wallet(true);
        snapshot.value_deposits(None, 2000);
        let value = snapshot.deposit_value.unwrap();
        assert_eq!(value.currency, "USDC");
        assert_eq!(value.amount, Some(125.0));
    }
}
