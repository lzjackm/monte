//! The EIP-712 digests ATLAS takes besides Opaque transactions: the owner
//! key's `setInstructionKey` bind (Typed only), and the first frame of the
//! trading websocket.
//!
//! Both domains are `EIP712Domain(string name,string version,uint256
//! chainId,bytes32 salt)` with name `atlas` and version `1`. A transaction
//! signs under the salt `keccak256("atlas")`, a message (the handshake)
//! under `keccak256("atlas/message")`. The domain's `chainId` is the
//! signer's choice (a browser wallet's own chain) and the Typed envelope
//! carries it; it is separate from the transaction's ATLAS chain ID.

use super::signing::{
    Address, Digest32, Nonce, SetInstructionKeyBind, TRANSACTION_SALT, keccak256,
};
use crate::evm::abi::{Word, address_word, int_word, uint_word};
use crate::evm::eip712::{struct_hash, typed_data_digest};

/// `keccak256("atlas/message")`.
pub(crate) fn message_salt() -> Digest32 {
    keccak256("atlas/message")
}

const DOMAIN_TYPE: &str = "EIP712Domain(string name,string version,uint256 chainId,bytes32 salt)";
pub(crate) const DOMAIN_NAME: &str = "atlas";
pub(crate) const DOMAIN_VERSION: &str = "1";

pub(crate) fn domain_separator(chain_id: u64, salt: &Digest32) -> Word {
    struct_hash(
        DOMAIN_TYPE,
        &[
            keccak256(DOMAIN_NAME),
            keccak256(DOMAIN_VERSION),
            uint_word(u128::from(chain_id)),
            *salt,
        ],
    )
}

/// A `bytesN` value, left-aligned in its word.
fn bytes_word(bytes: &[u8]) -> Word {
    let mut word = [0; 32];
    word[..bytes.len()].copy_from_slice(bytes);
    word
}

/// `purpose` of the trading websocket's handshake.
pub(crate) const HANDSHAKE_PURPOSE: &str = "gateway-rest/ws/v2";
const HANDSHAKE_TYPE: &str =
    "RetailWsHandshake(string purpose,address accountAddress,uint64 nonce,uint64 tsMs)";

/// What a key bound to `account` (or its owner key) signs as the first frame
/// of `/seq/ws`, under the message domain at `chain_id`.
pub(crate) fn handshake_digest(account: &Address, nonce: u64, ts_ms: u64, chain_id: u64) -> Word {
    let hash = struct_hash(
        HANDSHAKE_TYPE,
        &[
            keccak256(HANDSHAKE_PURPOSE),
            address_word(account),
            uint_word(u128::from(nonce)),
            uint_word(u128::from(ts_ms)),
        ],
    );
    typed_data_digest(&domain_separator(chain_id, &message_salt()), &hash)
}

/// One line the owner reads and accepts with a bind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub label: String,
    pub value: String,
}

const STATEMENT_TYPE: &str = "Statement(string label,string value)";

/// The commitment a bind carries: `keccak256` of the statements' struct
/// hashes, concatenated; `keccak256("")` for none. It is also the EIP-712
/// value of the `Statement[]` field.
pub(crate) fn statements_hash(statements: &[Statement]) -> Digest32 {
    let mut joined = Vec::with_capacity(32 * statements.len());
    for statement in statements {
        joined.extend_from_slice(&struct_hash(
            STATEMENT_TYPE,
            &[keccak256(&statement.label), keccak256(&statement.value)],
        ));
    }
    keccak256(joined)
}

/// Each struct of the bind's typed form: its name and fields, as the type
/// string writes them.
const BIND_STRUCTS: [(&str, &str); 7] = [
    (
        "AtlasTransaction",
        "uint8 txType,bytes1 sigSuite,Transaction_Gapless_Bind transaction",
    ),
    ("BuilderFeeCap", "int64 perpBps,int64 spotBps"),
    (
        "KeyChange_Bind",
        "bool Bind,uint8 scope,BuilderFeeCap builderFeeCap,uint8 nonceMode,Statement[] statements",
    ),
    (
        "Nonce_Gapless",
        "bool Gapless,uint64 gapless_nonce,uint64 expires_at",
    ),
    (
        "SetInstructionKey_Bind",
        "address account,address instructionKey,KeyChange_Bind change",
    ),
    ("Statement", "string label,string value"),
    (
        "Transaction_Gapless_Bind",
        "uint32 chainId,address authority,address signer,Nonce_Gapless nonce,bytes2 selector,SetInstructionKey_Bind command",
    ),
];

/// EIP-712 `encodeType` of `primary` among `structs`: its definition, then
/// every struct it reaches, sorted by name.
fn encode_type(primary: &str, structs: &[(&str, &str)]) -> String {
    let fields_of = |name: &str| {
        structs
            .iter()
            .find(|(struct_name, _)| *struct_name == name)
            .map(|(_, fields)| *fields)
    };
    let mut reached: Vec<&str> = Vec::new();
    let mut pending = vec![primary];
    while let Some(name) = pending.pop() {
        for field in fields_of(name).unwrap_or_default().split(',') {
            let kind = field.split(' ').next().unwrap_or_default();
            let kind = kind.trim_end_matches("[]");
            if fields_of(kind).is_some() && kind != primary && !reached.contains(&kind) {
                reached.push(kind);
                pending.push(kind);
            }
        }
    }
    reached.sort_unstable();
    let mut out = String::new();
    for name in std::iter::once(primary).chain(reached) {
        out.push_str(name);
        out.push('(');
        out.push_str(fields_of(name).unwrap_or_default());
        out.push(')');
    }
    out
}

fn bind_struct(name: &str, fields: &[Word]) -> Word {
    struct_hash(&encode_type(name, &BIND_STRUCTS), fields)
}

/// The struct hash of a bind the owner key `signer` signs for the wallet
/// whose main account is `authority`, under its gapless nonce.
pub(crate) fn bind_struct_hash(
    chain_id: u32,
    authority: &Address,
    signer: &Address,
    nonce: Nonce,
    bind: &SetInstructionKeyBind,
) -> Result<Word, String> {
    let Nonce::Gapless { nonce, expires_at } = nonce else {
        return Err("an owner key signs a bind under its gapless nonce".to_owned());
    };
    let cap = bind_struct(
        "BuilderFeeCap",
        &[
            int_word(i128::from(bind.perp_bps_cap)),
            int_word(i128::from(bind.spot_bps_cap)),
        ],
    );
    let change = bind_struct(
        "KeyChange_Bind",
        &[
            uint_word(1),
            uint_word(u128::from(bind.scope.code())),
            cap,
            uint_word(u128::from(bind.nonce_mode.code())),
            bind.statements,
        ],
    );
    let command = bind_struct(
        "SetInstructionKey_Bind",
        &[
            address_word(&bind.account),
            address_word(&bind.instruction_key),
            change,
        ],
    );
    let nonce = bind_struct(
        "Nonce_Gapless",
        &[
            uint_word(1),
            uint_word(u128::from(nonce)),
            uint_word(u128::from(expires_at)),
        ],
    );
    let transaction = bind_struct(
        "Transaction_Gapless_Bind",
        &[
            uint_word(u128::from(chain_id)),
            address_word(authority),
            address_word(signer),
            nonce,
            bytes_word(&super::signing::SET_INSTRUCTION_KEY),
            command,
        ],
    );
    Ok(bind_struct(
        "AtlasTransaction",
        &[
            uint_word(0),
            bytes_word(&[super::signing::TYPED_SECP256K1]),
            transaction,
        ],
    ))
}

/// The EIP-712 `types` of the bind, `EIP712Domain` included, as
/// `eth_signTypedData_v4` takes them.
pub(crate) fn bind_types() -> serde_json::Value {
    let mut types = serde_json::Map::new();
    let fields = |list: &str| {
        list.split(',')
            .map(|field| {
                let (kind, name) = field.split_once(' ').expect("type and name");
                serde_json::json!({"name": name, "type": kind})
            })
            .collect::<Vec<_>>()
    };
    types.insert(
        "EIP712Domain".to_owned(),
        fields("string name,string version,uint256 chainId,bytes32 salt").into(),
    );
    for (name, list) in BIND_STRUCTS {
        types.insert(name.to_owned(), fields(list).into());
    }
    types.into()
}

/// The transaction domain at `chain_id`, as typed data names it.
pub(crate) fn transaction_domain_json(chain_id: u64) -> serde_json::Value {
    serde_json::json!({
        "name": DOMAIN_NAME,
        "version": DOMAIN_VERSION,
        "chainId": chain_id,
        "salt": crate::evm::hex::hex_data(TRANSACTION_SALT),
    })
}

/// The transaction domain's separator at `chain_id`.
pub(crate) fn transaction_domain(chain_id: u64) -> Word {
    domain_separator(chain_id, &TRANSACTION_SALT)
}

#[cfg(test)]
mod tests {
    use super::super::signing::tests::{TEST_ADDRESS, bytes};
    use super::super::signing::{InstructionKeyScope, MAINNET_CHAIN_ID, NonceMode};
    use super::*;

    fn hex(bytes: impl AsRef<[u8]>) -> String {
        crate::evm::hex::hex_data(bytes)
    }

    /// The domain separators the API docs give at domain chain ID 33003.
    #[test]
    fn domain_separators_are_the_docs() {
        assert_eq!(
            hex(transaction_domain(33_003)),
            "0xe0e97202f14bcda4ed7c24f5dded18d85650617ac46c68ce41061bd185143a47"
        );
        assert_eq!(
            hex(domain_separator(33_003, &message_salt())),
            "0x61127394f706a3eb01b1c79f18d9ae294317a81ef5fde3c10001ac64fae4c2f9"
        );
    }

    /// The docs' handshake example.
    #[test]
    fn the_handshake_digest_is_the_docs() {
        let digest = handshake_digest(&bytes(TEST_ADDRESS), 7, 1_791_210_612_345, 33_003);
        assert_eq!(
            hex(digest),
            "0x7a7a014443a44143110c0c429b3947c75b478c1125314d10dfd4ba0158cd730f"
        );
    }

    #[test]
    fn the_bind_encode_type_is_the_docs() {
        assert_eq!(
            encode_type("AtlasTransaction", &BIND_STRUCTS),
            "AtlasTransaction(uint8 txType,bytes1 sigSuite,Transaction_Gapless_Bind transaction)\
             BuilderFeeCap(int64 perpBps,int64 spotBps)\
             KeyChange_Bind(bool Bind,uint8 scope,BuilderFeeCap builderFeeCap,uint8 nonceMode,Statement[] statements)\
             Nonce_Gapless(bool Gapless,uint64 gapless_nonce,uint64 expires_at)\
             SetInstructionKey_Bind(address account,address instructionKey,KeyChange_Bind change)\
             Statement(string label,string value)\
             Transaction_Gapless_Bind(uint32 chainId,address authority,address signer,Nonce_Gapless nonce,bytes2 selector,SetInstructionKey_Bind command)"
        );
    }

    /// The bind's struct hash, rebuilt by hand: each struct hashed under its
    /// full `encodeType` (the docs' type strings, written out here rather
    /// than composed by [`encode_type`]), its fields in the docs' order.
    #[test]
    fn the_bind_struct_hash_follows_the_documented_types() {
        let authority = bytes::<20>("0x1111111111111111111111111111111111111111");
        let signer = bytes::<20>(TEST_ADDRESS);
        let bind = SetInstructionKeyBind {
            account: authority,
            instruction_key: bytes("0x70997970c51812dc3a010c7d01b50e0d17dc79c8"),
            scope: InstructionKeyScope::Full,
            perp_bps_cap: 0,
            spot_bps_cap: 0,
            nonce_mode: NonceMode::Increasing,
            statements: statements_hash(&[Statement {
                label: "Request".to_owned(),
                value: "enableTrading".to_owned(),
            }]),
        };
        let nonce = Nonce::Gapless {
            nonce: 1,
            expires_at: 1_800_000_000,
        };
        let cap_type = "BuilderFeeCap(int64 perpBps,int64 spotBps)";
        let statement_type = "Statement(string label,string value)";
        let change_def = "KeyChange_Bind(bool Bind,uint8 scope,BuilderFeeCap builderFeeCap,\
                          uint8 nonceMode,Statement[] statements)";
        // Each type is its own definition, then every struct it reaches,
        // sorted by name.
        let change_type = format!("{change_def}{cap_type}{statement_type}");
        let command_type = format!(
            "SetInstructionKey_Bind(address account,address instructionKey,KeyChange_Bind change)\
             {cap_type}{change_def}{statement_type}"
        );
        let nonce_type = "Nonce_Gapless(bool Gapless,uint64 gapless_nonce,uint64 expires_at)";
        let transaction_type = format!(
            "Transaction_Gapless_Bind(uint32 chainId,address authority,address signer,\
             Nonce_Gapless nonce,bytes2 selector,SetInstructionKey_Bind command)\
             BuilderFeeCap(int64 perpBps,int64 spotBps)\
             KeyChange_Bind(bool Bind,uint8 scope,BuilderFeeCap builderFeeCap,uint8 nonceMode,\
             Statement[] statements){nonce_type}\
             SetInstructionKey_Bind(address account,address instructionKey,KeyChange_Bind change)\
             {statement_type}"
        );
        let cap = struct_hash(cap_type, &[int_word(0), int_word(0)]);
        let change = struct_hash(
            &change_type,
            &[
                uint_word(1),
                uint_word(3),
                cap,
                uint_word(1),
                bind.statements,
            ],
        );
        let command = struct_hash(
            &command_type,
            &[
                address_word(&bind.account),
                address_word(&bind.instruction_key),
                change,
            ],
        );
        let nonce_hash = struct_hash(
            nonce_type,
            &[uint_word(1), uint_word(1), uint_word(1_800_000_000)],
        );
        let mut selector = [0; 32];
        selector[..2].copy_from_slice(&[0xef, 0x2b]);
        let transaction = struct_hash(
            &transaction_type,
            &[
                uint_word(33_003),
                address_word(&authority),
                address_word(&signer),
                nonce_hash,
                selector,
                command,
            ],
        );
        let mut sig_suite = [0; 32];
        sig_suite[0] = 0x11;
        let expected = struct_hash(
            &encode_type("AtlasTransaction", &BIND_STRUCTS),
            &[uint_word(0), sig_suite, transaction],
        );
        assert_eq!(
            bind_struct_hash(MAINNET_CHAIN_ID, &authority, &signer, nonce, &bind).unwrap(),
            expected
        );
        // An owner key signs a bind under its gapless nonce only.
        assert!(
            bind_struct_hash(
                MAINNET_CHAIN_ID,
                &authority,
                &signer,
                Nonce::Increasing(1),
                &bind
            )
            .is_err()
        );
    }

    #[test]
    fn no_statements_commit_to_the_empty_hash() {
        assert_eq!(statements_hash(&[]), keccak256([]));
    }
}
