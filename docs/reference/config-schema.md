# Config Schema

- **Strict parsing everywhere:** every config struct rejects unknown JSON keys
  (`deny_unknown_fields`), so typos fail at load time.
- **Python generates, Rust validates:** prefer the Python helpers under
  `src/monte/` rather than hand-writing JSON; inspect emitted JSON for
  reproducibility.
- **`runtime.json` never embeds `strategy`:** live runs keep strategy logic
  and venue/runtime wiring in separate files so the same strategy JSON runs in
  simulation, shadow, and live.

Field-level map of the JSON configs. Source of truth:

- general runtime, Strategy, signal sampling, sampler, lookahead, and Signal config:
  [`crates/config/src/lib.rs`](../../crates/config/src/lib.rs)
- strategy simulation specs:
  [`crates/runtime/src/strategy_simulation/spec.rs`](../../crates/runtime/src/strategy_simulation/spec.rs)
- simulator timing:
  [`crates/simulator/src/config.rs`](../../crates/simulator/src/config.rs)

## Contents

- [Object Shape](#object-shape)
- [Strategy Config](#strategy-config)
- [Runtime Config](#runtime-config)
- [Signal Sampling Config](#signal-sampling-config)
- [Simulation Config](#simulation-config)
- [Validation Notes](#validation-notes)

## Object Shape

Most configured objects use this shape:

```json
{
  "id": "LinearCombination:...",
  "type": "LinearCombination",
  "weights": [0.8, 0.2],
  "signals": ["PriceForNotional:...", "Midpoint:..."]
}
```

- `type` chooses a Rust constructor.
- `id` is a deterministic reference used by other config objects.
- Nested Signal parameters serialize as Signal IDs; the top-level `signals`
  array holds the full definitions needed to build the graph.

## Strategy Config

`StrategyConfig` is the core strategy object, used by live trading and
strategy simulation.

| Field | Required | Meaning |
| --- | --- | --- |
| `actors` | no | Actor configs. Each Actor has `type`, usually `instrument`, usually `valuation`, and actor-specific parameters. |
| `signals` | no | Signal graph definitions used by Actors, PnL mark, and any composed Signals. |
| `feeds` | no | Feed subscriptions. Python `Strategy` normally infers these from Actors and Signals. |
| `feed_settings` | no | Instrument-to-settings map: what each feed does with its market data, such as `max_book_depth_bps`. See [Feed settings](../concepts/strategies/config.md#feed-settings). |
| `global_position_projectors` | no | Projectors that convert instrument positions into equivalent positions for actors. |
| `max_short_position` | no | Optional per-instrument short limit. When that instrument's working and new sell quantity, less its position, would exceed it, a blocked sell submit is dropped and a blocked sell `ModifyLimit` is converted to a `Cancel` of the stale resting sell order. Working sells are every sell that could still fill: resting, cancel pending until confirmed, and unanswered IOCs. |
| `max_order_price_deviation_bps` | no | Optional instrument-to-basis-points price collar. When set for an instrument, `SubmitLimit`, `SubmitIoc`, and `ModifyLimit` intents whose price deviates further than this from the instrument's own book Microprice (excluding own resting orders; falling back to best bid or ask when one-sided) are blocked, with a blocked `ModifyLimit` converted to a `Cancel`. Fails closed if the book has no valid external reference price. |
| `pnl_mark_signal` | no | Signal ID or instrument-to-Signal-ID map used to mark inventory for PnL monitoring. Formerly `pnl_valuation`, still accepted. |
| `pnl_monitor_params` | yes | Drawdown and pause/resume parameters. |
| `trading_hours` | no | `{"time_zone", "start", "end", "days"?}`: when the Strategy may place orders. IANA `time_zone`, `HH:MM` or `HH:MM:SS` local times; `days` from `Mon`..`Sun`, default every day. See [Trading hours](../concepts/strategies/config.md#trading-hours). |

Where a run starts is not part of the strategy config: live, it is read from
the account (see [Position At Startup](../operations/live-strategies.md#position-at-startup)),
and a simulation sets `starting_positions` in its spec. The removed
`starting_position` and `starting_positions` fields still load at `0`, with a
warning to delete them; any other value is rejected.

`pnl_monitor_params` takes only these fields:

| Field | Meaning |
| --- | --- |
| `drawdown_reduce` | Drawdown level where Strategy behavior should reduce risk. |
| `drawdown_shutdown` | Drawdown level where Strategy behavior should stop trading. |
| `pnl_mark_resume_delay_seconds` | Seconds that PnL mark must remain valid before a paused Strategy resumes. Defaults to `10`. Formerly `pnl_valuation_resume_delay_seconds`, still accepted. |

Each Actor `type` has its own config type in
`crates/config/src/actor_config.rs` (`QuoterConfig`, `AggressorConfig`). The
strategy config, each Actor, and `pnl_monitor_params` reject any key they do
not take, and any value of the wrong type, when the config loads; the error
names the key and the section, such as
``actors[0] (Quoter:q1): unknown field `postOnly` ``. See
[Actors](../concepts/actors/README.md); Signal fields are in
[Signal Library](../signals/README.md).

## Runtime Config

`RuntimeConfig` holds live or service runtime concerns such as venue and
post-trade settings. For `monte_bot`, the behavior-only `StrategyConfig` goes
in a separate strategy JSON file passed with `--strategy`; the strategy process injects it in
memory before schema validation and runner construction. Runtime JSON files
must not contain `strategy` or `strategy_path`.

| Field | Required | Meaning |
| --- | --- | --- |
| `strategy_id` | yes | Strategy identifier in `StrategyName:identifier` form. |
| `venue` | one of `venue`, `venues` | Venue config, tagged by `type`: `Kuru2`, `Crystal`, `Perpl`, `AftermathPerps`, `HelloTrade`, `Hyperliquid`, `Kraken`, `Lighter`, `Atlas`, `Extended`, `Okx`, `Binance`, `Bybit`, `Coinbase`, `Travix`, `Polymarket`, `Univ3`, or `Univ4`. |
| `venues` | one of `venue`, `venues` | A list of venue configs, for a strategy trading several venues: one per instrument its actors trade. Errors name each as `venues[i]`. See [Several Venues](../operations/live-strategies.md#several-venues). |
| `onchain_blocks` | no | Which blocks on-chain feeds follow: `finalized` (the default) or `proposed`, on the live stream's proposed channel. See [Proposed Channel](market-data-spec/onchain-engine.md#proposed-channel). |
| `post_trade` | no | Post-trade writer settings: `async_queue_capacity`. Output paths are not config; `monte_bot` writes to `--output-dir` (see [Output Files](../operations/live-strategies.md#output-files)), and `jsonl_path`, `actions_csv_path`, and `responses_csv_path` are rejected. |
| `max_feed_silence_seconds` | no | Instrument-to-seconds map: how long a feed may go without an envelope before the live runtime marks it stale, for feeds that should not use the default of 30 s (90 s for an on-chain feed). Each instrument must be one of the strategy's feeds, and each limit positive. See [Silent Feeds](../architecture/feed-validity.md#silent-feeds). |

Every venue type also takes `private_key_env`, the environment variable its
signing key is read from (default `STRATEGY_PRIVATE_KEY`), except `Okx`,
`Binance`, `Bybit`, and a Perpl venue with `order_entry` `forwarded`, which use
API credentials instead of a wallet key. Venues may share a
key only where their nonces cannot collide: at most one venue per key sends
its own transactions (Perpl, Crystal, `Kuru2` with `order_entry` `direct`),
at most one signs Kuru Relay intents (`Kuru2` through Relay), and an
AftermathPerps, HelloTrade, Hyperliquid, Kraken, Lighter, Atlas, Extended, Coinbase,
Travix, or Polymarket venue shares its key with nothing.

`venue` fields by `type`:

- `Kuru2`: `instrument`, `tick_size`, `market_address`, optional `symbol`,
  `order_entry` (`relay`, the default, or `direct`), and the AccountCore
  `account_id`, required for `relay`; rejects unknown fields. With `direct`, also the gas
  its own transactions pay: `gas` (`packed_base`, `packed_per_op`, `ioc`
  limits) and `max_fee_per_gas_gwei` / `max_priority_fee_per_gas_gwei`; see
  [Gas](../venues/order-entry/kuru2.md#gas).
- `Perpl`: `instrument` (its market ID comes from
  `crates/market_data/config/perpl-market-ids.json`), `tick_size`,
  `leverage`, and limits, plus `order_entry` (`direct`, the default, or
  `forwarded`: Perpl's API submits orders and pays gas). `forwarded` requires
  `account_address` and takes optional `api_key_env` (default
  `PERPL_API_KEY`), `api_secret_env` (default `PERPL_API_SECRET`), and
  `network` (`mainnet` or `testnet`); see
  [Perpl Live](../venues/order-entry/perpl.md#forwarded-order-entry).
- `AftermathPerps`: `instrument`, `tick_size`, `grpc_url`, `market_id`,
  `account_id`, `capability_id`, optional `capability_role` (`"admin"` or
  `"assistant"`; omit to accept either wallet role), `ioc_order_type` (`"ioc"`
  or `"fok"`; `"market"` is refused, as it sends no limit price), `leverage`, `order_ttl_ms`, `max_gas_budget_mist`,
  `gas_price_mist`, `submit_enabled` (default `true`), `builder_code`
  (`integrator_id`, `integrator_fee_bps`), `feed_mode` (`"finalized"` or
  `"executed"`), `stream_url`, `stream_api_key_env`, `base_price_feed_id` /
  `collateral_price_feed_id` (auto-resolved via GraphQL if omitted),
  `call_package_override` + `package_version_override`, `private_key_env`
  (default `STRATEGY_PRIVATE_KEY`: Ed25519 or ML-DSA-65), `pq_private_key_env`
  (2-of-2 Hybrid multisig), and `sender_address` (Sui Address Alias); see
  [Aftermath Perps Order Entry](../venues/order-entry/aftermath-perps.md).
- `Crystal`, `HelloTrade`, `Hyperliquid`: see
  [Crystal](../venues/order-entry/crystal.md),
  [HelloTrade](../venues/order-entry/hellotrade.md), and
  [Hyperliquid](../venues/order-entry/hyperliquid.md) for their venue-specific
  fields.
- `Kraken`: `instrument`, `tick_size`, `native_id` (WebSocket v2 pair such as
  `BTC/USD`), `target_base_quantity`, and optional `api_key_env` (default
  `KRAKEN_API_KEY`) and `shutdown_grace_secs`; see
  [Kraken Order Entry](../venues/order-entry/kraken.md).
- `Lighter`: `instrument`, `tick_size`, `market_index`, `account_index`,
  `api_key_index`, and optionally `network` and `shutdown_grace_secs`; see
  [Lighter Live](../venues/order-entry/lighter.md).
- `Atlas`: `instrument`, `tick_size`, `market_id` (a perp's `marketId`),
  `account`, and optionally `nonce_channel` (0 to 3), `api_url`,
  `websocket_url` and `shutdown_grace_secs`; see
  [ATLAS Order Entry](../venues/order-entry/atlas.md).
- `Extended`: `instrument`, `market_name` (`BTC-USD` or `BTCSPOT-USD`),
  `tick_size`, `target_base_quantity` (spot live), optional `leverage` (integer
  >= 1; spot always 1x), `api_key_env` (default `EXTENDED_API_KEY`),
  `private_key_env` (default `STRATEGY_PRIVATE_KEY`), `network` (`mainnet` or
  `testnet`), and `shutdown_grace_secs`; see
  [Extended Order Entry](../venues/order-entry/extended.md).
- `Polymarket`: `instrument`, `token_id` (1–80 decimal digits), `tick_size`,
  `target_base_quantity` (required live), optional `network` (`mainnet` or
  `amoy`), `signature_type` (`eoa`, `proxy`, `gnosis_safe`, `poly1271`),
  `funder_address`, `use_exchange_v3`, `enable_heartbeats`, `api_key_env`,
  `api_secret_env`, `api_passphrase_env`, `private_key_env`, and
  `shutdown_grace_secs`; see
  [Polymarket Order Entry](../venues/order-entry/polymarket.md).
- `Okx`: `instrument`, `native_id` (`BTC-USDT` or `BTC-USDT-SWAP`),
  `tick_size`, `leverage` (perps only) or `target_base_quantity` (spot only),
  and optionally `network` (`mainnet` or `testnet`), `api_key_env`,
  `api_secret_env`, `api_passphrase_env`, and `shutdown_grace_secs`; see
  [OKX Live](../venues/order-entry/okx.md).
- `Binance`: `instrument`, `tick_size`, `symbol`, optional `category` (`spot`
  or `perp`, inferred from `instrument` when omitted), `leverage` (perp only),
  `target_base_quantity` (spot only), and optionally `network`,
  `shutdown_grace_secs`, `api_key_env` (default `BINANCE_API_KEY`), and
  `api_secret_env` (default `BINANCE_API_SECRET`); see
  [Binance Live](../venues/order-entry/binance.md).
- `Bybit`: `instrument`, `tick_size`, `category` (`spot` or `linear`),
  `symbol`, `leverage` (required for `linear`), `target_base_quantity` (required
  for live `spot`), and optionally `network`, `api_key_env` (default
  `BYBIT_API_KEY`), `api_secret_env` (default `BYBIT_API_SECRET`), and
  `shutdown_grace_secs`; see [Bybit Order Entry](../venues/order-entry/bybit.md).
- `Coinbase`: `instrument`, `product_id`, `tick_size`, `target_base_quantity`,
  optional `api_key_name_env` (default `COINBASE_API_KEY_NAME`), and optionally
  `shutdown_grace_secs`; see
  [Coinbase Order Entry](../venues/order-entry/coinbase.md).
- `Travix`: `instrument`, `pair_name` (contract pair symbol such as `MON-USDC`),
  `tick_size`, and optionally `network` (`mainnet` or `staging`), `rest_url`,
  `websocket_url`, `leverage`, `margin_type` (`1` isolated or `2` cross),
  `private_key_env` (default `STRATEGY_PRIVATE_KEY`), and `shutdown_grace_secs`;
  see [Travix Order Entry](../venues/order-entry/travix.md).
- `Univ3`: `instrument`, `tick_size`, `pool_address`, `executor_address`,
  `target_base_quantity`, and optionally `chain_id` (inferred from
  `instrument`, defaulting to `143`), `factory_address`, `range_tick_spacings`,
  `pending_timeout_secs`, `shutdown_grace_secs`, `max_order_quantity`,
  `max_order_quote_notional`, and `private_key_env`; see
  [UNIV3 Order Entry](../venues/order-entry/univ3.md).
- `Univ4`: `instrument`, `tick_size`, `currency0`, `currency1`, `fee`,
  `tick_spacing`, `executor_address`, `target_base_quantity`, and optionally
  `chain_id` (inferred from `instrument`, defaulting to `143`),
  `pool_manager_address`, `hooks`, `range_tick_spacings`,
  `pending_timeout_secs`, `shutdown_grace_secs`, `max_order_quantity`,
  `max_order_quote_notional`, and `private_key_env`; see
  [UNIV4 Order Entry](../venues/order-entry/univ4.md).
- `Kuru2`, `Crystal`, `Kraken`, `Extended` spot, `Okx` spot, `Binance` spot,
  `Bybit` spot, `Coinbase`, `Univ3`, `Univ4`, and `Polymarket` also take
  `target_base_quantity`, the base balance the account holds when flat. Required
  to trade live: the run starts at the account's base balance minus it. See
  [Position At Startup](../operations/live-strategies.md#position-at-startup).
- `tick_size` is venue metadata for the executable instrument; the runtime
  rounds actor order prices to valid ticks with it.

See [Order Entry](../venues/order-entry/README.md) for each venue's full
configuration.

## Signal Sampling Config

`SignalSamplingConfig` is consumed by the Rust `signal_sampling` binary. Python
`SignalSamplingSpec` emits this shape.

| Field | Required | Meaning |
| --- | --- | --- |
| `signals` | no | Signal definitions available to output columns, samplers, and lookaheads. |
| `output_signals` | yes | Signal IDs to write as columns. |
| `samplers` | no | Samplers that decide when a sample is written, such as `BookSampler`, `TradeSampler`, `ClockSampler`, `EOPSignalSampler`, `ImpulseSampler`, and `EndSampler`. |
| `lookaheads` | no | Lookahead columns: a signal's value at a later time, added to each sample. |
| `feeds` | no | Feed instruments. Python helpers infer these from Signals, samplers, and lookaheads. |
| `feed_settings` | no | Instrument-to-settings map, as in the strategy config. |
| `init_ts` | no | Warmup start timestamp. Market data before `start_ts` updates Signals but does not write rows. |
| `start_ts` | no | Sampling start timestamp. |
| `end_ts` | no | Sampling end timestamp. |
| `name` | no | Stable sampling run name used by helper-managed output paths. |
| `output_path` | no | Direct output CSV path; must lie inside `SIGNAL_SAMPLING_ROOT` unless overridden with `--output-path`. |
| `output_format` | no | Currently only `csv` is supported. Omitted defaults to CSV. |

Sampler and lookahead objects also use `id` and `type`. Common sampler fields:

| Type | Main fields |
| --- | --- |
| `BookSampler` | `instrument`, `bbo_price_only`, `bbo_quantity_only`, `intra_packet` |
| `TradeSampler` | `instrument`, `min_quantity`, `intra_packet` |
| `ClockSampler` | `interval_ms` |
| `EOPSignalSampler` | `input_signal`, `threshold`, `mode` |
| `ImpulseSampler` | `input_signal` |
| `EndSampler` | none |

Common lookahead fields:

| Type | Main fields |
| --- | --- |
| `TimeLookahead` | `signal`, `seconds` |
| `TradeCountLookahead` | `signal`, `instrument`, `length` |
| `BBOPriceChangeLookahead` | `signal`, `instrument`, `length` |
| `BBOQuantityChangeLookahead` | `signal`, `instrument`, `length` |
| `VolumeLookahead` | `signal`, `instrument`, `volume` |
| `SignalLookahead` | `observation_signal`, `clock_signal`, `threshold_signal` |

## Simulation Config

Strategy simulation is configured separately from `StrategyConfig`. The Python
`StrategySimulation` and `StrategySimulationBatch` helpers write
`simulation.json` plus one or more `strategy.json` files.

Single-case simulation:

```json
{
  "strategy_path": "strategy.json",
  "market_data_root": "tests/fixtures/market_data",
  "instruments": ["KURU2.MONUSDC", "COINBASE.MONUSD"],
  "start_ns": 1782694800000000000,
  "end_ns": 1782694860000000000,
  "default_tick_size": 0.000001,
  "tick_sizes": {
    "KURU2.MONUSDC": 0.000001
  },
  "simulator": {
    "instrument": "KURU2.MONUSDC",
    "submit_latency_to_md_ms": 400,
    "cancel_latency_to_md_ms": 400,
    "fill_delta_vs_md_ms": 0
  },
  "output": {
    "fills_csv": "fills.csv",
    "states_csv": "states.csv",
    "summary_json": "summary.json"
  }
}
```

Top-level simulation fields:

| Field | Required | Meaning |
| --- | --- | --- |
| `strategy_path` | yes for single-case specs | Path to a separate Strategy JSON file. Relative paths resolve from the simulation config directory. |
| `strategy_cases` | yes for batch specs | Cases, each with `strategy_path`, `output`, an optional `name` (default `strategy_<n>`), and optional `starting_positions` that replace the spec's for that case. |
| `starting_positions` | no | Instrument-to-position map, in base units, where every case starts, e.g. `{"KURU2.MONUSDC": -50000}`. Unlisted instruments start flat. |
| `market_data_root` | yes | Root containing normalized historical market-data files. |
| `instruments` | yes | Feed instruments to replay. |
| `start_ns` | yes | Trading start timestamp in nanoseconds. |
| `end_ns` | yes | Trading end timestamp in nanoseconds. Must be greater than `start_ns`. |
| `init_ns` | no | Warmup timestamp. Must be less than or equal to `start_ns`. |
| `default_tick_size` | yes | Positive default tick size. |
| `tick_sizes` | no | Instrument-specific tick-size overrides. |
| `size_steps` | no | Instrument-specific size steps: every size a reducing actor sends is a whole number of one. Defaults to the instrument's recording (KURU2 and Kuru `size_precision`, Perpl `size_decimals`, Aftermath Perps `lot_size`, HelloTrade `quantity_increment` or else `quantity_precision`, Hyperliquid `sz_decimals`, Lighter `size_decimals`, Extended `size_step`, Kraken `qty_precision`, OKX `lot_size * contract_value`, Binance `step_size`, Bybit `qty_step`, Coinbase `base_increment`, Travix `quantity_step`, Polymarket 0.01-share lot). |
| `min_order_notionals` | no | Instrument-specific minimum order values, in quote. Defaults to the instrument's recording (KURU2 `min_quote_notional`, Crystal `min_size`, Lighter `min_quote_amount`, Kraken `min_quote_amount`, Binance `min_notional`, Bybit `min_notional`, Coinbase `quote_min_size`, Travix `min_notional`), where its segments carry it, and for a Hyperliquid main-dex perp to the 10 USDC live order entry applies. |
| `fees_bps` | no | Instrument-to-fees map, in bps of notional, e.g. `{"KURU2.MONUSDC": {"maker": 0, "taker": 1}}`; negative is a rebate. Each simulated instrument's fees default to its venue's lowest-volume tier (`default_fee_bps` in `crates/venues/src/fees.rs`, or the selected `account_type` tier on Lighter); a side given replaces that side's default. An instrument with no default must give both. Each must be below 100 bps in magnitude, and name a simulated instrument. |
| `gas` | no | KURU2 instrument-to-gas map, for `direct` order entry. An instrument not listed pays no gas. See [Gas](#gas). |
| `simulator` | yes unless `simulators` is used | Single executable-instrument simulator config. |
| `simulators` | yes unless `simulator` is used | Multiple simulator configs. Use either `simulator` or `simulators`, not both. |
| `output` | no | Output paths for single-case specs. |

A simulated instrument also takes its minimum order quantity from its recording (Kuru `min_size`, HelloTrade `min_quantity`, Lighter `min_base_amount`, Extended `min_order_size`, Kraken `min_base_amount`, OKX `min_size * contract_value`, Binance `min_qty`, Bybit `min_order_qty`, Coinbase `base_min_size`, Travix `min_quantity`, Polymarket `min_order_size`), where its segments carry it.

### Gas

Each call pays its gas limit times `base_fee_gwei + priority_fee_gwei`, in
MON, valued at `mark_instrument`'s ending PnL mark or at `mon_price`. Requests
are split into calls as live KURU2 order entry splits them.

| Field | Default | Meaning |
| --- | --- | --- |
| `base_fee_gwei` | 100 | Base fee. |
| `priority_fee_gwei` | 0 | Tip. |
| `packed_base`, `packed_per_op`, `ioc` | 420,000, 100,000, 600,000 | Gas limits, as in the venue config's `gas`. |
| `mark_instrument` | the instrument, if its recorded base is MON | Instrument whose PnL mark prices MON. Required otherwise, unless `mon_price` is set. |
| `mon_price` | none | Fixed MON price in quote, in place of `mark_instrument`. |

### Simulator Timing

| Field | Default | Meaning |
| --- | --- | --- |
| `instrument` | required | Instrument whose order book the simulator executes against. |
| `submit_latency_to_md_ms` | `0` | Delay from Strategy submit decision to simulated exchange visibility. |
| `cancel_latency_to_md_ms` | `0` | Delay from Strategy cancel decision to simulated exchange visibility. |
| `modify_latency_to_md_ms` | `cancel_latency_to_md_ms` | Delay for modify-style requests. |
| `fill_delta_vs_md_ms` | `0` | Timestamp delta between the market-data event that caused a fill and when the fill response is visible to Strategy. Negative values use simulator lookahead and require submit, cancel, and modify latencies to be at least `-fill_delta_vs_md_ms`. |
| `level_cancel_ahead_exponent` | `2` | Level venues only. The share of a level's canceled quantity taken from ahead of a simulated order is `(ahead / level) ^ exponent`. Must be positive and finite; `1` spreads cancels evenly through the queue. |
| `clock` | `"receive"` | `"receive"` matches on the recorder's receive time. `"venue"` matches on the venue's own time: request latencies then run to the venue stamping the request, and `fill_delta_vs_md_ms` must be `0`. Hyperliquid, Binance perps, Bitget, Bybit, and OKX only. See [Venue Time](../concepts/execution-and-simulator-semantics.md#venue-time). |
| `response_latency_ms` | `0` | With `clock: "venue"` only: delay from the venue stamping any response to the Strategy receiving it. |
| `account_type` | `"premium"` (Lighter only) | Lighter account tier (`"premium"`, `"standard"`, or `"plus"`). Simulations assume `"premium"` by default; set `submit_latency_to_md_ms` and `cancel_latency_to_md_ms` to base latencies without speed bumps, and the simulator adds the tier's speed bump as an offset (`+140 ms` non-post-only/IOC on `"premium"`; `+300 ms` cancel and non-post-only/IOC on `"standard"`/`"plus"`), enforces single-key FIFO ordering, and sets Lighter's default fee tier unless `fees_bps` overrides it. Refused on other venues. |

`instrument` must be on an order-by-order venue (Kuru, KURU2, Perpl,
Crystal, Aftermath Perps) or a level venue (Binance, Bitget, Bybit, Coinbase, Extended, Gate,
HelloTrade, Hyperliquid, Kraken, Lighter, OKX, Polymarket; see
[Level Venues](../concepts/simulator-fill-model/level-venues.md)); strategy
simulation rejects any other.

See [Execution And Simulator Semantics](../concepts/execution-and-simulator-semantics.md)
for how these fields interact with replay timestamps, fills, and response CSVs.

### Outputs

Each output is optional, and a run writes a file only when
`output` gives its path, so `output` can name any combination of them, or none
(or be left out) to print only the summary. Two outputs of a run cannot share a
path. The Python API always names `summary_json`.

| Field | Meaning |
| --- | --- |
| `actions_csv` | Strategy submit, cancel, modify, and IOC action decisions. |
| `responses_csv` | Simulated order acceptances, rejections, cancel acceptances/rejections, and expirations: every response but fills. A modify is answered by the old order's cancel response and the new order's accept or reject. Rejection rows include a `response_detail` id column. |
| `fills_csv` | Simulated fills, with the same columns as `responses_csv`. |
| `states_csv` | Strategy mode changes: one row when the run is ready and one per mode change, with PnL, high-water mark, drawdown, fair value, and fair value validity. |
| `summary_json` | The case's summary, the same JSON the run prints (for a batch, that case's entry under `strategies`), written once the run succeeds. |

The summary JSON printed by the runner has top-level `pnl`, `closed_usd`, and
`instr_stats`. Each traded instrument in `instr_stats` includes
`ending_position`, `num_fills`, `volume`, `pass_volume`, `aggr_volume`,
`num_submit_attempts`, `num_submit_rejects`, `num_submit_successes`,
`num_cancel_attempts`, `num_cancel_rejects`, `num_cancel_successes`,
`min_position`, `max_position`, and `ending_mark_price`. Positions in
`instr_stats` are that instrument's own position; they are never summed
across instruments, which can trade in different units. With `gas`, the summary
also has `gas_quote` and `pnl_after_gas`, and each listed instrument has
`gas` (`calls`, `gas`, `gas_mon`, `gas_quote`).

## Validation Notes

- `start_ns` must be less than `end_ns`.
- `init_ns`, when present, must be less than or equal to `start_ns`.
- `default_tick_size` must be positive and finite.
- A simulation must specify at least one feed instrument and at least one
  simulator.
- Inline `strategy` objects are not accepted; use `strategy_path`.
- Single-case simulation uses top-level `strategy_path` and `output`.
- Batch simulation uses `strategy_cases`; the runner rejects a mix of
  top-level `strategy_path`/`output` and batch cases.
- Signal references must point to Signals present in the `signals` array.
- Strategy, Actor, and `pnl_monitor_params` keys must be ones they take.
- PnL mark Signal IDs must exist and be valid for the Strategy's
  instruments.

## Related Docs

- [Object Configuration](../architecture/object-configuration.md)
- [SignalSampling](../core-workflow/signal-sampling.md)
- [Build A Strategy](../core-workflow/build-a-strategy.md)
- [Strategies](../concepts/strategies/README.md)
- [Simulator Fill Model](../concepts/simulator-fill-model/README.md)
