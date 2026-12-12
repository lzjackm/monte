<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/monte-logo-white.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/monte-logo-black.svg">
  <img alt="monte" src="docs/assets/monte-logo-black.svg" width="220">
</picture>

An open-source Rust and Python framework for recording market data, researching microstructure signals, running queue-accurate simulations, and operating live algorithmic market-making strategies across centralized exchanges and on-chain order books.

**One code path from tick replay to live trading:** signal sampling, strategy simulation, shadow live, and live execution all run the same Rust packet loop, `MarketDataEngine`, `SignalGraph`, and `StrategyEngine`. Python builds deterministic JSON configurations, runs research and model fitting, and analyzes post-trade results.

**[Documentation](https://monte.trade)** · **[Trading Primer (New to Quant?)](docs/trading-primer.md)** · **[Interactive Signal Viewer Demo](https://monte.trade/demo/signal-viewer/)** · **[5-Minute Local Quickstart](#1-run-the-5-minute-local-quickstart-no-server-db-or-api-keys)** · **[Telegram](https://t.me/monte_users)**

![LiveViewer showing ladder-aligned live price charts, resting order lifetimes, fill arrows, and multi-venue order-book ladders across Hyperliquid, Lighter, KURU2, Binance, Bybit, Coinbase, and OKX](docs/assets/live-viewer.jpg)
*LiveViewer monitoring a quoting strategy alongside real-time order-book ladders across on-chain and centralized venues (see also the [interactive Signal Viewer demo](https://monte.trade/demo/signal-viewer/)).*

---

## Why This Stack

- **Research-to-production parity:** Signals, actors, risk controls, and order state machines run identically in replay, simulation, shadow mode, and live execution.
- **Hybrid CEX + on-chain CLOB + AMM coverage:** Record and normalize centralized exchanges, perp DEXs, EVM order-by-order CLOBs, and Uniswap v3/v4 pools into one unified feed and signal graph.
- **Microstructure-accurate simulator:** Order-by-order queue tracking for L3 venues, empirically measured level-venue queue models (`book_lead_ns`) for L2 venues, configurable feed/order latencies, and `exclude_own_orders` microprice markouts.
- **Full vertical workflow:** Market-data recorders, Avro segment archival, NATS live streaming, Postgres segment catalog, Data Dashboard, LiveViewer (real-time order ladders and operator controls), and post-trade analysis.
- **Deterministic & AI-agent friendly:** Behavior is pinned by replay fixtures (`tests/fixtures/`), and the repo includes structured engineering rules ([AGENTS.md](AGENTS.md)) and reusable agent skills (`skills/`).

---

## Architecture

```mermaid
flowchart TD
    LiveEx[Live venue streams] --> Recording[Recorder]
    HistEx[Historical APIs / chain logs] --> Backfill[Backfill]
    Recording --> Files[(Avro Segments)]
    Recording --> NATS[(Core NATS live stream)]
    Backfill --> Files

    Files --> Reader[Historical Replay]
    NATS --> Consumer[Live Consumer]
    Reader --> Loop[VenueEventLoop]
    Consumer --> Loop

    Loop --> Engine[MarketDataEngine: Feeds + SignalGraph]
    Engine --> Strategy[StrategyEngine: Actors, Risk, OrderManager]
    Engine --> Sampling[SignalSamplingProcess]

    Strategy --> Venue[ExecutionVenue]
    Venue --> Sim[Exchange Simulator]
    Venue --> Live[Live Venue Adapter]
    Sampling --> CSV[(Sample Table / Signal Viewer)]
```

See [System Overview](docs/architecture/overview.md) for the full packet lifecycle and process layout.

---

## Supported Venues

| Venue | Market Data | Order Entry | Chain | Type | Granularity |
| :--- | :---: | :---: | :--- | :--- | :--- |
| **Kuru (KURU2)** | [✓](docs/venues/market-data/kuru2.md) | [✓](docs/venues/order-entry/kuru2.md) | Monad | Spot | Order by order |
| **HelloTrade** | [✓](docs/venues/market-data/hellotrade.md) | [✓](docs/venues/order-entry/hellotrade.md) | Monad | Perpetual | Levels |
| **Crystal** | [✓](docs/venues/market-data/crystal.md) | [✓](docs/venues/order-entry/crystal.md) | Monad | Spot | Order by order |
| **Uniswap v3 (UNIV3)** | [✓](docs/venues/market-data/univ3.md) | [✓](docs/venues/order-entry/univ3.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Spot (AMM) | Levels (from pool) |
| **Uniswap v4 (UNIV4)** | [✓](docs/venues/market-data/univ4.md) | [✓](docs/venues/order-entry/univ4.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | Spot (AMM) | Levels (from pool) |
| **Aftermath Perps (AFPERPS)** | [✓](docs/venues/market-data/aftermath-perps.md) | [✓](docs/venues/order-entry/aftermath-perps.md) | Sui | Perpetual | Order by order |
| **Extended** | [✓](docs/venues/market-data/extended.md) | [✓](docs/venues/order-entry/extended.md) | Starknet / Arc | Spot, perpetual | Levels |
| **Hyperliquid** | [✓](docs/venues/market-data/hyperliquid.md) | [✓](docs/venues/order-entry/hyperliquid.md) | Hyperliquid | Perpetual | Levels |
| **Lighter** | [✓](docs/venues/market-data/lighter.md) | [✓](docs/venues/order-entry/lighter.md) | Lighter | Perpetual | Levels |
| **ATLAS** | [✓](docs/venues/market-data/atlas.md) | [✓](docs/venues/order-entry/atlas.md) | Off-chain | Perpetual | Levels |
| **Binance** | [✓](docs/venues/market-data/binance.md) | [✓](docs/venues/order-entry/binance.md) | Off-chain | Spot, perpetual | Levels |
| **Bitget** | [✓](docs/venues/market-data/bitget.md) | | Off-chain | Spot, perpetual | Levels |
| **Bybit** | [✓](docs/venues/market-data/bybit.md) | [✓](docs/venues/order-entry/bybit.md) | Off-chain | Spot, perpetual | Levels |
| **Crypto.com (CDC)** | [✓](docs/venues/market-data/cdc.md) | | Off-chain | Spot, perpetual | Levels |
| **Coinbase** | [✓](docs/venues/market-data/coinbase.md) | [✓](docs/venues/order-entry/coinbase.md) | Off-chain | Spot | Levels |
| **Gate** | [✓](docs/venues/market-data/gate.md) | | Off-chain | Spot, perpetual | Levels |
| **Kraken** | [✓](docs/venues/market-data/kraken.md) | [✓](docs/venues/order-entry/kraken.md) | Off-chain | Spot | Levels |
| **OKX** | [✓](docs/venues/market-data/okx.md) | [✓](docs/venues/order-entry/okx.md) | Off-chain | Spot, perpetual | Levels |
| **Polymarket** | [✓](docs/venues/market-data/polymarket.md) | | Off-chain | Prediction market | Levels |
| **Upbit** | [✓](docs/venues/market-data/upbit.md) | | Off-chain | Spot | Levels |
| **NASDAQ** | [✓](docs/venues/market-data/nasdaq.md) (Databento) | | Off-chain | US equities | Top of book, levels, order by order |
| **NYSE** | [✓](docs/venues/market-data/nyse.md) (Databento) | | Off-chain | US equities | Levels, order by order |
| **NYSE Arca** | [✓](docs/venues/market-data/arca.md) (Databento) | | Off-chain | US equities | Levels, order by order |
| **Cboe BZX (BATS)** | [✓](docs/venues/market-data/bats.md) (Databento) | | Off-chain | US equities | Levels, order by order |
| **Cboe EDGX** | [✓](docs/venues/market-data/edgx.md) (Databento) | | Off-chain | US equities | Levels, order by order |
| **IEX** | [✓](docs/venues/market-data/iex.md) (Databento) | | Off-chain | US equities | Top of book |
| **Databento blended markets** (`EQUS.MINI`) | [✓](docs/venues/market-data/databento.md) | | Off-chain | US equities | Top of book |
| **Pyth Pro** (price feed) | [✓](docs/venues/market-data/pyth.md) | | Off-chain | Metals, FX, US equities, crypto | Top of book (aggregate, no sizes) |

---

## Quick Start

### Prerequisites

- **Rust:** `1.95+` (see [Cargo.toml](Cargo.toml))
- **Python:** `3.10+` (`3.12` recommended for research notebooks)
- **Node.js:** optional, for [Data Dashboard](data-dashboard/README.md) and [LiveViewer](apps/live-viewer)

### 1. Run the 5-Minute Local Quickstart (No Server, DB, or API Keys)

```sh
git clone https://github.com/monad-xyz/monte.git
cd monte

python3 examples/local_quickstart.py
```

This runs the entire research-to-simulation loop locally on the repository's bundled 30-minute multi-venue Avro fixtures (`COINBASE`, `BINANCE`, `BYBIT`, and `KURU2`) with zero external Python dependencies:

1. **Signal sampling** (`signal_sampling` Rust binary) over the 15-minute training window.
2. **Valuation fitting** (zero-intercept NNLS predicting 2-second `KURU2.MONUSDC` moves from multi-venue CEX order-book signals).
3. **Out-of-sample simulation** (`strategy_simulation` Rust binary) over the held-out 15-minute window quoting `KURU2.MONUSDC`, comparing a simple midpoint baseline against the fitted multi-venue valuation.
4. **Artifact export** of production-compatible `valuation.json` and `strategy.json`.

### 2. Optional: Install Python Notebook Libraries & Run Tests

The core Python package under `src/` uses only the standard library (`PYTHONPATH=src`). For Jupyter notebooks and the full fitting helpers, install the research libraries in a virtualenv:

```sh
python3 -m venv .venv
source .venv/bin/activate
python -m pip install pandas numpy scipy matplotlib jupyter
```

Run the Rust workspace tests and Python replay/simulation fixture tests:

```sh
cargo test --workspace
PYTHONPATH=src python3 -m unittest discover -s tests
```

> **Tip:** For research runs over large real datasets, set `MONTE_CARGO_PROFILE=release` so the Python wrappers build and run release binaries (5–7× faster, identical output). Leave it unset for test runs.

### 3. Run the Live Stack Locally (Docker Compose)

Spin up NATS, five live MON recorders (`COINBASE.MONUSD`, `HYPERLIQUID.MONUSDCP`, `KRAKEN.MONUSD`, `KURU2.MONUSDC`, `LIGHTER.MONUSDCP`), and **LiveViewer** on your laptop with one command (no API keys or cloud server required):

```sh
docker compose -f docker/docker-compose.yml up --build
# Open http://127.0.0.1:8787 to watch all five MON order-book ladders live
```

Finalized 15-minute Avro segments are written to `./.docker-data/market_data` and can be replayed directly with `MARKET_DATA_ROOT=./.docker-data/market_data`. See [docker/README.md](docker/README.md) for details—this Docker setup is an optional local testing sandbox; production hosts run native `systemd` services.

### 4. Try the Interactive Signal Viewer Demo

Step through a real Rust `signal_sampling` + `strategy_simulation` trace in your browser (multi-venue order books, fitted valuation signal tree, and simulated submits, cancels, and fills — no backend or API keys required):

```sh
python3 -m http.server 8000 --directory demo
# Open http://localhost:8000/
```

To regenerate the demo from the Rust binary and fixtures, run `python3 scripts/build_demo.py`.

### 5. End-to-End Production Recording, Modeling & Live Trading

Follow the [Production Setup Guide](docs/operations/production-setup.md) to deploy recorders, inspect coverage in the Data Dashboard, sample signals, fit a valuation model ([examples/build_strategy.ipynb](examples/build_strategy.ipynb)), simulate, and run a strategy in shadow mode and live mode watched in LiveViewer.

---

## Repository Layout

| Path | Description |
| :--- | :--- |
| `crates/` | Rust workspace: market data, feeds, signals, engine, actors, strategy, simulator, execution, venues, recorders, `signal_sampling`, `live_viewer`, and `runtime`. See [crates/README.md](crates/README.md). |
| `src/monte/` | Python package for declarative signal/strategy configs, replay orchestration, model fitting, and deployment helpers. |
| `apps/docs/` | VitePress documentation and hosted Signal Viewer demo site ([monte.trade](https://monte.trade)). |
| `apps/live-viewer/` | Real-time browser UI for order-book ladders, strategy status, and operator controls. |
| `data-dashboard/` | Web dashboard for market-data segment coverage and hourly market statistics. |
| `docs/` | Comprehensive documentation covering concepts, architecture, venues, workflows, and operations. Start at [docs/README.md](docs/README.md). |
| `examples/` | End-to-end Jupyter notebooks and local sampling/profiling scripts. |
| `demo/` | Static interactive Signal Viewer replay generated from real Rust `signal_sampling` + `strategy_simulation` outputs. |
| `control-repo-example/` | Template control repository for host deployment and production strategy tracking. |
| `skills/` | Reusable AI coding agent skills for adding market-data sources and building fair-value models. |
| `tests/` | Python integration, signal sampling, and strategy simulation fixture tests. |

---

## Documentation

- **[Documentation Index](docs/README.md)** — full map of concepts, workflows, internals, and venue guides
- **[Quickstart](docs/quickstart.md)** — 5-minute local quickstart and first-strategy walkthrough
- **[Production Setup](docs/operations/production-setup.md)** — cloud recorders, Postgres, Data Dashboard, and live trading
- **[Glossary](docs/glossary.md)** — canonical terminology (segments, feeds, signals, valuations, markouts)
- **[System Overview](docs/architecture/overview.md)** — design principles, processes, and packet flow
- **[Quant Workflow](docs/quant-workflow.md)** — signal sampling, fitting, simulation, and post-trade analysis

---

## Community, Contributing & Security

- **User Discussion:** Join the [Telegram group](https://t.me/monte_users) for questions and user discussion.
- **Contributing:** Please read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) before opening a pull request.
- **Security:** This software can sign transactions and submit live orders. Please review [SECURITY.md](SECURITY.md) before running live strategies and for reporting vulnerabilities.

---

## License

Licensed under the [Apache License, Version 2.0](LICENSE).

---

## Disclaimer

This software is experimental and provided for research and educational purposes. It has not been audited and may contain bugs, security vulnerabilities, or errors that could result in loss of funds. Use it at your own risk, and do not use it with assets you cannot afford to lose.

The software is provided “as is,” without warranty of any kind, as set out in the [LICENSE](LICENSE). Monad Foundation and the contributors do not operate, monitor, or control any deployment of this software, and are not responsible for how it is used or for any trading outcomes, including losses.

Nothing in this repository is investment, financial, trading, legal, or tax advice, or a recommendation to buy, sell, or trade any asset. Any strategies, parameters, or examples included are illustrative only and are not represented as profitable or suitable for live trading.

You are solely responsible for your use of this software and for complying with all laws and regulations that apply to you, including those governing market manipulation, spoofing, wash trading, algorithmic trading, licensing or registration, and sanctions. Inclusion of any venue, protocol, or integration does not imply endorsement of, or affiliation with, that venue or protocol.
