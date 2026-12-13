# Running Live Strategies

This page covers launching, verifying, and operating `monte_bot` on a
production host — from offline validation and shadow mode to live trading,
startup safety checks, and output logs.

Related docs:
- [Order Entry](../venues/order-entry/README.md) — per-venue rules, funding,
  and tuning variables.
- [Prod Strategy Architecture](../architecture/prod-strategy-architecture.md) —
  how the live process works internally.
- [Users And Permissions](users-and-permissions.md) — file modes, ownership,
  and the systemd unit.
- [Tracking Production Strategies](strategy-repo.md) — version-controlling
  strategy configs in your control repo.

## Contents

- [Launch Lifecycle](#launch-lifecycle)
- [Modes](#modes)
- [Shadow Mode](#shadow-mode)
  - [Run](#run)
  - [Smoke Test](#smoke-test)
  - [Records](#records)
- [Live Simulation Mode](#live-simulation-mode)
- [Live Mode](#live-mode)
  - [Strategy Directory](#strategy-directory)
  - [Secrets](#secrets)
  - [Check Before Trading](#check-before-trading)
- [Startup Safety & Multi-Venue](#startup-safety-multi-venue)
  - [Orders Resting At Startup](#orders-resting-at-startup)
  - [Position At Startup](#position-at-startup)
  - [One Wallet Per Strategy](#one-wallet-per-strategy)
  - [Several Venues](#several-venues)
- [Advanced Options](#advanced-options)
  - [Proposed Blocks](#proposed-blocks)
  - [Venues](#venues)
  - [Busy Polling And CPU Pinning](#busy-polling-and-cpu-pinning)
- [Outputs & Logging](#outputs-logging)
  - [Output Files](#output-files)
  - [Strategy Log File](#strategy-log-file)

## Launch Lifecycle

Every strategy runs on the same prod host as its recorders and local NATS
server (`127.0.0.1:4222`). Follow this progression for every new or updated
config:

```mermaid
flowchart LR
    Dry["1. --dry-run (offline config check)"] --> Shadow["2. --shadow-live (live NATS, local acks)"]
    Shadow --> Sim["3. --live-sim (live NATS, simulated fills & PnL)"]
    Sim --> Pre["4. --live --max-messages 0 (venue startup checks)"]
    Pre --> Live["5. --live (starts Stopped)"]
    Live -->|enable in LiveViewer| Normal["6. Normal (quoting live)"]
```

| Step | Command flags | Connects to NATS? | Touches venue? | Sends real orders? |
| --- | --- | --- | --- | --- |
| 1. Offline check | `--dry-run` | No | No | No |
| 2. Shadow smoke test | `--shadow-live --max-messages 0` | No | No | No |
| 3. Shadow run | `--shadow-live` | Yes | No | No (local acks, no fills) |
| 4. Live simulation | `--live-sim` | Yes | No | No (queue-simulated fills, latencies & fees) |
| 5. Venue pre-check | `--live --max-messages 0` | No | Yes (wallet lock, cancels resting orders, reads position) | No |
| 6. Live run | `--live` | Yes | Yes | Only after setting mode to `Normal` in LiveViewer |

Key guarantees:
- **Loads `Stopped` by default** and sends nothing until an operator enables
  `Normal` in LiveViewer (unless `--initial-strategy-mode normal` is passed).
- **One wallet per strategy:** startup locks the signer address (and AccountCore
  account on KURU2), so two strategies cannot share a wallet.
- **Clean startup:** before trading, startup cancels resting orders in its
  market and initializes position from the venue account.
- **Durable audit log:** every ack, fill, reject, and mode change is written to
  a per-run strategy log file alongside post-trade CSV/JSONL outputs.

## Modes

| Mode | Flag | Orders |
| --- | --- | --- |
| Shadow | `--shadow-live` | Never sent. A local client acknowledges them. |
| Live simulation | `--live-sim` | Never sent. Executed locally against the live NATS order book by `MultiInstrumentOrderBookExchangeSimulator` with queue modeling, latencies, and venue fees. |
| Live | `--live` | Signed and sent to the venue `runtime.json` names: on chain, over ATLAS's, HelloTrade's, Hyperliquid's, Kraken's, OKX's, Binance's, or Bybit's websocket, or over Coinbase's, Extended's, Lighter's, Polymarket's, or Travix's REST API. |

- All three live-stream modes share the runtime config, signal graph, actor
  logic, post-trade action records, and `VenueEventLoop::process_live_packet`
  path; only the execution client differs.
- All start in `Stopped` unless `--initial-strategy-mode normal` is passed.
- There is no per-venue flag: `--live` reads each venue's `type` from
  `runtime.json` (`Kuru2`, `Crystal`, `Perpl`, `AftermathPerps`, `HelloTrade`, `Hyperliquid`,
  `Kraken`, `Lighter`, `Atlas`, `Extended`, `Okx`, `Binance`, `Bybit`, `Coinbase`,
  `Travix`, or `Polymarket`). Retired KURU1 (`Kuru1` / `Kuru`) configs are refused.

## Shadow Mode

Runs a strategy on the live stream without sending real orders. Always run
shadow mode before enabling live execution for a new config.

- The local client generates accepted and cancel-accepted events, and
  acknowledges a modify as the old order's cancel plus the new order's accept.
- It never talks to the venue and never invents fills.

### Run

Start the recorders with live NATS enabled
(`MARKET_DATA_NATS_URL=nats://127.0.0.1:4222`), then on the same prod host:

```sh
target/release/monte_bot \
  --config /path/to/runtime.json \
  --strategy /path/to/strategy.json \
  --prod-strategy-id 0 \
  --shadow-live \
  --nats-url nats://127.0.0.1:4222
```

Subjects are derived automatically from `strategy.feeds`; pass `--subject` one
or more times to override. For example, feeds on `BINANCE.XAUTUSDTP`,
`KURU2.XAUT0USDC`, and `OKX.XAUUSDTP` derive:

```text
md.binance.xautusdtp.default
md.kuru2.xaut0usdc.default
md.okx.xauusdtp.default
```

When overriding subjects, each feed must match **exactly one** channel and
subject, or startup refuses. On-chain venues publish both `default` and
`proposed`, so `md.>` or `md.kuru2.*.*` would deliver a KURU2 feed twice — name
the channel explicitly (`md.kuru2.*.default`). Likewise, avoid overlapping
subjects such as `md.okx.>` alongside `md.*.*.default`.

### Smoke Test

- `--max-messages 0` validates config loading, post-trade sink creation,
  strategy assembly, and subject derivation without connecting to NATS:

  ```sh
  target/release/monte_bot \
    --config /path/to/runtime.json \
    --strategy /path/to/strategy.json \
    --shadow-live \
    --max-messages 0
  ```

- A positive `--max-messages` runs a finite live test, then prints packet
  counts, order requests, action records, fills, and last event timestamps by
  instrument.

### Records

Action records go to the run's [output files](#output-files). Fill records stay
empty because shadow mode creates no fills.

## Live Simulation Mode

Runs a strategy through the full live loop (`LiveRuntime`, feed validity checks,
LiveViewer telemetry, operator controls, fill markouts, and post-trade logs)
against live NATS market data while executing orders in Monte's order-book
exchange simulator (`MultiInstrumentOrderBookExchangeSimulator`). No signing
keys, wallet locks, or exchange connections are used.

```sh
target/release/monte_bot \
  --config /path/to/runtime.json \
  --strategy /path/to/strategy.json \
  --live-sim \
  --sim-config /path/to/sim.json \
  --nats-url nats://127.0.0.1:4222 \
  --initial-strategy-mode normal
```

Optional `--sim-config` JSON (defaults to `50 ms` order latencies, `0 ms` fill
delta, backlog recovery disabled, and each venue's default maker/taker fees
from `monte_venues::fees` when omitted):

```json
{
  "default_submit_latency_to_md_ms": 60,
  "default_cancel_latency_to_md_ms": 60,
  "default_modify_latency_to_md_ms": 60,
  "default_fill_delta_vs_md_ms": 20,
  "max_feed_age_seconds": 2.0,
  "simulators": [
    {
      "instrument": "LIGHTER.ETHUSDCP",
      "submit_latency_to_md_ms": 60,
      "cancel_latency_to_md_ms": 60,
      "fill_delta_vs_md_ms": 20
    }
  ],
  "fees_bps": { "LIGHTER.ETHUSDCP": { "maker": 0.4, "taker": 2.8 } },
  "starting_positions": { "LIGHTER.ETHUSDCP": 0.0 },
  "size_steps": { "LIGHTER.ETHUSDCP": 0.0001 },
  "min_order_notionals": { "LIGHTER.ETHUSDCP": 10.0 }
}
```

- **Isolation from live bots:** `--live-sim` appends `_sim` to `strategy_id`,
  giving it separate default NATS status/control/log subjects and a separate
  default `/data/post_trade/<strategy_name>` directory so paper-trading
  commands and simulated fills cannot collide with a live run. Non-zero
  `--prod-strategy-id` values are refused under `--live-sim`.
- **Fill latency & backlog recovery:** `default_fill_delta_vs_md_ms` /
  `fill_delta_vs_md_ms` (must be `>= 0` in `--live-sim`) models delayed fill
  notifications after market data. Setting `max_feed_age_seconds` enables
  NATS delivery-backlog recovery: if incoming envelopes lag past that age,
  open simulated orders are canceled, backlog is drained for one quiet window,
  and feeds resume with existing simulated positions intact once cancels drain
  (requiring a fresh non-empty `BookSnapshot` on snapshot-backed venues, while
  incremental-only venues such as Lighter, OKX, and Coinbase resume directly
  after the quiet window). Overdue strategy clock/markout timers and engine
  deadlines (>= 100 ms) preempt pending feed packets so they do not starve
  under busy feeds (without triggering feed-silence checks while packets are
  waiting).
- **Known limits:** simulated orders never impact the real order book, on-chain
  KURU2 gas is not metered in live-sim, and venue order size rules are not
  queried from exchange APIs (pass `size_steps` / `min_order_notionals` in
  `--sim-config` to enforce them).

## Live Mode

Every venue runs on one live loop (live stream, control and status, post-trade
records, reject policies, graceful shutdown); see
[Prod Strategy Architecture](../architecture/prod-strategy-architecture.md).
[Order Entry](../venues/order-entry/README.md) documents only per-venue
differences.

### Strategy Directory

Keep each strategy's files in a dedicated host-local directory:

```text
/data/runtime/kuru2_xaut0usdc/qty_0p002_edge_2bps/
  strategy.json
  runtime.json
  secrets.env
```

- What each file holds:
  [Artifacts](../architecture/prod-strategy-architecture.md#artifacts). Compare
  `strategy.json` hashes across simulation and live runs.
- `runtime.json` does not embed or point at `strategy.json`; pass it with
  `--strategy`.
- `secrets.env` is owned by the service user (`0600`); configs are `0640` so
  operators in the service group can review them. Owners, modes, and the
  systemd unit: [Users And Permissions](users-and-permissions.md).
- Version-control `strategy.json` and `runtime.json` — never `secrets.env` — in
  your control repo; see [Tracking Production Strategies](strategy-repo.md).

### Secrets

`--secrets-env` loads `secrets.env` over the process environment. Variable names
are uniform across venues:

| Variable | Venues | Required | When unset |
| --- | --- | --- | --- |
| `STRATEGY_PRIVATE_KEY` | Kuru2, Crystal, Perpl (`direct`), Univ3, Univ4, Aftermath Perps, HelloTrade, Hyperliquid, Lighter, ATLAS, Extended, Kraken, Coinbase, Travix, Polymarket | Yes, or each venue's `private_key_env` (Aftermath Perps accepts Ed25519 or ML-DSA-65 `suiprivkey1...` / Base64 / 32-byte hex, plus optional `pq_private_key_env` for Hybrid multisig) | |
| `EXTENDED_API_KEY` | Extended | Yes, or `api_key_env` | |
| `POLYMARKET_API_KEY`, `POLYMARKET_API_SECRET`, `POLYMARKET_API_PASSPHRASE` | Polymarket | Yes, or `api_*_env` | |
| `KRAKEN_API_KEY` | Kraken | Yes, or `api_key_env` | |
| `COINBASE_API_KEY_NAME` | Coinbase | Yes, or `api_key_name_env` | |
| `OKX_API_KEY`, `OKX_API_SECRET`, `OKX_API_PASSPHRASE` | OKX | Yes, or `api_*_env` | |
| `BINANCE_API_KEY`, `BINANCE_API_SECRET` | Binance | Yes, or `api_*_env` | |
| `BYBIT_API_KEY`, `BYBIT_API_SECRET` | Bybit | Yes, or `api_*_env` | |
| `PERPL_API_KEY`, `PERPL_API_SECRET` | Perpl (`forwarded`) | Yes, or `api_*_env` | |
| `RPC_URL` (or `<CHAIN>_RPC_URL`) | Kuru2, Crystal, Perpl, Univ3, Univ4 | Yes (`https://` required; `RPC_URL` on Monad, or `ETHEREUM_RPC_URL` / `HYPEREVM_RPC_URL` / `BASE_RPC_URL` / `ARBITRUM_RPC_URL` / `ELYSIUM_RPC_URL` for non-Monad Univ3/Univ4) | |
| `RECONCILE_RPC_URL` | Kuru2 | Yes (`https://`, independent host from `RPC_URL`; optional with `--disable-kuru2-reconcile`) | |
| `MAX_FEE_PER_GAS_WEI` | Kuru2, Crystal, Perpl, Univ3, Univ4 | No | `eth_gasPrice`, capped at 500 gwei |
| `MAX_PRIORITY_FEE_PER_GAS_WEI` | Kuru2, Crystal, Perpl, Univ3, Univ4 | No | 2 gwei (capped at `max_fee_per_gas`) |

- On-chain strategies need `STRATEGY_PRIVATE_KEY` and an `https://` RPC URL
  (`RPC_URL` on Monad; for Univ3/Univ4 on other supported EVM chains, the
  chain-specific `<CHAIN>_RPC_URL` variable) (Kuru2 also requires an
  independent `https://` `RECONCILE_RPC_URL`; Perpl
  `forwarded` uses `PERPL_API_KEY`, `PERPL_API_SECRET`, and `RPC_URL`);
  HelloTrade, Hyperliquid, Lighter, and ATLAS strategies need only the key (on
  Lighter, the API key's private key; on ATLAS, the instruction key's); Extended needs `EXTENDED_API_KEY` and
  `STRATEGY_PRIVATE_KEY` (the Stark private key); Kraken needs `KRAKEN_API_KEY` and
  `STRATEGY_PRIVATE_KEY` (the base64 API secret); Coinbase needs
  `COINBASE_API_KEY_NAME` and `STRATEGY_PRIVATE_KEY` (the CDP private key);
  Polymarket needs `STRATEGY_PRIVATE_KEY` (Polygon EVM key) and
  `POLYMARKET_API_KEY`, `POLYMARKET_API_SECRET`, `POLYMARKET_API_PASSPHRASE`;
  OKX, Binance, and Bybit use their own API credential variables instead of
  `STRATEGY_PRIVATE_KEY`.
- **Monad gas fees** (`gas_limit * min(max_fee, base_fee + priority_fee)`):
  - Neither gas variable set: `max_fee` follows `eth_gasPrice` (refreshed every
    second), capped at a 500 gwei default ceiling, and `priority_fee` defaults
    to 2 gwei (never above `max_fee`).
  - `MAX_FEE_PER_GAS_WEI` alone: `max_fee` follows `eth_gasPrice` up to the
    configured cap, with the 2 gwei default priority fee (never above `max_fee`).
  - `MAX_PRIORITY_FEE_PER_GAS_WEI` alone: `max_fee` follows `eth_gasPrice`
    between the configured tip and the 500 gwei default ceiling (startup
    rejects a tip above 500 gwei unless `MAX_FEE_PER_GAS_WEI` is also set).
  - Both set: fixed fees (startup rejects priority fee above max fee).
- Optional venue-specific tuning variables are listed in
  [Order Entry](../venues/order-entry/README.md).
- A venue setting `private_key_env` reads its key from that variable instead of
  `STRATEGY_PRIVATE_KEY`; see [Several Venues](#several-venues) for key-sharing
  rules.

### Check Before Trading

1. **Offline check** (no secrets, network, or output files):

   ```sh
   monte_bot --config runtime.json --strategy strategy.json --dry-run
   ```

   Rejects unknown config keys by name (so a misspelt limit like
   `max_short_postion` fails here instead of trading without a short limit).

2. **Venue pre-check** (loads secrets, opens [output files](#output-files),
   takes the wallet lock, and runs venue startup checks including resting-order
   cancels and position reads, without sending new orders or connecting to
   NATS):

   ```sh
   monte_bot --config runtime.json --strategy strategy.json \
     --secrets-env secrets.env --live --max-messages 0
   ```

3. **Launch live:**

   ```sh
   target/release/monte_bot \
     --config /data/runtime/kuru2_xaut0usdc/qty_0p002_edge_2bps/runtime.json \
     --strategy /data/runtime/kuru2_xaut0usdc/qty_0p002_edge_2bps/strategy.json \
     --secrets-env /data/runtime/kuru2_xaut0usdc/qty_0p002_edge_2bps/secrets.env \
     --prod-strategy-id 0 \
     --live \
     --nats-url nats://127.0.0.1:4222
   ```

4. **Enable trading:** it loads `Stopped`; verify feeds, balances, and position
   in LiveViewer, then switch the strategy mode to `Normal`.

## Startup Safety & Multi-Venue

### Orders Resting At Startup

A run that terminates without landing its cancels (for example, a fatal venue
error while RPC is down) can leave orders resting on the book. Before trading on
KURU2, Crystal, Perpl, Aftermath Perps, HelloTrade, Hyperliquid, Kraken, Lighter, ATLAS, Extended,
OKX, Binance, Bybit, Coinbase, Travix, or Polymarket, startup:

- cancels every order its account rests in the strategy's market (on ATLAS,
  only the orders this writer placed on its nonce channel);
- re-reads the account and refuses to start unless it is empty;
- retries up to three rounds, one second apart (a cancel can miss an order
  modified by a concurrent fill; persistent orders abort startup);
- logs every cancelled order:

  ```text
  KURU2: cancelling 2 orders resting at startup: [OccupiedSlot { slot: 4, order_id: 700001 }, ...]
  KURU2: no orders rest after 2 startup cancels
  ```

Startup **refuses to start** when it detects:
- **An order in another market:** indicates a shared or misconfigured wallet
  (KURU2 reads only its own market, so it cannot catch this; ATLAS allows
  resting orders on other markets of the same account and refuses another
  writer's resting order on its own market). Startup cancels
  and confirms its own market's resting orders first so they are not left
  unmanaged, leaves the foreign-market order untouched, and then refuses to
  trade. Fatal-error sweeps on Crystal and Perpl filter to their own market so
  a foreign-market order never blocks cancelling the strategy's own quotes.
- **A pending transaction:** startup refuses without cancelling anything,
  because an earlier run's in-flight transaction could land after startup
  cancels and place an untracked order. Reconcile it first.

**Graceful shutdown** cancels every open order. Venues with cancel-all support
(`cancel_all` in `crates/core/src/venue_capabilities.rs`, currently HelloTrade,
Lighter, Extended, Binance, Bybit, and Polymarket) send one cancel-all per instrument so even untracked orders are
cleared, while still reporting each order individually.

On **KURU2 through Relay**, graceful shutdown also runs a post-cancel sweep: it
stops signing, waits until no in-flight intent can still land, and cancels
anything remaining on the account (see
[Kuru Relay order entry](../architecture/kuru-relay.md)). A lost Relay reply no
longer terminates the run immediately — the worker waits out the intent deadline
and checks on-chain whether it executed, failing only if the chain cannot settle
it.

*(Policy code: `crates/venues/src/resting_at_startup.rs`.)*

### Position At Startup

Because a strategy tracks position from its own fills, a restart without an
account read would quote as if flat. After clearing resting orders, startup
reads the account and initializes position from it (feeding the Quoter's
position limits, skew, and PnL starting position):

- **Perps** (Perpl, Aftermath Perps, HelloTrade, Hyperliquid, Lighter, ATLAS, Extended perps, OKX perps,
  Binance perps, Bybit linear, Travix): account position in the instrument.
- **Spot** (KURU2, Crystal, Kraken, Extended spot, OKX spot, Binance spot, Bybit
  spot, Coinbase, Polymarket): account base balance minus `target_base_quantity` in `runtime.json`
  (the base balance held when flat):
  - Fills move base balance by exact fill size, so restarts preserve inventory;
    quote deposits and price moves do not affect it.
  - Base deposits or withdrawals **do** affect it: update `target_base_quantity`
    by the same amount in the same change.
  - Required for live spot strategies. To start flat on current balances, set
    `target_base_quantity` to the current base balance.
  - Balance includes funds reserved/locked by resting orders (none remain after
    startup cancels).
- **Several venues:** each venue's account provides its own instrument's
  position.

The read uses the same venue queries as wallet balances (HelloTrade
`account_summary`, Hyperliquid `clearinghouseState`, Kraken `Balance`, Lighter
`account`, ATLAS `getBalances` and `getPositions`, Extended `balance` / `positions` / `spot/balances`, OKX `balance` /
`positions`, Binance `/api/v3/account` or `/fapi/v2/account`, Bybit
`wallet-balance` and `position/list`, Coinbase `accounts`, Polymarket
`/balance-allowance`, Travix
`account/balance` and `position`, Perpl `getPosition`, Aftermath Perps
`/api/perpetuals/accounts/positions`, KURU2 AccountCore balances, Crystal
deposited/wallet balances) and logs the result:

```text
WETH: base balance 0.046 less target_base_quantity 0.04
KURU2.WETHUSDC: starting from the account's position 0.006
```

- A failed position read aborts startup.
- Legacy `starting_position` / `starting_positions` keys in strategy configs
  load as `0` with a warning to delete them.
- *(Code: `crates/runtime/src/venue_position.rs`.)*

### One Wallet Per Strategy

- Every strategy trades with its own wallet (`STRATEGY_PRIVATE_KEY` has no
  shared fallback). Two strategies on one wallet race on nonces and net their
  positions into one balance.
- Live startup takes an exclusive lock on the signer address under
  `/run/monte-wallets` (provisioned `0700` for `monte` via
  `/etc/tmpfiles.d/monte-wallets.conf`; override with `MONTE_WALLET_LOCK_DIR`). A
  second strategy or `--live --max-messages 0` check using the same key refuses
  to start and names the lock holder.
- KURU2 also locks its AccountCore `account_id` because multiple keys can be
  authorized on one account (through Relay, trading key and funds are separate;
  see [Kuru2 Live](../venues/order-entry/kuru2.md)). Coinbase locks both the
  CDP `api_key_name` and the account's portfolio ID (`retail_portfolio_id`),
  since multiple CDP API keys can share one Coinbase portfolio.

### Several Venues

One strategy can trade multiple venues (one per instrument its actors trade),
such as a KURU2 Quoter and a Perpl Quoter sharing a
[global position projector](../concepts/actors/global-position.md). List them
under `venues` instead of `venue` in `runtime.json`:

```json
{
  "strategy_id": "Strategy:kuru2_perpl_btc",
  "venues": [
    {"type": "Kuru2", "instrument": "KURU2.CBBTCUSDC", "tick_size": 0.1,
     "market_address": "0x...", "account_id": 12,
     "target_base_quantity": 0.002},
    {"type": "Perpl", "instrument": "PERPL.BTCAUSDP", "tick_size": 0.1,
     "leverage": 10}
  ]
}
```

In this example, KURU2 uses Relay so both venues can sign with
`STRATEGY_PRIVATE_KEY` (trading key for KURU2, account owner on Perpl).

- **Key-sharing rule (no nonce collisions):** venues that send on-chain
  transactions directly (Perpl, Crystal, KURU2 `direct`) consume the key's
  account nonce and cannot share a key with each other. KURU2 via Relay signs
  intents on separate intent nonces, so it may share a key with one direct
  on-chain venue (but not another Relay venue). Aftermath Perps, HelloTrade, Hyperliquid,
  Kraken, Lighter, ATLAS, Extended, Coinbase, Travix, and Polymarket never share keys. Validation checks `private_key_env`
  names (default `STRATEGY_PRIVATE_KEY`), and startup checks resolved keys
  before locking. Put all keys in the strategy's single `secrets.env`.
- **Sequential startup:** venues initialize in list order (checks, wallet lock,
  resting-order cancels, position read). Any failure leaves no orders resting.
- **1-to-1 instrument mapping:** every actor's instrument maps to one venue,
  and every listed venue is traded. Each actor is validated against its venue's
  rules (post-only, `modify` support).
- **Unified risk unit:** a fatal error on any venue, an invalid feed, reject
  policies, or drawdown limits pause or stop all venues together.
- **Shutdown:** drains each venue in parallel; a previously failed venue is set
  aside so others still cancel, then shutdown reports it
  (`failed_venues=[perpl(...)]`). Graceful shutdown waits for the slowest
  venue's grace period.
- **Status & pre-checks:** status reports `wallets` in list order (keeping
  `wallet` as the first venue for older viewers). `--live --max-messages 0`
  runs startup checks and cancels across every listed venue.

## Advanced Options

### Proposed Blocks

On-chain feeds (KURU2, Crystal, Perpl) default to `"finalized"` blocks. To
subscribe to proposed blocks (~0.55 s earlier), set in `runtime.json` and
restart:

```json
"onchain_blocks": "proposed"
```

- Off-chain feeds are unaffected.
- **Trade-off:** abandoned proposals occur roughly once every 2.4 days on
  mainnet; the strategy sees those trades and book state until the recorder
  resyncs and re-seeds the feed (see
  [Proposed Channel](../reference/market-data-spec/onchain-engine.md#proposed-channel)).
- **Simulation difference:** offline simulation still replays finalized blocks
  at finalized receive times.

### Venues

Each venue differs in order entry, funding, startup checks, modify support, and
fill delivery. See [Order Entry](../venues/order-entry/README.md) for the
comparison table and per-venue setup.

### Busy Polling And CPU Pinning

Off by default. Both shadow and live modes accept two flags that trade a
dedicated CPU core for lower wakeup latency:

- `--busy-poll`: spins on the NATS socket instead of sleeping in the kernel
  (consumes 100% of one core continuously).
- `--pin-cpu N`: pins the live loop thread to CPU `N` after startup (earlier
  helper threads keep the unit's CPUs; threads spawned later inherit the pin).

Always use both flags together **and** isolate CPU `N` under
`cpu_isolation.strategies` in `production-services.json` (see
[CPU isolation](host-tuning.md#cpu-isolation)). Do not exclude `N` from
`system.slice` alone — strategy units live in `system.slice`, so pinning would
fail. Every strategy unit already gets `CPUWeight=1000` (see
[CPU weights](host-tuning.md#cpu-weights)).

Evaluate impact using the status line's `delivery_*` (wakeup) and `envelope_*`
(turnaround) timings
([Envelope Timing](../architecture/prod-strategy-architecture.md#envelope-timing)).

## Outputs & Logging

### Output Files

Shadow and live runs write one set of files per run into `--output-dir`
(default `/data/post_trade/<strategy name>`, where `<strategy name>` strips the
`Strategy:` prefix from `strategy_id`):

```text
<output dir>/<session_id>-post_trade.jsonl    action and fill records
<output dir>/<session_id>-actions.csv         actions, as CSV
<output dir>/<session_id>-responses.csv       acks, rejects, and fills, as CSV
<output dir>/<session_id>-strategy_log.jsonl  durable strategy log (below)
```

- **`session_id`** matches the status payload shown in LiveViewer
  (`<strategy name>-<UTC start>-<pid>`, e.g.
  `kuru2_monusdc-20261123T153012Z-4242`), so restarts never overwrite prior
  runs and files sort chronologically.
- Dry runs write nothing.
- Even under `UMask=0077`, the process adds group-read bits on output files (and
  group-traverse on the output dir) so operators in the service group can
  inspect runs without `sudo`.

### Strategy Log File

Both modes write every venue ack, fill, reject, mode change, and runtime error
to `<session_id>-strategy_log.jsonl` — the durable copy of what LiveViewer
streams on `strategy.<id>.log`.

Each line is one JSON entry tagged with its batch `sequence`:

```json
{"sequence":2,"timestamp_ns":1792269268122029568,"kind":"cancel_ack","internal_order_id":"Strategy:test|Quoter:q|buy|1","instrument":"KURU2.XAUT0USDC","side":"buy","price":3300.84,"quantity":0.05,"message":null,"transaction_hash":"0x5d0c...e41a"}
```

- **`kind`:** `ack`, `cancel_ack`, `modify_ack`, `fill`, `reject`,
  `cancel_reject`, `modify_reject`, `error`, `warn`, or `info`. Modifies log
  once as the new order's `modify_ack` or `modify_reject`.
- **Rejects:** `reject`, `cancel_reject`, and `modify_reject` include a stable
  `reject_reason` code (such as `order_already_filled`, `replaced_order_gone`,
  `post_only_would_cross`, or `reverted`) alongside the venue's raw `message`.
- **Mode transitions:** logged as `strategy mode <from> -> <to>: <reason>`
  (also printed to the journal) with the cause (startup, control command,
  invalid/recovered PnL marks, drawdown, submit reject policy, or shutdown).
  Transitions to `Stopped` log as `error`; others as `info`.
- **Non-blocking I/O:** the status-publisher thread writes and flushes after
  each batch, never the trading loop. A full telemetry queue drops a whole batch
  (visible as a gap in `sequence`), and disk write failures log once without
  stopping trading.
