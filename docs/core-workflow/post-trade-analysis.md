# Post-Trade Analysis

Post-trade records capture every order decision, venue reply, fill, and latency
timestamp so you can debug strategy behavior, measure fill quality (edge and
markouts), and diagnose tick-to-trade latency in both simulation and live
trading.

Key rules:

- **Three kinds of record:** actions (what the Strategy saw when it acted),
  responses (what the venue or simulator returned), and fills (what the
  owning Actor saw when its order filled). They are separate from operational
  logs.
- **Actions and fills record the context at the time:** the Actor's fair
  value and its `is_valid`, the best bid and ask with their quantities, and
  the instrument position. Edge is measured against what the Strategy knew,
  not hindsight.
- **Responses are an audit trail, stale ones included.** A `cancel_rejected`
  that lands after the order filled still gets a row, but only applied
  responses change order state or wake Actors.
- **A modify is the new order's action,** answered by the old order's cancel
  response and the new order's accept or reject.
- **Fill edge is positive when the fill beat fair value,** with the same sign
  convention as order-generation edge.
- **Simulation writes fills to their own `fills.csv`;** live writes them as
  `fill` rows in `responses.csv`, and a JSONL log. A simulation writes each of
  `actions.csv`, `responses.csv`, and `fills.csv` only when its output names
  it.

Simulation outputs: [Build A Strategy](build-a-strategy.md#outputs). Order
states: [Order Management](../concepts/order-management.md).

## Contents

- [Where Records Go](#where-records-go)
- [Action Data](#action-data)
- [Response Data](#response-data)
- [Fill Data](#fill-data)
- [Latency Timestamps](#latency-timestamps)

## Where Records Go

| Run | Records |
| --- | --- |
| Strategy simulation | Whichever of `actions.csv`, `responses.csv`, and `fills.csv` the simulation output names; fills are in `fills.csv`, with the same columns as `responses.csv`. See [Build A Strategy](build-a-strategy.md#outputs). |
| Live | Per run, `<session_id>-post_trade.jsonl`, `<session_id>-actions.csv`, and `<session_id>-responses.csv` in the output dir, `/data/post_trade/<strategy name>` unless `--output-dir` says otherwise. See [Output Files](../operations/live-strategies.md#output-files). |

### Which file answers which question?

| Question | Where to look |
| --- | --- |
| Why did the bot submit, modify, or cancel an order (and what fair value / BBO / position did it see)? | `actions.csv` |
| Why was an order rejected, or did a cancel race with a fill? | `responses.csv` |
| What fills occurred, at what price/fee, and how much edge did they capture? | `fills.csv` (simulation) or `fill` rows in `responses.csv` (live) |
| Where is live tick-to-trade latency spent (recorder → NATS → decision → send → venue)? | Hop timestamps in `actions.csv` and `responses.csv` ([Latency Timestamps](#latency-timestamps)) |
| Full human-readable history of mode changes, rejects, and errors (live) | `<session_id>-strategy_log.jsonl` ([Strategy Log File](../operations/live-strategies.md#strategy-log-file)) |

## Action Data

What the Strategy saw when it acted. One record per order action:

- Passive limit submit.
- Modify of a resting limit order.
- Cancel of a passive limit order.
- IOC submit.
- Cancels sent as part of a batch.

Each action record includes:

- Timestamp, Strategy ID, Actor ID, Actor type (`Quoter` or `Aggressor`).
- Strategy state, including paused states.
- Action type: limit submit, IOC submit, modify, or cancel. A modify row names
  the new order; the JSONL record also names the order it replaces
  (`parent_internal_order_id`).
- Order identifier, if known. The JSONL records give the internal order ID
  whole (`strategy|actor|side|nonce`); the CSVs give only its nonce, which a
  run never reuses, so a CSV row joins a JSONL record on that last field.
- Side, price, quantity, order type, and time-in-force.
- Instrument position at action time (`position_instr`).
- Value and `is_valid` of the Actor's fair-value Signal.
- Best bid, best bid quantity, best ask, and best ask quantity, when available.
- Live only: when the data behind it was received and when the order went
  out; see [Latency Timestamps](#latency-timestamps).

## Response Data

What the venue, live adapter, or simulator returned for an earlier action: an
audit trail of the action-response model.

- A response row is written even if the response is stale when processed. If
  the Strategy cancels, the order fills before the cancel lands, and the cancel
  later rejects, `responses.csv` still has the `cancel_rejected` row. The
  [order manager](../concepts/order-management.md#order-states) ignores it, but
  it helps debugging and reconciliation.
- Only applied responses change order state or wake Actors; stale ones trigger
  no new decisions.
- A response whose venue time comes in a later message, as a Hyperliquid
  accept's does, is applied at once, but its row is written once the time
  comes, and always before the next row of its order.

Each response row includes:

- Timestamp: the time the Strategy orders the response by. Live, it is the
  venue's own time where the message that answered gave one, and otherwise
  when the venue worker had the answer, so it mixes clocks; `venue_ts` holds
  the venue's time alone (see
  [Latency Timestamps](#latency-timestamps)). In simulation it is when the
  Strategy receives the response.
- Response type: `accepted`, `rejected`, `cancel_accepted`, `cancel_rejected`,
  `expired`, or `fill`. A modify is answered by the old order's cancel response
  and the new order's accept or reject.
- `response_detail` reason for rejects, when available.
- Strategy, Actor, internal order, venue order, and transaction identifiers.
- Instrument, side, price, quantity, and remaining quantity, when known from
  the originating action or fill.
- Fair value and best bid/offer at response time, when available.
- Live only: when the venue's answer was observed and applied; see
  [Latency Timestamps](#latency-timestamps).

## Fill Data

What the owning Actor saw when its order filled, to measure execution quality
and post-trade edge. Each fill record includes:

- Timestamp, Strategy ID, Actor ID and type of the Actor that owned the order.
- Order identifier, and the fill's transaction hash on on-chain venues.
- Fill side, price, and quantity; remaining order quantity, if applicable.
- Fee amount.
- Instrument position after the fill (`position_instr_after_fill`).
- That Actor's fair value and its `is_valid` at fill time.
- Best bid, best bid quantity, best ask, and best ask quantity at fill time,
  when available.

Fill edge uses the same sign convention as
[order-generation edge](../concepts/actors/README.md#edge-and-position-skew):

```text
buy_fill_edge_bps  = (fair_value_at_fill / fill_price - 1) * 10,000
sell_fill_edge_bps = (fill_price / fair_value_at_fill - 1) * 10,000
```

## Latency Timestamps

Every point in time the system records on the way from a venue's update to
the strategy's order and back. The CSV columns are nanoseconds since the Unix
epoch, and live and shadow-live runs fill them; simulation leaves them empty.

| # | Point in time | Recorded as | Set by |
| --- | --- | --- | --- |
| 1 | The venue's time for the update, or block time on chain (whole seconds) | `event_ts_ns` on the envelope and in the archive; `source_event_ts` in `actions.csv` | Venue or chain |
| 2 | Recorder receives the data | `received_ts_ns` on the envelope, `receivedTimestampNs` in the archive; `feed_receive_ts` in `actions.csv` | Recorder |
| 3 | Recorder writes the envelope to NATS | `published_ts_ns` on the envelope; `packet_publish_ts` in `actions.csv` | Recorder |
| 4 | Strategy reads the envelope; also the strategy's time for everything the packet sets off | `packet_receive_ts` | Strategy |
| 5 | Strategy decides; shared by every action of one cycle | `decision_ts` | Strategy |
| 6 | Just before the strategy hands the orders to the venue client | `action_enqueue_ts` | Strategy |
| 7 | The send to the venue starts | `send_start_ts` | Venue sender |
| 8 | The send returns | `send_done_ts` | Venue sender |
| 9 | Receipt polling starts | `receipt_poll_start_ts` | Venue receipt poller |
| 10 | The venue's answer is observed | `answer_observed_ts` in `responses.csv` | Venue client or worker |
| 11 | The venue's own time for the answer: the time in its message off chain, the block's on chain (whole seconds); empty where it gave none | `venue_ts` in `responses.csv` | Venue or chain |
| 12 | Strategy applies the answer | `response_apply_ts` in `responses.csv` | Strategy |

Columns 4 to 9 are in `actions.csv`. Where #1 to #3 come from is in
[Timestamps](../concepts/timestamps.md) and
[Live Deployment Design](../architecture/live-deployment-design.md).

**Which rows carry them:**

- #1 to #4 are set only on actions a market data packet set off. An action
  set off by an order event, such as a fill, or by a clock event has only
  `decision_ts` and `action_enqueue_ts`, so nothing records when its trigger
  arrived.
- Each response row also carries `latest_market_data_source_ts_seen` and
  `latest_market_data_receive_ts_seen`: #1 and #2 of the newest packet the
  strategy had seen, not times of their own.
- The envelope's `normalized_ts_ns` is always a copy of `event_ts_ns`.

**What each venue sets** (#7 to #11; the rest are the same everywhere):

| Venue | Send (#7, #8) | Answer (#9, #10, #11) |
| --- | --- | --- |
| KURU2 through Relay | Relay call start and its answer, which carries the transaction hash | Every order is polled: all three, #11 the receipt's block time |
| KURU2 direct | `eth_sendRawTransactionSync` start and its receipt | #10 equals #8, and #11 is the block time on the receipt's logs; a send that returns no receipt falls back to polling, which sets all three |
| Crystal, Perpl, UNIV3, UNIV4 | `eth_sendRawTransactionSync` start and its receipt | #10: when the venue worker had the answer (the send's return, or the log poll that found a fill). #11: the block time of what a receipt shows; none for a refusal before the chain |
| Aftermath Perps | Sui gRPC v2 `ExecuteTransaction` start (after BCS encoding and signing) and its reply; default timing for refused or disabled requests | #10: when the `aftermath-perps-oe` worker received the execution result, reconciliation outcome, or finalized checkpoint event. #11: transaction `timestamp_ms` on executed/reconciled responses (when reported) and checkpoint timestamp on passive fills/external cancels; none for pre-chain refusals or disabled policy |
| HelloTrade | The message's write to the websocket, once signed; a cancel waiting for its order's placement reply starts once that comes | #10: when the venue worker had the answer (an API reply or execution report). #11: an execution report's `eventTimestamp`; none for an error reply, or for what recovery settles over REST |
| Hyperliquid | The post's write to the websocket, once signed; a replace is timed under its new order | #10: when the venue worker had the answer (a post reply, order update, or fill). #11: a fill's `time` or an order update's `statusTimestamp`; none for a post reply. See [Hyperliquid timestamps](../venues/order-entry/hyperliquid.md#timestamps) |
| Lighter | The batch's `sendTx` or `sendTxBatch` start, once signed, and the API server's reply; a request waiting behind the batch in flight starts with the next | #10: when the venue worker had the answer (an order update, trade, or transaction outcome). #11: an order update's `transaction_time` or a trade's `timestamp`; none for a refused transaction |
| ATLAS | The signed transaction's write to `/seq/ws`; a write resent in recovery keeps its first timing | #10: when the venue worker had the answer (a write's reply or a `stream.orders` report). #11: a fill report's `timestamp`; none for a write's reply, which carries no time |
| Extended | `POST /api/v1/user/order`, `DELETE /api/v1/user/order`, or `massCancel` start, once signed, and the HTTP response; a replace (`cancelId`) is timed under its new order | #10: when the `extended-oe` worker had the answer (REST reply or account WebSocket `ORDER` / `TRADE`). #11: an `ORDER` update's `updatedTime` or a `TRADE`'s `createdTime`; none for a REST refusal or local check |
| Polymarket | `POST /order`, `DELETE /order`, or `DELETE /cancel-market-orders` start, once EIP-712 signed, and the HTTP response | #10: when the `polymarket-oe` worker had the answer (REST reply or User WebSocket `order` / `trade`). #11: `trade.match_time_micro` (falling back to `matchtime` / `timestamp`) or `order.timestamp`; none for REST replies or local checks |
| Kraken | The `add_order` or `cancel_order` frame's write to the websocket | #10: when the venue worker had the answer (a reply, `executions` update, or REST recovery result). #11: `time_in` on WS replies, `timestamp` on `executions` updates, and `time` / `closetm` on REST recovery (`TradesHistory` / `QueryOrders`); none for local refusals |
| OKX | The batch's write to the private websocket (`batch-orders`, `batch-amend-orders`, `batch-cancel-orders`); a replace is timed under its new order | #10: when the `okx-oe` worker had the answer (a reply or `orders` channel push). #11: the reply's `ts` / `outTime`, a fill's `fillTime`, or an `orders` push's `cTime` / `uTime`; none for local refusals |
| Binance | The signed request's write to the WebSocket API (`order.place`, `order.cancel`, `order.cancelReplace`, `order.modify`, Spot `openOrders.cancelAll`), or the REST `DELETE /fapi/v1/allOpenOrders` call on USD-M cancel-all; a replace is timed under its new order | #10: when the venue worker had the answer (WS API reply, Spot `executionReport`, or USD-M `ORDER_TRADE_UPDATE`). #11: `transactTime`, `updateTime`, or `T` / `E` from Binance; none for a local or error refusal |
| Bybit | The frame's write to the Trade WS (or the REST `cancel-all` request on shutdown) | #10: when the venue worker had the answer (a Trade WS reply or Private WS `order` / `execution` message). #11: an `order` update's `updatedTime` (or `createdTime`), an `execution`'s `execTime`, or a Trade WS reply's `header.Timenow` |
| Coinbase | `POST /api/v3/brokerage/orders` or `batch_cancel` start, after JWT signing, and the HTTP response | #10: when the venue worker had the answer (REST reply or `user` WebSocket order update). #11: the `user` WebSocket message `timestamp`, or `last_fill_time` when recovery settles a filled order over REST; none for a REST submit/cancel reply or an unfilled recovery settlement |
| Travix | `POST /api/v1/order` or `DELETE /api/v1/order/{id}` start and HTTP response | #10: when the `travix-oe` worker had the answer (REST reply, `v1_orders` update, or `GET /api/v1/order/trades` reconciliation). #11: trade `created_at` or `v1_orders` `updated_at`; none for local refusals or REST error replies |

On a websocket venue #8 is when the write returned, not the venue's answer:
the answer is #10. A request nothing was sent for, such as one refused
locally, has no #7 or #8.

**#10 to #12** is the wait for the strategy to take the answer. Venue threads
wake the live loop as they queue an answer (see
[Live Data Path](../architecture/prod-strategy-architecture.md#live-data-path)), so it is the time
to hand it over plus any strategy work already running, not a wait for the
next market data message.

**Differences across hosts:** each time is the wall clock of the host that
took it. A difference between a recorder's time (#2, #3) and the strategy's
(#4 onward) holds only when both run on one host or their clocks are closely
synchronized.

**Aggregates:** the live status line also reports, per window, the time each
envelope takes, the stretches between NATS reads, and delivery from publish
to read; see
[Envelope Timing](../architecture/prod-strategy-architecture.md#envelope-timing).
