//! Bind a strategy's ATLAS instruction key to an account, signed by the
//! account owner in a browser wallet (Rabby, MetaMask): this tool never sees
//! the owner key, and sends nothing.
//!
//! ```text
//! # 1. Print the EIP-712 typed data and a console snippet the wallet signs:
//! atlas_bind_key typed-data --owner 0xOWNER --key 0xKEY --nonce 1 \
//!     --expires-at 1800000000 [--account 0xACCOUNT] \
//!     [--terms atlas-terms-of-use@VERSION 0xCONTENTHASH] [--domain-chain-id 1]
//! # 2. Turn the wallet's signature into the request that submits the bind:
//! atlas_bind_key envelope <the same arguments> --signature 0xSIG
//! ```
//!
//! `--key` is the instruction key's address (derived from its private key;
//! only the address is needed here). `--nonce` is the owner
//! key's next gapless nonce: 1 for a new wallet, else `ownerKeyNonce + 1`
//! from `atlas.getKeys`. `--expires-at` is Unix seconds, at most 14 days
//! ahead. A new wallet's first bind accepts the Terms of Use in force
//! (`atlas.getTerms`: `id@version contentHash`) with `--terms`, and is sent
//! as `atlas.sendWalletReadyRequest` (`enableTrading`); a further bind on an
//! active wallet carries no terms and is sent as `atlas.sendRawTransaction`.
//! Both go to `POST https://api.atlas.layerzero.network/seq/tx`.
//!
//! The bind gives the key the Full scope, increasing nonces (what order
//! entry requires), and no builder fee. `--domain-chain-id` is the EIP-712
//! domain's chain ID, the wallet's current chain (1, Ethereum, by default),
//! so the wallet signs without switching networks; the envelope carries it.

use monte_venues::atlas::bind::{BindRequest, enable_trading_statements, parse_address};
use monte_venues::atlas::{InstructionKeyScope, NonceMode};
use std::env;
use std::process::ExitCode;

const USAGE: &str = "usage: atlas_bind_key typed-data|envelope --owner ADDRESS --key ADDRESS \
    --nonce N --expires-at UNIX_SECONDS [--account ADDRESS] [--authority ADDRESS] \
    [--terms ID@VERSION CONTENT_HASH] [--domain-chain-id ID] [--signature HEX]";

/// The longest an owner request may be signed ahead of its expiry.
const MAX_EXPIRY_S: u64 = 14 * 24 * 60 * 60;

fn main() -> ExitCode {
    match run(env::args().skip(1).collect()) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<String, String> {
    let mut args = args.into_iter();
    let command = args.next().ok_or(USAGE)?;
    let (mut owner, mut key, mut account, mut authority) = (None, None, None, None);
    let (mut nonce, mut expires_at, mut terms, mut signature) = (None, None, None, None);
    let mut domain_chain_id = 1u64;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{arg} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--owner" => owner = Some(parse_address(&value()?)?),
            "--key" => key = Some(parse_address(&value()?)?),
            "--account" => account = Some(parse_address(&value()?)?),
            "--authority" => authority = Some(parse_address(&value()?)?),
            "--nonce" => nonce = Some(number(&value()?)?),
            "--expires-at" => expires_at = Some(number(&value()?)?),
            "--domain-chain-id" => domain_chain_id = number(&value()?)?,
            "--signature" => signature = Some(value()?),
            "--terms" => {
                let version = value()?;
                let content_hash = value()?;
                let (id, version) = version
                    .split_once('@')
                    .ok_or("--terms takes ID@VERSION then the content hash")?;
                terms = Some(enable_trading_statements(id, version, &content_hash));
            }
            "--help" | "-h" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    let owner = owner.ok_or("--owner is required")?;
    let expires_at = expires_at.ok_or("--expires-at is required")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_secs();
    if expires_at <= now || expires_at > now + MAX_EXPIRY_S {
        return Err(format!(
            "--expires-at {expires_at} must be after now ({now}) and at most 14 days ahead"
        ));
    }
    let request = BindRequest {
        owner,
        authority: authority.unwrap_or(owner),
        account: account.unwrap_or(owner),
        instruction_key: key.ok_or("--key is required")?,
        scope: InstructionKeyScope::Full,
        nonce_mode: NonceMode::Increasing,
        gapless_nonce: nonce.ok_or("--nonce is required")?,
        expires_at,
        statements: terms.unwrap_or_default(),
        domain_chain_id,
    };
    match command.as_str() {
        "typed-data" => typed_data(&request),
        "envelope" => envelope(&request, &signature.ok_or("--signature is required")?),
        _ => Err(USAGE.to_owned()),
    }
}

fn number(text: &str) -> Result<u64, String> {
    text.parse()
        .map_err(|_| format!("{text} is not a whole number"))
}

fn typed_data(request: &BindRequest) -> Result<String, String> {
    let typed = request.typed_data();
    let owner = monte_venues::evm::hex::hex_data(request.owner);
    let digest = monte_venues::evm::hex::hex_data(request.digest()?);
    let json = serde_json::to_string(&typed).map_err(|error| error.to_string())?;
    Ok(format!(
        "Typed data for eth_signTypedData_v4 (digest {digest}):\n{}\n\n\
         In the browser console of any page with the owner's wallet connected:\n\
         await ethereum.request({{method: 'eth_requestAccounts'}});\n\
         await ethereum.request({{method: 'eth_signTypedData_v4', params: ['{owner}', \
         JSON.stringify({json})]}})\n\n\
         Then run `atlas_bind_key envelope` with the same arguments and --signature.",
        serde_json::to_string_pretty(&typed).map_err(|error| error.to_string())?
    ))
}

fn envelope(request: &BindRequest, signature: &str) -> Result<String, String> {
    let envelope = request.envelope(signature)?;
    let body = request.request(&envelope);
    Ok(format!(
        "Signed bind (txId {}):\n{envelope}\n\nSubmit it:\n\
         curl -s https://api.atlas.layerzero.network/seq/tx -H 'content-type: application/json' \
         -d '{body}'",
        monte_venues::evm::hex::hex_data(request.digest()?)
    ))
}
