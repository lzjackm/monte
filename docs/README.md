![monte](assets/monte-logo-purple.svg)

An open-source Rust and Python framework for recording market data, researching
microstructure signals, running queue-accurate simulations, and operating live
algorithmic trading strategies across centralized exchanges and on-chain order
books. The source code is available on [GitHub](https://github.com/monad-xyz/monte), and user discussion happens in the [Telegram group](https://t.me/monte_users).

**One code path from tick replay to live trading:** Rust runs market data,
Signals, simulation, and live execution. Python builds deterministic JSON
configs, launches the Rust binaries, fits models, and analyzes post-trade
results.

![LiveViewer showing ladder-aligned live price charts, resting order lifetimes, fill arrows, and multi-venue order-book ladders across Hyperliquid, Lighter, KURU2, Binance, Bybit, Coinbase, and OKX](assets/live-viewer.jpg)

## Pick Your Path

| Goal | Start Here |
| --- | --- |
| **New to quant trading?** | [Trading & Market-Making Primer](trading-primer.md) — 5-minute plain-English intro to order books, spreads, fair value, edge, skew, and jargon. |
| **Try it locally in 5 minutes** (no server, DB, or API keys) | [Quickstart (Local)](quickstart.md) — runs signal sampling, linear regression fitting, and out-of-sample simulation on bundled Avro fixtures. Or browse the [Interactive Signal Viewer Demo](https://monte.trade/demo/signal-viewer/) and [Interactive LiveViewer Demo](https://monte.trade/demo/live-viewer/). |
| **Research signals & build a strategy** | Read the 4 core concepts ([Market Data](concepts/market-data.md), [Signals](concepts/signals.md), [Actors](concepts/actors/README.md), [Strategies](concepts/strategies/README.md)), then follow [Quant Workflow](quant-workflow.md). |
| **Deploy recorders & trade live** | [Production Setup](operations/production-setup.md) → [Running Live Strategies](operations/live-strategies.md) → [LiveViewer](core-workflow/live-viewer/README.md). |
| **Add a venue or hack on Rust** | [System Overview](architecture/overview.md) → [Market Data Internals](#market-data-internals) → [AGENTS.md](../AGENTS.md) and [Testing](core-workflow/testing.md). |

## Five Core Terms

Skim these five terms before diving in (full definitions in the [Glossary](glossary.md)):

- **Segment:** a UTC-aligned 15-minute Avro file recording one instrument's market data stream.
- **Feed:** the live or replayed order book and trade state for one instrument, plus a validity flag.
- **Signal:** a deterministic value (plus `is_valid`) updated as packets arrive — composed in Python, executed in Rust.
- **Valuation:** a Signal that estimates fair value for an instrument (for example, a fitted `LinearCombination`).
- **Actor:** a strategy component (`Quoter` or `Aggressor`) that turns a valuation and position into order requests.

## How It Fits Together

```mermaid
flowchart LR
    Rec[Recorders] --> Avro[(Avro Segments)]
    Rec --> NATS[(NATS Live Stream)]
    Avro --> Loop[VenueEventLoop]
    NATS --> Loop
    Loop --> Engine[MarketDataEngine: Feeds + Signals]
    Engine --> Sample[signal_sampling → CSV]
    Engine --> Strat[StrategyEngine: Actors + Risk]
    Strat --> Sim[Exchange Simulator]
    Strat --> Live[Live Venue Adapter]
```

See [System Overview](architecture/overview.md) for the full packet lifecycle
and process layout.

## Venues

| Venue | Market data | Order entry | Chain | Type | Data granularity |
| --- | --- | --- | --- | --- | --- |
| Kuru (KURU2) | [✓](venues/market-data/kuru2.md) | [✓](venues/order-entry/kuru2.md) | Monad | Spot | Order by order |
| HelloTrade | [✓](venues/market-data/hellotrade.md) | [✓](venues/order-entry/hellotrade.md) | Monad | Perpetual | Levels |
| Crystal | [✓](venues/market-data/crystal.md) | [✓](venues/order-entry/crystal.md) | Monad | Spot | Order by order |
| Travix | [✓](venues/market-data/travix.md) | [✓](venues/order-entry/travix.md) | Off-chain | Perpetual | Levels |
| Uniswap v3 (UNIV3) | [✓](venues/market-data/univ3.md) | [✓](venues/order-entry/univ3.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Spot (AMM) | Levels, drawn from each pool |
| Uniswap v4 (UNIV4) | [✓](venues/market-data/univ4.md) | [✓](venues/order-entry/univ4.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Spot (AMM) | Levels, drawn from each pool |
| Aftermath Perps (AFPERPS) | [✓](venues/market-data/aftermath-perps.md) | [✓](venues/order-entry/aftermath-perps.md) | Sui | Perpetual | Order by order |
| Extended | [✓](venues/market-data/extended.md) | [✓](venues/order-entry/extended.md) | Starknet / Arc | Spot, perpetual | Levels |
| Hyperliquid | [✓](venues/market-data/hyperliquid.md) | [✓](venues/order-entry/hyperliquid.md) | Hyperliquid | Perpetual | Levels |
| Lighter | [✓](venues/market-data/lighter.md) | [✓](venues/order-entry/lighter.md) | Lighter | Perpetual | Levels |
| ATLAS | [✓](venues/market-data/atlas.md) | [✓](venues/order-entry/atlas.md) | Off-chain | Spot, perpetual | Levels |
| Binance | [✓](venues/market-data/binance.md) | [✓](venues/order-entry/binance.md) | Off-chain | Spot, perpetual | Levels |
| Bitget | [✓](venues/market-data/bitget.md) |  | Off-chain | Spot, perpetual | Levels |
| Bybit | [✓](venues/market-data/bybit.md) | [✓](venues/order-entry/bybit.md) | Off-chain | Spot, perpetual | Levels |
| Crypto.com (CDC) | [✓](venues/market-data/cdc.md) |  | Off-chain | Spot, perpetual | Levels |
| Coinbase | [✓](venues/market-data/coinbase.md) | [✓](venues/order-entry/coinbase.md) | Off-chain | Spot | Levels |
| Gate | [✓](venues/market-data/gate.md) |  | Off-chain | Spot, perpetual | Levels |
| KuCoin | [✓](venues/market-data/kucoin.md) |  | Off-chain | Spot, perpetual | Levels |
| Kraken | [✓](venues/market-data/kraken.md) | [✓](venues/order-entry/kraken.md) | Off-chain | Spot | Levels |
| OKX | [✓](venues/market-data/okx.md) | [✓](venues/order-entry/okx.md) | Off-chain | Spot, perpetual | Levels |
| Polymarket | [✓](venues/market-data/polymarket.md) | [✓](venues/order-entry/polymarket.md) | Polygon | Prediction market | Levels |
| Upbit | [✓](venues/market-data/upbit.md) |  | Off-chain | Spot | Levels |
| NASDAQ | [✓](venues/market-data/nasdaq.md) (Databento) |  | Off-chain | US equities | Top of book, levels, order by order |
| NYSE | [✓](venues/market-data/nyse.md) (Databento) |  | Off-chain | US equities | Levels, order by order |
| NYSE Arca | [✓](venues/market-data/arca.md) (Databento) |  | Off-chain | US equities | Levels, order by order |
| Cboe BZX (BATS) | [✓](venues/market-data/bats.md) (Databento) |  | Off-chain | US equities | Levels, order by order |
| Cboe EDGX | [✓](venues/market-data/edgx.md) (Databento) |  | Off-chain | US equities | Levels, order by order |
| IEX | [✓](venues/market-data/iex.md) (Databento) |  | Off-chain | US equities | Top of book |
| Databento blended markets (`EQUS.MINI`) | [✓](venues/market-data/databento.md) |  | Off-chain | US equities | Top of book |
| Pyth Pro (price feed) | [✓](venues/market-data/pyth.md) |  | Off-chain | Metals, FX, US equities, crypto | Top of book (aggregate, no sizes) |

## Concepts

- **Market data**
  - [Market Data](concepts/market-data.md): what each venue sends, which
    clock a packet runs on, the corrections applied to a book, and when a
    feed is invalid.
    - [Instruments](reference/instruments.md): canonical instrument IDs and
      where to find which instruments exist.
    - [Market Data by Venue](venues/market-data/README.md): what each venue
      publishes, its data granularity, and how we record it.
  - How recorders, parsers, and feeds work underneath:
    [Market Data Internals](#market-data-internals).
- **Signals**
  - [Signals](concepts/signals.md): values, validity, impulses, and
    dependencies.
    - [Signal Callbacks](concepts/signal-callbacks.md): which callback a
      Signal implements, and when each runs.
  - How the Engine orders callbacks and builds configs:
    [Engine Internals](#engine-internals).
- **Strategies and orders**
  - [Strategies](concepts/strategies/README.md): position, PnL monitor, the
    strategy state machine, and how orders flow.
    - [Strategy Config](concepts/strategies/config.md): every key, feed
      settings, and a two-instrument example.
  - [Actors](concepts/actors/README.md): how `Quoter` and `Aggressor` price
    and size orders.
  - How the order manager and simulator work underneath:
    [Strategy Internals](#strategy-internals).

## Research

- Signals:
  [Signal Library](signals/README.md) (every built-in Signal and its parameters),
  [Fit Signals](signals/fit-signals.md),
  [Write a New Signal](core-workflow/writing-a-new-signal.md),
  [Sample Signals](core-workflow/signal-sampling.md),
  [Use Signal Viewer](core-workflow/signal-viewer.md)
- Models and strategies:
  [Signal Research Best Practices](core-workflow/signal-research-best-practices.md),
  [Fit a Model](core-workflow/fitting-a-model.md),
  [Build a Strategy and Simulate](core-workflow/build-a-strategy.md),
  [Conduct Post-Trade Analysis](core-workflow/post-trade-analysis.md)
- Tools:
  [Run Feed Replay](core-workflow/feed-replay.md),
  [Profile](core-workflow/profiling.md)
- Recipes (end-to-end case studies):
  [Recipes](recipes/README.md),
  [Developing a New Signal: PassiveOFIImpulse](recipes/developing-a-new-signal.md)

## Production

In the order you set it up: a host, then recording, then live trading. How
each piece works underneath is in the internals sections below.

- **Set up a host**
  - [Production Setup](operations/production-setup.md): end-to-end guide from
    fresh server to recorders, Postgres, Data Dashboard, and live trading.
  - [Host Roles](operations/host-roles.md): prod and research hosts, colos,
    which build each job runs, and how to send research to a host.
  - [Deployment](operations/deployment.md): how deployment works, setting up
    and updating hosts, and adding recorded instruments.
    - [Host Tuning](operations/host-tuning.md): CPU weights, CPU isolation /
      busy polling, and segment compaction.
    - [Segment Pipeline & Troubleshooting](operations/segment-pipeline.md):
      spool ingestion, uploads, diagnostics, missing segments, and unresolved
      markets.
    - [NATS Server](operations/nats-server.md): production's settings,
      restarting safely, and delivery latency.
  - [Users And Permissions](operations/users-and-permissions.md): the service
    user, operator access, file modes, and the strategy unit.
- **Record market data**
  - [Live Recording Setup](operations/recorder-setup/README.md): recorder
    environment, per-venue settings, supervision, and repair.
  - [Data Backfill](operations/data-backfill/README.md): record a past range,
    build fixtures, and repair history.
  - [Data Dashboard](operations/dashboard.md): coverage and hourly stats.
    - [Market Stats](operations/market-stats.md): the hourly stats job behind
      it.
- **Trade live**
  - [Running Live Strategies](operations/live-strategies.md): shadow mode,
    live mode, and pre-trade checks.
  - [Order Entry](venues/order-entry/README.md): how each venue's order
    entry behaves, and how to set it up.
  - [Use LiveViewer](core-workflow/live-viewer/README.md): live ladders,
    strategy status, and operator controls.
    - [LiveViewer Development](core-workflow/live-viewer/development.md): the
      `/events` stream, UI development against live data, and the design
      system.
  - [Tracking Production Strategies](operations/strategy-repo.md): keeping a
    versioned record of what runs in prod.

## Working In The Repo

For anyone writing code or configs, whatever the topic.

- [AGENTS.md](../AGENTS.md): the rules for every change: commit format,
  terminology, tests, and per-area checklists.
- [Glossary](glossary.md): the canonical terms and the names they replace.
- [Troubleshooting & FAQ](troubleshooting.md): quick fixes for common local,
  deployment, and live-trading errors.
- [CLI Commands](reference/cli-commands.md): common repo commands, by task.
- [Config Schema](reference/config-schema.md): every field of the JSON
  configs Python writes and Rust reads.
- [Testing](core-workflow/testing.md): the suites, which fixtures pin which
  behavior, and how to regenerate and review them.

## Market Data Internals

Reference materials for adding a venue or changing a recorder, venue parser,
or feed, in the order data flows. Adding a venue: start with Recording and the
Market Data Correctness checklist.

- **From venue to segment**
  - [Recording](architecture/recording.md): how recorders write segments and
    the live stream, and the contract every recorder keeps.
  - [Venue Book Messages](architecture/venue-book-messages.md): each venue's
    channels, book messages, message rates, and how deep its book reaches.
    - [Market Data by Venue](venues/market-data/README.md): each venue's
      streams, segments, and recorder, in its Recording and Development
      section.
  - [Market Definitions](architecture/market-definitions.md): how a recorder
    names a market, and the definition each segment carries.
  - [Instrument Metadata](reference/instrument-metadata.md): per-instrument
    quantity multipliers, and how to check and change them.
  - [Market Data Storage And Replay Spec](reference/market-data-spec/README.md):
    wire formats, segment schemas, and the on-chain recording engine.
- **Storing and distributing segments**
  - [Segment Index](architecture/segment-index.md): how finalized segments are
    registered, uploaded, and exported.
  - [Live Deployment Design](architecture/live-deployment-design.md): the
    production services, live stream transport and envelope, segment
    lifecycle, and host layout.
- **From segment to packet**
  - [Market Update Types](architecture/market-update-types.md): packets,
    updates, and the per-venue mapping.
  - [Timestamps](concepts/timestamps.md): why replay runs on receive time,
    on-chain restamping, rows without a receive time, and feed age.
  - [Market Data Correctness](architecture/market-data-correctness.md): the
    invariants every venue parser and recorder must hold.
- **From packet to feed**
  - [Market Data Feeds](architecture/market-data-feeds.md): how a feed is
    seeded, maintained, and recovered.
  - [Feed Validity](architecture/feed-validity.md): every way a feed becomes
    invalid, how it recovers, where it shows, and the gaps it misses.

## Engine Internals

For implementing a Signal or changing the Engine. The
[System Overview](architecture/overview.md#packet-lifecycle-in-brief) and
[Signals](concepts/signals.md#python-construction) have the summaries a
newcomer needs.

- [Packet Lifecycle](architecture/packet-lifecycle.md): exact callback order
  within a packet and clock event.
- [Object Configuration](architecture/object-configuration.md): how Python
  configs become Rust objects, and what happens at startup.

## Strategy Internals

For debugging order, simulation, or live strategy behavior, or changing the
order manager, simulator, or live process. A strategy author needs only the
summaries in [Strategies](concepts/strategies/README.md#orders) and
[Build a Strategy](core-workflow/build-a-strategy.md#what-the-simulator-models).

- [Order Management](concepts/order-management.md): every order state and
  transition, one cancel in flight, modifies, and the reject policy.
- [Execution And Simulator Semantics](concepts/execution-and-simulator-semantics.md):
  the simulation loop, simulator time, latency parameters, and how each
  request is answered.
  - [Simulator Fill Model](concepts/simulator-fill-model/README.md): queue
    position, passive fills, and the level-venue queue estimate.
- [Prod Strategy Architecture](architecture/prod-strategy-architecture.md):
  the live strategy process: startup, threads, order submission, risk, and
  shutdown.
  - [Kuru Relay Order Entry](architecture/kuru-relay.md): how KURU2 orders
    are signed and sent through Kuru Relay.

## Analysis

Measurements behind past design choices:

- [Handling Leading Trades](analysis/leading-trades.md): timing evidence for
  which venues apply trades to the book before the venue's book update.

## Disclaimer

This software is experimental and provided for research and educational purposes. It has not been audited and may contain bugs, security vulnerabilities, or errors that could result in loss of funds. Use it at your own risk, and do not use it with assets you cannot afford to lose.

The software is provided “as is,” without warranty of any kind, as set out in the [LICENSE](../LICENSE). Monad Foundation and the contributors do not operate, monitor, or control any deployment of this software, and are not responsible for how it is used or for any trading outcomes, including losses.

Nothing in this repository is investment, financial, trading, legal, or tax advice, or a recommendation to buy, sell, or trade any asset. Any strategies, parameters, or examples included are illustrative only and are not represented as profitable or suitable for live trading.

You are solely responsible for your use of this software and for complying with all laws and regulations that apply to you, including those governing market manipulation, spoofing, wash trading, algorithmic trading, licensing or registration, and sanctions. Inclusion of any venue, protocol, or integration does not imply endorsement of, or affiliation with, that venue or protocol.
