//! The owner key's `setInstructionKey` bind of the strategy's instruction
//! key, prepared for a browser wallet to sign: the owner's private key never
//! reaches this code.
//!
//! [`BindRequest::typed_data`] is what `eth_signTypedData_v4` takes; the
//! wallet returns `r ‖ s ‖ v`, and [`BindRequest::envelope`] checks that it
//! recovers the owner and wraps it into the Typed envelope the venue takes:
//! with `atlas.sendWalletReadyRequest` (`enableTrading`, a wallet's first
//! bind, whose statements accept the Terms of Use) or
//! `atlas.sendRawTransaction` (a further bind on an active wallet), both
//! over HTTP `POST /seq/tx`.

use super::signing::{
    Address, Command, Digest32, InstructionKeyScope, MAINNET_CHAIN_ID, Nonce, NonceMode,
    SetInstructionKeyBind, keccak256, transaction_bytes, typed_envelope,
};
pub use super::typed::Statement;
use super::typed::{
    bind_struct_hash, bind_types, statements_hash, transaction_domain, transaction_domain_json,
};
use crate::evm::eip712::typed_data_digest;
use crate::evm::hex::{hex_data, parse_hex_bytes};
use serde_json::{Value, json};

/// Everything the owner signs.
#[derive(Clone, Debug)]
pub struct BindRequest {
    /// The owner key's address, which signs.
    pub owner: Address,
    /// The wallet's main account: the transaction's authority.
    pub authority: Address,
    /// The account the key trades for: the main account or a sub-account.
    pub account: Address,
    pub instruction_key: Address,
    pub scope: InstructionKeyScope,
    pub nonce_mode: NonceMode,
    /// The owner slot's next gapless nonce: `ownerKeyNonce + 1` from
    /// `atlas.getKeys`, or 1 for a new wallet.
    pub gapless_nonce: u64,
    /// Unix seconds, at most 14 days ahead.
    pub expires_at: u64,
    pub statements: Vec<Statement>,
    /// The EIP-712 domain's chain ID: the wallet's own chain, so it signs
    /// without switching networks. The envelope carries it.
    pub domain_chain_id: u64,
}

impl BindRequest {
    fn bind(&self) -> SetInstructionKeyBind {
        SetInstructionKeyBind {
            account: self.account,
            instruction_key: self.instruction_key,
            scope: self.scope,
            perp_bps_cap: 0,
            spot_bps_cap: 0,
            nonce_mode: self.nonce_mode,
            statements: statements_hash(&self.statements),
        }
    }

    fn nonce(&self) -> Nonce {
        Nonce::Gapless {
            nonce: self.gapless_nonce,
            expires_at: self.expires_at,
        }
    }

    /// The digest the owner's signature is over: also the bind's `txId`.
    pub fn digest(&self) -> Result<Digest32, String> {
        let hash = bind_struct_hash(
            MAINNET_CHAIN_ID,
            &self.authority,
            &self.owner,
            self.nonce(),
            &self.bind(),
        )?;
        Ok(typed_data_digest(
            &transaction_domain(self.domain_chain_id),
            &hash,
        ))
    }

    /// The typed data a wallet's `eth_signTypedData_v4` signs, which hashes
    /// to [`Self::digest`].
    pub fn typed_data(&self) -> Value {
        let statements: Vec<Value> = self
            .statements
            .iter()
            .map(|line| json!({"label": line.label, "value": line.value}))
            .collect();
        json!({
            "types": bind_types(),
            "primaryType": "AtlasTransaction",
            "domain": transaction_domain_json(self.domain_chain_id),
            "message": {
                "txType": 0,
                "sigSuite": "0x11",
                "transaction": {
                    "chainId": MAINNET_CHAIN_ID,
                    "authority": hex_data(self.authority),
                    "signer": hex_data(self.owner),
                    "nonce": {
                        "Gapless": true,
                        "gapless_nonce": self.gapless_nonce.to_string(),
                        "expires_at": self.expires_at.to_string(),
                    },
                    "selector": "0xef2b",
                    "command": {
                        "account": hex_data(self.account),
                        "instructionKey": hex_data(self.instruction_key),
                        "change": {
                            "Bind": true,
                            "scope": self.scope.code(),
                            "builderFeeCap": {"perpBps": "0", "spotBps": "0"},
                            "nonceMode": self.nonce_mode.code(),
                            "statements": statements,
                        },
                    },
                },
            },
        })
    }

    /// The signed envelope, `0x` hex, from the wallet's `signature` (`r ‖ s
    /// ‖ v` hex, `v` 0, 1, 27 or 28). Refuses a signature that does not
    /// recover the owner over [`Self::digest`], or whose `s` is high.
    pub fn envelope(&self, signature: &str) -> Result<String, String> {
        let mut signature: [u8; 65] = parse_hex_bytes(signature.trim())
            .map_err(|error| format!("the signature is not 65 bytes of hex: {error}"))?;
        signature[64] = match signature[64] {
            0 | 27 => 0,
            1 | 28 => 1,
            other => return Err(format!("the signature's v is {other}, not 0, 1, 27 or 28")),
        };
        let half_order: [u8; 32] =
            parse_hex_bytes("7fffffffffffffffffffffffffffffff5d576e7357a4501ddfe92f46681b20a0")
                .expect("constant");
        if signature[32..64] > half_order[..] {
            return Err("the signature's s is above half the group order".to_owned());
        }
        let digest = self.digest()?;
        let recovered = recover(&digest, &signature)?;
        if recovered != self.owner {
            return Err(format!(
                "the signature recovers {}, not the owner {}; check the owner and every field",
                hex_data(recovered),
                hex_data(self.owner)
            ));
        }
        let transaction = transaction_bytes(
            MAINNET_CHAIN_ID,
            &self.authority,
            &self.owner,
            self.nonce(),
            &Command::SetInstructionKeyBind(self.bind()),
        );
        Ok(hex_data(typed_envelope(
            &transaction,
            self.domain_chain_id,
            &signature,
        )))
    }

    /// The JSON-RPC request for `POST /seq/tx` that submits `envelope`: an
    /// `enableTrading` wallet-ready request when the statements carry the
    /// terms, a plain `atlas.sendRawTransaction` otherwise.
    pub fn request(&self, envelope: &str) -> Value {
        if self.statements.is_empty() {
            return json!({"jsonrpc": "2.0", "id": 1, "method": "atlas.sendRawTransaction",
                          "params": [envelope]});
        }
        let statements: Vec<Value> = self
            .statements
            .iter()
            .map(|line| json!({"label": line.label, "value": line.value}))
            .collect();
        json!({"jsonrpc": "2.0", "id": 1, "method": "atlas.sendWalletReadyRequest",
               "params": ["enableTrading", envelope, statements]})
    }
}

/// The address whose key made `signature` (`v` 0 or 1) over `digest`.
fn recover(digest: &Digest32, signature: &[u8; 65]) -> Result<Address, String> {
    use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
    use secp256k1::{Message, SECP256K1};
    let id = RecoveryId::try_from(i32::from(signature[64])).map_err(|error| error.to_string())?;
    let signature = RecoverableSignature::from_compact(&signature[..64], id)
        .map_err(|error| format!("the signature is malformed: {error}"))?;
    let key = SECP256K1
        .recover_ecdsa(Message::from_digest(*digest), &signature)
        .map_err(|error| format!("the signature recovers no key: {error}"))?;
    let hash = keccak256(&key.serialize_uncompressed()[1..]);
    let mut address = [0; 20];
    address.copy_from_slice(&hash[12..]);
    Ok(address)
}

/// The statements of a wallet's first bind: acceptance of the terms in force
/// (`atlas.getTerms`: `id`, `version`, `contentHash`), then the request kind.
pub fn enable_trading_statements(
    terms_id: &str,
    terms_version: &str,
    content_hash: &str,
) -> Vec<Statement> {
    vec![
        Statement {
            label: "Atlas Terms of Use".to_owned(),
            value: format!("{terms_id}@{terms_version} {content_hash}"),
        },
        Statement {
            label: "Request".to_owned(),
            value: "enableTrading".to_owned(),
        },
    ]
}

/// An address from `0x` and 40 hex digits.
pub fn parse_address(text: &str) -> Result<Address, String> {
    parse_hex_bytes(text.trim()).map_err(|error| format!("{text} is not an address: {error}"))
}

#[cfg(test)]
mod tests {
    use super::super::signing::InstructionKey;
    use super::super::signing::tests::{TEST_ADDRESS, TEST_KEY, bytes};
    use super::*;

    /// A first bind by the test key (Hardhat's first account) as owner, of
    /// Hardhat's second account as the instruction key.
    fn request(domain_chain_id: u64) -> BindRequest {
        let owner = bytes::<20>(TEST_ADDRESS);
        BindRequest {
            owner,
            authority: owner,
            account: owner,
            instruction_key: bytes("0x70997970c51812dc3a010c7d01b50e0d17dc79c8"),
            scope: InstructionKeyScope::Full,
            nonce_mode: NonceMode::Increasing,
            gapless_nonce: 1,
            expires_at: 1_800_000_000,
            statements: enable_trading_statements(
                "atlas-terms-of-use",
                "1",
                &format!("0x{}", "ab".repeat(32)),
            ),
            domain_chain_id,
        }
    }

    /// The owner's signature over the digest, as a wallet returns it.
    fn owner_signature(request: &BindRequest) -> String {
        let key = InstructionKey::new(TEST_KEY).unwrap();
        hex_data(key.sign_digest(&request.digest().unwrap()))
    }

    /// The Typed envelope is `0x00 0x11 ‖ transaction ‖ domain chain ID (u64)
    /// ‖ 0x41 ‖ signature`, the transaction being the bind under the owner's
    /// gapless nonce.
    #[test]
    fn a_signed_bind_wraps_into_the_typed_envelope() {
        let request = request(1);
        let signature = owner_signature(&request);
        let envelope = request.envelope(&signature).unwrap();
        let transaction = transaction_bytes(
            MAINNET_CHAIN_ID,
            &request.authority,
            &request.owner,
            request.nonce(),
            &Command::SetInstructionKeyBind(request.bind()),
        );
        assert_eq!(
            envelope,
            format!(
                "0x0011{}{}41{}",
                &hex_data(&transaction)[2..],
                "0000000000000001",
                &signature[2..]
            )
        );
        // A wallet's v of 27 or 28 is the same signature.
        let v = u8::from_str_radix(&signature[signature.len() - 2..], 16).unwrap();
        let wallet = format!("{}{:02x}", &signature[..signature.len() - 2], v + 27);
        assert_eq!(request.envelope(&wallet).unwrap(), envelope);
        let body = request.request(&envelope);
        assert_eq!(body["method"], "atlas.sendWalletReadyRequest");
        assert_eq!(body["params"][0], "enableTrading");
        assert_eq!(body["params"][2][1]["value"], "enableTrading");
    }

    /// The typed data carries the fields the digest hashes; numbers it
    /// writes as strings compare equal either way in `eth_signTypedData_v4`.
    #[test]
    fn the_typed_data_names_the_bind() {
        let typed = request(1).typed_data();
        let message = &typed["message"]["transaction"];
        assert_eq!(typed["primaryType"], "AtlasTransaction");
        assert_eq!(message["selector"], "0xef2b");
        assert_eq!(message["command"]["change"]["scope"], 3);
        assert_eq!(message["command"]["change"]["nonceMode"], 1);
        assert_eq!(message["nonce"]["gapless_nonce"], "1");
        assert_eq!(
            message["command"]["change"]["statements"][0]["value"],
            format!("atlas-terms-of-use@1 0x{}", "ab".repeat(32))
        );
        assert_eq!(typed["types"]["KeyChange_Bind"][4]["type"], "Statement[]");
        assert_eq!(typed["domain"]["chainId"], 1);
    }

    /// A signature over another domain chain ID, or by another key, does not
    /// recover the owner.
    #[test]
    fn a_signature_by_another_key_or_domain_is_refused() {
        let signature = owner_signature(&request(1));
        let error = request(33_003).envelope(&signature).unwrap_err();
        assert!(error.contains("not the owner"), "{error}");
        let other = InstructionKey::new(&"11".repeat(32)).unwrap();
        let request = request(1);
        let error = request
            .envelope(&hex_data(other.sign_digest(&request.digest().unwrap())))
            .unwrap_err();
        assert!(error.contains("not the owner"), "{error}");
        assert!(request.envelope("0x1234").is_err());
    }
}
