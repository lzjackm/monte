# ATLAS Market Data

Live-only level-delta and trade feed for ATLAS perpetual and spot markets, from the public `/market/ws` websocket.

| | |
| --- | --- |
| **Products & IDs** | Perpetuals (`ATLAS.BTCUSDTP`) and spot (`ATLAS.ZROUSDT`), addressed by numeric `marketId` (a perp's is `2^32 + id`) |
| **Book** | One venue snapshot on subscribe (up to 500 levels a side), then absolute level changes (`order_book`, `interval` `0ms`); capped at `max_book_depth_bps` |
| **Trades vs. book** | Not measured; `trades_lead_the_book` is off |
| **Per-event updates** | **Event-driven (not fixed-interval conflated)** — `order_book` subscribes at `interval: "0ms"` (no 50 ms conflation) with chained `prevUpdateId` → `updateId` deltas, and `trades` emits one row per trade print (whether each `0ms` book frame is strictly 1:1 with a matching-engine event vs. batched per block is unmeasured). |
| **Same-event correlation** | **No** — book rows archive `sourceSequence` (`updateId`) and `prevUpdateId`, while trade rows set both to `null` and carry `tradeId`; `streamSeq` (`seq`) is independent per subscription (`order_book` vs. `trades`), and no order, tx, or shared sequence ID links trades to each other or to book updates. |
| **Venue time ⇒ distinct event** | **Unmeasured (assume No)** — both `order_book` and `trades` carry millisecond `timestamp` (falling back to `receivedTimestampNs` if absent), but clock alignment between the two streams has not been measured (`supports_venue_time: false`). |
| **Clock** | Replay on receive time; the venue's message `timestamp` (ms) preserved (`supports_venue_time`: **no**, not yet checked) |
| **Seeding & backfill** | No minute book snapshots; late joiners seed from level updates; **live-only** (no backfill) |
| **Simulation & trading** | No queue model yet (signals only) · [ATLAS Order Entry](../order-entry/atlas.md) *(perps only)* |
| **Units** | Base units (markets whose size multiplier is not 1 are refused; no `instrument-metadata.json` entry needed) |

::: warning Watch out
- **No simulator queue model:** no level-queue measurement exists for ATLAS yet, so `QueueModel::for_instrument` returns `None` and a strategy simulation refuses ATLAS instruments. Recordings can be used for signal sampling.
- **No minute book snapshots:** ATLAS sends a snapshot only on subscribe, so a consumer that joins later seeds from level updates and never holds a book it can prove complete.
- **No unseed marker on a gap:** on lost frames the recorder resubscribes and the new snapshot replaces the book, but it publishes no empty-snapshot marker in between, so a live consumer keeps the old book until the snapshot arrives.
- **Live-only:** a stopped recorder leaves a permanent gap.
:::

## How the Feed Works

### Instruments

- **Native ID:** the `marketId` from `atlas.getSymbols` (`4294967297` is the BTC perp; a spot market's is its `id`).
- **Instrument ID:** a perp is its base, its quote and `P` (`BTCUSDT-PERP` is `ATLAS.BTCUSDTP`); a spot market is its base then its quote (`ZRO/USDT` is `ATLAS.ZROUSDT`). The rule is in `crates/venues/src/atlas.rs`, with a test pinning every mainnet market's name.
- **Validation & units:** at startup the recorder looks each market up with `atlas.getSymbols` and refuses an unlisted `marketId` or a market whose size multiplier is not 1.
- **Market definitions:** each segment header carries the instrument, `marketId`, kind, the venue's symbol, base, quote, tick size, lot size, minimum and maximum order size and notional, and the aggressive collar under `market_definition`. Simulation reads the lot size, minimum order size and minimum notional from it. See [Market Definitions](../../architecture/market-definitions.md).

### Book

- **One venue snapshot, then level changes:** `order_book` sends a snapshot on subscribe, then each change as an absolute level quantity (`"0"` removes a level). The recorder subscribes with `interval` `0ms`, every change rather than 50 ms conflations.
- **Message order:** each book message carries `updateId` (increasing, not contiguous), and each change names the message before it (`prevUpdateId`). There is no checksum.
- **Seeding:** like Lighter's, the feed does not wait for a snapshot (`feed_waits_for_a_snapshot` is false), since one comes only on subscribe.

### Trades and book alignment

- **Trades:** `trades` sends the last 50 trades on subscribe, then each new trade with its aggressor side. The trades sent on subscribe are history and are not recorded.
- **Trades leading the book:** not measured yet, so the Engine does not apply trades to the book (`trades_lead_the_book` is false).

### Clock and latency

- **Replay clock:** the recorder's receive time (`receivedTimestampNs`). `timestampNs` is the message's `timestamp` (ms) for book messages and the trade's `timestamp` (ms) for trades.
- **Venue time (`supports_venue_time: false`):** not yet checked against recorded fills.
- **Transport choice:** the venue offers one market websocket; no alternative transport was benchmarked.

## Gaps and Validity

- **Sequence checks:** each subscription numbers its frames (`seq`, from 1). A frame that skips, repeats or steps back, or a change whose `prevUpdateId` is past the book's `updateId`, means frames were lost: the recorder drops that subscription's frames, unsubscribes and subscribes again, and the new snapshot replaces the book. A change at or before the book's `updateId` is stale and skipped.
- **Disconnects:** the recorder exits with an error when the socket ends, goes silent for 60 s, or the venue closes a subscription (`stream.closed`), so the service manager restarts it.
- **Feed validity:** see [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

```json
{
  "name": "atlas",
  "binary": "atlas_recorder",
  "instruments": [{"market_id": 4294967297}]
}
```

- **Binary:** `atlas_recorder` (`crates/market_data/src/atlas.rs`).
- **Env vars:** `MARKET_DATA_RECORDED_INSTRUMENTS` and `MARKET_DATA_SEGMENT_SPOOL` (required); optional `ATLAS_API_URL` (default `https://api.atlas.layerzero.network`) and `ATLAS_WS_URL` (default `wss://ws.atlas.layerzero.network`).
- **Output layout:** `atlas/<perp|spot>/events/<SYMBOL>/YYYY/MM/DD/`, schema `crates/market_data/schemas/atlas_market_event.avsc`.
- **Replay:** the shared level archive (`crates/market_data/src/replay/atlas.rs`).
- **Fixture:** `tests/fixtures/market_data/atlas/` holds about five minutes of the BTC perp, sampled by `tests/test_level_book_signal_sampling.py`.
