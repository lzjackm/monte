//! ATLAS transactions: the bytes a command encodes to, the digest a key
//! signs, and the envelope `atlas.sendRawTransaction` takes.
//!
//! A transaction is `chainId (u32) ‖ authority (20) ‖ signer (20) ‖ nonce ‖
//! command`, the nonce its tag then its fields as big-endian u64s, and the
//! command its 2-byte selector then its fields in the Bounded Canonical
//! Encoding: integers big-endian at their fixed width (two's complement when
//! signed), a bool one byte, an enum or option its one-byte tag then its
//! fields. Quantities are mantissas at scale 8 and prices at scale 10.
//!
//! The instruction key signs orders and cancels in Opaque mode (scheme
//! `0x01`): two keccaks over the transaction, no type strings. The digest is
//! also the transaction's ID (`txId`), which the venue's answers and fill
//! reports name. The envelope is `0x00 ‖ 0x01 ‖ transaction ‖ 0x41 ‖ r ‖ s ‖
//! v`, `v` the recovery ID 0 or 1 and `s` at most half the group order.
//!
//! The layouts, selectors and constants are those of ATLAS's public API docs
//! (docs.atlas.layerzero.network/api/authentication); the tests build each
//! command's bytes from the docs' field tables.

use crate::evm::signer::EvmLocalSigner;
use sha3::{Digest, Keccak256};

/// ATLAS mainnet's chain ID (its zone ID), which every transaction signs.
pub const MAINNET_CHAIN_ID: u32 = 33_003;

pub(crate) type Address = [u8; 20];
pub(crate) type ClientOrderId = [u8; 16];
pub(crate) type Digest32 = [u8; 32];

/// The one transaction type, the first byte of every envelope.
const TRANSACTION_TYPE: u8 = 0x00;
/// Opaque digest mode, one secp256k1 key.
pub(crate) const OPAQUE_SECP256K1: u8 = 0x01;
/// Typed (EIP-712) digest mode, one secp256k1 key.
pub(crate) const TYPED_SECP256K1: u8 = 0x11;

pub(crate) const PLACE_ORDER: [u8; 2] = [0x61, 0xcd];
pub(crate) const CANCEL_ORDER: [u8; 2] = [0x65, 0x5f];
pub(crate) const CANCEL_ALL_ORDERS: [u8; 2] = [0xce, 0xb1];
pub(crate) const SET_INSTRUCTION_KEY: [u8; 2] = [0xef, 0x2b];

/// A quantity's mantissa scale: 0.5 is `50_000_000`.
pub(crate) const QUANTITY_DECIMALS: u32 = 8;
/// A price's mantissa scale: 70300 is `703_000_000_000_000`.
pub(crate) const PRICE_DECIMALS: u32 = 10;

const SIGNATURE_BYTES: usize = 65;
/// The proof's length as its one-byte VLQ count: one 65-byte signature.
const SINGLE_SIGNATURE_PROOF: u8 = SIGNATURE_BYTES as u8;

/// The last 20 bytes of `keccak256("atlas/transaction/v1")`: the EIP-191
/// "intended validator" of every Opaque transaction digest.
const OPAQUE_TRANSACTION_VALIDATOR: [u8; 20] = [
    0x66, 0x04, 0x19, 0xa3, 0x21, 0x00, 0xa2, 0x47, 0xf5, 0xa9, 0x04, 0x10, 0xa7, 0xd8, 0xdf, 0x86,
    0x78, 0x05, 0x2e, 0x27,
];
/// `keccak256("atlas")`: the transaction domain's salt, in every deployment.
pub(crate) const TRANSACTION_SALT: Digest32 = [
    0xb7, 0xd6, 0xc2, 0x42, 0xd4, 0x54, 0x0c, 0x76, 0x4b, 0xa9, 0xe7, 0x59, 0xf9, 0xbb, 0x31, 0x8a,
    0x9c, 0xa9, 0xc8, 0x55, 0xfe, 0xd6, 0x04, 0x2f, 0x49, 0x5d, 0x28, 0x7c, 0xb9, 0xcd, 0x8d, 0x7b,
];

pub(crate) fn keccak256(bytes: impl AsRef<[u8]>) -> Digest32 {
    Keccak256::digest(bytes.as_ref()).into()
}

/// The nonce a transaction spends, in its key slot's mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Nonce {
    /// The owner key's slot: one above the last accepted, and the Unix
    /// second the request expires at.
    Gapless { nonce: u64, expires_at: u64 },
    /// An instruction key bound `INCREASING`: `(unix_ms << 18) | (seq << 8) |
    /// channel`.
    Increasing(u64),
}

impl Nonce {
    fn write(self, out: &mut Vec<u8>) {
        match self {
            Self::Gapless { nonce, expires_at } => {
                out.push(0);
                out.extend_from_slice(&nonce.to_be_bytes());
                out.extend_from_slice(&expires_at.to_be_bytes());
            }
            Self::Increasing(nonce) => {
                out.push(1);
                out.extend_from_slice(&nonce.to_be_bytes());
            }
        }
    }
}

/// Bits of an increasing nonce below its millisecond.
const NONCE_MILLIS_SHIFT: u32 = 18;
const NONCE_SEQUENCE_SHIFT: u32 = 8;
const NONCE_CHANNEL_MASK: u64 = 0b11;
/// One step of the sequence: the next nonce in the same millisecond.
const NONCE_STEP: u64 = 1 << NONCE_SEQUENCE_SHIFT;
/// Channels 0 to 3.
pub(crate) const NONCE_CHANNELS: u8 = 4;

/// `(unix_ms << 18) | (seq << 8) | channel`.
pub(crate) fn pack_nonce(unix_ms: u64, seq: u16, channel: u8) -> u64 {
    debug_assert!(seq < 1024 && channel < NONCE_CHANNELS);
    (unix_ms << NONCE_MILLIS_SHIFT)
        | (u64::from(seq) << NONCE_SEQUENCE_SHIFT)
        | (u64::from(channel) & NONCE_CHANNEL_MASK)
}

/// The millisecond an increasing nonce names.
#[cfg(test)]
pub(crate) fn nonce_millis(nonce: u64) -> u64 {
    nonce >> NONCE_MILLIS_SHIFT
}

/// The nonces one writer signs on its channel: each above the last, and no
/// lower than the current millisecond's first, so a clock that steps back
/// never lowers them and a second order in one millisecond takes the next
/// sequence number. The venue takes a nonce only above the highest it has
/// applied on the channel, so one channel must have one writer.
#[derive(Clone, Debug)]
pub(crate) struct NonceChannel {
    channel: u8,
    last: Option<u64>,
}

impl NonceChannel {
    pub(crate) fn new(channel: u8) -> Result<Self, String> {
        if channel >= NONCE_CHANNELS {
            return Err(format!(
                "ATLAS nonce channel {channel} is not 0 to {}",
                NONCE_CHANNELS - 1
            ));
        }
        Ok(Self {
            channel,
            last: None,
        })
    }

    /// The next nonce at `now_ms`.
    pub(crate) fn next(&mut self, now_ms: u64) -> u64 {
        let first = pack_nonce(now_ms, 0, self.channel);
        let next = match self.last {
            Some(last) if last + NONCE_STEP > first => last + NONCE_STEP,
            _ => first,
        };
        self.last = Some(next);
        next
    }
}

/// A market as a command names it: spot or perp, and its ID among them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Market {
    Spot(u32),
    Perp(u32),
}

/// A perp's `marketId` in reads and streams is `2^32 + id`.
#[cfg(test)]
const PERP_MARKET_FLAG: u64 = 1 << 32;

impl Market {
    /// The market a read's or stream's `marketId` names.
    pub(crate) fn from_market_id(market_id: u64) -> Result<Self, String> {
        let id = u32::try_from(market_id & 0xffff_ffff).expect("masked");
        match market_id >> 32 {
            0 => Ok(Self::Spot(id)),
            1 => Ok(Self::Perp(id)),
            _ => Err(format!("ATLAS marketId {market_id} names no market kind")),
        }
    }

    /// The `marketId` reads and streams name this market by.
    #[cfg(test)]
    pub(crate) fn market_id(self) -> u64 {
        match self {
            Self::Spot(id) => u64::from(id),
            Self::Perp(id) => PERP_MARKET_FLAG | u64::from(id),
        }
    }

    fn write(self, out: &mut Vec<u8>) {
        let (tag, id) = match self {
            Self::Spot(id) => (0, id),
            Self::Perp(id) => (1, id),
        };
        out.push(tag);
        out.extend_from_slice(&id.to_be_bytes());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Buy,
    Sell,
}

/// Order entry sends IOC and GTC; FOK completes the documented layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum TimeInForce {
    Ioc,
    Gtc,
    Fok,
}

/// Order entry sends limit orders; market orders complete the documented
/// layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum OrderKind {
    Limit { price: i64, post_only: bool },
    Market,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BuilderFee {
    pub builder_id: Address,
    /// Bps at scale 8.
    pub rate: i64,
}

/// `placeOrder`, always cross-margined: order entry sends no isolated order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaceOrder {
    pub account: Address,
    pub market: Market,
    pub client_order_id: ClientOrderId,
    pub side: Side,
    /// Scale 8.
    pub quantity: i64,
    pub kind: OrderKind,
    pub time_in_force: TimeInForce,
    pub reduce_only: bool,
    pub builder_fee: Option<BuilderFee>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrderTarget {
    /// The `seq` of the order's `orderId`, `perp:1:48213` is 48213.
    OrderId(u64),
    /// The client order ID it was placed under.
    ClientOrderId(ClientOrderId),
}

/// `cancelOrder`. `client_order_id` names this request, not the order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CancelOrder {
    pub account: Address,
    pub client_order_id: ClientOrderId,
    pub market: Market,
    pub target: OrderTarget,
}

/// `cancelAllOrders` on one market.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CancelAllOrders {
    pub account: Address,
    pub client_order_id: ClientOrderId,
    pub market: Market,
}

/// What an instruction key may sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstructionKeyScope {
    /// Cancels, the dead-man switch, and reduce-only orders.
    ReduceOnly,
    /// Every trading command.
    Full,
}

impl InstructionKeyScope {
    pub(crate) fn code(self) -> u8 {
        match self {
            Self::ReduceOnly => 2,
            Self::Full => 3,
        }
    }
}

/// How a bound key's nonces are checked; fixed until the key is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NonceMode {
    Gapless,
    Increasing,
}

impl NonceMode {
    pub(crate) fn code(self) -> u8 {
        match self {
            Self::Gapless => 0,
            Self::Increasing => 1,
        }
    }
}

/// `setInstructionKey` binding a key: what only the owner key signs, Typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SetInstructionKeyBind {
    pub account: Address,
    pub instruction_key: Address,
    pub scope: InstructionKeyScope,
    /// The highest builder fee the key may sign, bps at scale 8.
    pub perp_bps_cap: i64,
    pub spot_bps_cap: i64,
    pub nonce_mode: NonceMode,
    /// `keccak256` of the statements' struct hashes, concatenated.
    pub statements: Digest32,
}

/// `cancelAllOrders` would cancel other writers' orders on the market too,
/// so order entry never sends it; it completes the documented layout.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Command {
    PlaceOrder(PlaceOrder),
    CancelOrder(CancelOrder),
    CancelAllOrders(CancelAllOrders),
    SetInstructionKeyBind(SetInstructionKeyBind),
}

impl Command {
    pub(crate) fn selector(&self) -> [u8; 2] {
        match self {
            Self::PlaceOrder(_) => PLACE_ORDER,
            Self::CancelOrder(_) => CANCEL_ORDER,
            Self::CancelAllOrders(_) => CANCEL_ALL_ORDERS,
            Self::SetInstructionKeyBind(_) => SET_INSTRUCTION_KEY,
        }
    }

    /// The selector, then the command's fields.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.selector());
        match self {
            Self::PlaceOrder(order) => {
                out.extend_from_slice(&order.account);
                order.market.write(out);
                out.extend_from_slice(&order.client_order_id);
                out.push(match order.side {
                    Side::Buy => 0,
                    Side::Sell => 1,
                });
                out.extend_from_slice(&order.quantity.to_be_bytes());
                match order.kind {
                    OrderKind::Limit { price, post_only } => {
                        out.push(0);
                        out.extend_from_slice(&price.to_be_bytes());
                        out.push(u8::from(post_only));
                    }
                    OrderKind::Market => out.push(1),
                }
                out.push(match order.time_in_force {
                    TimeInForce::Ioc => 0,
                    TimeInForce::Gtc => 1,
                    TimeInForce::Fok => 2,
                });
                // Cross margin.
                out.push(0);
                out.push(u8::from(order.reduce_only));
                match order.builder_fee {
                    None => out.push(0),
                    Some(fee) => {
                        out.push(1);
                        out.extend_from_slice(&fee.builder_id);
                        out.extend_from_slice(&fee.rate.to_be_bytes());
                    }
                }
            }
            Self::CancelOrder(cancel) => {
                out.extend_from_slice(&cancel.account);
                out.extend_from_slice(&cancel.client_order_id);
                cancel.market.write(out);
                match cancel.target {
                    OrderTarget::OrderId(seq) => {
                        out.push(0);
                        out.extend_from_slice(&seq.to_be_bytes());
                    }
                    OrderTarget::ClientOrderId(id) => {
                        out.push(1);
                        out.extend_from_slice(&id);
                    }
                }
            }
            Self::CancelAllOrders(cancel) => {
                out.extend_from_slice(&cancel.account);
                out.extend_from_slice(&cancel.client_order_id);
                cancel.market.write(out);
            }
            Self::SetInstructionKeyBind(bind) => {
                out.extend_from_slice(&bind.account);
                out.extend_from_slice(&bind.instruction_key);
                // `change`: Bind.
                out.push(0);
                out.push(bind.scope.code());
                out.extend_from_slice(&bind.perp_bps_cap.to_be_bytes());
                out.extend_from_slice(&bind.spot_bps_cap.to_be_bytes());
                out.push(bind.nonce_mode.code());
                out.extend_from_slice(&bind.statements);
            }
        }
    }
}

/// The transaction's bytes, the same under either digest mode.
pub(crate) fn transaction_bytes(
    chain_id: u32,
    authority: &Address,
    signer: &Address,
    nonce: Nonce,
    command: &Command,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(160);
    out.extend_from_slice(&chain_id.to_be_bytes());
    out.extend_from_slice(authority);
    out.extend_from_slice(signer);
    nonce.write(&mut out);
    command.write(&mut out);
    out
}

/// `keccak256(0x19 0x00 ‖ validator ‖ 0x00 ‖ 0x01 ‖ keccak256("atlas") ‖
/// keccak256(transaction))`: what the key signs, and the transaction's ID.
pub(crate) fn opaque_digest(transaction: &[u8]) -> Digest32 {
    let mut hasher = Keccak256::new();
    hasher.update([0x19, 0x00]);
    hasher.update(OPAQUE_TRANSACTION_VALIDATOR);
    hasher.update([TRANSACTION_TYPE, OPAQUE_SECP256K1]);
    hasher.update(TRANSACTION_SALT);
    hasher.update(keccak256(transaction));
    hasher.finalize().into()
}

/// The Opaque envelope: `0x00 0x01 ‖ transaction ‖ 0x41 ‖ signature`.
pub(crate) fn opaque_envelope(transaction: &[u8], signature: &[u8; SIGNATURE_BYTES]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + transaction.len() + 1 + SIGNATURE_BYTES);
    out.extend_from_slice(&[TRANSACTION_TYPE, OPAQUE_SECP256K1]);
    out.extend_from_slice(transaction);
    out.push(SINGLE_SIGNATURE_PROOF);
    out.extend_from_slice(signature);
    out
}

/// The Typed envelope: `0x00 0x11 ‖ transaction ‖ domain chain ID (u64) ‖
/// 0x41 ‖ signature`.
pub(crate) fn typed_envelope(
    transaction: &[u8],
    domain_chain_id: u64,
    signature: &[u8; SIGNATURE_BYTES],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + transaction.len() + 8 + 1 + SIGNATURE_BYTES);
    out.extend_from_slice(&[TRANSACTION_TYPE, TYPED_SECP256K1]);
    out.extend_from_slice(transaction);
    out.extend_from_slice(&domain_chain_id.to_be_bytes());
    out.push(SINGLE_SIGNATURE_PROOF);
    out.extend_from_slice(signature);
    out
}

/// A signed transaction: the envelope and the ID the venue names it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SignedTransaction {
    pub envelope: Vec<u8>,
    pub tx_id: Digest32,
}

impl SignedTransaction {
    /// `0x` and lowercase hex, as `atlas.sendRawTransaction` takes it.
    pub(crate) fn envelope_hex(&self) -> String {
        crate::evm::hex::hex_data(&self.envelope)
    }

    /// `0x` and lowercase hex, as answers and reports name it.
    pub(crate) fn tx_id_hex(&self) -> String {
        crate::evm::hex::hex_data(self.tx_id)
    }
}

/// An instruction key: the hot key bound to the trading account. It signs
/// trading commands only.
#[derive(Clone)]
pub(crate) struct InstructionKey {
    key: EvmLocalSigner,
}

impl InstructionKey {
    /// From the key's 32 bytes of hex. An error never quotes the key.
    pub(crate) fn new(private_key_hex: &str) -> Result<Self, String> {
        EvmLocalSigner::from_private_key_hex(private_key_hex.trim())
            .map(|key| Self { key })
            .map_err(|error| format!("invalid ATLAS instruction key: {error}"))
    }

    pub(crate) fn address(&self) -> Address {
        self.key.address()
    }

    pub(crate) fn address_hex(&self) -> String {
        self.key.address_hex()
    }

    /// `r ‖ s ‖ v` over `digest`, `s` low and `v` 0 or 1, deterministic
    /// (RFC 6979).
    pub(crate) fn sign_digest(&self, digest: &Digest32) -> [u8; SIGNATURE_BYTES] {
        let (y_parity, rs) = self.key.sign(digest);
        let mut signature = [0; SIGNATURE_BYTES];
        signature[..64].copy_from_slice(&rs);
        signature[64] = y_parity;
        signature
    }

    /// `command` for `authority`, signed Opaque under `nonce`.
    pub(crate) fn sign_opaque(
        &self,
        chain_id: u32,
        authority: &Address,
        nonce: Nonce,
        command: &Command,
    ) -> SignedTransaction {
        let transaction = transaction_bytes(chain_id, authority, &self.address(), nonce, command);
        let tx_id = opaque_digest(&transaction);
        let signature = self.sign_digest(&tx_id);
        SignedTransaction {
            envelope: opaque_envelope(&transaction, &signature),
            tx_id,
        }
    }
}

/// `text` as an exact mantissa at `decimals`, refusing a digit past the
/// scale (the venue refuses rather than rounds) and anything not a plain
/// decimal.
pub(crate) fn mantissa(text: &str, decimals: u32) -> Result<i64, String> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = body.split_once('.').unwrap_or((body, ""));
    let digits_ok = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || !digits_ok(whole) || !digits_ok(fraction) {
        return Err(format!("{text:?} is not a plain decimal"));
    }
    let fraction = fraction.trim_end_matches('0');
    if fraction.len() > decimals as usize {
        return Err(format!("{text} has more than {decimals} decimals"));
    }
    let scale = 10_i128.pow(decimals);
    let whole: i128 = whole
        .parse()
        .map_err(|_| format!("{text} is out of range"))?;
    let fraction_value: i128 = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<i128>().expect("digits") * 10_i128.pow(decimals - fraction.len() as u32)
    };
    let value = whole
        .checked_mul(scale)
        .and_then(|value| value.checked_add(fraction_value))
        .ok_or_else(|| format!("{text} is out of range"))?;
    let value = if negative { -value } else { value };
    i64::try_from(value).map_err(|_| format!("{text} is out of range"))
}

/// A mantissa at `decimals` as a plain decimal, trailing zeros dropped.
pub(crate) fn decimal_text(mantissa: i64, decimals: u32) -> String {
    let scale = 10_u64.pow(decimals);
    let sign = if mantissa < 0 { "-" } else { "" };
    let magnitude = mantissa.unsigned_abs();
    let whole = magnitude / scale;
    let fraction = magnitude % scale;
    if fraction == 0 {
        return format!("{sign}{whole}");
    }
    let fraction = format!("{fraction:0width$}", width = decimals as usize);
    format!("{sign}{whole}.{}", fraction.trim_end_matches('0'))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Hardhat's first account: a public test key, never funded on ATLAS.
    pub(crate) const TEST_KEY: &str =
        "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    pub(crate) const TEST_ADDRESS: &str = "0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266";

    pub(crate) fn bytes<const N: usize>(text: &str) -> [u8; N] {
        crate::evm::hex::parse_hex_bytes(text).unwrap()
    }

    fn hex(bytes: impl AsRef<[u8]>) -> String {
        crate::evm::hex::hex_data(bytes)
    }

    #[test]
    fn the_frame_constants_are_their_hashes() {
        assert_eq!(
            &keccak256("atlas/transaction/v1")[12..],
            &OPAQUE_TRANSACTION_VALIDATOR
        );
        assert_eq!(keccak256("atlas"), TRANSACTION_SALT);
    }

    #[test]
    fn the_test_key_is_hardhats_first_account() {
        let key = InstructionKey::new(TEST_KEY).unwrap();
        assert_eq!(key.address_hex(), TEST_ADDRESS);
        let error = InstructionKey::new("0x1234").err().unwrap();
        assert!(!error.contains("1234"), "{error}");
    }

    /// The docs' example: ms 1791210612345 on channel 0, the same ms again,
    /// and channel 3.
    #[test]
    fn increasing_nonces_pack_as_the_docs_show() {
        assert_eq!(pack_nonce(1_791_210_612_345, 0, 0), 469_555_114_762_567_680);
        assert_eq!(pack_nonce(1_791_210_612_345, 1, 0), 469_555_114_762_567_936);
        assert_eq!(pack_nonce(1_791_210_612_345, 0, 3), 469_555_114_762_567_683);
        assert_eq!(nonce_millis(469_555_114_762_567_936), 1_791_210_612_345);
    }

    #[test]
    fn a_channel_never_repeats_or_lowers_a_nonce() {
        let mut channel = NonceChannel::new(2).unwrap();
        let first = channel.next(1_791_210_612_345);
        assert_eq!(first, pack_nonce(1_791_210_612_345, 0, 2));
        // The same millisecond takes the next sequence number.
        assert_eq!(
            channel.next(1_791_210_612_345),
            pack_nonce(1_791_210_612_345, 1, 2)
        );
        // A clock stepping back keeps counting up.
        assert_eq!(
            channel.next(1_791_210_612_000),
            pack_nonce(1_791_210_612_345, 2, 2)
        );
        // A later millisecond starts its sequence again.
        assert_eq!(
            channel.next(1_791_210_612_346),
            pack_nonce(1_791_210_612_346, 0, 2)
        );
        assert!(NonceChannel::new(4).is_err());
    }

    #[test]
    fn market_ids_name_spot_and_perp_markets() {
        assert_eq!(
            Market::from_market_id(4_294_967_297).unwrap(),
            Market::Perp(1)
        );
        assert_eq!(Market::from_market_id(1).unwrap(), Market::Spot(1));
        assert_eq!(Market::Perp(28).market_id(), 4_294_967_324);
        assert!(Market::from_market_id(3 << 32).is_err());
    }

    #[test]
    fn mantissas_are_exact_or_refused() {
        assert_eq!(mantissa("0.5", QUANTITY_DECIMALS).unwrap(), 50_000_000);
        assert_eq!(mantissa("0.080000", QUANTITY_DECIMALS).unwrap(), 8_000_000);
        assert_eq!(
            mantissa("70300", PRICE_DECIMALS).unwrap(),
            703_000_000_000_000
        );
        assert_eq!(mantissa("0.0000001", PRICE_DECIMALS).unwrap(), 1_000);
        assert_eq!(mantissa("-3.514", 8).unwrap(), -351_400_000);
        assert!(mantissa("0.000000001", QUANTITY_DECIMALS).is_err());
        assert!(mantissa("1e5", QUANTITY_DECIMALS).is_err());
        assert!(mantissa("", QUANTITY_DECIMALS).is_err());
        assert!(mantissa(".5", QUANTITY_DECIMALS).is_err());
        assert!(mantissa("99999999999999", PRICE_DECIMALS).is_err());
        assert_eq!(decimal_text(50_000_000, 8), "0.5");
        assert_eq!(decimal_text(703_000_000_000_000, 10), "70300");
        assert_eq!(decimal_text(-351_400_000, 8), "-3.514");
    }

    const ACCOUNT: &str = "0x1111111111111111111111111111111111111111";
    /// The docs' increasing nonce example: ms 1791210612345, channel 0.
    const NONCE: u64 = 469_555_114_762_567_680;

    /// `chainId ‖ authority ‖ signer ‖ nonce` as the docs' envelope table
    /// lays them out, for an increasing nonce.
    fn header(authority: &Address, signer: &Address, nonce: u64) -> Vec<u8> {
        let mut out = vec![0x00, 0x00, 0x80, 0xeb];
        out.extend_from_slice(authority);
        out.extend_from_slice(signer);
        out.push(1);
        out.extend_from_slice(&nonce.to_be_bytes());
        out
    }

    /// Each command's bytes, built by hand from the field tables of the
    /// docs' "Every action's layout", and checked against the encoder.
    #[test]
    fn commands_encode_as_the_documented_layout() {
        let account = bytes::<20>(ACCOUNT);
        let signer = bytes::<20>(TEST_ADDRESS);
        let client_order_id = bytes::<16>("0x5f1c9a7e3b2d4c6e8a0b1d3f5e7c9a2b");
        let builder = bytes::<20>("0x0000000000000000000000000000000000000007");
        let place = |kind, time_in_force, reduce_only, builder_fee| {
            Command::PlaceOrder(PlaceOrder {
                account,
                market: Market::Perp(1),
                client_order_id,
                side: Side::Sell,
                quantity: mantissa("0.5", QUANTITY_DECIMALS).unwrap(),
                kind,
                time_in_force,
                reduce_only,
                builder_fee,
            })
        };
        // Selector, account, market (tag 1 perp, u32 1), client order ID,
        // side (1 sell), quantity 0.5 at scale 8, then the order type and
        // whatever follows it.
        let place_fields = |kind: &[u8], tail: &[u8]| {
            let mut out = vec![0x61, 0xcd];
            out.extend_from_slice(&account);
            out.extend_from_slice(&[1, 0, 0, 0, 1]);
            out.extend_from_slice(&client_order_id);
            out.push(1);
            out.extend_from_slice(&50_000_000_i64.to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(tail);
            out
        };
        // Limit (0), price 70300 at scale 10, post-only.
        let mut limit = vec![0];
        limit.extend_from_slice(&703_000_000_000_000_i64.to_be_bytes());
        limit.push(1);
        // FOK (2), cross (0), reduce-only, builder fee present (1).
        let mut with_builder = vec![2, 0, 1, 1];
        with_builder.extend_from_slice(&builder);
        with_builder.extend_from_slice(&250_000_000_i64.to_be_bytes());
        let cancel_by_order_id = {
            let mut out = vec![0x65, 0x5f];
            out.extend_from_slice(&account);
            out.extend_from_slice(&client_order_id);
            out.extend_from_slice(&[1, 0, 0, 0, 1, 0]);
            out.extend_from_slice(&48_213_u64.to_be_bytes());
            out
        };
        let cancel_by_client_order_id = {
            let mut out = vec![0x65, 0x5f];
            out.extend_from_slice(&account);
            out.extend_from_slice(&client_order_id);
            out.extend_from_slice(&[0, 0, 0, 0, 3, 1]);
            out.extend_from_slice(&[0xab; 16]);
            out
        };
        let cancel_all = {
            let mut out = vec![0xce, 0xb1];
            out.extend_from_slice(&account);
            out.extend_from_slice(&client_order_id);
            out.extend_from_slice(&[1, 0, 0, 0, 1]);
            out
        };
        let cases = [
            (
                "limit post-only GTC",
                place(
                    OrderKind::Limit {
                        price: mantissa("70300", PRICE_DECIMALS).unwrap(),
                        post_only: true,
                    },
                    TimeInForce::Gtc,
                    false,
                    None,
                ),
                // GTC (1), cross (0), not reduce-only, no builder fee.
                place_fields(&limit, &[1, 0, 0, 0]),
            ),
            (
                "market FOK reduce-only with a builder fee",
                place(
                    OrderKind::Market,
                    TimeInForce::Fok,
                    true,
                    Some(BuilderFee {
                        builder_id: builder,
                        rate: 250_000_000,
                    }),
                ),
                place_fields(&[1], &with_builder),
            ),
            (
                "market IOC",
                place(OrderKind::Market, TimeInForce::Ioc, false, None),
                place_fields(&[1], &[0, 0, 0, 0]),
            ),
            (
                "cancel by order ID",
                Command::CancelOrder(CancelOrder {
                    account,
                    client_order_id,
                    market: Market::Perp(1),
                    target: OrderTarget::OrderId(48_213),
                }),
                cancel_by_order_id,
            ),
            (
                "cancel by client order ID",
                Command::CancelOrder(CancelOrder {
                    account,
                    client_order_id,
                    market: Market::Spot(3),
                    target: OrderTarget::ClientOrderId([0xab; 16]),
                }),
                cancel_by_client_order_id,
            ),
            (
                "cancel all",
                Command::CancelAllOrders(CancelAllOrders {
                    account,
                    client_order_id,
                    market: Market::Perp(1),
                }),
                cancel_all,
            ),
        ];
        for (name, command, fields) in cases {
            let transaction = transaction_bytes(
                MAINNET_CHAIN_ID,
                &account,
                &signer,
                Nonce::Increasing(NONCE),
                &command,
            );
            let mut expected = header(&account, &signer, NONCE);
            expected.extend_from_slice(&fields);
            assert_eq!(hex(&transaction), hex(&expected), "{name}");
        }
    }

    /// A limit order with no builder fee is 66 bytes of command after the
    /// 53-byte header (an increasing nonce is 9 bytes, a gapless one 17).
    #[test]
    fn transactions_have_the_documented_lengths() {
        let account = bytes::<20>(ACCOUNT);
        let command = Command::PlaceOrder(PlaceOrder {
            account,
            market: Market::Perp(1),
            client_order_id: [0; 16],
            side: Side::Buy,
            quantity: 1,
            kind: OrderKind::Limit {
                price: 1,
                post_only: false,
            },
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            builder_fee: None,
        });
        let transaction = transaction_bytes(
            MAINNET_CHAIN_ID,
            &account,
            &account,
            Nonce::Increasing(NONCE),
            &command,
        );
        assert_eq!(transaction.len(), 4 + 20 + 20 + 9 + 66);
        let gapless = transaction_bytes(
            MAINNET_CHAIN_ID,
            &account,
            &account,
            Nonce::Gapless {
                nonce: 7,
                expires_at: 1_800_000_000,
            },
            &command,
        );
        assert_eq!(gapless.len(), transaction.len() + 8);
        let mut nonce = vec![0];
        nonce.extend_from_slice(&7_u64.to_be_bytes());
        nonce.extend_from_slice(&1_800_000_000_u64.to_be_bytes());
        assert_eq!(&gapless[44..61], &nonce[..]);
    }

    /// The Opaque digest is the docs' framed hash, `0x19 0x00 ‖
    /// 0x660419a32100a247f5a90410a7d8df8678052e27 ‖ 0x00 0x01 ‖
    /// keccak256("atlas") ‖ keccak256(transaction)`, spelled out here from
    /// the docs rather than from the module's constants.
    #[test]
    fn the_opaque_digest_is_the_documented_frame() {
        let transaction = b"any transaction bytes";
        let mut frame = vec![0x19, 0x00];
        frame.extend_from_slice(&bytes::<20>("0x660419a32100a247f5a90410a7d8df8678052e27"));
        frame.extend_from_slice(&[0x00, 0x01]);
        frame.extend_from_slice(&keccak256("atlas"));
        frame.extend_from_slice(&keccak256(transaction));
        assert_eq!(opaque_digest(transaction), keccak256(frame));
    }

    /// A signed cancel: the envelope is `0x00 0x01 ‖ transaction ‖ 0x41 ‖ r ‖
    /// s ‖ v`, its ID is the Opaque digest, and the signature recovers the
    /// instruction key over that ID.
    #[test]
    fn a_signed_command_wraps_the_transaction_and_recovers_the_key() {
        use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
        use secp256k1::{Message, SECP256K1};
        let key = InstructionKey::new(TEST_KEY).unwrap();
        let account = bytes::<20>(ACCOUNT);
        let command = Command::CancelOrder(CancelOrder {
            account,
            client_order_id: [7; 16],
            market: Market::Perp(1),
            target: OrderTarget::ClientOrderId([9; 16]),
        });
        let signed = key.sign_opaque(
            MAINNET_CHAIN_ID,
            &account,
            Nonce::Increasing(NONCE),
            &command,
        );
        let transaction = transaction_bytes(
            MAINNET_CHAIN_ID,
            &account,
            &key.address(),
            Nonce::Increasing(NONCE),
            &command,
        );
        assert_eq!(signed.tx_id, opaque_digest(&transaction));
        let envelope = &signed.envelope;
        assert_eq!(envelope.len(), 2 + transaction.len() + 1 + SIGNATURE_BYTES);
        assert_eq!(&envelope[..2], &[0x00, 0x01]);
        assert_eq!(&envelope[2..2 + transaction.len()], &transaction[..]);
        assert_eq!(envelope[2 + transaction.len()], 0x41);
        let signature = &envelope[envelope.len() - SIGNATURE_BYTES..];
        assert!(signature[64] <= 1);
        let recovered = SECP256K1
            .recover_ecdsa(
                Message::from_digest(signed.tx_id),
                &RecoverableSignature::from_compact(
                    &signature[..64],
                    RecoveryId::try_from(i32::from(signature[64])).unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            &keccak256(&recovered.serialize_uncompressed()[1..])[12..],
            key.address()
        );
        // Deterministic signing: the same command signs the same envelope.
        let again = key.sign_opaque(
            MAINNET_CHAIN_ID,
            &account,
            Nonce::Increasing(NONCE),
            &command,
        );
        assert_eq!(again, signed);
        assert!(signed.envelope_hex().starts_with("0x0001000080eb"));
    }

    /// The bind's fields after the selector: account, key, `change` tag 0
    /// (bind), scope, the two fee caps, the nonce mode, and the statements
    /// hash.
    #[test]
    fn a_bind_encodes_as_the_documented_layout() {
        let account = bytes::<20>(ACCOUNT);
        let instruction_key = bytes::<20>(TEST_ADDRESS);
        let statements = keccak256([]);
        let command = Command::SetInstructionKeyBind(SetInstructionKeyBind {
            account,
            instruction_key,
            scope: InstructionKeyScope::Full,
            perp_bps_cap: 5,
            spot_bps_cap: -1,
            nonce_mode: NonceMode::Increasing,
            statements,
        });
        let mut out = Vec::new();
        command.write(&mut out);
        let mut expected = vec![0xef, 0x2b];
        expected.extend_from_slice(&account);
        expected.extend_from_slice(&instruction_key);
        expected.extend_from_slice(&[0, 3]);
        expected.extend_from_slice(&5_i64.to_be_bytes());
        expected.extend_from_slice(&(-1_i64).to_be_bytes());
        expected.push(1);
        expected.extend_from_slice(&statements);
        assert_eq!(hex(&out), hex(&expected));
    }

    /// A signature recovers the test key over the digest, the check the
    /// venue makes, with `s` low.
    #[test]
    fn a_signature_recovers_the_instruction_key() {
        use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
        use secp256k1::{Message, SECP256K1};
        let key = InstructionKey::new(TEST_KEY).unwrap();
        let digest = keccak256("any digest");
        let signature = key.sign_digest(&digest);
        let recovered = SECP256K1
            .recover_ecdsa(
                Message::from_digest(digest),
                &RecoverableSignature::from_compact(
                    &signature[..64],
                    RecoveryId::try_from(i32::from(signature[64])).unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        let address = &keccak256(&recovered.serialize_uncompressed()[1..])[12..];
        assert_eq!(address, key.address());
        // Low s: at most half the group order.
        let half_order =
            bytes::<32>("0x7fffffffffffffffffffffffffffffff5d576e7357a4501ddfe92f46681b20a0");
        assert!(signature[32..64] <= half_order[..]);
    }
}
