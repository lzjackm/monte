//! A local secp256k1 key signing typed EIP-1559 transactions and 32-byte
//! digests, such as EIP-712 typed data and EIP-191 messages.
//!
//! Signing goes through libsecp256k1, Bitcoin Core's C library, which signs
//! in about two thirds of the pure-Rust `k256`'s time. Both take the nonce
//! from RFC 6979 and return low `s`, so the signatures are the same bytes.

use super::EvmError;
use super::hex::decode_secret_hex;
use secp256k1::{Message, PublicKey, SECP256K1, SecretKey};
use sha3::{Digest, Keccak256};

#[derive(Clone)]
pub(crate) struct EvmLocalSigner {
    secret_key: SecretKey,
    address: [u8; 20],
}

impl Drop for EvmLocalSigner {
    fn drop(&mut self) {
        self.secret_key.non_secure_erase();
    }
}

impl EvmLocalSigner {
    pub(crate) fn from_private_key_hex(private_key_hex: &str) -> Result<Self, EvmError> {
        // Never quote the key in an error.
        let private_key = decode_secret_hex(private_key_hex)?;
        let bytes: [u8; 32] = private_key.as_slice().try_into().map_err(|_| {
            EvmError::new(format!(
                "invalid EVM private key: {} bytes, not 32",
                private_key.len()
            ))
        })?;
        let secret_key = SecretKey::from_byte_array(bytes)
            .map_err(|error| EvmError::new(format!("invalid EVM private key: {error}")))?;
        let point = PublicKey::from_secret_key(SECP256K1, &secret_key).serialize_uncompressed();
        let hash = Keccak256::digest(&point[1..]);
        let mut address = [0u8; 20];
        address.copy_from_slice(&hash[12..]);
        Ok(Self {
            secret_key,
            address,
        })
    }

    pub(crate) fn address_hex(&self) -> String {
        format!("0x{}", hex::encode(self.address))
    }

    pub(crate) fn address(&self) -> [u8; 20] {
        self.address
    }

    /// A 65-byte `r ‖ s ‖ v` signature over `digest`, with low `s` and `v`
    /// 27 or 28, as `eth_sign`, `personal_sign`, and `eth_signTypedData` return.
    pub(crate) fn sign_digest(&self, digest: &[u8; 32]) -> Result<[u8; 65], EvmError> {
        let (y_parity, signature) = self.sign(digest);
        let mut output = [0u8; 65];
        output[..64].copy_from_slice(&signature);
        output[64] = 27 + y_parity;
        Ok(output)
    }

    /// The `y` parity and the 64-byte `r ‖ s` of a signature over `digest`.
    pub(crate) fn sign(&self, digest: &[u8; 32]) -> (u8, [u8; 64]) {
        let (recovery_id, signature) = SECP256K1
            .sign_ecdsa_recoverable(Message::from_digest(*digest), &self.secret_key)
            .serialize_compact();
        // An Ethereum signature's recovery id is 0 or 1: libsecp256k1 never
        // returns one for an `r` past the group order.
        (i32::from(recovery_id) as u8 & 1, signature)
    }

    pub(crate) fn sign_eip1559(
        &self,
        transaction: &Eip1559Transaction,
    ) -> Result<Vec<u8>, EvmError> {
        // Reserve headroom for the 0x02 type byte and up to 9 bytes of RLP
        // list prefix so the unsigned fields are encoded once and reused for
        // the signed transaction in a single allocation.
        const HEADROOM: usize = 1 + 9;
        let unsigned_payload_len = transaction.fields_payload_len();
        // Signature fields (y_parity + r + s) take at most 1 + 33 + 33 = 67 bytes.
        let mut buf = Vec::with_capacity(HEADROOM + unsigned_payload_len + 67);
        buf.resize(HEADROOM, 0);
        transaction.push_fields(&mut buf);
        let fields_len = buf.len() - HEADROOM;

        let mut prefix = [0u8; 9];
        let unsigned_prefix_len = write_rlp_prefix_array(&mut prefix, 0xc0, fields_len);
        let mut hasher = Keccak256::new();
        hasher.update([0x02]);
        hasher.update(&prefix[..unsigned_prefix_len]);
        hasher.update(&buf[HEADROOM..]);
        let digest: [u8; 32] = hasher.finalize().into();

        let (y_parity, signature) = self.sign(&digest);
        push_rlp_u128(&mut buf, u128::from(y_parity));
        push_rlp_bytes_trimmed(&mut buf, &signature[..32]);
        push_rlp_bytes_trimmed(&mut buf, &signature[32..]);

        let signed_payload_len = buf.len() - HEADROOM;
        let signed_prefix_len = write_rlp_prefix_array(&mut prefix, 0xc0, signed_payload_len);
        let header_len = 1 + signed_prefix_len;
        buf[0] = 0x02;
        buf[1..header_len].copy_from_slice(&prefix[..signed_prefix_len]);
        buf.copy_within(HEADROOM.., header_len);
        buf.truncate(header_len + signed_payload_len);
        Ok(buf)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Eip1559Transaction {
    pub(crate) chain_id: u64,
    pub(crate) nonce: u64,
    pub(crate) max_priority_fee_per_gas: u128,
    pub(crate) max_fee_per_gas: u128,
    pub(crate) gas_limit: u64,
    pub(crate) to: [u8; 20],
    pub(crate) value: u128,
    pub(crate) data: Vec<u8>,
}

impl Eip1559Transaction {
    fn fields_payload_len(&self) -> usize {
        rlp_u128_len(u128::from(self.chain_id))
            + rlp_u128_len(u128::from(self.nonce))
            + rlp_u128_len(self.max_priority_fee_per_gas)
            + rlp_u128_len(self.max_fee_per_gas)
            + rlp_u128_len(u128::from(self.gas_limit))
            + rlp_bytes_len(&self.to)
            + rlp_u128_len(self.value)
            + rlp_bytes_len(&self.data)
            + 1 // empty access list: 0xc0
    }

    fn push_fields(&self, out: &mut Vec<u8>) {
        push_rlp_u128(out, u128::from(self.chain_id));
        push_rlp_u128(out, u128::from(self.nonce));
        push_rlp_u128(out, self.max_priority_fee_per_gas);
        push_rlp_u128(out, self.max_fee_per_gas);
        push_rlp_u128(out, u128::from(self.gas_limit));
        push_rlp_bytes(out, &self.to);
        push_rlp_u128(out, self.value);
        push_rlp_bytes(out, &self.data);
        out.push(0xc0); // empty access list
    }

    #[cfg(test)]
    pub(crate) fn rlp_unsigned(&self) -> Vec<u8> {
        let payload_len = self.fields_payload_len();
        let mut out = Vec::with_capacity(rlp_prefix_len(payload_len) + payload_len);
        push_rlp_prefix(&mut out, 0xc0, payload_len);
        self.push_fields(&mut out);
        out
    }
}

fn rlp_prefix_len(payload_len: usize) -> usize {
    if payload_len < 56 {
        1
    } else {
        1 + minimal_be_len(payload_len)
    }
}

fn minimal_be_len(value: usize) -> usize {
    let leading_zero_bytes = (value.leading_zeros() as usize) / 8;
    std::mem::size_of::<usize>() - leading_zero_bytes.min(std::mem::size_of::<usize>() - 1)
}

fn write_rlp_prefix_array(out: &mut [u8; 9], offset: u8, payload_len: usize) -> usize {
    if payload_len < 56 {
        out[0] = offset + payload_len as u8;
        return 1;
    }
    let bytes = payload_len.to_be_bytes();
    let first_nonzero = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len() - 1);
    let len_slice = &bytes[first_nonzero..];
    out[0] = offset + 55 + len_slice.len() as u8;
    out[1..1 + len_slice.len()].copy_from_slice(len_slice);
    1 + len_slice.len()
}

fn push_rlp_prefix(out: &mut Vec<u8>, offset: u8, payload_len: usize) {
    let mut prefix = [0u8; 9];
    let len = write_rlp_prefix_array(&mut prefix, offset, payload_len);
    out.extend_from_slice(&prefix[..len]);
}

fn rlp_u128_len(value: u128) -> usize {
    if value == 0 || value < 0x80 {
        1
    } else {
        let byte_len = 16 - (value.leading_zeros() as usize) / 8;
        1 + byte_len
    }
}

fn rlp_bytes_len(bytes: &[u8]) -> usize {
    if bytes.len() == 1 && bytes[0] < 0x80 {
        1
    } else {
        rlp_prefix_len(bytes.len()) + bytes.len()
    }
}

fn push_rlp_u128(out: &mut Vec<u8>, value: u128) {
    if value == 0 {
        out.push(0x80);
        return;
    }
    let bytes = value.to_be_bytes();
    let first_nonzero = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len() - 1);
    push_rlp_bytes(out, &bytes[first_nonzero..]);
}

fn push_rlp_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.len() == 1 && bytes[0] < 0x80 {
        out.push(bytes[0]);
        return;
    }
    push_rlp_prefix(out, 0x80, bytes.len());
    out.extend_from_slice(bytes);
}

fn push_rlp_bytes_trimmed(out: &mut Vec<u8>, bytes: &[u8]) {
    match bytes.iter().position(|byte| *byte != 0) {
        Some(index) => push_rlp_bytes(out, &bytes[index..]),
        None => out.push(0x80),
    }
}

pub(crate) fn rlp_u128(value: u128) -> Vec<u8> {
    let mut out = Vec::with_capacity(rlp_u128_len(value));
    push_rlp_u128(&mut out, value);
    out
}

pub(crate) fn rlp_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rlp_bytes_len(bytes));
    push_rlp_bytes(&mut out, bytes);
    out
}

pub(crate) fn rlp_list(items: &[Vec<u8>]) -> Vec<u8> {
    let payload_len: usize = items.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(rlp_prefix_len(payload_len) + payload_len);
    push_rlp_prefix(&mut out, 0xc0, payload_len);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evm_signer_derives_address_from_private_key() {
        let signer = EvmLocalSigner::from_private_key_hex(
            "0x0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();

        assert_eq!(
            signer.address_hex(),
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
    }

    #[test]
    fn evm_signer_builds_typed_eip1559_transaction() {
        let signer = EvmLocalSigner::from_private_key_hex(
            "0x0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        let transaction = Eip1559Transaction {
            chain_id: 10_143,
            nonce: 7,
            max_priority_fee_per_gas: 1_000_000_000,
            max_fee_per_gas: 1_000_000_000,
            gas_limit: 250_000,
            to: [0x11; 20],
            value: 0,
            data: vec![0xab, 0xcd],
        };

        let raw = signer.sign_eip1559(&transaction).unwrap();

        assert_eq!(raw[0], 0x02);
        assert!(raw.len() > transaction.rlp_unsigned().len());
    }

    /// The EIP-712 example: Cow signs a Mail to Bob.
    #[test]
    fn signs_the_eip712_reference_mail() {
        use crate::evm::abi::{Word, address_word};
        use crate::evm::eip712::{Eip712Domain, struct_hash, typed_data_digest};
        use crate::evm::hex::{decode_hex_data, parse_address};
        use sha3::{Digest, Keccak256};

        let person = |name: &str, wallet: &str| -> Word {
            struct_hash(
                "Person(string name,address wallet)",
                &[
                    Keccak256::digest(name).into(),
                    address_word(&parse_address(wallet).unwrap()),
                ],
            )
        };
        let mail = struct_hash(
            "Mail(Person from,Person to,string contents)Person(string name,address wallet)",
            &[
                person("Cow", "0xCD2a3d9F938E13CD947Ec05AbC7FE734Df8DD826"),
                person("Bob", "0xbBbBBBBbbBBBbbbBbbBbbbbBBbBbbbbBbBbbBBbB"),
                Keccak256::digest("Hello, Bob!").into(),
            ],
        );
        let domain = Eip712Domain {
            name: "Ether Mail".into(),
            version: "1".into(),
            chain_id: 1,
            verifying_contract: parse_address("0xCcCCccccCCCCcCCCCCCcCcCccCcCCCcCcccccccC")
                .unwrap(),
        };
        let digest = typed_data_digest(&domain.separator(), &mail);
        assert_eq!(
            hex::encode(digest),
            "be609aee343fb3c4b28e1df9e632fca64fcfaede20f02e86244efddf30957bd2"
        );

        // The spec's private key for Cow: keccak256("cow").
        let signer =
            EvmLocalSigner::from_private_key_hex(&hex::encode(Keccak256::digest("cow"))).unwrap();
        let signature = signer.sign_digest(&digest).unwrap();
        let expected = decode_hex_data(
            "0x4355c47d63924e8a72e509b65029052eb6c299d53a04e167c5775fd466751c9d\
             07299936d304c153f6443dfa05f40ff007d72911b6f72307f996231605b915621c",
        )
        .unwrap();
        assert_eq!(signature.as_slice(), expected.as_slice());
    }

    #[test]
    fn personal_sign_matches_a_known_signature() {
        use crate::evm::eip712::personal_message_digest;
        // eth_account `Account.from_key(0x...01).sign_message("hello")`.
        let signer = EvmLocalSigner::from_private_key_hex(
            "0x0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        let signature = signer
            .sign_digest(&personal_message_digest(b"hello"))
            .unwrap();
        assert_eq!(
            hex::encode(signature),
            "e5ddc160e4c8f92de507c7db9b982d4f9b7197bfa421864aeadc586bc96b09ae\
             0ba0c5b131650ae4994cff1839341d00f3735ef5abc62ac8fe2cf50f65208e2a1b"
        );
    }

    #[test]
    fn rlp_encoder_matches_small_known_values() {
        assert_eq!(rlp_u128(0), vec![0x80]);
        assert_eq!(rlp_u128(15), vec![0x0f]);
        assert_eq!(rlp_bytes(b"dog"), vec![0x83, b'd', b'o', b'g']);
        assert_eq!(
            rlp_list(&[rlp_bytes(b"cat"), rlp_bytes(b"dog")]),
            vec![0xc8, 0x83, b'c', b'a', b't', 0x83, b'd', b'o', b'g']
        );
    }

    #[test]
    fn sign_eip1559_matches_reference_rlp_encoding() {
        let signer = EvmLocalSigner::from_private_key_hex(
            "0x0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        for data in [vec![], vec![0x01], vec![0xab, 0xcd], vec![0xef; 200]] {
            let tx = Eip1559Transaction {
                chain_id: 10_143,
                nonce: 42,
                max_priority_fee_per_gas: 1_500_000_000,
                max_fee_per_gas: 50_000_000_000,
                gas_limit: 250_000,
                to: [0x22; 20],
                value: 0,
                data,
            };
            let ref_fields = vec![
                rlp_u128(u128::from(tx.chain_id)),
                rlp_u128(u128::from(tx.nonce)),
                rlp_u128(tx.max_priority_fee_per_gas),
                rlp_u128(tx.max_fee_per_gas),
                rlp_u128(u128::from(tx.gas_limit)),
                rlp_bytes(&tx.to),
                rlp_u128(tx.value),
                rlp_bytes(&tx.data),
                rlp_list(&[]),
            ];
            let ref_unsigned = rlp_list(&ref_fields);
            assert_eq!(tx.rlp_unsigned(), ref_unsigned);

            let mut signing_payload = Vec::with_capacity(1 + ref_unsigned.len());
            signing_payload.push(0x02);
            signing_payload.extend_from_slice(&ref_unsigned);
            let digest: [u8; 32] = Keccak256::digest(&signing_payload).into();
            let (y_parity, sig) = signer.sign(&digest);

            let trim = |b: &[u8]| match b.iter().position(|x| *x != 0) {
                Some(i) => rlp_bytes(&b[i..]),
                None => rlp_u128(0),
            };
            let mut signed_fields = ref_fields;
            signed_fields.extend([
                rlp_u128(u128::from(y_parity)),
                trim(&sig[..32]),
                trim(&sig[32..]),
            ]);
            let mut expected = vec![0x02];
            expected.extend_from_slice(&rlp_list(&signed_fields));
            assert_eq!(signer.sign_eip1559(&tx).unwrap(), expected);
        }
    }
}
