# Market Data Storage and Replay Specification

- **Receive-time replay clock:** off-chain venues segment and replay on
  recorder receive time; on-chain venues segment on block time and restamp to
  receive time during replay.
- **1-second file discovery padding:** replay expands `[start, end]` by 1 s on
  each side when matching segment filenames so rows straddling a boundary are
  never missed.
- **Quantity conversion happens at read time:** raw venue quantities stay in
  Avro segments and are converted to base units on replay and live consumption.

The implementation contract for the `monte-market-data` crate, for
contributors changing a recorder, a venue parser, or replay. Read
[Recording](../../architecture/recording.md) first for the recorder model.

| Page | Covers |
| --- | --- |
| This page | Quantity conversion, the replay contract, and which clock replay runs on |
| [Public Websocket Feeds](public-feeds.md) | The segment layout CDC, Hyperliquid, Coinbase, Kraken, Polymarket, and Upbit share |
| [On-chain Recording Engine](onchain-engine.md) | The shared on-chain loop: blocks, windows, snapshots, resume, live stream |

- **Each venue's** events, segments, normalization, seeding, and settings are
  in the Recording and Development section of its
  [market data page](../../venues/market-data/README.md), including the
  retired Kuru's segment format, which still replays.
- **Operating recorders** (shared environment, supervision, repair) is in
  [Recorder Setup](../../operations/recorder-setup/README.md).

## Contents

- [Quantity Conversion](#quantity-conversion)
- [Replay Contract](#replay-contract)
- [Timestamp Basis](#timestamp-basis)
  - [Clock field per venue](#clock-field-per-venue)
  - [What the clock decides](#what-the-clock-decides)
  - [File names and discovery](#file-names-and-discovery)

## Quantity Conversion

- **Configured in**
  [`config/instrument-metadata.json`](../../../crates/market_data/config/instrument-metadata.json),
  keyed by canonical instrument.
- **Archives and live envelopes keep decoded venue quantities.** Replay and
  live consumers convert book and trade quantities into underlying units
  before delivering engine packets.
- **Prices and raw wire fields are preserved.**
- **One multiplier applies to all of history.** See
  [Instrument Metadata](../instrument-metadata.md) for the schema, overrides,
  contract values, and stats backfills.

## Replay Contract

Historical replay has two layers:

- **`HistoricalMarketDataReader`** reads one instrument's Avro files and turns
  venue rows into `MarketDataPacket`s: the `MarketDataUpdate`s that share one
  timestamp. Each parser looks one row ahead to bundle same-timestamp rows into
  one packet, so consumers see them as one atomic unit and run end-of-packet
  logic once. A recorder publishes the same rows live as one envelope, so a
  live strategy gets the same packet.
- **`HistoricalReplayRun`** owns a run's feed list and time window, and merges
  the per-feed packet streams before handing packets to `MarketDataEngine`.

Ordering:

- **Within a feed**, readers keep record order within each loaded window.
  CSV signal sampling loads one-minute windows, which can change order across
  window boundaries; see
  [Signal sampling input memory](../../core-workflow/profiling.md#signal-sampling-input-memory).
- **Across feeds**, `HistoricalReplayRun` does the only merge: it takes the
  lowest-timestamp stream head, breaking ties by the configured feed order.
  Multi-feed runs are deterministic without reordering any feed.

## Timestamp Basis

This is the archive-side detail: which field each venue stores and how files
are segmented and read. For what a strategy sees in replay and live, see
[Timestamps](../../concepts/timestamps.md).

- **Replay runs on receive time**, the time the data was received, and live
  stamps packets the same way. A strategy sees one ordering in production and
  in research.
- **Why not exchange time:** exchange clocks lag, round to the millisecond,
  and occasionally jump. Ordering by them gives an order no live system saw.
- **On-chain venues** (Aftermath Perps, Crystal, Kuru, KURU2, Perpl, UNIV3, UNIV4): a
  following recorder stamps each block when it receives it, strictly
  increasing per run, and archives that on every row of the block as
  `receivedTimestampNs`. Live
  publishes the block with the same time. A block arrives about 2 s after its
  whole-second block time, since only finalized blocks are recorded, so
  ordering on block time would put an on-chain packet ahead of CEX packets
  that live trading saw first.
- **Backfilled and catch-up rows** were never received live and keep
  `receivedTimestampNs` null. They replay on block time, except that once a
  feed has replayed a receive time, a row without one is held at or after it,
  so the feed never steps back. Archives from before the field existed replay
  on block time. See `replay/receive_time.rs`.

### Clock field per venue

Each archived row carries up to three timestamps, normalized to Unix epoch
nanoseconds:

1. **Receive time (`receivedTimestampNs`):** when the recorder received the
   data. Replay and live trading run on this clock (`MarketUpdateHeader::timestamp_ns`).
2. **Venue time (`timestampNs`):** the venue's matching-engine or event time,
   exposed as `MarketUpdateHeader::venue_timestamp_ns` (a row whose
   `timestampNs` equals its `receivedTimestampNs` has no venue time). See
   [Venue Time](../../concepts/execution-and-simulator-semantics.md#venue-time).
3. **Publish / message time (`eventTimestampNs`, optional):** when the venue
   sent/published the message, archived where a venue reports it separately
   from execution time (useful for offline publish-lag and network-latency
   analysis; ignored by replay).

| Venue (stream) | Receive time (replay clock) | Venue time (`timestampNs` → `venue_timestamp_ns`) | Publish / message time (`eventTimestampNs`) |
| --- | --- | --- | --- |
| **Binance** spot — book (`depth`) | `receivedTimestampNs` | `receivedTimestampNs` (spot partial depth has no venue time; diff depth uses `E`, minute images use write time) | `E` (diff depth only; `null` on partial depth / minute images) |
| **Binance** spot — trades (`trade`) | `receivedTimestampNs` | `T` (trade execution time) | `E` (event/send time) |
| **Binance** perp — book (`depth`) | `receivedTimestampNs` | `T` (transaction time; falls back to `E`; minute images use write time) | `E` (event/send time; `null` on minute images) |
| **Binance** perp — trades (`trade`) | `receivedTimestampNs` | `T` (trade execution time) | `E` (event/send time) |
| **Bitget** — book (`books50` / `books`) | `receivedTimestampNs` | `data[].ts` (ms; minute images use write time) | Envelope `ts` (ms; `null` on minute images) |
| **Bitget** — trades (`publicTrade`) | `receivedTimestampNs` | `data[].T` (trade fill time, ms) | Envelope `ts` (ms) |
| **Bybit** — book (`orderbook`) | `receivedTimestampNs` | `cts` (matching-engine time; falls back to `ts`; minute images use write time) | — (not archived separately) |
| **Bybit** — trades (`publicTrade`) | `receivedTimestampNs` | `T` (trade fill time) | — (not archived separately) |
| **CDC** — book (`book`, `book.update`) | `receivedTimestampNs` | `tt` (matching-engine time, ms; falls back to `t`; minute images use write time) | `t` (publish time, ms; `null` on minute images) |
| **CDC** — trades (`trade`) | `receivedTimestampNs` | `t` (trade execution time, ms) | — (not archived separately) |
| **Coinbase** — book (`level2`) | `receivedTimestampNs` | Envelope `timestamp` on snapshots; max level `event_time` on updates | — (not archived separately) |
| **Coinbase** — trades (`matches`; legacy `market_trades`) | `receivedTimestampNs` | Trade `time` | — (not archived separately) |
| **Gate** — book (`obu`) | `receivedTimestampNs` | `result.t_us` (μs, falls back to `result.t` ms / envelope `time_us`; minute images use write time) | Envelope `time_us` (μs, falls back to `time_ms` / `time`; `null` on minute images) |
| **Gate** — trades (`trades`) | `receivedTimestampNs` | `result.create_time_us` (μs, falls back to `create_time_ms` / `create_time` / envelope `time_us`) | Envelope `time_us` (μs, falls back to `time_ms` / `time`) |
| **Hyperliquid** — book (`l2` -> `L2Book`, `bbo`; legacy `l2Book`) & trades | `receivedTimestampNs` | Server `time` | — (not archived separately) |
| **Kraken** — book & trades | `receivedTimestampNs` | Message `timestamp` (minute images use write time) | — (not archived separately) |
| **KuCoin** — book (`obu`, `increment@10ms`) | `receivedTimestampNs` | `d.M` (ns matching-engine time; minute images use write time) | `P` (ns publish time; `null` on minute images) |
| **KuCoin** — trades (`trade`) | `receivedTimestampNs` | `d.M` (ns matching-engine time) | `P` (ns publish time) |
| **Lighter** — book (`order_book`) | `receivedTimestampNs` | `last_updated_at` (μs) | — (not archived separately) |
| **Lighter** — trades (`trade`) | `receivedTimestampNs` | `transaction_time` (μs) | — (not archived separately) |
| **ATLAS** — book (`order_book`) | `receivedTimestampNs` | Message `timestamp` (ms) | — (not archived separately) |
| **ATLAS** — trades (`trades`) | `receivedTimestampNs` | Trade `timestamp` (ms) | — (not archived separately) |
| **Extended** — book (`full`, `bbo`) | `receivedTimestampNs` | Envelope `ts` (ms; minute images use write time) | — (null) |
| **Extended** — trades (`trades`) | `receivedTimestampNs` | Trade `T` (ms) | Envelope `ts` (ms) |
| **OKX** — book & trades | `receivedTimestampNs` | `ts` (ms) | — (not archived separately) |
| **Polymarket** — book (`book`, `price_change`) | `receivedTimestampNs` | `timestamp` (ms; minute images use write time) | — (not archived separately) |
| **Polymarket** — trades (`last_trade_price`) | `receivedTimestampNs` | `timestamp` (ms) | — (not archived separately) |
| **Travix** — book (`v1_orderbook`) | `receivedTimestampNs` | — (no venue timestamp on book frames; `timestampNs` stores receive/image time) | — (not archived separately) |
| **Travix** — trades (`v1_trades`) | `receivedTimestampNs` | `timestamp` (ms; falls back to receive time if absent) | — (not archived separately) |
| **Upbit** — book (`orderbook`) | `receivedTimestampNs` | `timestamp` (`tms`, ms) | `timestamp` (`tms`, ms) |
| **Upbit** — trades (`trade`) | `receivedTimestampNs` | `trade_timestamp` (`ttms`, matching-engine execution time, ms) | `timestamp` (`tms`, message publish time, ms) |
| **Databento** — events | `tsRecvNs` (Databento gateway `ts_recv`) | `tsEventNs` (`ts_event`) | `tsInDelta` (optional ns delta; not a separate epoch timestamp) |
| **Databento** — MBO `snapshots` | `snapshotTimestampNs` (Databento gateway `ts_recv`) | `snapshotTimestampNs` | — |
| **Pyth Pro** | `tsUpdateNs` (Pyth's channel tick time) | `tsFeedNs` (when the price was generated) | — (`tsLocalRecvNs`, the recorder's receive time, is archived for latency analysis) |
| **HelloTrade** | `timestampNs` (recorder receive time) | `sourceTimestampNs` (0 when absent) | — (not archived separately) |
| **On-chain** (Aftermath Perps, Crystal, Kuru, KURU2, Perpl, UNIV3, UNIV4) | `receivedTimestampNs` where not null, else `timestampNs` (block or Sui checkpoint time) | `timestampNs` (block or checkpoint time; `venue_timestamp_ns` is `None` on chain) | — |
| **On-chain snapshot streams** | `snapshotTimestampNs` (block time) | `snapshotTimestampNs` (block time) | — |

Two things the field names do not say:

- **Databento's receive time** is `ts_recv` as the DBN message carries it,
  which is Databento's gateway, not our host. Every other websocket venue uses
  the recorder's own clock.
- **Pyth Pro** replays on `tsUpdateNs`, the channel tick Pyth published the
  quote at, not on receive time, so a backfill from Pyth's history replays
  like the recording. See [Pyth Pro](../../venues/market-data/pyth.md#clock-and-latency).
- **HelloTrade** is off-chain and stores receive time, but under
  `timestampNs`, the name on-chain venues use for block time. Its files carry a
  `timestamp_basis` metadata key saying which it is.

### What the clock decides

The basis decides three things, which must agree:

- which timestamp a row is filtered and ordered by on replay;
- which one groups rows into a packet, so a packet is one source message
  rather than rows that happen to share a rounded exchange timestamp;
- which one segments archive files, so a file's name describes the interval
  of the clock replay searches by.

**On-chain venues are the exception to the last two.**

- Their files stay segmented, and their rows read and filtered, by block time:
  a restart re-records its open window from the chain, which gives the same
  blocks but not the same receive times.
- Replay restamps a feed's packets onto receive time after reading them. It
  splits a packet whose rows came from blocks received apart (several blocks
  share a whole-second block time) into one per block, as live sends them.
- A block read for one replay window but received after it ends is carried
  into the window it was received in, not dropped.

### File names and discovery

- **Files are named for the interval they cover**, not for their rows:
  `<segment_start_ns>_<segment_end_ns>`, clipped at the run's start for its
  first file and at the recorder's stop for its last. A file never claims
  coverage it lacks, and consecutive files leave no gap.
- **Older archives** are named from their last row, and off-chain ones on a
  clock replay no longer searches by, so a row in range can sit in a file
  whose name falls outside it.
- **So file discovery searches one second either side** of the requested range
  and leaves each reader's row filter to decide. The worst gap seen in
  practice is about 200 ms.
