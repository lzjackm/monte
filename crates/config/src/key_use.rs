/// How a venue uses its signing key, which decides whether two venues in a
/// multi-venue strategy may share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyUse {
    /// Sends its own transactions, numbered from the key's account nonce:
    /// Crystal, Perpl, and KURU2 with `order_entry` `direct`. A second sender
    /// on the key would take its nonces, and Perpl and Crystal stop when the
    /// nonce moves under them.
    AccountNonce,
    /// Signs Kuru Relay intents, numbered by the key's own intent nonce on
    /// the trading wallet, and sends no transaction: KURU2 through Relay. Its
    /// account nonce never moves.
    RelayIntents,
    /// Signs for an off-chain or non-EVM venue (AftermathPerps, Atlas,
    /// Extended, HelloTrade, Hyperliquid, Lighter, Travix), whose signing nonces are not
    /// checked against the others; it shares its key with nothing.
    Unshared,
}

impl KeyUse {
    /// Whether venues using one key in these ways can share it: at most one
    /// of them moves the account nonce, at most one signs Relay intents (two
    /// would interleave intent nonces and each other's would revert), and
    /// none is [`KeyUse::Unshared`] unless it is alone.
    pub fn can_share(uses: &[KeyUse]) -> bool {
        let count = |kind| uses.iter().filter(|&&used| used == kind).count();
        uses.len() <= 1
            || (count(KeyUse::Unshared) == 0
                && count(KeyUse::AccountNonce) <= 1
                && count(KeyUse::RelayIntents) <= 1)
    }
}
