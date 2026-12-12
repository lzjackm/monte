//! One live strategy per wallet.
//!
//! Each strategy trades with its own key (`STRATEGY_PRIVATE_KEY`). A second
//! strategy started with the same key would race the first for nonces and net
//! both positions into one balance, so a live venue claims an exclusive lock on
//! its signer address before it trades, and refuses to start if another
//! process holds it.
//!
//! A venue whose funds sit in an account other signers may trade (KURU2
//! through Kuru Relay, Hyperliquid through API wallets, Lighter through API
//! keys) also claims that
//! account, so two strategies with different keys cannot share one balance.
//!
//! A strategy trading several venues may sign for two of them with one key
//! where their nonces cannot collide (see `monte_config::KeyUse`), so a
//! process's second claim of a name it already holds succeeds.

use crate::RuntimeBuildError;
use monte_market_data::process_lock::{self, LockError};
use std::{
    collections::BTreeSet,
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// The names this process holds. A lock belongs to its open file, so the
/// process's own second attempt would find it held.
static HELD: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Overrides where wallet locks live.
pub const WALLET_LOCK_DIR_ENV: &str = "MONTE_WALLET_LOCK_DIR";
const DEFAULT_WALLET_LOCK_DIR: &str = "/run/monte-wallets";

/// Claim `address` for this process until it exits. A second claim from this
/// process succeeds: config and startup checks decide which of a strategy's
/// venues may share a key.
pub fn claim(address: &str) -> Result<(), RuntimeBuildError> {
    let address = address.to_ascii_lowercase();
    claim_named(&address, |holder| {
        format!(
            "wallet {address} is already trading under {holder}. Each strategy needs its own \
             STRATEGY_PRIVATE_KEY; give this one a separate wallet or stop the other first."
        )
    })
}

/// Claim the trading account `account` (for example `kuru2-143-account-12`)
/// for this process until it exits.
pub fn claim_account(account: &str) -> Result<(), RuntimeBuildError> {
    claim_named(account, |holder| {
        format!(
            "account {account} is already trading under {holder}. Each strategy needs its own \
             account; onboard this one onto a separate root or stop the other first."
        )
    })
}

/// Claim the Hyperliquid account `account` for this process until it exits.
/// Each API wallet the account approves has a key of its own, so the signer's
/// claim alone would let two strategies trade one account.
pub fn claim_hyperliquid_account(account: &str) -> Result<(), RuntimeBuildError> {
    let account = account.to_ascii_lowercase();
    claim_named(&format!("hyperliquid-{account}"), |holder| {
        format!(
            "Hyperliquid account {account} is already trading under {holder}. Each strategy \
             needs its own account; give this one a separate account or stop the other first."
        )
    })
}

/// Claim Travix wallet `account` for this process until it exits.
pub fn claim_travix_account(account: &str) -> Result<(), RuntimeBuildError> {
    let account = account.to_ascii_lowercase();
    claim_named(&format!("travix-{account}"), |holder| {
        format!(
            "Travix account {account} is already trading under {holder}. Each strategy \
             needs its own account; give this one a separate account or stop the other first."
        )
    })
}

/// Claim nonce channel `channel` of ATLAS instruction key `key` for this
/// process until it exits: a channel's nonces are one writer's.
pub fn claim_atlas_key_channel(key: &str, channel: u8) -> Result<(), RuntimeBuildError> {
    let key = key.to_ascii_lowercase();
    claim_named(&format!("atlas-{key}-channel-{channel}"), |holder| {
        format!(
            "ATLAS key {key} channel {channel} is already trading under {holder}. Each \
             strategy on one key needs its own nonce_channel."
        )
    })
}

/// Claim market `market_id` of ATLAS account `account` for this process
/// until it exits: the position there is one strategy's.
pub fn claim_atlas_account_market(account: &str, market_id: u64) -> Result<(), RuntimeBuildError> {
    let account = account.to_ascii_lowercase();
    claim_named(&format!("atlas-{account}-market-{market_id}"), |holder| {
        format!(
            "ATLAS account {account} already trades market {market_id} under {holder}. Each \
             strategy needs its own account or market."
        )
    })
}

/// Claim Lighter API key `api_key_index` of account `account_index` for this
/// process until it exits: its transaction nonces are one sender's.
pub fn claim_lighter_api_key(
    account_index: i64,
    api_key_index: u8,
) -> Result<(), RuntimeBuildError> {
    claim_named(
        &format!("lighter-{account_index}-key-{api_key_index}"),
        |holder| {
            format!(
                "Lighter API key {api_key_index} of account {account_index} is already trading \
                 under {holder}. Each strategy needs its own API key; give this one another \
                 key or stop the other first."
            )
        },
    )
}

/// Claim Lighter account `account_index` for this process until it exits.
/// An account can hold many API keys, so the key's claim alone would let two
/// strategies trade one account.
pub fn claim_lighter_account(account_index: i64) -> Result<(), RuntimeBuildError> {
    claim_named(&format!("lighter-{account_index}"), |holder| {
        format!(
            "Lighter account {account_index} is already trading under {holder}. Each strategy \
             needs its own account; give this one a separate account or stop the other first."
        )
    })
}

/// Claim Extended API key fingerprint `key_fp` for this process until it exits.
pub fn claim_extended_key(key_fp: &str) -> Result<(), RuntimeBuildError> {
    claim_named(&format!("extended-key-{key_fp}"), |holder| {
        format!(
            "Extended API key {key_fp} is already trading under {holder}. Each strategy \
             needs its own sub-account and API key; give this one a separate sub-account or stop the other first."
        )
    })
}

/// Claim Extended Starknet account public key fingerprint for this process until it exits.
/// An Extended sub-account can hold multiple API keys, so locking the Stark account key
/// prevents two API keys on the same sub-account from trading concurrently.
pub fn claim_extended_account(pub_fp: &str) -> Result<(), RuntimeBuildError> {
    claim_named(&format!("extended-account-{pub_fp}"), |holder| {
        format!(
            "Extended Stark account {pub_fp} is already trading under {holder}. Each strategy \
             needs its own sub-account; stop the other first."
        )
    })
}

/// Claim Extended `l2Vault` ID for this process until it exits.
pub fn claim_extended_vault(l2_vault: u32) -> Result<(), RuntimeBuildError> {
    claim_named(&format!("extended-vault-{l2_vault}"), |holder| {
        format!(
            "Extended vault {l2_vault} is already trading under {holder}. Each strategy \
             needs its own sub-account; stop the other first."
        )
    })
}

/// Claim Polymarket API key fingerprint `key_fp` for this process until it exits.
pub fn claim_polymarket_key(key_fp: &str) -> Result<(), RuntimeBuildError> {
    claim_api_key("Polymarket", "polymarket-key", key_fp)
}

/// Claim Polymarket funder account address for this process until it exits when
/// it differs from the EOA signing key (Proxy, Gnosis Safe, or Deposit Wallet).
pub fn claim_polymarket_account(account: &str) -> Result<(), RuntimeBuildError> {
    let lower = account.trim().to_ascii_lowercase();
    claim_named(&format!("polymarket-account-{lower}"), |holder| {
        format!(
            "Polymarket funder account {lower} is already trading under {holder}. Each strategy \
             needs its own account; stop the other first."
        )
    })
}

fn claim_api_key(
    venue: &str,
    lock_prefix: &str,
    fingerprint: &str,
) -> Result<(), RuntimeBuildError> {
    claim_named(&format!("{lock_prefix}-{fingerprint}"), |holder| {
        format!(
            "{venue} API key ({fingerprint}) is already trading under {holder}. Each strategy \
             needs its own {venue} API key and account; stop the other first."
        )
    })
}

/// Claim a Kraken API key (by its non-secret SHA-256 fingerprint) for this
/// process until it exits: its REST nonces and spot balances belong to one
/// strategy.
pub fn claim_kraken_api_key(fingerprint: &str) -> Result<(), RuntimeBuildError> {
    claim_api_key("Kraken", "kraken-key", fingerprint)
}

/// Claim OKX API key `api_key` for this process until it exits so two
/// strategies cannot trade the same OKX API key concurrently. Uses a SHA-256
/// fingerprint so the raw API key is never written to the lock directory.
pub fn claim_okx_api_key(api_key: &str) -> Result<(), RuntimeBuildError> {
    let fp = monte_venues::okx::api_key_fingerprint(api_key);
    claim_api_key("OKX", "okx-key", &fp)
}

/// Claim OKX account / sub-account `uid` for this process until it exits.
/// An OKX account can hold several API keys, so locking the key alone would
/// allow two strategies with different keys to trade the same account.
pub fn claim_okx_account(uid: &str) -> Result<(), RuntimeBuildError> {
    let uid_id: String = uid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    claim_named(&format!("okx-uid-{uid_id}"), |holder| {
        format!(
            "OKX account {uid} is already trading under {holder}. Each strategy needs its own \
             sub-account; give this one a separate sub-account or stop the other first."
        )
    })
}

/// Claim a Binance API key (by its non-secret SHA-256 fingerprint) for this
/// process until it exits so two live strategies cannot share one key.
pub fn claim_binance_api_key(api_key: &str) -> Result<(), RuntimeBuildError> {
    let fp = monte_venues::strategy_key::api_key_fingerprint(api_key);
    claim_api_key("Binance", "binance-key", &fp)
}

/// Claim a Binance account (by category and numeric `uid`) for this process
/// until it exits so two strategies with different API keys cannot share one
/// Binance account.
pub fn claim_binance_account(category: &str, uid: u64) -> Result<(), RuntimeBuildError> {
    claim_named(&format!("binance-{category}-account-{uid}"), |holder| {
        format!(
            "Binance {category} account {uid} is already trading under {holder}. Each strategy \
             needs its own account; give this one a separate account or stop the other first."
        )
    })
}

/// Claim a Bybit API key for this process until it exits. Uses a SHA-256
/// fingerprint so the raw API key is never written to the lock directory.
pub fn claim_bybit_api_key(api_key: &str) -> Result<(), RuntimeBuildError> {
    let fp = monte_venues::strategy_key::api_key_fingerprint(api_key);
    claim_api_key("Bybit", "bybit-key", &fp)
}

/// Claim Bybit account UID `uid` for this process until it exits. One account
/// can hold many API keys, so the key's claim alone would let two strategies
/// trade one account.
pub fn claim_bybit_account(uid: &str) -> Result<(), RuntimeBuildError> {
    if uid.is_empty()
        || !uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(RuntimeBuildError::Venue(format!(
            "wallet lock: invalid Bybit account UID {uid:?}"
        )));
    }
    claim_named(&format!("bybit-uid-{uid}"), |holder| {
        format!(
            "Bybit account {uid} is already trading under {holder}. Each strategy needs its own \
             subaccount; give this one a separate subaccount or stop the other first."
        )
    })
}

/// Claim Coinbase CDP API key `api_key_name` for this process until it exits.
/// Uses a SHA-256 fingerprint for the lock filename so raw key names are not
/// written to the lock directory.
pub fn claim_coinbase_api_key(api_key_name: &str) -> Result<(), RuntimeBuildError> {
    let fp = monte_venues::strategy_key::api_key_fingerprint(api_key_name);
    claim_api_key("Coinbase", "coinbase-key", &fp)
}

/// Claim Coinbase portfolio `portfolio_id` for this process until it exits.
/// Multiple CDP API keys can share one Coinbase portfolio, so locking the
/// portfolio prevents two strategies with different keys from cancelling each
/// other's orders or netting fills into the same base balance.
pub fn claim_coinbase_portfolio(portfolio_id: &str) -> Result<(), RuntimeBuildError> {
    let trimmed = portfolio_id.trim();
    let fp = monte_venues::strategy_key::api_key_fingerprint(trimmed);
    claim_named(&format!("coinbase-portfolio-{fp}"), |holder| {
        format!(
            "Coinbase portfolio {trimmed} is already trading under {holder}. Each strategy \
             needs its own portfolio; give this one a separate portfolio or stop the other first."
        )
    })
}

fn claim_named(name: &str, held: impl Fn(&str) -> String) -> Result<(), RuntimeBuildError> {
    validate_lock_name(name)?;
    let mut held_here = HELD.lock().unwrap_or_else(|error| error.into_inner());
    if held_here.contains(name) {
        return Ok(());
    }
    let dir = env::var_os(WALLET_LOCK_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_WALLET_LOCK_DIR));
    let file = acquire(&dir, name, held)?;
    process_lock::hold_for_process(file)
        .map_err(|error| RuntimeBuildError::Venue(format!("wallet lock: {error:#}")))?;
    held_here.insert(name.to_owned());
    Ok(())
}

fn validate_lock_name(name: &str) -> Result<(), RuntimeBuildError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\0')
    {
        return Err(RuntimeBuildError::Venue(format!(
            "wallet lock: invalid lock name {name:?}"
        )));
    }
    Ok(())
}

fn acquire(
    dir: &Path,
    name: &str,
    held: impl Fn(&str) -> String,
) -> Result<fs::File, RuntimeBuildError> {
    validate_lock_name(name)?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(dir).map_err(|error| {
        RuntimeBuildError::Venue(format!(
            "wallet lock: failed to create {}: {error}",
            dir.display()
        ))
    })?;
    match process_lock::try_exclusive(&dir.join(format!("{name}.lock"))) {
        Ok(file) => Ok(file),
        Err(LockError::Other(error)) => {
            Err(RuntimeBuildError::Venue(format!("wallet lock: {error:#}")))
        }
        Err(LockError::Held { holder }) => Err(RuntimeBuildError::Venue(held(&holder))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_held_by_another_claim_is_refused_with_its_holder() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("monte-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _first = acquire(&dir, "kuru2-143-account-12", |_| unreachable!()).unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o700, "newly created wallet lock dir must be 0700");
        let error = acquire(&dir, "kuru2-143-account-12", |holder| {
            format!("held by {holder}")
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("held by pid"), "{error}");
        // A different account is free.
        acquire(&dir, "kuru2-143-account-13", |_| unreachable!()).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_world_writable_wallet_lock_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("monte-unsafe-lock-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o1777)).unwrap();
        let error = acquire(&dir, "0xwallet", |_| unreachable!())
            .unwrap_err()
            .to_string();
        assert!(error.contains("unsafe mode"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_invalid_lock_names() {
        let dir = std::env::temp_dir().join(format!("monte-invalid-name-{}", std::process::id()));
        for bad in ["", ".", "..", "../escape", "a/b", "bad\0name"] {
            let error = acquire(&dir, bad, |_| unreachable!())
                .unwrap_err()
                .to_string();
            assert!(error.contains("invalid lock name"), "name={bad:?}: {error}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Two venues of one strategy signing with one key both claim it.
    #[test]
    fn a_process_claims_a_name_it_already_holds() {
        let dir = std::env::temp_dir().join(format!("monte-reclaim-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // SAFETY: only this test sets the variable.
        unsafe { env::set_var(WALLET_LOCK_DIR_ENV, &dir) };
        let name = "0xreclaim-test-wallet";
        claim_named(name, |_| unreachable!()).unwrap();
        claim_named(name, |holder| format!("held by {holder}")).unwrap();
        // Another process would still find it held.
        let error = acquire(&dir, name, |holder| format!("held by {holder}"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("held by pid"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }
}
