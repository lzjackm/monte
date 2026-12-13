use super::*;
use crate::test_env::{
    replay_recent, scripted_socket, segment_definition, segment_files, segment_rows, serve_json,
};
use std::path::Path;

/// An HTTP API serving a trimmed mainnet `atlas.getSymbols`.
async fn fake_symbols() -> String {
    serve_json(|target, body| {
        if target != "/market/rpc" || body["method"] != "atlas.getSymbols" {
            return (404, json!({"message": "NotFound"}));
        }
        let row = |symbol: &str, id: u64, base: &str, kind: &str, multiplier: &str| {
            json!({"symbol": symbol, "marketId": id, "baseAsset": base, "quoteAsset": "USDT",
                   "kind": kind, "tickSize": "1", "lotSize": "0.00001",
                   "minOrderSize": "0.00001", "maxOrderSize": "100", "minOrderNotional": "10",
                   "maxOrderNotional": "500000", "multiplier": multiplier,
                   "aggressiveCollarBps": 125})
        };
        (
            200,
            json!({"jsonrpc": "2.0", "id": body["id"], "result": [
                row("BTCUSDT-PERP", 4294967297, "BTC", "perp", "1"),
                row("ZRO/USDT", 1, "ZRO", "spot", "1"),
                row("ODDUSDT-PERP", 4294967299, "ODD", "perp", "10"),
            ]}),
        )
    })
    .await
}

fn with_recorder_env(
    runtime: &tokio::runtime::Runtime,
    name: &str,
    market_ids: &[u64],
    vars: &[(&str, Option<&str>)],
    body: impl FnOnce(&Path),
) {
    let api_url = runtime.block_on(fake_symbols());
    let entries: Vec<JsonValue> = market_ids
        .iter()
        .map(|id| json!({"market_id": id}))
        .collect();
    let mut all_vars = vec![
        ("ATLAS_API_URL", Some(api_url.as_str())),
        ("ATLAS_WS_URL", None),
    ];
    all_vars.extend_from_slice(vars);
    crate::test_env::with_recorder_env(name, &entries, &all_vars, body);
}

fn frame(stream: &str, subscription: &str, seq: u64, snapshot: bool, data: JsonValue) -> JsonValue {
    json!({"jsonrpc": "2.0", "method": format!("stream.{stream}"),
           "params": {"subscriptionId": subscription, "seq": seq.to_string(),
                      "snapshot": snapshot, "data": data}})
}

/// The host lists the market ID; the recorder names the market by the
/// checked-in rule and writes the definition into the segment. The book's
/// snapshot and a delta are recorded; a delta whose `prevUpdateId` is past
/// the book's is dropped (the recorder resubscribes); the trades snapshot is
/// history and skipped; a new trade is recorded. Replay reads them back.
#[test]
fn a_recording_carries_the_definition_and_drops_a_gapped_delta() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let book = |update: &str, prev: Option<&str>, bids: JsonValue, asks: JsonValue| {
        let mut data = json!({"marketId": 4294967297u64, "symbol": "BTCUSDT-PERP",
                              "updateId": update, "bids": bids, "asks": asks, "timestamp": now});
        if let Some(prev) = prev {
            data["prevUpdateId"] = json!(prev);
        }
        data
    };
    let trade = |id: &str| {
        json!({"marketId": 4294967297u64, "symbol": "BTCUSDT-PERP", "price": "70280",
               "size": "0.1", "side": "buy", "timestamp": now, "tradeId": id})
    };
    let messages = vec![
        json!({"jsonrpc": "2.0", "id": 1, "result": {"subscriptionId": "b1", "snapshotSupported": true}}),
        json!({"jsonrpc": "2.0", "id": 2, "result": {"subscriptionId": "t1", "snapshotSupported": true}}),
        frame(
            "order_book",
            "b1",
            1,
            true,
            book(
                "100",
                None,
                json!([["70200", "0.3"]]),
                json!([["70300", "1.2"]]),
            ),
        ),
        frame(
            "order_book",
            "b1",
            2,
            false,
            book(
                "105",
                Some("100"),
                json!([]),
                json!([["70300", "0"], ["70400", "1.2"]]),
            ),
        ),
        // Older than the book: skipped, not a gap.
        frame(
            "order_book",
            "b1",
            3,
            false,
            book("104", Some("99"), json!([]), json!([])),
        ),
        // Names a message the recorder never saw: a gap.
        frame(
            "order_book",
            "b1",
            4,
            false,
            book("120", Some("110"), json!([["70250", "1"]]), json!([])),
        ),
        frame(
            "trades",
            "t1",
            1,
            true,
            json!([trade("core:1:1"), trade("core:1:0")]),
        ),
        frame("trades", "t1", 2, false, json!([trade("core:1:2")])),
    ];
    let socket = runtime.block_on(scripted_socket(2, messages));
    with_recorder_env(
        &runtime,
        "atlas_definition",
        &[4294967297],
        &[("ATLAS_WS_URL", Some(socket.url.as_str()))],
        |root| {
            let error = runtime
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(20), run_from_env()).await
                })
                .expect("the recorder ends")
                .expect_err("the venue closed");
            assert!(error.to_string().contains("closed"), "{error:#}");
            let files = segment_files(&root.join("market_data/atlas/perp/events/BTCUSDTP"));
            assert_eq!(files.len(), 1, "{files:?}");
            let definition: MarketDefinition = segment_definition(&files[0]);
            assert_eq!(definition.instrument, "ATLAS.BTCUSDTP");
            assert_eq!(definition.market_id, 4294967297);
            assert_eq!(
                segment_rows(&files[0]),
                3,
                "the snapshot, one delta, one trade"
            );

            let packets = replay_recent(&root.join("market_data"), "ATLAS.BTCUSDTP").unwrap();
            let updates: usize = packets.iter().map(|packet| packet.updates().len()).sum();
            // The snapshot, the delta (both its levels), and the trade.
            assert_eq!(updates, 3, "{packets:?}");
        },
    );
}

#[test]
fn markets_the_venue_does_not_list_or_size_in_base_are_refused() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    with_recorder_env(
        &runtime,
        "atlas_unlisted",
        &[4294967297, 4294967999],
        &[],
        |_| {
            let error = runtime.block_on(Config::from_env()).err().expect("refused");
            assert!(
                format!("{error:#}").contains("ATLAS lists no market 4294967999"),
                "{error:#}"
            );
        },
    );
    with_recorder_env(&runtime, "atlas_units", &[4294967299], &[], |_| {
        let error = runtime.block_on(Config::from_env()).err().expect("refused");
        assert!(format!("{error:#}").contains("not base units"), "{error:#}");
    });
    with_recorder_env(&runtime, "atlas_twice", &[1, 1], &[], |_| {
        let error = runtime.block_on(Config::from_env()).err().expect("refused");
        assert!(format!("{error:#}").contains("listed twice"), "{error:#}");
    });
}

/// A delta without `prevUpdateId` drops the subscription immediately (so a
/// same-batch follow-up delta is ignored and a matching `stream.closed` does
/// not fail the recorder).
#[test]
fn missing_prev_update_id_resubscribes_and_ignores_matching_stream_closed() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let messages = vec![
        json!({"jsonrpc": "2.0", "id": 1, "result": {"subscriptionId": "b1", "snapshotSupported": true}}),
        json!({"jsonrpc": "2.0", "id": 2, "result": {"subscriptionId": "t1", "snapshotSupported": true}}),
        frame(
            "order_book",
            "b1",
            1,
            true,
            json!({"marketId": 4294967297u64, "symbol": "BTCUSDT-PERP", "updateId": "100",
                   "bids": [["70200", "0.3"]], "asks": [["70300", "1.2"]], "timestamp": now}),
        ),
        // Delta missing prevUpdateId -> drops b1 immediately.
        frame(
            "order_book",
            "b1",
            2,
            false,
            json!({"marketId": 4294967297u64, "symbol": "BTCUSDT-PERP", "updateId": "105",
                   "bids": [["70250", "1"]], "asks": [], "timestamp": now}),
        ),
        // Same-batch follow-up delta on b1 must be ignored (not archived).
        frame(
            "order_book",
            "b1",
            3,
            false,
            json!({"marketId": 4294967297u64, "symbol": "BTCUSDT-PERP", "updateId": "106",
                   "prevUpdateId": "100", "bids": [["70260", "1"]], "asks": [], "timestamp": now}),
        ),
        // Matching stream.closed for intentionally dropped b1 must be ignored.
        json!({"jsonrpc": "2.0", "method": "stream.closed", "params": {"subscriptionId": "b1"}}),
    ];
    let socket = runtime.block_on(scripted_socket(2, messages));
    with_recorder_env(
        &runtime,
        "atlas_missing_prev",
        &[4294967297],
        &[("ATLAS_WS_URL", Some(socket.url.as_str()))],
        |root| {
            let error = runtime
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(20), run_from_env()).await
                })
                .expect("the recorder ends")
                .expect_err("the venue closed");
            // Should end from websocket EOF, NOT from stream.closed on b1.
            assert!(
                !error.to_string().contains("ATLAS closed a subscription"),
                "{error:#}"
            );
            let files = segment_files(&root.join("market_data/atlas/perp/events/BTCUSDTP"));
            assert_eq!(files.len(), 1, "{files:?}");
            // Only the initial snapshot was archived; both post-gap deltas were dropped.
            assert_eq!(segment_rows(&files[0]), 1);
        },
    );
}
