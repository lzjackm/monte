# ATLAS Order Entry

Live trading on ATLAS perpetuals with orders an instruction key signs, sent over ATLAS's trading websocket, with fills from the account's order report stream and no gas.

| | |
| --- | --- |
| **Products & IDs** | Perpetuals (`ATLAS.BTCUSDTP`, `market_id: 4294967297`) · spot markets refused |
| **Transport** | Trading WS `/seq/ws` (signed transactions, JSON-RPC answers) + account WS `/account/ws` (`stream.orders`) on an `atlas-oe` worker; HTTP `/seq/tx` for recovery's cancel resends and shutdown cancels |
| **Auth & gas** | Instruction key (secp256k1) bound to the account by its owner; no gas |
| **Order types** | Limit `Ioc` and `Gtc`, post-only on `Gtc` (`post_only` not required) |
| **Client order IDs** | Yes (16 bytes, pre-ack cancels supported) |
| **Native modify** | No (`price_change_mode: modify` refused) |
| **Fills** | `stream.orders` WS reports |
| **Fees** | Reported per fill (`fills_report_fees: true`; fee config keys refused) |
| **Position & margin** | Cross margin; starting position read from the account (`atlas.getPositions`) |
| **Startup** | Cancels this writer's orders on the market; other writers' orders are logged and left |
| **Shutdown** | Cancel per order by client order ID over HTTP, then a sweep of this writer's orders (`shutdown_grace_secs`: `10` s) |
| **Dead-man switch** | None |
| **Reconnect & recovery** | Resubscribe after the last report applied, look up unanswered placements by client order ID (never resent), resend unanswered cancels over HTTP, wait for fills, verify position |
| **Market data** | [ATLAS Market Data](../market-data/atlas.md) |

::: warning Watch out
- **The owner binds the key first:** the instruction key must be bound to the account with the Full scope and increasing nonces before startup (`atlas_bind_key`, below). Startup refuses an unbound key or one with another scope or nonce mode.
- **One writer per nonce channel:** the venue takes a nonce only above the highest it has applied on the channel, so each writer on one key needs its own `nonce_channel` (0 to 3). The wallet lock claims the key's channel and the account's market.
- **Aggressive collar:** a taking order's limit must lie within the market's collar around the mark (`aggressiveCollarBps` in `getSymbols`: 125 bps on BTC, 250 on ETH, 500 on most others). The venue refuses an order past it whole; the adapter does not track the mark, so it cannot check this locally.
- **Host clock:** increasing nonces carry the Unix millisecond, which must stay within the venue's window (60 s behind, 10 s ahead).
- **No simulator queue model:** ATLAS has no level-queue measurement yet, so a strategy cannot be simulated on its recordings; see [ATLAS Market Data](../market-data/atlas.md).
:::

Venue-neutral steps: [Running Live Strategies](../../operations/live-strategies.md) · Comparison: [Order Entry](README.md#comparison).

## Orders

- Every order is a limit `placeOrder`, cross-margined, not reduce-only, with no builder fee. An IOC fills at its limit or better and its remainder expires; a GTC order rests, post-only when the strategy asks. A post-only IOC is refused locally.
- The price must be a whole number of the market's tick and the size a whole number of its lot, within its minimum and maximum size and notional; each is checked locally (`InvalidPrice`, `InvalidSize`, `BelowMinimumValue`).
- Each order carries a client order ID the adapter assigns before sending: the tag `MNTE`, the nonce channel, and a counter. Cancels name the order by it, so an order can be cancelled before its answer.
- The venue matches an order on arrival and answers with `placeOrderAccepted`: how much filled and how much rests. An IOC's answer always rests nothing. The answer carries no fees or fill prices.
- The venue has a `replaceOrder`, but it always rests a GTC order and loses queue priority, so the adapter sends no modify.
- A refusal is a JSON-RPC error, and its code decides the reason: 40, 55 (outside the collar) and 176 `InvalidPrice`; 42 and 43 `InvalidSize`; 59 `PostOnlyWouldCross`; 65 `NoFreeSlot`; -20001 `RateLimited`; codes that mean nothing was submitted (-10006, -10007, -10008, -10009, -20015, -11018, -11030, -11031, -11049, -11195, 227) `NotSent`; malformed or impossible orders (32, 33, 34, 38, 45, 46, 47, 49, 50, -32602, -10013, -10015, -10022) `InvalidOrder`; anything else, margin and nonce refusals included, `VenueError`.

## Fills and Fees

- Fills come from `stream.orders`, one report per fill, with its price, size, fee (quote asset, negative for a rebate), and maker or taker side.
- An order is `Accepted` at its answer, `Filled` once per fill, and ends once its fills add up to what the venue says filled: an IOC's remainder is then `Expired`. Fills reported before the answer wait for it. An ending whose fills have not arrived within 5 s starts recovery.
- `fills_report_fees` is true, so a config may not set fees. The default fees for simulation are tier 0 of the [published schedule](https://docs.atlas.layerzero.network/fees/trading-fees): perps 1.5 bps maker and 4.5 bps taker, spot 4.0 and 7.0, before any ZRO staking or market discount.

## Position and Margin

- The position is the account's cross position on the market (`atlas.getPositions`), read at startup once this writer's orders are cancelled, and again after each recovery, where it must equal what the fills add up to.
- A fill on the market that this venue did not place, or a liquidation or assignment fill, is fatal. Fills on the account's other markets are not this venue's and are ignored.
- Self-trade prevention is the venue's, always on and wallet-wide: an incoming order is never cancelled, and an order of the same account (or of the wallet, with the owner's `setStpLevel wallet`) resting against it is. Nothing per order keeps an order from matching another wallet's orders.

## Startup and Shutdown

- Startup checks the instrument and tick against `getSymbols`, and that the instruction key is bound to the account with the Full scope and increasing nonces (`atlas.getKeys`). It cancels the orders this writer rests on the market (client order IDs with its tag and nonce channel) over HTTP and confirms none is left. Orders of other writers on other markets are logged and left; an order of another writer on this strategy's market refuses startup (after our own orders are cancelled).
- It then subscribes to `stream.orders` and opens `/seq/ws` with a handshake frame the instruction key signs (EIP-712 `RetailWsHandshake`).
- Shutdown cancels each open order by client order ID over HTTP, then sweeps this writer's orders on the market. The venue's `cancelAllOrders` is never sent: it would take other writers' orders on the market too.
- `shutdown_grace_secs` defaults to 10, as on the other off-chain venues.

## Failures and Recovery

| Failure | Handling |
| --- | --- |
| Account stream silent for 10 s (it sends a heartbeat every second) or trading socket silent for 30 s | Recovery |
| A write with no answer within 10 s, or an answer whose outcome is unknown (-10010, -10011, -32603, -20003) | Recovery |
| Fills an ended order expects not arriving within 5 s | Recovery |
| A report gap the venue can no longer replay (`gapNotice`, after about an hour away) | Fatal |
| A position the fills do not explain, or a recovery that cannot finish | Fatal |

- Recovery resubscribes the account stream after the last report applied (`afterReportNo`), so the venue replays every report missed, and opens a new trading socket. New requests are refused as not sent meanwhile.
- A placement whose answer was lost is never resent: if it never reached the venue, a resend would place it now, at a price chosen for then. It is looked up by its client order ID (`getOrderByClOrdId`) until found, or until its nonce is too old for the venue to take (75 s after it was signed: the venue's 60 s window, the 10 s the host clock may run ahead, and 5 s for reads to catch up). Found, it was placed; never found, it is rejected as not sent. Recovery can therefore take up to that long after a lost placement.
- A cancel whose answer was lost is resent as the same bytes over `/seq/tx`; a resend of one that applied is refused for its nonce. Writes of a batch that were never attempted, because an earlier write failed, are rejected (or their cancels refused) as not sent at once.
- Recovery waits for every fill an ended order expects, then checks the position. Where the answer and the order reports disagree on how much an order filled, it waits for the most any of them says.
- An order report that ends an order without `filledSize`, or a fill without `tradeId`, is fatal. Ended orders and the trade IDs of their fills are kept for a while: a fill replayed with a trade ID already counted is skipped, while a new fill of an order that ended here, or a report saying it filled more than was counted, is fatal.
- On a fatal, the worker cancels open orders by client order ID and sweeps this writer's orders on the market over HTTP.

## Timestamps

- Send (#7, #8): the signed transaction's write to `/seq/ws`; a write resent in recovery keeps its first timing.
- Answer (#10): when the worker had the answer (a write's reply or a `stream.orders` report). Venue time (#11): a fill report's `timestamp`; a write's reply carries no time.

## Configuration

```json
{
  "type": "Atlas",
  "instrument": "ATLAS.BTCUSDTP",
  "tick_size": 1,
  "market_id": 4294967297,
  "account": "0x...",
  "nonce_channel": 0,
  "private_key_env": "ATLAS_KEY",
  "max_order_quantity": 0.05,
  "max_order_quote_notional": 2000
}
```

### Config fields

| Field | Required | Notes |
| --- | --- | --- |
| `instrument` | yes | `ATLAS.` and the market's symbol: base, quote, `P` for a perp |
| `tick_size` | yes | A whole number of the market's tick |
| `market_id` | yes | The perp's `marketId`, `2^32 + id` (4294967297 for BTC) |
| `account` | yes | The account traded, `0x` and 40 hex digits |
| `nonce_channel` | no | 0 to 3, default 0; each writer on one key needs its own |
| `private_key_env` | no | The instruction key's private key, default `STRATEGY_PRIVATE_KEY` |
| `api_url`, `websocket_url` | no | Default `https://api.atlas.layerzero.network`, `wss://ws.atlas.layerzero.network` |
| `shutdown_grace_secs` | no | Default 10 |
| `max_order_quantity`, `max_order_quote_notional` | no | Order size caps |

### Binding the key

The account's owner signs a `setInstructionKey` bind in a browser wallet, so the owner key never reaches monte. `atlas_bind_key typed-data` prints the EIP-712 typed data and a console snippet for `eth_signTypedData_v4`; `atlas_bind_key envelope` checks that the signature recovers the owner and turns it into the request to `POST /seq/tx` (`atlas.sendWalletReadyRequest` with the Terms of Use for a new wallet, `atlas.sendRawTransaction` otherwise). It prints the request and sends nothing. The bind gives the key the Full scope, increasing nonces, and no builder fee.

## Implementation Notes

- `crates/venues/src/atlas/signing.rs` encodes commands and signs them in Opaque mode: `keccak256(0x19 0x00 ‖ last 20 bytes of keccak256("atlas/transaction/v1") ‖ 0x00 ‖ 0x01 ‖ keccak256("atlas") ‖ keccak256(transaction))`. The digest is also the transaction's `txId`. `typed.rs` has the EIP-712 forms of the bind and the trading socket's handshake.
- The layouts, selectors and type strings follow the [API docs](https://docs.atlas.layerzero.network/api/authentication). The tests build each command's bytes by hand from the docs' field tables, check the docs' domain separators, handshake digest and nonce examples, and check that signatures recover the key (Hardhat's first account, a public test key).
- The transport is the venue's trading websocket; HTTP `/seq/tx` is used only where a socket is not, in recovery and shutdown. No benchmark of the two was made.

::: details Nonces
Nonces are increasing: `(unix_ms << 18) | (seq << 8) | channel`, each above the last on the channel and no lower than the current millisecond's first, so a clock that steps back never lowers them. A refused transaction spends no nonce.
:::
