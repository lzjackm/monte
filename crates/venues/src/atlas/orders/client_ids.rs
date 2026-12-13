//! The client order IDs this venue issues, which mark an order as this
//! writer's.

use super::super::signing::ClientOrderId;
use monte_core::Timestamp;

/// The first bytes of every client order ID this venue issues.
const TAG: &[u8; 4] = b"MNTE";

/// Client order IDs: `MNTE`, the nonce channel, three zero bytes, then a
/// big-endian counter started at the session's start time in nanoseconds,
/// so a restart never reuses one.
#[derive(Clone, Debug)]
pub(crate) struct ClientOrderIds {
    prefix: [u8; 8],
    start: u64,
    next: u64,
}

impl ClientOrderIds {
    pub(crate) fn new(channel: u8, start: Timestamp) -> Self {
        let mut prefix = [0; 8];
        prefix[..4].copy_from_slice(TAG);
        prefix[4] = channel;
        Self {
            prefix,
            start,
            next: start,
        }
    }

    pub(crate) fn issue(&mut self) -> ClientOrderId {
        let mut id = [0; 16];
        id[..8].copy_from_slice(&self.prefix);
        id[8..].copy_from_slice(&self.next.to_be_bytes());
        self.next += 1;
        id
    }

    /// Whether this writer issued `id`, by its tag and channel.
    pub(crate) fn is_ours(&self, id: &ClientOrderId) -> bool {
        id[..8] == self.prefix
    }

    /// Whether this session issued `id`, not an earlier one on the channel.
    pub(crate) fn issued_here(&self, id: &ClientOrderId) -> bool {
        let counter = u64::from_be_bytes(id[8..].try_into().expect("16-byte ID"));
        self.is_ours(id) && (self.start..self.next).contains(&counter)
    }

    /// Whether an earlier session on this channel issued `id` (`counter < start`).
    pub(crate) fn is_earlier_session(&self, id: &ClientOrderId) -> bool {
        let counter = u64::from_be_bytes(id[8..].try_into().expect("16-byte ID"));
        self.is_ours(id) && counter < self.start
    }
}

pub(crate) fn client_order_id_hex(id: &ClientOrderId) -> String {
    crate::evm::hex::hex_data(id)
}

pub(crate) fn parse_client_order_id(text: &str) -> Option<ClientOrderId> {
    crate::evm::hex::parse_hex_bytes(text).ok()
}
