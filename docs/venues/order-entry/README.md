# Order Entry

How each venue's order entry behaves: how orders reach the venue, what it accepts, where fills come from, and what happens at startup, shutdown, and on failure. Every venue page follows a standard **Order Entry Briefing** layout: an **At a Glance** spec table and **Watch out** callout at the top, **Orders**, **Fills and Fees**, **Position and Margin**, **Startup and Shutdown**, **Failures and Recovery**, and **Configuration** in the middle, and **Implementation Notes** (with collapsible reference details) at the bottom.

- Venue-neutral steps for going live (shadow mode, secrets, wallets, pre-trade checks): [Running Live Strategies](../../operations/live-strategies.md).
- How the live process sends orders and handles order events: [Prod Strategy Architecture](../../architecture/prod-strategy-architecture.md).

| Venue | Chain | Product | Transport | Modify | Cancel-all | Dead-man switch | Market data |
| --- | --- | --- | --- | --- | --- | --- | --- |
| [Kuru (KURU2)](kuru2.md) | Monad | Spot | Relay WS (default) or direct on-chain | Post-only in-place | No | None | [Yes](../market-data/kuru2.md) |
| [Perpl](perpl.md) | Monad | Perpetual | Direct on-chain (default) or forwarded API | In-place `Change` | No | None | [Yes](../market-data/perpl.md) |
| [HelloTrade](hellotrade.md) | Monad | Perpetual | EIP-712 signed WS | No | Yes (`cancelAll`) | None | [Yes](../market-data/hellotrade.md) |
| [Crystal](crystal.md) | Monad | Spot | Direct on-chain | In-place `replaceOrder` | No | None | [Yes](../market-data/crystal.md) |
| [Travix](travix.md) | Off-chain | Perpetual | REST + private WS (JWT) | No | No | None | [Yes](../market-data/travix.md) |
| [Uniswap v3 (UNIV3)](univ3.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Spot (CLMM) | On-chain (`MonteClmmExecutor`) | Atomic `v3ReplaceLimit` | Yes (`v3CancelAll`) | None | [Yes](../market-data/univ3.md) |
| [Uniswap v4 (UNIV4)](univ4.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Spot (CLMM) | On-chain (`MonteClmmExecutor`) | Atomic `v4ReplaceLimit` | Yes (`v4CancelAll`) | None | [Yes](../market-data/univ4.md) |
| [Aftermath Perps (AFPERPS)](aftermath-perps.md) | Sui | Perpetual | Direct on-chain (Sui Move PTBs over gRPC v2) | Atomic PTB `cancel_orders` + `place_limit_order` | No (`try_cancel_orders` batch) | None (`order_ttl_ms` + kill switch) | [Yes](../market-data/aftermath-perps.md) |
| [Extended](extended.md) | Starknet | Spot, perpetual | SNIP-12 signed REST + account WS | `cancelId` replace | Yes (`massCancel`) | `deadmanswitch` (30 s) | [Yes](../market-data/extended.md) |
| [Hyperliquid](hyperliquid.md) | Hyperliquid | Perpetual | Signed L1 actions over WS | `batchModify` (pipelined) | No | `scheduleCancel` (30 s) | [Yes](../market-data/hyperliquid.md) |
| [Lighter](lighter.md) | Lighter | Perpetual | Signed Schnorr tx over REST + WS | No | Yes (`CancelAllOrders`) | None | [Yes](../market-data/lighter.md) |
| [ATLAS](atlas.md) | Off-chain | Perpetual | Signed tx over WS (`/seq/ws`) | No | No | None | [Yes](../market-data/atlas.md) |
| [Binance](binance.md) | Off-chain | Spot, perpetual | WS API + User Data Stream | Spot `cancelReplace`; USD-M `modify` | Yes (per symbol) | None | [Yes](../market-data/binance.md) |
| [Bybit](bybit.md) | Off-chain | Spot, perpetual | V5 Trade WS + Private WS | No | Yes (per symbol) | None | [Yes](../market-data/bybit.md) |
| [Coinbase](coinbase.md) | Off-chain | Spot | REST (CDP JWT) + `user` WS | No | No (`batch_cancel`) | None | [Yes](../market-data/coinbase.md) |
| [Kraken](kraken.md) | Off-chain | Spot | Auth WS v2 + REST v0 | No | No (account-wide only) | None | [Yes](../market-data/kraken.md) |
| [OKX](okx.md) | Off-chain | Spot, perpetual | Private WS v5 | In-place `batch-amend-orders` | No | `cancel-all-after` (30 s) | [Yes](../market-data/okx.md) |
| [Polymarket](polymarket.md) | Polygon | Prediction market | EIP-712 REST + User WS | No | Yes (`cancel-market-orders`) | Optional (`/v1/heartbeats`, 5 s) | [Yes](../market-data/polymarket.md) |

## Comparison

### Execution, Auth & Orders

| Venue | Worker & transport | Secrets & funds | `post_only` required | Modify behavior | Gas limits |
| --- | --- | --- | --- | --- | --- |
| [Kuru2](kuru2.md) | `kuru2-relay-<n>` (Relay WS, 1/key) or `direct` on-chain | Key + `RPC_URL` + `RECONCILE_RPC_URL`; AccountCore deposit | No | Post-only Quoter only (`replaceBySlotPacked`); refused modify cancels old order | Relay pays; direct: packed 420k + 100k/order, IOC 600k |
| [Perpl](perpl.md) | `perpl-oe` (`evm/live.rs`) or `forwarded` API | Key + `RPC_URL` (forwarded: API key + `RPC_URL`); Perpl collateral | Yes | One `Change`, same order ID; refused change keeps parent | Place 450k, change 400k, cancel 300k, IOC 1.5M (forwarded: API pays) |
| [HelloTrade](hellotrade.md) | `hellotrade-oe`, EIP-712 WS | Key only (no gas); HelloTrade account | No | None (rejected at startup) | None |
| [Crystal](crystal.md) | `crystal-oe` (`evm/live.rs`) | Key + `RPC_URL`; deposits or wallet (`deposited_balances`) | Yes | One `replaceOrder`, same cloid; refused replace keeps parent | Limit/replace 350k, cancel 250k, IOC 600k |
| [Travix](travix.md) | `travix-oe`, REST + private WS | EVM wallet key (`private_key_env`, no gas); USDC collateral | No | None (rejected at startup) | None |
| [Univ3](univ3.md) / [Univ4](univ4.md) | `univ3-oe` / `univ4-oe` (`evm/live.rs`) | Key + chain RPC env var (`RPC_URL` on Monad; `ETHEREUM_RPC_URL`, `HYPEREVM_RPC_URL`, `BASE_RPC_URL`, `ARBITRUM_RPC_URL`, `ELYSIUM_RPC_URL`); pre-funded `MonteClmmExecutor` (EOA holds chain native gas token `MON`/`ETH`/`HYPE`) | Yes | Atomic `v3ReplaceLimit` / `v4ReplaceLimit`; refused replace keeps parent | Swap 350k, place 450k, cancel 400k, replace 650k, cancelAll 200k + 300k/order |
| [Aftermath Perps](aftermath-perps.md) | `aftermath-perps-oe`, Sui Move PTBs over gRPC v2 | `STRATEGY_PRIVATE_KEY` (Ed25519/ML-DSA-65/Hybrid) + `grpc_url`; `Account<USDC>` + SUI `AddressBalanceGas` | No | Atomic PTB `cancel_orders` + `place_limit_order`; refused replace keeps parent | `max_gas_budget_mist` (default 25M MIST); `gas_price_mist` defaults to `epoch_RGP` |
| [Extended](extended.md) | `extended-oe`, SNIP-12 REST + account WS | `EXTENDED_API_KEY` + Stark key (`STRATEGY_PRIVATE_KEY`, no gas); USDC collateral / spot balances | No | New signed order with `cancelId`; rejected modify may cancel parent | None |
| [Hyperliquid](hyperliquid.md) | `hyperliquid-oe`, signed L1 WS | API wallet key for `account_address` (no gas); perp balance | No | `batchModify` by cloid (new cloid, pipelined); crossing cancels old | None |
| [Lighter](lighter.md) | `lighter-oe`, REST (1 batch in flight) + WS | API key private key (no gas); USDC collateral | No | None (rejected at startup) | None |
| [ATLAS](atlas.md) | `atlas-oe`, trading WS + account WS | Instruction key bound by the owner (no gas); account collateral | No | None (rejected at startup) | None |
| [Binance](binance.md) | `binance-oe`, WS API (+ USD-M listenKey) | `BINANCE_API_KEY` + secret (HMAC or Ed25519, no gas); Spot or USD-M wallet | No | Spot `cancelReplace` (`STOP_ON_FAILURE`); USD-M `order.modify` (same IDs) | None |
| [Bybit](bybit.md) | `bybit-oe`, V5 Trade WS + Private WS | `BYBIT_API_KEY` + `BYBIT_API_SECRET` (no gas); UTA balances | No | None (rejected at startup) | None |
| [Coinbase](coinbase.md) | `coinbase-oe`, REST + `user` WS | CDP API key name + private key (no gas); portfolio spot balances | No | None (rejected at startup) | None |
| [Kraken](kraken.md) | `kraken-oe`, Auth WS v2 + REST v0 | `KRAKEN_API_KEY` + base64 secret (no gas); spot balances | No | None (rejected at startup) | None |
| [OKX](okx.md) | `okx-oe`, Private WS v5 | `OKX_API_KEY`, `OKX_API_SECRET`, `OKX_API_PASSPHRASE` (no gas); trading account | No | In-place `batch-amend-orders` (`cxlOnFail: false`); refused keeps parent | None |
| [Polymarket](polymarket.md) | `polymarket-oe`, EIP-712 REST + User WS | EVM key (`STRATEGY_PRIVATE_KEY`) + `POLYMARKET_API_KEY`/`SECRET`/`PASSPHRASE` (no gas); outcome shares + USDC/pUSD | No | None (rejected at startup) | None |

### Fills, Lifecycle & Safety

| Venue | Maker / taker fills | Startup position | Startup resting orders | Shutdown cancels & grace | Fatal-error sweep |
| --- | --- | --- | --- | --- | --- |
| [Kuru2](kuru2.md) | Maker: `KURU2` live stream; taker: receipt | Config (`target_base_quantity`) | Cancelled (own market only) | Packed cancel per order · 5 s | Relay: sweep after last intent expires; direct: left until next start |
| [Perpl](perpl.md) | Maker: log polling; taker: 1/maker from logs | Account | Cancelled | Cancel per order · 30 s | Worker sweep (forwarded waits ≤ 30 s for in-flight TTLs) |
| [HelloTrade](hellotrade.md) | Execution reports | Account | Cancelled | One `cancelAll` · 10 s | `cancelAll` on socket, else new session (no reconnect) |
| [Crystal](crystal.md) | Maker: log polling; taker: receipt in chain order | Config (`target_base_quantity`) | Cancelled | Cancel per order · 30 s | Worker sweep from account's own txs |
| [Travix](travix.md) | `v1_orders` + `GET /api/v1/order/trades` | Account | Cancelled (other market stops startup) | Per-order REST `DELETE` + sweep · 10 s | Per-order REST `DELETE` + open-orders sweep |
| [Univ3](univ3.md) / [Univ4](univ4.md) | Maker: auto-burn/collect receipt; taker: `SwapExecuted` | Executor base balance − `target_base_quantity` | Cancelled (`v3CancelAll` / `v4CancelAll`) | One `v3CancelAll` / `v4CancelAll` · 30 s | Worker `sweep_after_fatal` + `v3CancelAll` / `v4CancelAll` |
| [Aftermath Perps](aftermath-perps.md) | Maker: finalized Sui `CheckpointFeed`; taker: tx events (`FilledMakerOrders` + `FilledTakerOrder`) | Account (`/api/perpetuals/accounts/positions`) | Cancelled (other market stops startup) | Batched `try_cancel_orders` by `u128` order ID · 10 s | Worker `try_cancel_orders` sweep (bounded by `order_ttl_ms`) |
| [Extended](extended.md) | Account WS `TRADE` | Account (perp) / balance − `target_base_quantity` (spot) | Cancelled (other market stops startup) | One `massCancel` · 10 s | Worker sends `massCancel` (DMS stays armed) |
| [Hyperliquid](hyperliquid.md) | `userFills` | Account | Cancelled | Cancel per order (1 batch) · 10 s | Socket cancels + REST open-orders sweep (`scheduleCancel` fallback) |
| [Lighter](lighter.md) | `account_all_trades` | Account | Cancelled | One `CancelAllOrders` · 10 s | Worker sends `CancelAllOrders` |
| [ATLAS](atlas.md) | `stream.orders` | Account | Cancelled (this writer's orders only; others logged and left) | Cancel per order over HTTP + sweep · 10 s | Per-order cancel + sweep of this writer's orders |
| [Binance](binance.md) | Spot: `executionReport`; USD-M: `ORDER_TRADE_UPDATE` | Balance − `target_base_quantity` (spot) / account (perp) | Cancelled (other symbol stops startup) | Spot `openOrders.cancelAll`; USD-M `DELETE allOpenOrders` · 10 s | REST cancel-all for the symbol |
| [Bybit](bybit.md) | `execution.<category>` | Account (linear) / balance − `target_base_quantity` (spot) | Cancelled | One REST `cancel-all` · 10 s | REST `cancel-all` for `(category, symbol)` |
| [Coinbase](coinbase.md) | `user` channel (cumulative deltas) | Balance − `target_base_quantity` | Cancelled | Batched `batch_cancel` by order ID · 10 s | REST `batch_cancel` of open orders on product |
| [Kraken](kraken.md) | `executions` channel (`trade`) | Config (`target_base_quantity`) | Cancelled | Cancel per order by `cl_ord_id` · 10 s | Socket `cancel_order` + REST `OpenOrders` sweep |
| [OKX](okx.md) | `orders` channel | Account (perp) / balance − `target_base_quantity` (spot) | Cancelled (other inst stops startup) | Batched by `clOrdId` (chunks of 20) · 10 s | Socket `batch-cancel-orders` + REST sweep (`cancel-all-after` fallback) |
| [Polymarket](polymarket.md) | User WS `trade` (`MATCHED`, deduped) + `/data/trades` | `CONDITIONAL` share balance − `target_base_quantity` | Cancelled (other asset stops startup) | One `DELETE /cancel-market-orders` · 10 s | REST `DELETE /cancel-market-orders` for `(condition_id, token_id)` |

Every venue takes optional `max_order_quantity` and `max_order_quote_notional` order caps in `venue`. A strategy can trade several venues at once; see [Several Venues](../../operations/live-strategies.md#several-venues).
