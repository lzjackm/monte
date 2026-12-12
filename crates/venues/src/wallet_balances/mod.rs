//! Read-only funding information for strategy telemetry. No signing or sends.
//! Contract layouts follow the venue SDKs; amounts stay decimal strings.
mod binance;
mod evm;
mod hellotrade;
mod hyperliquid;
mod lighter;
mod okx;

use crate::atlas::balances::{check_atlas_owner, read_atlas_balances};
use crate::evm::{
    EvmError,
    hex::parse_address,
    market_definition::NATIVE_DECIMALS,
    rpc::JsonRpc,
};
use num_bigint::{BigInt, BigUint};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalletBalance {
    pub asset: String,
    pub amount: String,
    pub kind: String,
}

#[derive(Clone)]
pub enum BalanceSource {
    AftermathPerps(crate::aftermath_perps::balances::AftermathBalanceSource),
    Kuru2 {
        market: String,
        account_id: Option<u64>,
    },
    Crystal {
        market: String,
        router: String,
        deposited: bool,
    },
    Perpl {
        exchange: String,
        market_id: u64,
        instrument: String,
    },
    Clmm(crate::clmm::balances::ClmmBalanceSource),
    HelloTrade {
        api_url: String,
        native_id: String,
    },
    Hyperliquid {
        info_url: String,
        coin: String,
    },
    /// Spot balances read from Kraken's private `Balance` endpoint (`assetVersion=1`).
    Kraken {
        rest_url: String,
        base: String,
        quote: String,
        creds: crate::kraken::KrakenCredentials,
    },
    /// The owner is the account address.
    Atlas {
        api_url: String,
        market_id: u64,
        instrument: String,
    },
    /// The owner is the account index.
    Lighter {
        rest_url: String,
        market_index: i64,
        instrument: String,
    },
    /// The owner is the OKX API key label.
    Okx {
        rest_url: String,
        inst_id: String,
        credentials: crate::okx::OkxCredentials,
    },
    /// Spot (`/api/v3/account`) or USD-M perpetual (`/fapi/v2/account`), signed
    /// with the strategy's Binance API key and secret.
    Binance {
        rest_url: String,
        category: crate::binance::Category,
        symbol: String,
        base: String,
        quote: String,
        api_key: String,
        api_secret: String,
    },
    Bybit {
        rest_url: String,
        category: crate::bybit::Category,
        symbol: String,
        base: String,
        quote: String,
        api_key: String,
        api_secret: String,
    },
    /// Extended Exchange perpetual or spot sub-account (authenticated via `X-Api-Key`).
    Extended(crate::extended::ExtendedBalanceParams),
    /// Coinbase Advanced Trade spot account (authenticated via CDP JWT).
    Coinbase {
        rest_url: String,
        base_currency: String,
        quote_currency: String,
        signer: crate::coinbase::CoinbaseSigner,
    },
    /// Travix perpetual account (authenticated via wallet-login Bearer JWT).
    Travix {
        rest_url: String,
        pair_name: String,
        instrument: String,
        private_key_hex: String,
    },
    /// Polymarket CLOB account (authenticated via L2 HMAC-SHA256).
    Polymarket(crate::polymarket::PolymarketBalanceParams),
}

/// Reads use a separate client and a bounded timeout.
pub struct BalanceReader {
    rpc: Option<JsonRpc>,
    source: BalanceSource,
    owner: String,
}

type Result<T> = std::result::Result<T, EvmError>;

impl BalanceReader {
    pub fn new(source: BalanceSource, owner: String, rpc_url: Option<String>) -> Result<Self> {
        match &source {
            BalanceSource::Lighter { .. } => {
                owner
                    .parse::<i64>()
                    .map_err(|_| EvmError::new("Lighter account index invalid"))?;
            }
            BalanceSource::Kraken { .. } => {
                if owner.trim().is_empty() {
                    return Err(EvmError::new("Kraken account identifier is empty"));
                }
            }
            BalanceSource::Okx { .. } => {
                if owner.trim().is_empty() {
                    return Err(EvmError::new("OKX account label empty"));
                }
            }
            BalanceSource::Atlas { .. } => check_atlas_owner(&owner)?,
            BalanceSource::Binance { .. } | BalanceSource::Bybit { .. } => {}
            BalanceSource::Extended(_)
            | BalanceSource::Coinbase { .. }
            | BalanceSource::Travix { .. }
            | BalanceSource::Polymarket(_) => {
                if owner.trim().is_empty() {
                    return Err(EvmError::new("account identifier is empty"));
                }
            }
            _ => {
                parse_address(&owner)?;
            }
        }
        let rpc = rpc_url
            .map(|url| JsonRpc::new(url, Some(Duration::from_secs(5))))
            .transpose()?;
        Ok(Self { rpc, source, owner })
    }

    pub fn read(&self) -> Result<Vec<WalletBalance>> {
        match &self.source {
            BalanceSource::AftermathPerps(source) => {
                crate::aftermath_perps::balances::read_aftermath_perps_balances(source)
            }
            BalanceSource::Extended(params) => {
                crate::extended::read_extended_wallet_balances(params).map_err(EvmError::new)
            }
            BalanceSource::Polymarket(params) => {
                crate::polymarket::read_polymarket_wallet_balances(params).map_err(EvmError::new)
            }
            BalanceSource::HelloTrade { api_url, native_id } => {
                hellotrade::read_hellotrade_balances(api_url, &self.owner, native_id)
            }
            BalanceSource::Hyperliquid { info_url, coin } => {
                hyperliquid::read_hyperliquid_balances(info_url, &self.owner, coin)
            }
            BalanceSource::Kraken {
                rest_url,
                base,
                quote,
                creds,
            } => {
                let (base_amount, quote_amount) =
                    crate::kraken::read_balances_blocking(rest_url, creds, base, quote)
                        .map_err(EvmError::new)?;
                Ok(vec![
                    WalletBalance {
                        asset: base.clone(),
                        amount: base_amount,
                        kind: "deposited".into(),
                    },
                    WalletBalance {
                        asset: quote.clone(),
                        amount: quote_amount,
                        kind: "deposited".into(),
                    },
                ])
            }
            BalanceSource::Travix {
                rest_url,
                pair_name,
                instrument,
                private_key_hex,
            } => crate::travix::rest::read_wallet_balances(
                rest_url,
                pair_name,
                instrument,
                private_key_hex,
            ),
            BalanceSource::Atlas {
                api_url,
                market_id,
                instrument,
            } => read_atlas_balances(api_url, &self.owner, *market_id, instrument),
            BalanceSource::Lighter {
                rest_url,
                market_index,
                instrument,
            } => lighter::read_lighter_balances(rest_url, &self.owner, *market_index, instrument),
            BalanceSource::Okx {
                rest_url,
                inst_id,
                credentials,
            } => okx::read_okx_balances(rest_url, inst_id, credentials),
            BalanceSource::Binance {
                rest_url,
                category,
                symbol,
                base,
                quote,
                api_key,
                api_secret,
            } => binance::read_binance_balances(
                rest_url, *category, symbol, base, quote, api_key, api_secret,
            ),
            BalanceSource::Bybit {
                rest_url,
                category,
                symbol,
                base,
                quote,
                api_key,
                api_secret,
            } => crate::bybit::balances::read_bybit_balances(
                rest_url, *category, symbol, base, quote, api_key, api_secret,
            ),
            BalanceSource::Coinbase {
                rest_url,
                base_currency,
                quote_currency,
                signer,
            } => {
                let (base, quote) = crate::coinbase::fetch_spot_balances_blocking(
                    rest_url,
                    base_currency,
                    quote_currency,
                    signer,
                )
                .map_err(EvmError::new)?;
                Ok(vec![
                    WalletBalance {
                        asset: base_currency.clone(),
                        amount: base.to_string(),
                        kind: "deposited".to_owned(),
                    },
                    WalletBalance {
                        asset: quote_currency.clone(),
                        amount: quote.to_string(),
                        kind: "deposited".to_owned(),
                    },
                ])
            }
            BalanceSource::Kuru2 { market, account_id } => {
                self.read_kuru2_balances(&self.owner, market, *account_id)
            }
            BalanceSource::Crystal {
                market,
                router,
                deposited,
            } => self.read_crystal_balances(&self.owner, market, router, *deposited),
            BalanceSource::Clmm(clmm) => {
                let rpc = self
                    .rpc
                    .as_ref()
                    .ok_or_else(|| EvmError::new("Balance RPC is not configured"))?;
                crate::clmm::balances::read_clmm_executor_balances(rpc, clmm)
            }
            BalanceSource::Perpl {
                exchange,
                market_id,
                instrument,
            } => self.read_perpl_balances(&self.owner, exchange, *market_id, instrument),
        }
    }

    /// MON held directly by the account, which pays gas; `None` for venues
    /// that send no transactions (HelloTrade, Hyperliquid, Lighter).
    pub fn native_balance(&self) -> Result<Option<String>> {
        let Some(rpc) = &self.rpc else {
            return Ok(None);
        };
        let wei = rpc.hex_u128("eth_getBalance", serde_json::json!([self.owner, "latest"]))?;
        decimal_amount(BigUint::from(wei), NATIVE_DECIMALS).map(Some)
    }
}

pub(crate) fn decimal_amount(raw: BigUint, decimals: u32) -> Result<String> {
    if decimals > 36 {
        return Err(EvmError::new("Token decimals out of range"));
    }
    Ok(crate::units::format_biguint_decimal(&raw, decimals))
}

// Use fixed-point arithmetic when adding positions from separate margin accounts.
pub(crate) fn decimal_units(text: &str) -> Result<BigInt> {
    let unsigned = text
        .strip_prefix('-')
        .or_else(|| text.strip_prefix('+'))
        .unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty()
        || fraction.len() > 36
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(EvmError::new("position size invalid"));
    }
    let digits = format!("{whole}{fraction:0<36}");
    let amount = BigInt::parse_bytes(digits.as_bytes(), 10)
        .ok_or_else(|| EvmError::new("position size invalid"))?;
    Ok(if text.starts_with('-') {
        -amount
    } else {
        amount
    })
}

#[cfg(test)]
mod tests;
