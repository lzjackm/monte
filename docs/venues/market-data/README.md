# Market Data Venues

Each page covers one venue's public market data: what we record, how its
instrument IDs work, how its book and trades behave, and how to run its
recorder.

- How recorders are configured and run on a host:
  [Live Recording Setup](../../operations/recorder-setup/README.md).
- How segments are stored and replayed:
  [Market Data Storage and Replay Specification](../../reference/market-data-spec/README.md).

| Venue | Chain | Book granularity | Trades vs. book | Backfill | Simulatable | Order entry |
| --- | --- | --- | --- | --- | --- | --- |
| [Kuru (KURU2)](kuru2.md) | Monad | Order by order | Atomic | Yes (RPC / ClickHouse) | Yes (OrderByOrder) | [Yes](../order-entry/kuru2.md) |
| [Perpl](perpl.md) | Monad | Order by order | Atomic | Yes (RPC) | Yes (OrderByOrder) | [Yes](../order-entry/perpl.md) |
| [Crystal](crystal.md) | Monad | Order by order | Atomic | Yes (RPC) | Yes (OrderByOrder) | [Yes](../order-entry/crystal.md) |
| [HelloTrade](hellotrade.md) | Monad | Levels (images) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/hellotrade.md) |
| [Travix](travix.md) | Off-chain | Levels (diffs) | No local cleaning | Live-only | Signals only | [Yes](../order-entry/travix.md) |
| [Uniswap v3 (UNIV3)](univ3.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Levels (AMM curve) | Atomic | Yes (RPC) | Yes (CLMM) | [Yes](../order-entry/univ3.md) |
| [Uniswap v4 (UNIV4)](univ4.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Levels (AMM curve) | Atomic | Yes (RPC) | Yes (CLMM) | [Yes](../order-entry/univ4.md) |
| [Aftermath Perps (AFPERPS)](aftermath-perps.md) | Sui | Order by order | Atomic | Yes (gRPC / GraphQL) | Yes (OrderByOrder) | [Yes](../order-entry/aftermath-perps.md) |
| [Extended](extended.md) | Starknet | Levels (diffs + BBO) | No local cleaning | Live-only | Yes (Levels) | [Yes](../order-entry/extended.md) |
| [Hyperliquid](hyperliquid.md) | Hyperliquid | Levels (`l2` + `bbo`) | Book leads | Live-only | Yes (Levels) | [Yes](../order-entry/hyperliquid.md) |
| [Lighter](lighter.md) | Lighter | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/lighter.md) |
| [ATLAS](atlas.md) | Off-chain | Levels (diffs) | Not measured | Live-only | Signals only | [Yes](../order-entry/atlas.md) |
| [Binance](binance.md) | Off-chain | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/binance.md) |
| [Bitget](bitget.md) | Off-chain | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | No |
| [Bybit](bybit.md) | Off-chain | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/bybit.md) |
| [Crypto.com (CDC)](cdc.md) | Off-chain | Levels (diffs) | Trades lead | Live-only | Signals only | No |
| [Coinbase](coinbase.md) | Off-chain | Levels (diffs) | No local cleaning | Live-only | Yes (Levels) | [Yes](../order-entry/coinbase.md) |
| [Gate](gate.md) | Off-chain | Levels (diffs) | Book leads | Live-only | Yes (Levels) | No |
| [Kraken](kraken.md) | Off-chain | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/kraken.md) |
| [KuCoin](kucoin.md) | Off-chain | Levels (diffs) | No local cleaning | Live-only | Signals only | No |
| [OKX](okx.md) | Off-chain | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/okx.md) |
| [Polymarket](polymarket.md) | Polygon | Levels (diffs) | Book leads | Live-only | Yes (Levels) | [Yes](../order-entry/polymarket.md) |
| [Upbit](upbit.md) | Off-chain | Levels (images) | No local cleaning | Live-only | Signals only | No |
| [NASDAQ](nasdaq.md) (via Databento) | Off-chain | Top of book, levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [NYSE](nyse.md) (via Databento) | Off-chain | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [NYSE Arca](arca.md) (via Databento) | Off-chain | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [Cboe BZX (BATS)](bats.md) (via Databento) | Off-chain | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [Cboe EDGX](edgx.md) (via Databento) | Off-chain | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [IEX](iex.md) (via Databento) | Off-chain | Top of book | No local cleaning | Yes (Databento) | Signals only | No |
| [Databento blended markets](databento.md) (`EQUS.MINI`) | Off-chain | Top of book | No local cleaning | Yes (Databento) | Signals only | No |
| [Pyth Pro](pyth.md) *(price feed)* | Off-chain | Top of book (aggregate, no sizes) | No trades | Yes (Pyth Pro) | Signals only | No |
| [Kuru](kuru.md) *(retired; archived data only)* | Monad | Order by order | Atomic | Archived only | Yes (OrderByOrder) | No |
