use super::*;
use std::collections::BTreeSet;

const VALID_STRATEGY: &str = r#"
    {
      "actors": [
        {
          "id": "Quoter:q1",
          "type": "Quoter",
          "valuation": "LinearCombination:fair",
          "instrument": "KURU2.MONUSDC",
          "quantity": 1000,
          "iterations_widen": 50,
          "iterations_max": 100,
          "prop_skew_entry_widen": 0,
          "baseline_edge_bps": 2,
          "prop_skew_entry": 0.5,
          "prop_skew_exit": 0.25,
          "prop_maintain": 0.3
        },
        {
          "id": "Aggressor:a1",
          "type": "Aggressor",
          "valuation": "LinearCombination:fair",
          "instrument": "KURU2.MONUSDC",
          "quantity": 1000,
          "iterations_max": 100,
          "baseline_edge_bps": 1,
          "prop_skew_entry": 0.3,
          "prop_skew_exit": 0.15
        }
      ],
      "signals": [
        {
          "id": "PriceForSize:coinbase",
          "type": "PriceForSize",
          "instrument": "COINBASE.MONUSD",
          "target_qty": 10000
        },
        {
          "id": "Midpoint:okx",
          "type": "Midpoint",
          "instrument": "OKX.MONUSDT"
        },
        {
          "id": "LinearCombination:fair",
          "type": "LinearCombination",
          "weights": [0.8, 0.2],
          "signals": ["PriceForSize:coinbase", "Midpoint:okx"]
        }
      ],
      "feeds": [
        {
          "instrument": "COINBASE.MONUSD"
        },
        {
          "instrument": "KURU2.MONUSDC"
        },
        {
          "instrument": "OKX.MONUSDT"
        }
      ],
      "pnl_monitor_params": {
        "drawdown_reduce": 500,
        "drawdown_shutdown": 1500
      },
      "max_short_position": 500000
    }
    "#;

#[test]
fn parses_valid_strategy_json() {
    let config = StrategyConfig::from_json(VALID_STRATEGY).unwrap();

    assert_eq!(config.actors.len(), 2);
    assert_eq!(config.signals.len(), 3);
    assert_eq!(config.pnl_mark_signal, None);
    assert_eq!(config.feeds.len(), 3);
    assert_eq!(
        config.signals[2].dependencies(),
        BTreeSet::from([
            SignalId::from("Midpoint:okx"),
            SignalId::from("PriceForSize:coinbase")
        ])
    );
}

/// Strategy configs each guard rejects: a label (the test the row replaced),
/// the config, and the error it must report.
#[test]
fn rejects_invalid_strategy_configs() {
    use Rejected::{Json, Validation};
    let before_pnl_monitor = |field: &str| {
        VALID_STRATEGY.replace(
            "      \"pnl_monitor_params\": {",
            &format!("      {field},\n      \"pnl_monitor_params\": {{"),
        )
    };
    let quoter_with = |fields: &str| {
        VALID_STRATEGY.replace(
            "\"prop_maintain\": 0.3",
            &format!("\"prop_maintain\": 0.3, {fields}"),
        )
    };
    let mut failures = Vec::new();
    for (case, json, expected) in [
        (
            "rejects_a_negative_max_book_depth_bps",
            before_pnl_monitor(
                r#""feed_settings": {"COINBASE.MONUSD": {"max_book_depth_bps": -1}}"#,
            ),
            Validation(
                "feed_settings.COINBASE.MONUSD.max_book_depth_bps: must be a non-negative number",
            ),
        ),
        (
            "rejects_a_feed_setting_for_an_instrument_with_no_feed",
            before_pnl_monitor(r#""feed_settings": {"BINANCE.NOPE": {"max_book_depth_bps": 200}}"#),
            Validation("feed_settings.BINANCE.NOPE: names an instrument with no feed"),
        ),
        (
            "rejects_actor_global_position_params_without_projector",
            VALID_STRATEGY.replace(
                "\"prop_maintain\": 0.3",
                r#""prop_maintain": 0.3,
          "global_iterations_widen": 0.5,
          "global_iterations_max": 1,
          "prop_skew_global_entry_widen": 0,
          "prop_skew_global_entry": 1,
          "prop_skew_global_exit": 1,
          "global_position_projector_output_index": 0"#,
            ),
            Validation("global position params require global_position_projector"),
        ),
        (
            "rejects_linear_projector_with_mismatched_weights",
            VALID_STRATEGY.replacen(
                "      \"signals\": [",
                r#"      "global_position_projectors": [
        {
          "id": "LinearProjector:bad",
          "type": "LinearProjector",
          "instruments": ["KURU2.MONUSDC", "EXCH.BIGMONUSD"],
          "weights": [1]
        }
      ],
      "signals": ["#,
                1,
            ),
            Validation("instruments and weights must have the same length"),
        ),
        (
            "rejects_unknown_strategy_pnl_mark_signal",
            before_pnl_monitor(r#""pnl_mark_signal": "Midpoint:missing""#),
            Validation("unknown PnL mark signal Midpoint:missing"),
        ),
        (
            "rejects_duplicate_signal_ids",
            VALID_STRATEGY.replace("Midpoint:okx", "PriceForSize:coinbase"),
            Validation("duplicate signal id PriceForSize:coinbase"),
        ),
        (
            "rejects_unknown_signal_dependency",
            VALID_STRATEGY.replace(
                "\"signals\": [\"PriceForSize:coinbase\", \"Midpoint:okx\"]",
                "\"signals\": [\"PriceForSize:coinbase\", \"Midpoint:missing\"]",
            ),
            Validation("unknown signal dependency Midpoint:missing"),
        ),
        (
            "rejects_actor_with_unknown_valuation_signal",
            VALID_STRATEGY.replace(
                "\"valuation\": \"LinearCombination:fair\"",
                "\"valuation\": \"LinearCombination:missing\"",
            ),
            Validation("unknown valuation signal LinearCombination:missing"),
        ),
        (
            "rejects_quoter_side_valuation_with_unknown_signal",
            VALID_STRATEGY.replacen(
                "\"valuation\": \"LinearCombination:fair\",",
                "\"valuation\": \"LinearCombination:fair\", \"ask_valuation\": \"Midpoint:missing\",",
                1,
            ),
            Validation("unknown valuation signal Midpoint:missing"),
        ),
        (
            "rejects_side_valuations_on_an_aggressor",
            VALID_STRATEGY.replace(
                "\"type\": \"Aggressor\",",
                "\"type\": \"Aggressor\", \"bid_valuation\": \"Midpoint:okx\",",
            ),
            Validation("only a Quoter takes bid_valuation"),
        ),
        (
            "rejects_invalid_drawdown_ordering",
            VALID_STRATEGY.replace("\"drawdown_reduce\": 500", "\"drawdown_reduce\": 2000"),
            Validation("drawdown_reduce must be less than or equal to drawdown_shutdown"),
        ),
        (
            "rejects_negative_pnl_mark_resume_delay_seconds",
            VALID_STRATEGY.replace(
                "\"drawdown_shutdown\": 1500",
                "\"drawdown_shutdown\": 1500,\n        \"pnl_mark_resume_delay_seconds\": -1",
            ),
            Validation("pnl_monitor_params.pnl_mark_resume_delay_seconds: must be non-negative"),
        ),
        (
            "a_removed_starting_position_other_than_zero_is_rejected (starting_position)",
            strategy_with(r#""starting_position": -500"#),
            Validation("starting_position: was removed from the strategy config"),
        ),
        (
            "a_removed_starting_position_other_than_zero_is_rejected (starting_positions)",
            strategy_with(r#""starting_positions": {"KURU2.MONUSDC": 0, "OKX.MONUSDT": 2}"#),
            Validation("starting_positions.OKX.MONUSDT: was removed from the strategy config"),
        ),
        (
            "rejects_negative_max_short_position",
            VALID_STRATEGY.replace(
                "\"max_short_position\": 500000",
                "\"max_short_position\": -1",
            ),
            Validation("max_short_position: must be non-negative"),
        ),
        (
            "rejects_quoter_without_prop_maintain",
            VALID_STRATEGY.replace("\"prop_maintain\": 0.3", "\"post_only\": true"),
            Json("actors[0] (Quoter:q1): missing field `prop_maintain`"),
        ),
        (
            "rejects_negative_quoter_prop_improve",
            quoter_with("\"prop_improve\": -0.1"),
            Validation("Quoter:q1.prop_improve: must be non-negative"),
        ),
        (
            "rejects_invalid_quoter_price_change_mode",
            quoter_with("\"price_change_mode\": \"cancelish\""),
            Json(
                "actors[0] (Quoter:q1): unknown variant `cancelish`, expected one of `cancel_then_submit`, `cancel_and_submit`, `submit-then-cancel`, `submit_then_cancel`, `modify`",
            ),
        ),
        (
            "rejects_quoter_levels_without_level_spacing",
            quoter_with("\"num_levels\": 3"),
            Validation("Quoter:q1.level_spacing: is required when num_levels is greater than 1"),
        ),
        (
            "rejects_quoter_levels_with_modify",
            quoter_with(
                "\"num_levels\": 3, \"level_spacing\": 0.02, \"price_change_mode\": \"modify\"",
            ),
            Validation(
                "Quoter:q1.price_change_mode: modify is not supported when num_levels is greater than 1",
            ),
        ),
        (
            "rejects_invalid_quoter_num_levels",
            quoter_with("\"num_levels\": 0"),
            Validation("Quoter:q1.num_levels: must be a positive integer"),
        ),
    ] {
        if json == VALID_STRATEGY {
            failures.push(format!("{case}: the edit matched nothing"));
            continue;
        }
        failures.extend(check_rejected(case, StrategyConfig::from_json(&json), expected));
    }
    assert_no_failed_rows(&failures);
}

#[test]
fn parses_feed_settings_with_zero_for_every_level() {
    let json = VALID_STRATEGY.replace(
        "      \"pnl_monitor_params\": {",
        "      \"feed_settings\": {\"COINBASE.MONUSD\": {\"max_book_depth_bps\": 0}},\n      \"pnl_monitor_params\": {",
    );

    let config = StrategyConfig::from_json(&json).expect("valid");

    assert_eq!(
        config.feed_settings[&InstrumentId::from("COINBASE.MONUSD")].max_book_depth_bps,
        Some(0.0)
    );
}

/// Strategy files written before the glossary rename use `pnl_valuation` and
/// `pnl_valuation_resume_delay_seconds`. They read the same as the new names
/// until they are regenerated.
#[test]
fn reads_strategy_files_written_with_the_old_pnl_mark_names() {
    let with = |signal_key: &str, delay_key: &str| {
        VALID_STRATEGY.replace(
            "      \"pnl_monitor_params\": {",
            &format!(
                "      \"{signal_key}\": \"Midpoint:okx\",\n      \"pnl_monitor_params\": {{\n        \"{delay_key}\": 7,"
            ),
        )
    };
    let old =
        StrategyConfig::from_json(&with("pnl_valuation", "pnl_valuation_resume_delay_seconds"))
            .unwrap();
    let new = StrategyConfig::from_json(&with("pnl_mark_signal", "pnl_mark_resume_delay_seconds"))
        .unwrap();

    assert_eq!(old, new);
    assert_eq!(
        old.pnl_mark_signal,
        Some(PnlMarkSignalConfig::single("Midpoint:okx"))
    );
    assert_eq!(
        old.pnl_monitor_params.pnl_mark_resume_delay_seconds,
        Some(7.0)
    );
}

/// An old and a new name for the same setting cannot both be given: one
/// would silently win.
#[test]
fn rejects_an_old_and_a_new_name_for_the_same_setting() {
    let both = VALID_STRATEGY.replace(
        "      \"pnl_monitor_params\": {",
        "      \"pnl_mark_signal\": \"Midpoint:okx\",\n      \"pnl_valuation\": \"PriceForSize:coinbase\",\n      \"pnl_monitor_params\": {",
    );

    assert!(StrategyConfig::from_json(&both).is_err());
}

#[test]
fn parses_global_position_projectors() {
    let json = VALID_STRATEGY
        .replacen(
            "      \"signals\": [",
            r#"      "global_position_projectors": [
        {
          "id": "LinearProjector:mon_bigmon",
          "type": "LinearProjector",
          "instruments": ["KURU2.MONUSDC", "EXCH.BIGMONUSD"],
          "weights": [1, 100]
        }
      ],
      "signals": ["#,
            1,
        )
        .replace(
            "\"prop_maintain\": 0.3",
            r#""prop_maintain": 0.3,
          "global_iterations_widen": 0.5,
          "global_iterations_max": 1,
          "prop_skew_global_entry_widen": 0,
          "prop_skew_global_entry": 1,
          "prop_skew_global_exit": 1,
          "global_position_projector": "LinearProjector:mon_bigmon",
          "global_position_projector_output_index": 0"#,
        );

    let config = StrategyConfig::from_json(&json).unwrap();

    assert_eq!(config.global_position_projectors.len(), 1);
    assert_eq!(
        config.global_position_projectors[0].id.as_deref(),
        Some("LinearProjector:mon_bigmon")
    );
    assert_eq!(
        config.actors[0].fields().global_position_projector,
        Some("LinearProjector:mon_bigmon")
    );
}

#[test]
fn parses_valid_strategy_run_json() {
    let json = format!(
        r#"{{
              "strategy": {VALID_STRATEGY},
              "init_ts": "2026-06-03T09:00:00 GMT",
              "start_ts": "2026-06-03T09:49:48 GMT",
              "end_ts": "2026-06-03T09:49:58 GMT"
            }}"#
    );

    let config = StrategyRunConfig::from_json(&json).unwrap();

    assert_eq!(
        config.init_ts.as_ref().and_then(Value::as_str),
        Some("2026-06-03T09:00:00 GMT")
    );
    assert_eq!(config.start_ts.as_str(), Some("2026-06-03T09:49:48 GMT"));
    assert_eq!(config.end_ts.as_str(), Some("2026-06-03T09:49:58 GMT"));
    assert_eq!(config.strategy.actors.len(), 2);
    assert_eq!(config.strategy.signals.len(), 3);
    assert_eq!(config.strategy.feeds.len(), 3);
}

/// Live on-chain feeds follow finalized blocks unless a runtime opts in to
/// proposed ones; a misspelling must not quietly fall back.
#[test]
fn onchain_blocks_default_to_finalized_and_accept_proposed() {
    let config = RuntimeConfig::from_json(&valid_runtime_json()).unwrap();
    assert_eq!(config.onchain_blocks, OnchainBlocks::Finalized);
    assert_eq!(config.onchain_blocks.channel(), "default");

    let mut json: Value = serde_json::from_str(&valid_runtime_json()).unwrap();
    json["onchain_blocks"] = Value::from("proposed");
    let config = RuntimeConfig::from_json(&json.to_string()).unwrap();
    assert_eq!(config.onchain_blocks, OnchainBlocks::Proposed);
    assert_eq!(config.onchain_blocks.channel(), "proposed");

    json["onchain_blocks"] = Value::from("propsed");
    assert!(RuntimeConfig::from_json(&json.to_string()).is_err());
}

#[test]
fn parses_valid_runtime_json() {
    let config = RuntimeConfig::from_json(&valid_runtime_json()).unwrap();

    assert_eq!(config.strategy_id, Some(StrategyId::from("Strategy:test")));
    assert_eq!(
        config.strategy.pnl_mark_signal,
        Some(PnlMarkSignalConfig::single("LinearCombination:fair"))
    );
    assert_eq!(config.venues[0].venue_type(), "Kuru2");
    let venue = config.venues[0].as_kuru2().unwrap();
    assert_eq!(venue.instrument, Some(InstrumentId::from("KURU2.MONUSDC")));
    assert_eq!(venue.tick_size, Some(0.01));
    assert_eq!(venue.market_address.as_deref(), Some("0xmarket"));
    assert_eq!(
        venue.params.get("order_entry"),
        Some(&Value::from("direct"))
    );
    assert_eq!(config.post_trade.unwrap().async_queue_capacity, Some(4096));
}

#[test]
fn rejects_post_trade_output_paths() {
    for key in ["jsonl_path", "actions_csv_path", "responses_csv_path"] {
        let json = valid_runtime_json().replace(
            "\"async_queue_capacity\": 4096",
            &format!("\"async_queue_capacity\": 4096, \"{key}\": \"logs/out\""),
        );
        let error = RuntimeConfig::from_json(&json).unwrap_err().to_string();
        assert!(
            error.contains(&format!("post_trade.{key}")) && error.contains("--output-dir"),
            "{key}: {error}"
        );
    }
}

#[test]
fn max_feed_silence_seconds_names_a_feed_and_a_positive_limit() {
    let with = |overrides: &str| {
        valid_runtime_json().replace(
            "\n  \"post_trade\": {",
            &format!("\n  \"max_feed_silence_seconds\": {overrides},\n  \"post_trade\": {{"),
        )
    };
    let config = RuntimeConfig::from_json(&with(r#"{"COINBASE.MONUSD": 45}"#)).unwrap();
    assert_eq!(
        config.max_feed_silence_seconds[&InstrumentId::from("COINBASE.MONUSD")],
        45.0
    );
    assert!(
        RuntimeConfig::from_json(&valid_runtime_json())
            .unwrap()
            .max_feed_silence_seconds
            .is_empty()
    );
    assert_validation_message_contains(
        RuntimeConfig::from_json(&with(r#"{"BINANCE.NOPE": 45}"#)),
        "max_feed_silence_seconds.BINANCE.NOPE: names an instrument with no feed",
    );
    assert_validation_message_contains(
        RuntimeConfig::from_json(&with(r#"{"COINBASE.MONUSD": 0}"#)),
        "max_feed_silence_seconds.COINBASE.MONUSD: must be a positive number of seconds",
    );
    // A huge limit, as if to turn the check off, would overflow the live
    // loop's wake-up deadline.
    assert_validation_message_contains(
        RuntimeConfig::from_json(&with(r#"{"COINBASE.MONUSD": 1e12}"#)),
        "max_feed_silence_seconds.COINBASE.MONUSD: must be a positive number of seconds, at most 86400",
    );
}

#[test]
fn parses_kuru_order_limits() {
    let json = valid_runtime_json().replace(
        r#"  "venue": {
    "type": "Kuru2",
    "instrument": "KURU2.MONUSDC",
    "tick_size": 0.01,
    "market_address": "0xmarket",
    "order_entry": "direct"
  },"#,
        r#"  "venue": {
    "type": "Kuru2",
    "instrument": "KURU2.MONUSDC",
    "tick_size": 0.01,
    "market_address": "0xmarket",
    "order_entry": "direct",
    "max_order_quantity": 0.05,
    "max_order_quote_notional": 250
  },"#,
    );

    let config = RuntimeConfig::from_json(&json).unwrap();
    let venue = config.venues[0].as_kuru2().unwrap();

    assert_eq!(
        venue
            .params
            .get("max_order_quantity")
            .and_then(Value::as_f64),
        Some(0.05)
    );
    assert_eq!(
        venue
            .params
            .get("max_order_quote_notional")
            .and_then(Value::as_f64),
        Some(250.0)
    );
}

/// Runtime configs each venue or runtime guard rejects: a label (the test the
/// row replaced), the config, and the error it must report.
#[test]
fn rejects_invalid_runtime_and_venue_configs() {
    use Rejected::{Json, Validation};
    let crystal = crystal_runtime_json(CRYSTAL_VENUE);
    assert_eq!(crystal.matches("\"post_only\": true").count(), 1);
    let mut failures = Vec::new();
    for (case, json, expected) in [
        (
            "rejects_non_positive_kuru_order_limit",
            valid_runtime_json().replace(
                DEFAULT_VENUE,
                &DEFAULT_VENUE.replace("\"direct\"", "\"direct\",\n    \"max_order_quantity\": 0"),
            ),
            Validation("venue.max_order_quantity: must be positive"),
        ),
        (
            "rejects_runtime_without_strategy_id",
            valid_runtime_json().replace("  \"strategy_id\": \"Strategy:test\",\n", ""),
            Validation("strategy_id"),
        ),
        (
            "rejects_runtime_without_venue_tick_size",
            valid_runtime_json().replace("    \"tick_size\": 0.01,\n", ""),
            Validation("venue.tick_size: missing numeric field"),
        ),
        (
            "rejects_unknown_venue_type",
            valid_runtime_json().replace("\"type\": \"Kuru2\"", "\"type\": \"OtherVenue\""),
            Json("OtherVenue"),
        ),
        (
            "rejects_runtime_actor_instrument_that_does_not_match_single_venue",
            valid_runtime_json_with_strategy(&VALID_STRATEGY.replacen(
                "\"instrument\": \"KURU2.MONUSDC\",\n          \"quantity\": 1000",
                "\"instrument\": \"KURU2.OTHER\",\n          \"quantity\": 1000",
                1,
            )),
            Validation(
                "actor instrument KURU2.OTHER does not match venue instrument KURU2.MONUSDC",
            ),
        ),
        // Settlement mode has no safe default, so it must be set.
        (
            "crystal_venue_requires_settlement",
            crystal_runtime_json(&CRYSTAL_VENUE.replace("    \"deposited_balances\": true,\n", "")),
            Validation("venue.deposited_balances: required"),
        ),
        (
            "crystal_venue_rejects_foreign_instruments",
            crystal_runtime_json(&CRYSTAL_VENUE.replace("CRYSTAL.MONUSDC", "OTHER.MONUSDC")),
            Validation("venue.instrument: Crystal instruments start with CRYSTAL."),
        ),
        (
            "crystal_quoters_must_be_post_only",
            crystal.replace("\"post_only\": true", "\"post_only\": false"),
            Validation("actors[0].post_only: CRYSTAL only accepts post-only resting orders"),
        ),
        // A misspelt safety parameter must fail loudly, not fall back to a
        // default.
        (
            "crystal_venue_rejects_unknown_fields",
            crystal_runtime_json(&format!("{CRYSTAL_VENUE},\n    \"max_order_qty\": 1")),
            Json("unknown field `max_order_qty`"),
        ),
        // Leverage sets the collateral each order locks, and the exchange
        // reads zero as its maximum, so it has no safe default.
        (
            "perpl_venue_requires_leverage",
            perpl_runtime_json(&PERPL_VENUE.replace("    \"leverage\": 5,\n", "")),
            Validation("venue.leverage: missing numeric field"),
        ),
        (
            "perpl_venue_rejects_foreign_instruments",
            perpl_runtime_json(&PERPL_VENUE.replace("PERPL.MONAUSDP", "HYPERLIQUID.MONUSDC")),
            Validation("venue.instrument: Perpl instruments start with PERPL."),
        ),
        (
            "perpl_quoters_must_be_post_only",
            perpl_runtime_json(PERPL_VENUE).replace("\"post_only\": true", "\"post_only\": false"),
            Validation("actors[0].post_only: PERPL only accepts post-only resting orders"),
        ),
        (
            "perpl_venue_rejects_unknown_fields",
            perpl_runtime_json(&format!("{PERPL_VENUE},\n    \"native_id\": 10")),
            Json("unknown field `native_id`"),
        ),
        (
            "hellotrade_venue_requires_its_native_id_and_instruments (native_id)",
            hellotrade_runtime_json(&HELLOTRADE_VENUE.replace("    \"native_id\": \"BTC\",\n", "")),
            Validation("venue.native_id: missing string field"),
        ),
        (
            "hellotrade_venue_requires_its_native_id_and_instruments (instrument)",
            hellotrade_runtime_json(
                &HELLOTRADE_VENUE.replace("HELLOTRADE.BTCUSDCP", "OTHER.BTCUSDCP"),
            ),
            Validation("venue.instrument: HelloTrade instruments start with HELLOTRADE."),
        ),
        (
            "hellotrade_venue_rejects_unknown_fields_and_networks (field)",
            hellotrade_runtime_json(&format!("{HELLOTRADE_VENUE},\n    \"symbol\": \"BTC\"")),
            Json("unknown field `symbol`"),
        ),
        (
            "hellotrade_venue_rejects_unknown_fields_and_networks (network)",
            hellotrade_runtime_json(&format!("{HELLOTRADE_VENUE},\n    \"network\": \"devnet\"")),
            Json("unknown variant `devnet`"),
        ),
        (
            "kuru2_venue_rejects_foreign_instruments_bad_accounts_and_unknown_fields (instrument)",
            kuru2_runtime_json(&KURU2_VENUE.replace("KURU2.MONUSDC", "OTHER.MONUSDC")),
            Validation("venue.instrument: Kuru2 instruments start with KURU2."),
        ),
        (
            "kuru2_venue_rejects_foreign_instruments_bad_accounts_and_unknown_fields (account)",
            kuru2_runtime_json(
                &KURU2_VENUE.replace("\"account_id\": 42", "\"account_id\": 1099511627776"),
            ),
            Validation("venue.account_id: must be a positive integer below 2^40"),
        ),
        (
            "kuru2_venue_rejects_foreign_instruments_bad_accounts_and_unknown_fields (feeds)",
            kuru2_runtime_json(KURU2_VENUE).replace(
                "{\n          \"instrument\": \"KURU2.MONUSDC\"\n        },",
                "",
            ),
            Validation("strategy.feeds: must include the Kuru2 venue instrument KURU2.MONUSDC"),
        ),
        (
            "kuru2_venue_rejects_foreign_instruments_bad_accounts_and_unknown_fields (field)",
            kuru2_runtime_json(&format!("{KURU2_VENUE},\n    \"max_order_qty\": 1")),
            Validation("venue.max_order_qty: unknown Kuru2 field"),
        ),
    ] {
        failures.extend(check_rejected(
            case,
            RuntimeConfig::from_json(&json),
            expected,
        ));
    }
    assert_no_failed_rows(&failures);
}

#[test]
fn rejects_signal_dependency_cycles() {
    let json = r#"
        {
          "actors": [
            {
              "id": "Quoter:q1",
              "type": "Quoter",
              "valuation": "LinearCombination:a",
              "instrument": "KURU2.MONUSDC",
              "quantity": 1000,
              "iterations_widen": 50,
              "iterations_max": 100,
              "prop_skew_entry_widen": 0,
              "baseline_edge_bps": 2,
              "prop_skew_entry": 0.5,
              "prop_skew_exit": 0.25,
              "prop_maintain": 0.3
            }
          ],
          "signals": [
            {
              "id": "LinearCombination:a",
              "type": "LinearCombination",
              "signals": ["LinearCombination:b"]
            },
            {
              "id": "LinearCombination:b",
              "type": "LinearCombination",
              "signals": ["LinearCombination:a"]
            }
          ],
          "pnl_monitor_params": {
            "drawdown_reduce": 500,
            "drawdown_shutdown": 1500
          }
        }
        "#;

    assert_validation_message_contains(
        StrategyConfig::from_json(json),
        "signal dependency cycle detected",
    );
}

#[test]
fn parses_quoter_side_valuations() {
    let json = VALID_STRATEGY.replacen(
        "\"valuation\": \"LinearCombination:fair\",",
        "\"valuation\": \"LinearCombination:fair\", \"bid_valuation\": \"Midpoint:okx\", \"ask_valuation\": \"PriceForSize:coinbase\",",
        1,
    );
    let config = StrategyConfig::from_json(&json).unwrap();

    assert_eq!(
        config.actors[0].fields().bid_valuation,
        Some(&SignalId::from("Midpoint:okx"))
    );
    assert_eq!(
        config.actors[0].fields().ask_valuation,
        Some(&SignalId::from("PriceForSize:coinbase"))
    );
    assert_eq!(config.actors[1].fields().bid_valuation, None);
}

#[test]
fn parses_strategy_max_short_position() {
    let config = StrategyConfig::from_json(VALID_STRATEGY).unwrap();

    assert_eq!(config.max_short_position, Some(500_000.0));
    assert!(!config.names_removed_starting_position());
}

fn strategy_with(field: &str) -> String {
    VALID_STRATEGY.replace(
        "\"max_short_position\": 500000",
        &format!("\"max_short_position\": 500000,\n      {field}"),
    )
}

#[test]
fn parses_and_validates_max_order_price_deviation_bps() {
    let config = StrategyConfig::from_json(&strategy_with(
        r#""max_order_price_deviation_bps": {"KURU2.MONUSDC": 500}"#,
    ))
    .unwrap();
    assert_eq!(
        config
            .max_order_price_deviation_bps
            .get(&InstrumentId::from("KURU2.MONUSDC")),
        Some(&500.0)
    );

    let err = StrategyConfig::from_json(&strategy_with(
        r#""max_order_price_deviation_bps": {"KURU2.MONUSDC": 0}"#,
    ))
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("max_order_price_deviation_bps.KURU2.MONUSDC: must be a positive number of basis points"),
        "unexpected error: {err}"
    );

    let err = StrategyConfig::from_json(&strategy_with(
        r#""max_order_price_deviation_bps": {"KURU2.MONUSDC": -10}"#,
    ))
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("max_order_price_deviation_bps.KURU2.MONUSDC: must be a positive number of basis points"),
        "unexpected error: {err}"
    );

    let err = StrategyConfig::from_json(&strategy_with(
        r#""max_order_price_deviation_bps": {"UNKNOWN.PAIR": 250}"#,
    ))
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("max_order_price_deviation_bps.UNKNOWN.PAIR: names an instrument with no feed"),
        "unexpected error: {err}"
    );

    let err = StrategyConfig::from_json(&strategy_with(
        r#""max_order_price_deviation_bps": {"COINBASE.MONUSD": 250}"#,
    ))
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("max_order_price_deviation_bps.COINBASE.MONUSD: names an instrument no actor trades"),
        "unexpected error: {err}"
    );
}

#[test]
fn a_removed_starting_position_of_zero_still_loads() {
    for field in [
        r#""starting_position": 0"#,
        r#""starting_positions": {"KURU2.MONUSDC": 0}"#,
    ] {
        let config = StrategyConfig::from_json(&strategy_with(field)).unwrap();
        assert!(config.names_removed_starting_position(), "{field}");
    }
}

/// Every section of a strategy config rejects a key it does not take,
/// naming the key and where it is: a misspelt optional key would otherwise
/// leave its setting at the default.
#[test]
fn rejects_unknown_keys_naming_the_key_and_section() {
    for (from, to, expected) in [
        (
            "\"max_short_position\": 500000",
            "\"max_short_postion\": 500000",
            "unknown field `max_short_postion`, expected one of",
        ),
        (
            "\"prop_maintain\": 0.3",
            "\"prop_maintain\": 0.3, \"postOnly\": true",
            "actors[0] (Quoter:q1): unknown field `postOnly`, expected one of",
        ),
        (
            "\"prop_skew_exit\": 0.15",
            "\"prop_skew_exit\": 0.15, \"post_only\": true",
            "actors[1] (Aggressor:a1): unknown field `post_only`, expected one of",
        ),
        (
            "\"drawdown_shutdown\": 1500",
            "\"drawdown_shutdown\": 1500, \"drawdown_shutdwon\": 1000",
            "pnl_monitor_params: unknown field `drawdown_shutdwon`, expected one of",
        ),
        (
            "\"drawdown_shutdown\": 1500",
            "\"drawdown_shutdown\": 1500, \"pnl_mark_resume_delay_secs\": 600",
            "pnl_monitor_params: unknown field `pnl_mark_resume_delay_secs`, expected one of",
        ),
    ] {
        assert_eq!(VALID_STRATEGY.matches(from).count(), 1, "{from}");
        assert_json_error_contains(
            StrategyConfig::from_json(&VALID_STRATEGY.replace(from, to)),
            expected,
        );
    }
}

/// A number serde_json writes in exponent form still reads as an f64. With
/// `arbitrary_precision` (on here, as in every binary), serde's
/// `#[serde(tag = "type")]` read `1e-05` as a map and refused it.
#[test]
fn reads_an_exponent_form_number_in_an_actor() {
    let json = VALID_STRATEGY.replace(
        "\"prop_maintain\": 0.3",
        "\"prop_maintain\": 0.3, \"num_levels\": 3, \"level_spacing\": 1e-05",
    );

    let config = StrategyConfig::from_json(&json).unwrap();

    assert_eq!(
        config.actors[0].as_quoter().unwrap().level_spacing,
        Some(1e-05)
    );
}

/// An Actor's config is picked by its `type`, and each type's struct still
/// rejects keys it does not take.
#[test]
fn each_actor_type_rejects_keys_it_does_not_take() {
    let quoter = r#"{"type": "Quoter", "id": "Quoter:q", "valuation": "Midpoint:m",
        "instrument": "KURU2.MONUSDC", "quantity": 1, "iterations_widen": 1,
        "iterations_max": 1, "baseline_edge_bps": 0, "prop_skew_entry": 0,
        "prop_skew_exit": 0, "prop_maintain": 0"#;
    let parse = |extra: &str| serde_json::from_str::<ActorConfig>(&format!("{quoter}{extra}}}"));

    let ActorConfig::Quoter(config) = parse("").unwrap() else {
        panic!("expected a Quoter");
    };
    assert_eq!(config.price_change_mode, PriceChangeMode::CancelAndSubmit);
    assert_eq!(config.num_levels, 1);
    assert!(!config.post_only);
    assert!(
        parse(r#", "typo": 1"#)
            .unwrap_err()
            .to_string()
            .contains("unknown field `typo`")
    );
    // The Aggressor's struct has no Quoter fields, so the same keys fail
    // there on `prop_maintain`.
    let aggressor = quoter.replace("\"Quoter\",", "\"Aggressor\",");
    assert!(
        serde_json::from_str::<ActorConfig>(&format!("{aggressor}}}"))
            .unwrap_err()
            .to_string()
            .contains("unknown field `prop_maintain`")
    );
}

#[test]
fn rejects_wrongly_typed_and_unknown_type_actors() {
    for (from, to, expected) in [
        (
            "\"quantity\": 1000,\n          \"iterations_widen\"",
            "\"quantity\": \"10\",\n          \"iterations_widen\"",
            "actors[0] (Quoter:q1): invalid type: string \"10\", expected f64",
        ),
        (
            "\"type\": \"Aggressor\"",
            "\"type\": \"Aggresor\"",
            "actors[1] (Aggressor:a1): unknown variant `Aggresor`, expected `Quoter` or `Aggressor`",
        ),
        (
            "\"type\": \"Aggressor\",",
            "",
            "actors[1] (Aggressor:a1): missing field `type`",
        ),
    ] {
        assert_eq!(VALID_STRATEGY.matches(from).count(), 1, "{from}");
        assert_json_error_contains(
            StrategyConfig::from_json(&VALID_STRATEGY.replace(from, to)),
            expected,
        );
    }
}

/// The runtime config embeds the strategy file, and says so in its errors.
#[test]
fn runtime_config_names_the_strategy_in_its_errors() {
    let strategy = VALID_STRATEGY.replace(
        "\"prop_maintain\": 0.3",
        "\"prop_maintain\": 0.3, \"postOnly\": true",
    );
    let json = format!(r#"{{"venue": {{"type": "Perpl"}}, "strategy": {strategy}}}"#);

    assert_json_error_contains(
        RuntimeConfig::from_json(&json),
        "strategy: actors[0] (Quoter:q1): unknown field `postOnly`",
    );
}

/// `iterations_max` is required on a Quoter and an Aggressor.
#[test]
fn requires_iterations_max() {
    let json = VALID_STRATEGY.replace(
        "\"iterations_widen\": 50,\n          \"iterations_max\": 100,\n          \"prop_skew_entry_widen\": 0,",
        "",
    );
    assert_ne!(json, VALID_STRATEGY);
    let json = json.replace("\"iterations_max\": 100,", "");
    let Err(ConfigError::Validation(errors)) = StrategyConfig::from_json(&json) else {
        panic!("expected validation errors");
    };
    let messages: Vec<_> = errors.iter().map(ToString::to_string).collect();
    for expected in [
        "Quoter:q1.iterations_max: missing numeric field",
        "Aggressor:a1.iterations_max: missing numeric field",
    ] {
        assert!(
            messages.iter().any(|message| message == expected),
            "missing {expected:?} in {messages:#?}"
        );
    }
}

/// A Quoter needs `iterations_max >= iterations_widen > 0` and, if set, a
/// non-negative widen; an Aggressor takes no `iterations_widen` or widen, and,
/// if set, `iterations_max_with_inflights >= iterations_max`, which a Quoter
/// does not take.
#[test]
fn validates_iteration_params() {
    // Equal thresholds and no widen: the old `max_position` behavior.
    let equal = VALID_STRATEGY
        .replace("\"iterations_widen\": 50,", "\"iterations_widen\": 100,")
        .replace("\"prop_skew_entry_widen\": 0,\n", "");
    assert_ne!(equal, VALID_STRATEGY);
    StrategyConfig::from_json(&equal).unwrap();

    const AGGRESSOR_MAX: &str = "\"iterations_max\": 100,\n          \"baseline_edge_bps\": 1,";
    let with_inflights = |value: &str| {
        VALID_STRATEGY.replace(
            AGGRESSOR_MAX,
            &format!("{AGGRESSOR_MAX}\n          \"iterations_max_with_inflights\": {value},"),
        )
    };
    // A buffer above iterations_max, or none.
    StrategyConfig::from_json(&with_inflights("120")).unwrap();
    StrategyConfig::from_json(&with_inflights("100")).unwrap();
    for (value, expected) in [
        (
            "99",
            "Aggressor:a1.iterations_max_with_inflights: must be at least iterations_max",
        ),
        (
            "0",
            "Aggressor:a1.iterations_max_with_inflights: must be positive",
        ),
    ] {
        assert_validation_message_contains(
            StrategyConfig::from_json(&with_inflights(value)),
            expected,
        );
    }

    let cases = [
        (
            "\"iterations_widen\": 50,",
            "\"iterations_widen\": 101,",
            "Quoter:q1.iterations_max: must be at least iterations_widen",
        ),
        (
            "\"iterations_widen\": 50,",
            "\"iterations_widen\": 0,",
            "Quoter:q1.iterations_widen: must be positive",
        ),
        (
            "\"prop_skew_entry_widen\": 0,",
            "\"prop_skew_entry_widen\": -0.1,",
            "Quoter:q1.prop_skew_entry_widen: must be non-negative",
        ),
        (
            "\"iterations_max\": 100,\n          \"baseline_edge_bps\": 1,",
            "\"iterations_max\": 100,\n          \"iterations_widen\": 50,\n          \"baseline_edge_bps\": 1,",
            "Aggressor:a1.iterations_widen: only applies to a Quoter; an Aggressor stops at iterations_max",
        ),
        (
            "\"prop_skew_entry_widen\": 0,",
            "\"prop_skew_entry_widen\": 0,\n          \"iterations_max_with_inflights\": 120,",
            "Quoter:q1.iterations_max_with_inflights: only applies to an Aggressor; a Quoter sends no IOCs",
        ),
        (
            "\"iterations_max\": 100,\n          \"baseline_edge_bps\": 1,",
            "\"iterations_max\": 100,\n          \"global_iterations_max_with_inflights\": 2,\n          \"baseline_edge_bps\": 1,",
            "global position params require global_position_projector",
        ),
        (
            "\"quantity\": 1000,\n          \"iterations_widen\"",
            "\"quantity\": 0,\n          \"iterations_widen\"",
            "Quoter:q1.quantity: must be positive",
        ),
    ];
    for (from, to, expected) in cases {
        assert_eq!(VALID_STRATEGY.matches(from).count(), 1, "{from}");
        assert_validation_message_contains(
            StrategyConfig::from_json(&VALID_STRATEGY.replace(from, to)),
            expected,
        );
    }
}

#[test]
fn parses_valid_signal_sampling_json() {
    let json = r#"
        {
          "samplers": [
            {
              "id": "BookSampler:coinbase_bbo",
              "type": "BookSampler",
              "instrument": "COINBASE.MONUSD",
              "bbo_price_only": true,
              "bbo_quantity_only": false,
              "intra_packet": false
            },
            {
              "id": "TradeSampler:coinbase_large_trade",
              "type": "TradeSampler",
              "instrument": "COINBASE.MONUSD",
              "min_quantity": 1000,
              "intra_packet": false
            },
            {
              "id": "ClockSampler:500ms",
              "type": "ClockSampler",
              "interval_ms": 500
            },
            {
              "id": "EOPSignalSampler:coinbase_move",
              "type": "EOPSignalSampler",
              "input_signal": "PriceForSize:coinbase",
              "threshold": "Constant:threshold",
              "mode": "relative"
            }
          ],
          "signals": [
            {
              "id": "PriceForSize:coinbase",
              "type": "PriceForSize",
              "instrument": "COINBASE.MONUSD",
              "target_qty": 1000
            },
            {
              "id": "BookField:kuru_best_bid_price",
              "type": "BookField",
              "instrument": "KURU2.MONUSDC",
              "side": "bid",
              "field": "price",
              "level": 0
            },
            {
              "id": "Constant:threshold",
              "type": "Constant",
              "value": 0.01
            }
          ],
          "feeds": [
            {
              "instrument": "COINBASE.MONUSD"
            }
          ],
          "output_signals": ["BookField:kuru_best_bid_price"],
          "init_ts": 1699999900,
          "start_ts": 1700000000,
          "end_ts": 1700003600,
          "name": "coinbase_mon",
          "output_path": "samples.csv",
          "output_format": "csv"
        }
        "#;

    let config = SignalSamplingConfig::from_json(json).unwrap();

    assert_eq!(config.samplers.len(), 4);
    assert_eq!(
        config.samplers[0].id.as_deref(),
        Some("BookSampler:coinbase_bbo")
    );
    assert_eq!(
        config.signals[0].id,
        Some(SignalId::from("PriceForSize:coinbase"))
    );
    assert_eq!(config.signals.len(), 3);
    assert_eq!(
        config.output_signals,
        vec![SignalId::from("BookField:kuru_best_bid_price")]
    );
    assert_eq!(
        config.init_ts.as_ref().and_then(Value::as_i64),
        Some(1699999900)
    );
    assert_eq!(config.name.as_deref(), Some("coinbase_mon"));
    assert_eq!(config.output_path.as_deref(), Some("samples.csv"));
    assert_eq!(config.output_format.as_deref(), Some("csv"));
}

#[test]
fn parses_valid_signal_sampling_lookahead_json() {
    let json = r#"
        {
          "samplers": [
            {
              "id": "ClockSampler:1s",
              "type": "ClockSampler",
              "interval_ms": 1000
            }
          ],
          "signals": [
            {
              "id": "Midpoint:coinbase",
              "type": "Midpoint",
              "instrument": "COINBASE.MONUSD"
            },
            {
              "id": "MarketDataCounter:coinbase_packets",
              "type": "MarketDataCounter",
              "instrument": "COINBASE.MONUSD",
              "mode": "packets"
            },
            {
              "id": "Constant:threshold",
              "type": "Constant",
              "value": 2
            }
          ],
          "lookaheads": [
            {
              "id": "TimeLookahead:mid_1s",
              "type": "TimeLookahead",
              "signal": "Midpoint:coinbase",
              "seconds": 1
            },
            {
              "id": "TradeCountLookahead:mid_5_trades",
              "type": "TradeCountLookahead",
              "signal": "Midpoint:coinbase",
              "instrument": "COINBASE.MONUSD",
              "length": 5
            },
            {
              "id": "BBOPriceChangeLookahead:mid_5_prices",
              "type": "BBOPriceChangeLookahead",
              "signal": "Midpoint:coinbase",
              "instrument": "COINBASE.MONUSD",
              "length": 5
            },
            {
              "id": "BBOQuantityChangeLookahead:mid_5_quantities",
              "type": "BBOQuantityChangeLookahead",
              "signal": "Midpoint:coinbase",
              "instrument": "COINBASE.MONUSD",
              "length": 5
            },
            {
              "id": "VolumeLookahead:mid_1000",
              "type": "VolumeLookahead",
              "signal": "Midpoint:coinbase",
              "instrument": "COINBASE.MONUSD",
              "volume": 1000
            },
            {
              "id": "SignalLookahead:mid_packets",
              "type": "SignalLookahead",
              "observation_signal": "Midpoint:coinbase",
              "clock_signal": "MarketDataCounter:coinbase_packets",
              "threshold_signal": "Constant:threshold"
            }
          ],
          "output_signals": ["Midpoint:coinbase"],
          "feeds": [
            {
              "instrument": "COINBASE.MONUSD"
            }
          ]
        }
        "#;

    let config = SignalSamplingConfig::from_json(json).unwrap();

    assert_eq!(config.lookaheads.len(), 6);
    assert_eq!(
        config.lookaheads[5].lookahead_type.as_deref(),
        Some("SignalLookahead")
    );
}

/// A signal sampling config with nothing in it, with each top-level key in
/// `overrides` set, or removed where it is null.
fn sampling_json(overrides: Value) -> String {
    let mut config = serde_json::json!({
        "samplers": [],
        "signals": [],
        "output_signals": [],
        "feeds": []
    });
    for (key, value) in overrides.as_object().unwrap() {
        if value.is_null() {
            config.as_object_mut().unwrap().remove(key);
        } else {
            config[key] = value.clone();
        }
    }
    config.to_string()
}

/// Signal sampling configs each guard rejects: a label (the test the row
/// replaced), the config, and the error it must report.
#[test]
fn rejects_invalid_signal_sampling_configs() {
    use Rejected::{Json, Validation};
    use serde_json::json;
    let midpoint =
        json!({"id": "Midpoint:coinbase", "type": "Midpoint", "instrument": "COINBASE.MONUSD"});
    let threshold = json!({"id": "Constant:threshold", "type": "Constant", "value": 0.01});
    let mut failures = Vec::new();
    for (case, overrides, expected) in [
        (
            "rejects_event_clock_lookahead_without_instrument",
            json!({
                "samplers": [{"id": "ClockSampler:1s", "type": "ClockSampler", "interval_ms": 1000}],
                "signals": [midpoint],
                "lookaheads": [{
                    "id": "TradeCountLookahead:mid_5",
                    "type": "TradeCountLookahead",
                    "signal": "Midpoint:coinbase",
                    "length": 5
                }],
                "output_signals": ["Midpoint:coinbase"],
                "feeds": [{"instrument": "COINBASE.MONUSD"}]
            }),
            Validation("lookaheads[0].instrument: missing string field"),
        ),
        (
            "rejects_invalid_eop_signal_sampler_mode",
            json!({
                "samplers": [{
                    "type": "EOPSignalSampler",
                    "input_signal": "Midpoint:coinbase",
                    "threshold": "Constant:threshold",
                    "mode": "delta"
                }],
                "signals": [midpoint, threshold]
            }),
            Validation("samplers[0].mode: must be absolute or relative, got delta"),
        ),
        (
            "rejects_unknown_eop_signal_sampler_signal_refs",
            json!({
                "samplers": [{
                    "type": "EOPSignalSampler",
                    "input_signal": "Midpoint:missing",
                    "threshold": "Constant:threshold",
                    "mode": "absolute"
                }],
                "signals": [threshold]
            }),
            Validation("samplers[0].input_signal: unknown signal Midpoint:missing"),
        ),
        (
            "rejects_unknown_impulse_sampler_signal_ref",
            json!({"samplers": [{"type": "ImpulseSampler", "input_signal": "TradeAttrImpulse:missing"}]}),
            Validation("samplers[0].input_signal: unknown signal TradeAttrImpulse:missing"),
        ),
        (
            "rejects_unknown_signal_sampling_output_format",
            json!({"output_format": "parquet"}),
            Validation("unknown output format parquet"),
        ),
        (
            "rejects_missing_signal_sampling_signal_outputs",
            json!({"output_signals": null}),
            Json("missing field `output_signals`"),
        ),
        (
            "rejects_unknown_signal_sampling_signal_output",
            json!({"output_signals": ["Midpoint:missing"]}),
            Validation("output_signals[0]: unknown output signal Midpoint:missing"),
        ),
        (
            "rejects_invalid_clock_sampler_interval",
            json!({"samplers": [{"type": "ClockSampler", "interval_ms": 0}]}),
            Validation("samplers[0].interval_ms: must be positive"),
        ),
        (
            "rejects_legacy_trade_sampler_end_of_packet",
            json!({"samplers": [{
                "type": "TradeSampler",
                "instrument": "COINBASE.MONUSD",
                "end_of_packet": "true"
            }]}),
            Validation("samplers[0].end_of_packet: use intra_packet"),
        ),
        (
            "rejects_invalid_trade_sampler_intra_packet",
            json!({"samplers": [{
                "type": "TradeSampler",
                "instrument": "COINBASE.MONUSD",
                "intra_packet": "true"
            }]}),
            Validation("samplers[0].intra_packet: must be a boolean"),
        ),
        (
            "rejects_invalid_book_sampler_intra_packet",
            json!({"samplers": [{
                "type": "BookSampler",
                "instrument": "COINBASE.MONUSD",
                "intra_packet": "true"
            }]}),
            Validation("samplers[0].intra_packet: must be a boolean"),
        ),
        (
            "rejects_legacy_book_sampler_bbo_only_param",
            json!({"samplers": [{
                "id": "BookSampler:legacy",
                "type": "BookSampler",
                "instrument": "COINBASE.MONUSD",
                "bbo_only": true
            }]}),
            Validation("samplers[0].bbo_only: use bbo_price_only or bbo_quantity_only"),
        ),
        (
            "rejects_duplicate_sampler_ids",
            json!({"samplers": [
                {"id": "BookSampler:duplicate", "type": "BookSampler", "instrument": "COINBASE.MONUSD"},
                {"id": "BookSampler:duplicate", "type": "BookSampler", "instrument": "OKX.MONUSDT"}
            ]}),
            Validation("samplers[1].id: duplicate sampler id BookSampler:duplicate"),
        ),
        (
            "rejects_sampler_id_with_newline",
            json!({"samplers": [
                {"id": "ClockSampler:s\nINJECTED", "type": "ClockSampler", "interval_ms": 1000}
            ]}),
            Validation("samplers[0].id: sampler id must have the form SamplerName:identifier"),
        ),
        (
            "rejects_sampler_id_without_component_separator",
            json!({"samplers": [
                {"id": "plain_sampler", "type": "ClockSampler", "interval_ms": 1000}
            ]}),
            Validation("samplers[0].id: sampler id must have the form SamplerName:identifier"),
        ),
        (
            "rejects_lookahead_id_with_newline",
            json!({
                "signals": [midpoint],
                "output_signals": ["Midpoint:coinbase"],
                "samplers": [{"id": "ClockSampler:1s", "type": "ClockSampler", "interval_ms": 1000}],
                "lookaheads": [{
                    "id": "TimeLookahead:l\nINJECTED",
                    "type": "TimeLookahead",
                    "signal": "Midpoint:coinbase",
                    "seconds": 1
                }]
            }),
            Validation("lookaheads[0].id: lookahead id must have the form LookaheadName:identifier"),
        ),
        (
            "rejects_lookahead_id_without_component_separator",
            json!({
                "signals": [midpoint],
                "output_signals": ["Midpoint:coinbase"],
                "samplers": [{"id": "ClockSampler:1s", "type": "ClockSampler", "interval_ms": 1000}],
                "lookaheads": [{
                    "id": "plain_lookahead",
                    "type": "TimeLookahead",
                    "signal": "Midpoint:coinbase",
                    "seconds": 1
                }]
            }),
            Validation("lookaheads[0].id: lookahead id must have the form LookaheadName:identifier"),
        ),
        (
            "rejects_feed_without_instrument",
            json!({"feeds": [{"exchange": "COINBASE"}]}),
            Validation("feeds[0].instrument: missing string field"),
        ),
    ] {
        failures.extend(check_rejected(
            case,
            SignalSamplingConfig::from_json(&sampling_json(overrides)),
            expected,
        ));
    }
    assert_no_failed_rows(&failures);
}

const DEFAULT_VENUE: &str = r#""venue": {
    "type": "Kuru2",
    "instrument": "KURU2.MONUSDC",
    "tick_size": 0.01,
    "market_address": "0xmarket",
    "order_entry": "direct"
  }"#;

/// The valid runtime JSON trading Crystal instead of KURU2, with `venue` as the
/// body of the venue object.
fn crystal_runtime_json(venue: &str) -> String {
    let json = valid_runtime_json();
    assert!(json.contains(DEFAULT_VENUE));
    json.replace(
        DEFAULT_VENUE,
        &format!("\"venue\": {{\n    \"type\": \"Crystal\",\n{venue}\n  }}"),
    )
    .replace("KURU2.MONUSDC", "CRYSTAL.MONUSDC")
    // Crystal only accepts post-only resting orders.
    .replace(
        "\"prop_maintain\": 0.3",
        "\"prop_maintain\": 0.3,\n          \"post_only\": true",
    )
}

const CRYSTAL_VENUE: &str = r#"    "instrument": "CRYSTAL.MONUSDC",
    "tick_size": 0.00001,
    "market_address": "0x39fAE95717cfD4bdA22317F1c124660A166b6BEc",
    "deposited_balances": true,
    "max_order_quantity": 500"#;

#[test]
fn parses_crystal_venue() {
    let config = RuntimeConfig::from_json(&crystal_runtime_json(CRYSTAL_VENUE)).unwrap();

    assert_eq!(config.venues[0].venue_type(), "Crystal");
    assert!(config.venues[0].as_kuru2().is_none());
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("CRYSTAL.MONUSDC"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(0.00001));
    let venue = config.venues[0].as_crystal().unwrap();
    assert_eq!(venue.deposited_balances, Some(true));
    assert_eq!(venue.max_order_quantity, Some(500.0));
    assert_eq!(venue.router_address, None);
}

/// The valid runtime JSON trading Perpl instead of Kuru, with `venue` as the
/// body of the venue object.
fn perpl_runtime_json(venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"Perpl\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", "PERPL.MONAUSDP")
        // Perpl only accepts post-only resting orders.
        .replace(
            "\"prop_maintain\": 0.3",
            "\"prop_maintain\": 0.3,\n          \"post_only\": true",
        )
}

const PERPL_VENUE: &str = r#"    "instrument": "PERPL.MONAUSDP",
    "tick_size": 0.000001,
    "leverage": 5,
    "max_order_quantity": 10000"#;

#[test]
fn parses_perpl_venue() {
    let config = RuntimeConfig::from_json(&perpl_runtime_json(PERPL_VENUE)).unwrap();

    assert_eq!(config.venues[0].venue_type(), "Perpl");
    assert!(config.venues[0].as_crystal().is_none());
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("PERPL.MONAUSDP"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(0.000001));
    let venue = config.venues[0].as_perpl().unwrap();
    assert_eq!(venue.leverage, Some(5.0));
    assert_eq!(venue.exchange_address, None);
    assert_eq!(venue.max_order_quantity, Some(10000.0));
}

#[test]
fn perpl_leverage_is_whole_hundredths() {
    let venue = PERPL_VENUE.replace("\"leverage\": 5", "\"leverage\": 2.505");
    assert_validation_message_contains(
        RuntimeConfig::from_json(&perpl_runtime_json(&venue)),
        "venue.leverage: must be a whole number of hundredths",
    );
    let venue = PERPL_VENUE.replace("\"leverage\": 5", "\"leverage\": 2.5");
    assert!(RuntimeConfig::from_json(&perpl_runtime_json(&venue)).is_ok());
}

/// `order_entry` `forwarded`: the account's wallet, and the API key's
/// environment variables, which default.
#[test]
fn parses_a_forwarded_perpl_venue() {
    let venue = format!(
        "{PERPL_VENUE},\n    \"order_entry\": \"forwarded\",\n    \"account_address\": \"0x1234567890ABCDEF1234567890abcdef12345678\""
    );
    let config = RuntimeConfig::from_json(&perpl_runtime_json(&venue)).unwrap();
    let perpl = config.venues[0].as_perpl().unwrap();
    assert!(perpl.forwarded());
    assert_eq!(perpl.api_key_env(), "PERPL_API_KEY");
    assert_eq!(perpl.api_secret_env(), "PERPL_API_SECRET");
    assert_eq!(perpl.network, None);
    // It signs nothing, so it holds no wallet key.
    assert!(!config.venues[0].signs_with_key());

    let venue = format!(
        "{PERPL_VENUE},\n    \"order_entry\": \"forwarded\",\n    \"account_address\": \"0x1234567890abcdef1234567890abcdef12345678\",\n    \"api_key_env\": \"P_KEY\",\n    \"api_secret_env\": \"P_SECRET\",\n    \"network\": \"testnet\""
    );
    let config = RuntimeConfig::from_json(&perpl_runtime_json(&venue)).unwrap();
    let perpl = config.venues[0].as_perpl().unwrap();
    assert_eq!(
        (perpl.api_key_env(), perpl.api_secret_env()),
        ("P_KEY", "P_SECRET")
    );
    assert_eq!(perpl.network, Some(PerplNetworkConfig::Testnet));

    // The default stays direct, with a wallet key.
    let config = RuntimeConfig::from_json(&perpl_runtime_json(PERPL_VENUE)).unwrap();
    assert_eq!(
        config.venues[0].as_perpl().unwrap().order_entry(),
        PerplOrderEntry::Direct
    );
    assert!(config.venues[0].signs_with_key());
}

#[test]
fn a_forwarded_perpl_venue_needs_its_account_and_no_wallet_key() {
    let forwarded = format!("{PERPL_VENUE},\n    \"order_entry\": \"forwarded\"");
    for (venue, expected) in [
        (
            forwarded.clone(),
            "venue.account_address: required with order_entry forwarded",
        ),
        (
            format!("{forwarded},\n    \"account_address\": \"0x12\""),
            "venue.account_address: must be a 0x-prefixed 20-byte address",
        ),
        (
            format!(
                "{forwarded},\n    \"account_address\": \"0x1234567890abcdef1234567890abcdef12345678\",\n    \"private_key_env\": \"PERPL_KEY\""
            ),
            "venue.private_key_env: not used with order_entry forwarded",
        ),
        (
            format!(
                "{forwarded},\n    \"account_address\": \"0x1234567890abcdef1234567890abcdef12345678\",\n    \"api_key_env\": \"1BAD\""
            ),
            "venue.api_key_env: must name an environment variable",
        ),
        (
            format!(
                "{PERPL_VENUE},\n    \"account_address\": \"0x1234567890abcdef1234567890abcdef12345678\""
            ),
            "venue.account_address: only used with order_entry forwarded",
        ),
        (
            format!("{PERPL_VENUE},\n    \"network\": \"testnet\""),
            "venue.network: only used with order_entry forwarded",
        ),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&perpl_runtime_json(&venue)),
            expected,
        );
    }
    assert!(
        RuntimeConfig::from_json(&perpl_runtime_json(&format!(
            "{PERPL_VENUE},\n    \"order_entry\": \"sponsored\""
        )))
        .is_err()
    );
}

/// The valid runtime JSON trading HelloTrade instead of Kuru, with `venue` as
/// the body of the venue object.
fn hellotrade_runtime_json(venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"HelloTrade\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", "HELLOTRADE.BTCUSDCP")
}

const HELLOTRADE_VENUE: &str = r#"    "instrument": "HELLOTRADE.BTCUSDCP",
    "tick_size": 0.5,
    "native_id": "BTC",
    "leverage": 5,
    "max_order_quantity": 0.1"#;

#[test]
fn parses_hellotrade_venue() {
    let config = RuntimeConfig::from_json(&hellotrade_runtime_json(HELLOTRADE_VENUE)).unwrap();

    assert_eq!(config.venues[0].venue_type(), "HelloTrade");
    assert!(config.venues[0].as_crystal().is_none());
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("HELLOTRADE.BTCUSDCP"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(0.5));
    let venue = config.venues[0].as_hellotrade().unwrap();
    assert_eq!(venue.native_id.as_deref(), Some("BTC"));
    assert_eq!(venue.network, None);
    assert_eq!(venue.max_order_quantity, Some(0.1));

    let venue = format!("{HELLOTRADE_VENUE},\n    \"network\": \"testnet\"");
    let config = RuntimeConfig::from_json(&hellotrade_runtime_json(&venue)).unwrap();
    assert_eq!(
        config.venues[0].as_hellotrade().unwrap().network,
        Some(HelloTradeNetworkConfig::Testnet)
    );
}

/// HelloTrade's fees are bps. A fraction would charge 10,000 times too
/// little, so the old fraction fields are refused by name, and a fraction-like
/// guard on bps would be no guard: anything of 1% or more is refused.
#[test]
fn hellotrade_fees_are_bps() {
    let venue = format!("{HELLOTRADE_VENUE},\n    \"taker_fee_bps\": 200");
    assert_validation_message_contains(
        RuntimeConfig::from_json(&hellotrade_runtime_json(&venue)),
        "venue.taker_fee_bps: must be in bps, below 100 in magnitude",
    );
    let venue =
        format!("{HELLOTRADE_VENUE},\n    \"maker_fee_bps\": -1,\n    \"taker_fee_bps\": 2");
    let config = RuntimeConfig::from_json(&hellotrade_runtime_json(&venue)).unwrap();
    let VenueConfig::HelloTrade(venue) = &config.venues[0] else {
        panic!("not HelloTrade");
    };
    assert_eq!(
        (venue.maker_fee_bps, venue.taker_fee_bps),
        (Some(-1.0), Some(2.0))
    );
    for field in ["maker_fee_rate", "taker_fee_rate"] {
        let venue = format!("{HELLOTRADE_VENUE},\n    \"{field}\": 0.0002");
        assert_json_error_contains(
            RuntimeConfig::from_json(&hellotrade_runtime_json(&venue)),
            "_fee_bps, in bps (0.0002 is 2)",
        );
    }
}

/// The valid runtime JSON trading Hyperliquid instead of Kuru, with `venue`
/// as the body of the venue object.
fn hyperliquid_runtime_json(venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"Hyperliquid\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", "HYPERLIQUID.BTCUSDCP")
}

const HYPERLIQUID_VENUE: &str = r#"    "instrument": "HYPERLIQUID.BTCUSDCP",
    "tick_size": 1,
    "native_id": "BTC",
    "leverage": 5,
    "max_order_quantity": 0.01"#;

#[test]
fn parses_hyperliquid_venue() {
    let config = RuntimeConfig::from_json(&hyperliquid_runtime_json(HYPERLIQUID_VENUE)).unwrap();
    assert_eq!(config.venues[0].venue_type(), "Hyperliquid");
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("HYPERLIQUID.BTCUSDCP"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(1.0));
    assert_eq!(config.venues[0].target_base_quantity(), None);
    let venue = config.venues[0].as_hyperliquid().unwrap();
    assert_eq!(venue.native_id.as_deref(), Some("BTC"));
    assert_eq!(venue.network, None);
    assert_eq!(venue.account_address, None);

    let venue = format!(
        "{HYPERLIQUID_VENUE},\n    \"network\": \"testnet\",\n    \"account_address\": \
         \"0x19E7E376E7C213B7E7e7e46cc70A5dD086DAff2A\""
    );
    let config = RuntimeConfig::from_json(&hyperliquid_runtime_json(&venue)).unwrap();
    let venue = config.venues[0].as_hyperliquid().unwrap();
    assert_eq!(venue.network, Some(HyperliquidNetworkConfig::Testnet));
    assert!(venue.account_address.is_some());
}

#[test]
fn hyperliquid_venue_trades_one_main_dex_perp() {
    for (venue, expected) in [
        (
            HYPERLIQUID_VENUE.replace("    \"native_id\": \"BTC\",\n", ""),
            "venue.native_id: missing string field",
        ),
        (
            HYPERLIQUID_VENUE.replace("\"BTC\"", "\"xyz:TSLA\""),
            "venue.native_id: must be a perp on Hyperliquid's main dex",
        ),
        (
            HYPERLIQUID_VENUE.replace("\"BTC\"", "\"@107\""),
            "venue.native_id: must be a perp on Hyperliquid's main dex",
        ),
        (
            HYPERLIQUID_VENUE.replace("HYPERLIQUID.BTCUSDCP", "OTHER.BTCUSDCP"),
            "venue.instrument: Hyperliquid instruments start with HYPERLIQUID.",
        ),
        (
            HYPERLIQUID_VENUE.replace("\"leverage\": 5", "\"leverage\": 2.5"),
            "venue.leverage: must be a whole number",
        ),
        (
            format!("{HYPERLIQUID_VENUE},\n    \"account_address\": \"0x1234\""),
            "venue.account_address: must be a 0x-prefixed 20-byte hex address",
        ),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&hyperliquid_runtime_json(&venue)),
            expected,
        );
    }
    let venue = format!("{HYPERLIQUID_VENUE},\n    \"maker_fee_bps\": 0");
    assert_json_error_contains(
        RuntimeConfig::from_json(&hyperliquid_runtime_json(&venue)),
        "venue.maker_fee_bps: Hyperliquid fills report their own fee, so it is not configurable",
    );
}

/// The valid runtime JSON trading Lighter instead of Kuru, with `venue` as
/// the body of the venue object.
fn lighter_runtime_json(venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"Lighter\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", "LIGHTER.MONUSDCP")
}

const LIGHTER_VENUE: &str = r#"    "instrument": "LIGHTER.MONUSDCP",
    "tick_size": 0.00001,
    "market_index": 91,
    "account_index": 12345,
    "api_key_index": 4,
    "max_order_quantity": 5000"#;

#[test]
fn parses_lighter_venue() {
    let config = RuntimeConfig::from_json(&lighter_runtime_json(LIGHTER_VENUE)).unwrap();
    assert_eq!(config.venues[0].venue_type(), "Lighter");
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("LIGHTER.MONUSDCP"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(0.00001));
    assert_eq!(config.venues[0].target_base_quantity(), None);
    assert_eq!(config.venues[0].key_use(), KeyUse::Unshared);
    let venue = config.venues[0].as_lighter().unwrap();
    assert_eq!(venue.market_index, Some(91));
    assert_eq!(venue.account_index, Some(12345));
    assert_eq!(venue.api_key_index, Some(4));
    assert_eq!(venue.network, None);

    let venue = format!("{LIGHTER_VENUE},\n    \"network\": \"testnet\"");
    let config = RuntimeConfig::from_json(&lighter_runtime_json(&venue)).unwrap();
    let venue = config.venues[0].as_lighter().unwrap();
    assert_eq!(venue.network, Some(LighterNetworkConfig::Testnet));
}

#[test]
fn lighter_venue_names_its_market_account_and_key() {
    for (venue, expected) in [
        (
            LIGHTER_VENUE.replace("    \"market_index\": 91,\n", ""),
            "venue.market_index: missing integer field",
        ),
        (
            LIGHTER_VENUE.replace("    \"account_index\": 12345,\n", ""),
            "venue.account_index: missing integer field",
        ),
        (
            LIGHTER_VENUE.replace("\"api_key_index\": 4", "\"api_key_index\": 2"),
            "venue.api_key_index: must be from 4 to 254",
        ),
        (
            LIGHTER_VENUE.replace("\"api_key_index\": 4", "\"api_key_index\": 255"),
            "venue.api_key_index: must be from 4 to 254",
        ),
        (
            LIGHTER_VENUE.replace("LIGHTER.MONUSDCP", "OTHER.MONUSDCP"),
            "venue.instrument: Lighter instruments start with LIGHTER.",
        ),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&lighter_runtime_json(&venue)),
            expected,
        );
    }
    let venue = format!("{LIGHTER_VENUE},\n    \"maker_fee_bps\": 0");
    assert_json_error_contains(
        RuntimeConfig::from_json(&lighter_runtime_json(&venue)),
        "venue.maker_fee_bps: Lighter fills report their own fee, so it is not configurable",
    );
}

/// The valid runtime JSON trading ATLAS instead of Kuru, with `venue` as
/// the body of the venue object.
fn atlas_runtime_json(venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"Atlas\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", "ATLAS.BTCUSDTP")
}

const ATLAS_VENUE: &str = r#"    "instrument": "ATLAS.BTCUSDTP",
    "tick_size": 1,
    "market_id": 4294967297,
    "account": "0x1111111111111111111111111111111111111111",
    "nonce_channel": 1,
    "private_key_env": "ATLAS_KEY",
    "max_order_quote_notional": 2000"#;

#[test]
fn parses_atlas_venue() {
    let config = RuntimeConfig::from_json(&atlas_runtime_json(ATLAS_VENUE)).unwrap();
    assert_eq!(config.venues[0].venue_type(), "Atlas");
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("ATLAS.BTCUSDTP"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(1.0));
    assert_eq!(config.venues[0].target_base_quantity(), None);
    assert_eq!(config.venues[0].key_use(), KeyUse::Unshared);
    assert_eq!(config.venues[0].private_key_env(), "ATLAS_KEY");
    let venue = config.venues[0].as_atlas().unwrap();
    assert_eq!(venue.market_id, Some(4294967297));
    assert_eq!(venue.nonce_channel, Some(1));
    assert_eq!(venue.api_url, None);
}

#[test]
fn atlas_venue_names_its_market_and_account() {
    for (venue, expected) in [
        (
            ATLAS_VENUE.replace("    \"market_id\": 4294967297,\n", ""),
            "venue.market_id: missing integer field",
        ),
        (
            ATLAS_VENUE.replace("4294967297", "1"),
            "venue.market_id: must be a perp's marketId",
        ),
        (
            ATLAS_VENUE.replace("0x1111111111111111111111111111111111111111", "0x1234"),
            "venue.account: must be an address",
        ),
        (
            ATLAS_VENUE.replace("\"nonce_channel\": 1", "\"nonce_channel\": 4"),
            "venue.nonce_channel: must be from 0 to 3",
        ),
        (
            ATLAS_VENUE.replace("ATLAS.BTCUSDTP", "OTHER.BTCUSDTP"),
            "venue.instrument: Atlas instruments start with ATLAS.",
        ),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&atlas_runtime_json(&venue)),
            expected,
        );
    }
    let venue = format!("{ATLAS_VENUE},\n    \"taker_fee_bps\": 4.5");
    assert_json_error_contains(
        RuntimeConfig::from_json(&atlas_runtime_json(&venue)),
        "venue.taker_fee_bps: Atlas fills report their own fee, so it is not configurable",
    );
}

fn extended_runtime_json(instrument: &str, venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"Extended\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", instrument)
}

const EXTENDED_VENUE: &str = r#"    "instrument": "EXTENDED.BTCUSDCP",
    "market_name": "BTC-USD",
    "tick_size": 1.0,
    "max_order_quantity": 0.5"#;

#[test]
fn parses_extended_venue() {
    let config =
        RuntimeConfig::from_json(&extended_runtime_json("EXTENDED.BTCUSDCP", EXTENDED_VENUE))
            .unwrap();
    assert_eq!(config.venues[0].venue_type(), "Extended");
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("EXTENDED.BTCUSDCP"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(1.0));
    assert_eq!(config.venues[0].target_base_quantity(), None);
    assert_eq!(config.venues[0].key_use(), KeyUse::Unshared);
    let venue = config.venues[0].as_extended().unwrap();
    assert_eq!(venue.market_name.as_deref(), Some("BTC-USD"));
    assert_eq!(venue.network, None);
    assert_eq!(venue.api_key_env, None);

    let spot_venue = r#"    "instrument": "EXTENDED.BTCUSDC",
    "market_name": "BTCSPOT-USD",
    "tick_size": 1.0,
    "target_base_quantity": 0.1,
    "network": "testnet",
    "api_key_env": "MY_EXTENDED_KEY",
    "max_order_quantity": 0.5"#;
    let config =
        RuntimeConfig::from_json(&extended_runtime_json("EXTENDED.BTCUSDC", spot_venue)).unwrap();
    assert_eq!(config.venues[0].target_base_quantity(), Some(0.1));
    let venue = config.venues[0].as_extended().unwrap();
    assert_eq!(venue.market_name.as_deref(), Some("BTCSPOT-USD"));
    assert_eq!(venue.network, Some(ExtendedNetworkConfig::Testnet));
    assert_eq!(venue.api_key_env.as_deref(), Some("MY_EXTENDED_KEY"));
}

#[test]
fn extended_venue_validates_fields() {
    for (instrument, venue, expected) in [
        (
            "OTHER.BTCUSDCP",
            EXTENDED_VENUE.replace("EXTENDED.BTCUSDCP", "OTHER.BTCUSDCP"),
            "venue.instrument: Extended instruments start with EXTENDED.",
        ),
        (
            "EXTENDED.BTCUSDCP",
            EXTENDED_VENUE.replace("    \"market_name\": \"BTC-USD\",\n", ""),
            "venue.market_name: missing string field",
        ),
        (
            "EXTENDED.BTCUSDCP",
            format!("{EXTENDED_VENUE},\n    \"leverage\": 0"),
            "venue.leverage: must be at least 1",
        ),
        (
            "EXTENDED.BTCUSDC",
            EXTENDED_VENUE
                .replace("EXTENDED.BTCUSDCP", "EXTENDED.BTCUSDC")
                .replace("BTC-USD", "BTCSPOT-USD")
                + ",\n    \"leverage\": 2",
            "venue.leverage: spot markets on Extended always trade at 1x leverage",
        ),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&extended_runtime_json(instrument, &venue)),
            expected,
        );
    }
    let venue = format!("{EXTENDED_VENUE},\n    \"maker_fee_bps\": 0");
    assert_json_error_contains(
        RuntimeConfig::from_json(&extended_runtime_json("EXTENDED.BTCUSDCP", &venue)),
        "venue.maker_fee_bps: Extended fills report their own fee, so it is not configurable",
    );
}

fn polymarket_runtime_json(instrument: &str, venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"Polymarket\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", instrument)
}

const POLYMARKET_INSTRUMENT: &str = "POLYMARKET.BTC-UPDOWN-5M-1796977800_UP_6C76E172";
const POLYMARKET_VENUE: &str = r#"    "instrument": "POLYMARKET.BTC-UPDOWN-5M-1796977800_UP_6C76E172",
    "token_id": "680365523289402212777539161929193033256950430613224179496882687630311948288",
    "tick_size": 0.01,
    "target_base_quantity": 0.0,
    "max_order_quantity": 100.0"#;

#[test]
fn parses_polymarket_venue() {
    let config = RuntimeConfig::from_json(&polymarket_runtime_json(
        POLYMARKET_INSTRUMENT,
        POLYMARKET_VENUE,
    ))
    .unwrap();
    assert_eq!(config.venues[0].venue_type(), "Polymarket");
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from(POLYMARKET_INSTRUMENT))
    );
    assert_eq!(config.venues[0].tick_size(), Some(0.01));
    assert_eq!(config.venues[0].target_base_quantity(), Some(0.0));
    assert_eq!(config.venues[0].key_use(), KeyUse::Unshared);
    let venue = config.venues[0].as_polymarket().unwrap();
    assert_eq!(venue.network, None);
    assert_eq!(venue.signature_type, None);
    assert_eq!(venue.api_key_env(), DEFAULT_POLYMARKET_API_KEY_ENV);

    let smart_wallet = format!(
        "{POLYMARKET_VENUE},\n    \"network\": \"amoy\",\n    \"signature_type\": \"poly1271\",\n    \"funder_address\": \"0x1111111111111111111111111111111111111111\",\n    \"use_exchange_v3\": true,\n    \"enable_heartbeats\": true"
    );
    let config = RuntimeConfig::from_json(&polymarket_runtime_json(
        POLYMARKET_INSTRUMENT,
        &smart_wallet,
    ))
    .unwrap();
    let venue = config.venues[0].as_polymarket().unwrap();
    assert_eq!(venue.network, Some(PolymarketNetworkConfig::Amoy));
    assert_eq!(
        venue.signature_type,
        Some(PolymarketSignatureTypeConfig::Poly1271)
    );
    assert_eq!(venue.use_exchange_v3, Some(true));
    assert_eq!(venue.enable_heartbeats, Some(true));
}

#[test]
fn polymarket_venue_validates_fields() {
    for (instrument, venue, expected) in [
        (
            "OTHER.YES_12345678",
            POLYMARKET_VENUE.replace(POLYMARKET_INSTRUMENT, "OTHER.YES_12345678"),
            "venue.instrument: Polymarket instruments start with POLYMARKET.",
        ),
        (
            POLYMARKET_INSTRUMENT,
            POLYMARKET_VENUE.replace(
                "    \"token_id\": \"680365523289402212777539161929193033256950430613224179496882687630311948288\",\n",
                "",
            ),
            "venue.token_id: missing string field",
        ),
        (
            POLYMARKET_INSTRUMENT,
            POLYMARKET_VENUE.replace(
                "680365523289402212777539161929193033256950430613224179496882687630311948288",
                "0xabc",
            ),
            "venue.token_id: must be 1..=80 ASCII decimal digits",
        ),
        (
            POLYMARKET_INSTRUMENT,
            format!("{POLYMARKET_VENUE},\n    \"signature_type\": \"gnosis_safe\""),
            "venue.funder_address: required when signature_type is proxy, gnosis_safe, or poly1271",
        ),
        (
            POLYMARKET_INSTRUMENT,
            format!("{POLYMARKET_VENUE},\n    \"funder_address\": \"not-an-address\""),
            "venue.funder_address: must be a 0x-prefixed 40-hex-char EVM address",
        ),
        (
            POLYMARKET_INSTRUMENT,
            POLYMARKET_VENUE.replace("\"tick_size\": 0.01", "\"tick_size\": 1.0"),
            "venue.tick_size: must be strictly between 0 and 1",
        ),
        (
            POLYMARKET_INSTRUMENT,
            POLYMARKET_VENUE.replace("\"tick_size\": 0.01", "\"tick_size\": 0.0"),
            "venue.tick_size: must be strictly between 0 and 1",
        ),
        (
            POLYMARKET_INSTRUMENT,
            format!("{POLYMARKET_VENUE},\n    \"shutdown_grace_secs\": 0"),
            "venue.shutdown_grace_secs: must be positive",
        ),
        (
            POLYMARKET_INSTRUMENT,
            format!("{POLYMARKET_VENUE},\n    \"api_key_env\": \"\""),
            "venue.api_key_env",
        ),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&polymarket_runtime_json(instrument, &venue)),
            expected,
        );
    }
    let venue = format!("{POLYMARKET_VENUE},\n    \"maker_fee_bps\": 0");
    assert_json_error_contains(
        RuntimeConfig::from_json(&polymarket_runtime_json(POLYMARKET_INSTRUMENT, &venue)),
        "venue.maker_fee_bps: Polymarket fills report their own fee, so it is not configurable",
    );
    let venue = format!("{POLYMARKET_VENUE},\n    \"taker_fee_bps\": 0");
    assert_json_error_contains(
        RuntimeConfig::from_json(&polymarket_runtime_json(POLYMARKET_INSTRUMENT, &venue)),
        "venue.taker_fee_bps: Polymarket fills report their own fee, so it is not configurable",
    );
}

fn binance_runtime_json(instrument: &str, venue: &str) -> String {
    valid_runtime_json()
        .replace(
            DEFAULT_VENUE,
            &format!("\"venue\": {{\n    \"type\": \"Binance\",\n{venue}\n  }}"),
        )
        .replace("KURU2.MONUSDC", instrument)
}

const BINANCE_SPOT_VENUE: &str = r#"    "instrument": "BINANCE.BTCUSDT",
    "tick_size": 0.01,
    "symbol": "BTCUSDT",
    "target_base_quantity": 0.5"#;

const BINANCE_PERP_VENUE: &str = r#"    "instrument": "BINANCE.BTCUSDTP",
    "tick_size": 0.1,
    "symbol": "BTCUSDT",
    "leverage": 5"#;

#[test]
fn parses_binance_spot_and_perp_venues() {
    let spot_cfg =
        RuntimeConfig::from_json(&binance_runtime_json("BINANCE.BTCUSDT", BINANCE_SPOT_VENUE))
            .unwrap();
    assert_eq!(spot_cfg.venues[0].venue_type(), "Binance");
    assert!(!spot_cfg.venues[0].signs_with_key());
    assert_eq!(spot_cfg.venues[0].target_base_quantity(), Some(0.5));
    let spot = spot_cfg.venues[0].as_binance().unwrap();
    assert_eq!(spot.resolved_category(), Some(BinanceCategoryConfig::Spot));
    assert_eq!(spot.api_key_env(), "BINANCE_API_KEY");
    assert_eq!(spot.api_secret_env(), "BINANCE_API_SECRET");

    let perp_cfg = RuntimeConfig::from_json(&binance_runtime_json(
        "BINANCE.BTCUSDTP",
        &format!("{BINANCE_PERP_VENUE},\n    \"network\": \"testnet\""),
    ))
    .unwrap();
    let perp = perp_cfg.venues[0].as_binance().unwrap();
    assert_eq!(perp.resolved_category(), Some(BinanceCategoryConfig::Perp));
    assert_eq!(perp.leverage, Some(5.0));
    assert_eq!(perp.network, Some(BinanceNetworkConfig::Testnet));
}

#[test]
fn validates_binance_venue() {
    for (instrument, venue, expected) in [
        (
            "BINANCE.BTCUSDT",
            BINANCE_SPOT_VENUE.replace("BTCUSDT", "btcusdt"),
            "venue.symbol: must be uppercase ASCII letters and digits",
        ),
        (
            "BINANCE.BTCUSDT",
            format!("{BINANCE_SPOT_VENUE},\n    \"category\": \"perp\""),
            "venue.category: does not match venue.instrument",
        ),
        (
            "BINANCE.BTCUSDT",
            format!("{BINANCE_SPOT_VENUE},\n    \"leverage\": 5"),
            "venue.leverage: only used for Binance perp, not spot",
        ),
        (
            "BINANCE.BTCUSDTP",
            BINANCE_PERP_VENUE.replace("\"leverage\": 5", "\"leverage\": 2.5"),
            "venue.leverage: must be a whole number",
        ),
        (
            "BINANCE.BTCUSDTP",
            format!("{BINANCE_PERP_VENUE},\n    \"target_base_quantity\": 0.1"),
            "venue.target_base_quantity: only used for Binance spot",
        ),
        (
            "BINANCE.BTCUSDTP",
            format!("{BINANCE_PERP_VENUE},\n    \"api_key_env\": \"1BAD\""),
            "venue.api_key_env: must name an environment variable",
        ),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&binance_runtime_json(instrument, &venue)),
            expected,
        );
    }
    let venue = format!("{BINANCE_SPOT_VENUE},\n    \"maker_fee_bps\": 0");
    assert_json_error_contains(
        RuntimeConfig::from_json(&binance_runtime_json("BINANCE.BTCUSDT", &venue)),
        "venue.maker_fee_bps: Binance fills report their own fee, so it is not configurable",
    );
}

/// Fees are configurable only where fills do not report them: elsewhere a
/// fee setting would change nothing, and whoever set it would think it did.
#[test]
fn venues_whose_fills_report_fees_refuse_fee_settings() {
    for (runtime_json, venue_type) in [
        (
            hyperliquid_runtime_json(&format!("{HYPERLIQUID_VENUE},\n    \"taker_fee_bps\": 4.5")),
            "Hyperliquid",
        ),
        (
            kuru2_runtime_json(&format!("{KURU2_VENUE},\n    \"maker_fee_bps\": 0")),
            "Kuru2",
        ),
    ] {
        assert_json_error_contains(
            RuntimeConfig::from_json(&runtime_json),
            &format!("{venue_type} fills report their own fee, so it is not configurable"),
        );
    }
}

/// The valid runtime JSON trading KURU2, with `venue` as the venue body.
fn kuru2_runtime_json(venue: &str) -> String {
    valid_runtime_json().replace(
        DEFAULT_VENUE,
        &format!("\"venue\": {{\n    \"type\": \"Kuru2\",\n{venue}\n  }}"),
    )
}

const KURU2_VENUE: &str = r#"    "instrument": "KURU2.MONUSDC",
    "tick_size": 0.00001,
    "market_address": "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D",
    "account_id": 42,
    "max_order_quantity": 5000"#;

#[test]
fn parses_kuru2_venue() {
    let config = RuntimeConfig::from_json(&kuru2_runtime_json(KURU2_VENUE)).unwrap();

    assert_eq!(config.venues[0].venue_type(), "Kuru2");
    assert_eq!(
        config.venues[0].instrument(),
        Some(&InstrumentId::from("KURU2.MONUSDC"))
    );
    assert_eq!(config.venues[0].tick_size(), Some(0.00001));
    let venue = config.venues[0].as_kuru2().unwrap();
    assert_eq!(
        venue.params.get("account_id").and_then(Value::as_u64),
        Some(42)
    );
    assert_eq!(venue.symbol, None);
}

#[test]
fn spot_venues_take_a_non_negative_target_base_quantity() {
    let kuru2 = format!("{KURU2_VENUE},\n    \"target_base_quantity\": 0.04");
    let config = RuntimeConfig::from_json(&kuru2_runtime_json(&kuru2)).unwrap();
    assert_eq!(config.venues[0].target_base_quantity(), Some(0.04));
    let crystal = format!("{CRYSTAL_VENUE},\n    \"target_base_quantity\": 1500");
    let config = RuntimeConfig::from_json(&crystal_runtime_json(&crystal)).unwrap();
    assert_eq!(config.venues[0].target_base_quantity(), Some(1500.0));
    let config = RuntimeConfig::from_json(&kuru2_runtime_json(KURU2_VENUE)).unwrap();
    assert_eq!(config.venues[0].target_base_quantity(), None);

    let negative = format!("{KURU2_VENUE},\n    \"target_base_quantity\": -0.04");
    assert_validation_message_contains(
        RuntimeConfig::from_json(&kuru2_runtime_json(&negative)),
        "venue.target_base_quantity: must be non-negative",
    );
}

/// Only a venue with a native modify takes a Quoter in `modify` mode; on the
/// others a modify of an order that just filled stacks a new order. KURU2
/// takes one when the Quoter is post-only.
#[test]
fn modify_quoters_need_a_venue_with_a_native_modify() {
    let with_modify = |json: String| {
        assert_eq!(json.matches("\"prop_maintain\": 0.3").count(), 1);
        json.replace(
            "\"prop_maintain\": 0.3",
            "\"prop_maintain\": 0.3, \"price_change_mode\": \"modify\"",
        )
    };
    for json in [
        crystal_runtime_json(CRYSTAL_VENUE),
        perpl_runtime_json(PERPL_VENUE),
        hyperliquid_runtime_json(HYPERLIQUID_VENUE),
    ] {
        RuntimeConfig::from_json(&with_modify(json)).unwrap();
    }
    assert_validation_message_contains(
        RuntimeConfig::from_json(&with_modify(hellotrade_runtime_json(HELLOTRADE_VENUE))),
        "actors[0].price_change_mode: HELLOTRADE has no native modify",
    );

    // KURU2 replaces a post-only order in place, in one transaction, so it
    // takes a post-only modify Quoter and refuses any other.
    let kuru2 = kuru2_runtime_json(KURU2_VENUE);
    assert_validation_message_contains(
        RuntimeConfig::from_json(&with_modify(kuru2.clone())),
        "actors[0].price_change_mode: KURU2 sends a modify as one in-place replace only for a post-only Quoter",
    );
    let post_only = with_modify(kuru2).replace(
        "\"price_change_mode\": \"modify\"",
        "\"price_change_mode\": \"modify\", \"post_only\": true",
    );
    RuntimeConfig::from_json(&post_only).unwrap();
}

/// The venue rules are strategy rules, read off each actor's instrument, so a
/// strategy file is refused for them without a runtime config, as strategy
/// simulation runs it.
#[test]
fn strategy_validation_applies_each_actors_venue_rules() {
    let on = |instrument: &str, extra: &str| {
        VALID_STRATEGY
            .replacen(
                "\"instrument\": \"KURU2.MONUSDC\"",
                &format!("\"instrument\": \"{instrument}\""),
                1,
            )
            .replace(
                "\"prop_maintain\": 0.3",
                &format!("\"prop_maintain\": 0.3{extra}"),
            )
    };
    let modify = ", \"price_change_mode\": \"modify\"";
    StrategyConfig::from_json(&on("HYPERLIQUID.MONUSDCP", modify)).unwrap();
    StrategyConfig::from_json(&on("BINANCE.MONUSDTP", modify)).unwrap();
    assert_validation_message_contains(
        StrategyConfig::from_json(&on("HELLOTRADE.BTCUSDCP", modify)),
        "actors[0].price_change_mode: HELLOTRADE has no native modify",
    );
    assert_validation_message_contains(
        StrategyConfig::from_json(&on("KURU1.MONUSDC", modify)),
        "actors[0].price_change_mode: KURU1 has no native modify",
    );
    assert_validation_message_contains(
        StrategyConfig::from_json(&on("PERPL.MONAUSDP", "")),
        "actors[0].post_only: PERPL only accepts post-only resting orders",
    );
    StrategyConfig::from_json(&on("PERPL.MONAUSDP", ", \"post_only\": true")).unwrap();
}

/// The error a rejected config must report: which path (validation or JSON
/// parsing) and a substring of its message.
#[derive(Debug)]
enum Rejected {
    Validation(&'static str),
    Json(&'static str),
}

/// The check `assert_validation_message_contains` or
/// `assert_json_error_contains` makes, by `expected`'s kind: `None` when the
/// row passes, or a failure naming the table row `case`.
fn check_rejected<T>(
    case: &str,
    result: Result<T, ConfigError>,
    expected: Rejected,
) -> Option<String> {
    let (message, substring) = match (result, &expected) {
        (Err(ConfigError::Validation(errors)), Rejected::Validation(substring)) => (
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
            *substring,
        ),
        (Err(ConfigError::Json(error)), Rejected::Json(substring)) => {
            (error.to_string(), *substring)
        }
        (Err(error), _) => return Some(format!("{case}: expected {expected:?}, got {error:?}")),
        (Ok(_), _) => return Some(format!("{case}: expected {expected:?}, got Ok")),
    };
    (!message.contains(substring))
        .then(|| format!("{case}: expected error to contain {substring:?}, got:\n{message}"))
}

/// Fails once for a whole table, listing every row that failed, so one run
/// shows them all.
fn assert_no_failed_rows(failures: &[String]) {
    assert!(
        failures.is_empty(),
        "{} table row(s) failed:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

fn assert_validation_message_contains<T>(result: Result<T, ConfigError>, expected: &str) {
    let Err(ConfigError::Validation(errors)) = result else {
        panic!("expected validation error");
    };
    let messages = errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        messages.contains(expected),
        "expected validation messages to contain {expected:?}, got:\n{messages}"
    );
}

fn assert_json_error_contains<T>(result: Result<T, ConfigError>, expected: &str) {
    let Err(ConfigError::Json(error)) = result else {
        panic!("expected JSON parse error");
    };
    let message = error.to_string();
    assert!(
        message.contains(expected),
        "expected JSON error to contain {expected:?}, got:\n{message}"
    );
}

fn valid_runtime_json() -> String {
    let strategy = VALID_STRATEGY.replace(
        "      \"pnl_monitor_params\": {",
        "      \"pnl_mark_signal\": \"LinearCombination:fair\",\n      \"pnl_monitor_params\": {",
    );
    valid_runtime_json_with_strategy(&strategy)
}

fn valid_runtime_json_with_strategy(strategy: &str) -> String {
    format!(
        r#"{{
  "strategy_id": "Strategy:test",
  "venue": {{
    "type": "Kuru2",
    "instrument": "KURU2.MONUSDC",
    "tick_size": 0.01,
    "market_address": "0xmarket",
    "order_entry": "direct"
  }},
  "strategy": {strategy},
  "post_trade": {{
    "async_queue_capacity": 4096
  }}
}}"#
    )
}

/// A `direct` KURU2 venue may set its gas limits and fee caps; each is checked,
/// and under Relay (where Kuru pays the gas) they are refused, not ignored.
#[test]
fn kuru2_direct_venue_takes_gas_limits_and_fee_caps() {
    let direct = |extra: &str| {
        kuru2_runtime_json(&format!(
            "{KURU2_VENUE},\n    \"order_entry\": \"direct\",\n{extra}"
        ))
    };
    let config = RuntimeConfig::from_json(&direct(
        r#"    "gas": {"packed_base": 260000, "packed_per_op": 70000, "ioc": 450000},
    "max_fee_per_gas_gwei": 250,
    "max_priority_fee_per_gas_gwei": 2.5"#,
    ))
    .unwrap();
    let venue = config.venues[0].as_kuru2().unwrap();
    assert_eq!(venue.params["gas"]["packed_per_op"], Value::from(70000));
    assert_eq!(
        venue.params["max_priority_fee_per_gas_gwei"],
        Value::from(2.5)
    );
    // A tip of 0 is allowed.
    RuntimeConfig::from_json(&direct(r#"    "max_priority_fee_per_gas_gwei": 0"#)).unwrap();

    for (extra, message) in [
        (
            r#"    "gas": {"packed_bse": 260000}"#,
            "venue.gas.packed_bse: unknown gas field",
        ),
        (
            r#"    "gas": {"packed_base": 0}"#,
            "venue.gas.packed_base: must be a positive whole number of gas",
        ),
        (
            r#"    "gas": {"ioc": 1.5}"#,
            "venue.gas.ioc: must be a positive whole number of gas",
        ),
        (r#"    "gas": 500000"#, "venue.gas: must be an object"),
        (
            r#"    "max_fee_per_gas_gwei": 0"#,
            "venue.max_fee_per_gas_gwei: must be a positive number of gwei",
        ),
        (
            r#"    "max_priority_fee_per_gas_gwei": -1"#,
            "venue.max_priority_fee_per_gas_gwei: must be a number of gwei",
        ),
        (
            r#"    "max_fee_per_gas_gwei": 100,
    "max_priority_fee_per_gas_gwei": 150"#,
            "venue.max_priority_fee_per_gas_gwei: is above venue.max_fee_per_gas_gwei",
        ),
        (
            r#"    "max_priority_fee_per_gas_gwei": 600"#,
            "venue.max_priority_fee_per_gas_gwei: is above the default max fee ceiling",
        ),
    ] {
        assert_validation_message_contains(RuntimeConfig::from_json(&direct(extra)), message);
    }

    let relay = kuru2_runtime_json(&format!(
        "{KURU2_VENUE},\n    \"gas\": {{\"packed_base\": 260000}},\n    \"max_priority_fee_per_gas_gwei\": 2"
    ));
    for key in ["venue.gas", "venue.max_priority_fee_per_gas_gwei"] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&relay),
            &format!("{key}: only applies with venue.order_entry direct"),
        );
    }
}

#[test]
fn kuru2_order_entry_is_relay_or_direct_and_relay_needs_an_account() {
    let without_account = KURU2_VENUE.replace("\n    \"account_id\": 42,", "");
    // Relay, explicitly or by default, needs the owner's account.
    for venue in [
        without_account.clone(),
        format!("{without_account},\n    \"order_entry\": \"relay\""),
    ] {
        assert_validation_message_contains(
            RuntimeConfig::from_json(&kuru2_runtime_json(&venue)),
            "venue.account_id: is required when venue.order_entry is relay",
        );
    }
    // Direct trades the signer's own account by default.
    let direct = format!("{without_account},\n    \"order_entry\": \"direct\"");
    let config = RuntimeConfig::from_json(&kuru2_runtime_json(&direct)).unwrap();
    assert_eq!(
        config.venues[0]
            .as_kuru2()
            .unwrap()
            .params
            .get("order_entry"),
        Some(&Value::from("direct"))
    );
    let bad = format!("{},\n    \"order_entry\": \"websocket\"", KURU2_VENUE);
    assert_validation_message_contains(
        RuntimeConfig::from_json(&kuru2_runtime_json(&bad)),
        "venue.order_entry: must be \"relay\" or \"direct\"",
    );
}

/// A strategy quoting KURU2 cbBTC and the Perpl BTC perpetual: a KURU2
/// Quoter replacing by cancel-and-submit, a Perpl Quoter modifying in place.
fn two_venue_runtime() -> Value {
    serde_json::json!({
        "strategy_id": "Strategy:test",
        "venues": [
            {
                "type": "Kuru2",
                "instrument": "KURU2.CBBTCUSDC",
                "tick_size": 0.1,
                "market_address": "0xmarket",
                "order_entry": "direct",
                "private_key_env": "KURU2_PRIVATE_KEY"
            },
            {
                "type": "Perpl",
                "instrument": "PERPL.BTCAUSDP",
                "tick_size": 0.1,
                "leverage": 10,
                "private_key_env": "PERPL_PRIVATE_KEY"
            }
        ],
        "strategy": {
            "actors": [
                {
                    "id": "Quoter:kuru2", "type": "Quoter", "valuation": "Midpoint:fair",
                    "instrument": "KURU2.CBBTCUSDC", "quantity": 0.0002,
                    "iterations_widen": 4, "iterations_max": 6, "baseline_edge_bps": 4,
                    "prop_skew_entry": 0.15, "prop_skew_exit": 0.05, "prop_maintain": 0.4,
                    "post_only": true, "price_change_mode": "cancel_and_submit"
                },
                {
                    "id": "Quoter:perpl", "type": "Quoter", "valuation": "Midpoint:fair",
                    "instrument": "PERPL.BTCAUSDP", "quantity": 0.0002,
                    "iterations_widen": 4, "iterations_max": 6, "baseline_edge_bps": 5,
                    "prop_skew_entry": 0.15, "prop_skew_exit": 0.075, "prop_maintain": 0.2,
                    "post_only": true, "price_change_mode": "modify"
                }
            ],
            "signals": [
                {"id": "Midpoint:fair", "type": "Midpoint", "instrument": "COINBASE.BTCUSD"}
            ],
            "feeds": [
                {"instrument": "KURU2.CBBTCUSDC"},
                {"instrument": "PERPL.BTCAUSDP"},
                {"instrument": "COINBASE.BTCUSD"}
            ],
            "pnl_monitor_params": {"drawdown_reduce": 10, "drawdown_shutdown": 20}
        }
    })
}

fn runtime_error_paths(json: &Value) -> Vec<(String, String)> {
    match RuntimeConfig::from_json(&json.to_string()) {
        Err(ConfigError::Validation(errors)) => errors
            .into_iter()
            .map(|error| (error.path, error.message))
            .collect(),
        other => panic!("expected validation errors, got {other:?}"),
    }
}

/// Each actor is checked against its own venue's rules: a cancel-and-submit
/// Quoter on KURU2 and a modify Quoter on Perpl both pass.
#[test]
fn parses_a_strategy_trading_two_venues() {
    let config = RuntimeConfig::from_json(&two_venue_runtime().to_string()).unwrap();

    let types: Vec<_> = config.venues.iter().map(VenueConfig::venue_type).collect();
    assert_eq!(types, ["Kuru2", "Perpl"]);
    let perpl = InstrumentId::from("PERPL.BTCAUSDP");
    assert_eq!(config.venue_for(&perpl).unwrap().venue_type(), "Perpl");
    assert_eq!(config.venues[0].private_key_env(), "KURU2_PRIVATE_KEY");
    assert_eq!(config.venue_path(1), "venues[1]");
}

/// `venue` and `venues` name the same thing; a file sets exactly one.
#[test]
fn a_runtime_names_one_venue_or_lists_them() {
    let config = RuntimeConfig::from_json(&valid_runtime_json()).unwrap();
    assert_eq!(config.venues.len(), 1);
    assert_eq!(config.venues[0].private_key_env(), "STRATEGY_PRIVATE_KEY");
    assert_eq!(config.venue_path(0), "venue");

    let mut both = two_venue_runtime();
    both["venue"] = both["venues"][0].clone();
    let error = RuntimeConfig::from_json(&both.to_string()).unwrap_err();
    assert!(error.to_string().contains("not both"), "{error}");

    let mut neither = two_venue_runtime();
    neither.as_object_mut().unwrap().remove("venues");
    let error = RuntimeConfig::from_json(&neither.to_string()).unwrap_err();
    assert!(
        error.to_string().contains("missing field `venue`"),
        "{error}"
    );

    let mut empty = two_venue_runtime();
    empty["venues"] = serde_json::json!([]);
    assert!(runtime_error_paths(&empty).contains(&(
        "venues".to_owned(),
        "must list at least one venue".to_owned()
    )));
}

/// Errors name a listed venue by its place in the list.
#[test]
fn a_listed_venues_errors_name_it_by_index() {
    let mut json = two_venue_runtime();
    json["venues"][1]
        .as_object_mut()
        .unwrap()
        .remove("tick_size");

    let paths: Vec<_> = runtime_error_paths(&json)
        .into_iter()
        .map(|(path, _)| path)
        .collect();

    assert!(
        paths.contains(&"venues[1].tick_size".to_owned()),
        "{paths:?}"
    );
}

/// Venues may share a key only where their nonces cannot collide: two that
/// send their own transactions cannot, while KURU2 through Relay sends none.
#[test]
fn venues_share_a_key_only_where_their_nonces_cannot_collide() {
    // KURU2 direct and Perpl both send transactions from the key's nonce.
    let mut direct = two_venue_runtime();
    direct["venues"][1]["private_key_env"] = Value::from("KURU2_PRIVATE_KEY");
    assert!(
        runtime_error_paths(&direct)
            .iter()
            .any(|(path, message)| path == "venues[1].private_key_env"
                && message.contains("venues[0], venues[1] all sign with KURU2_PRIVATE_KEY")),
    );

    // Leaving both unset shares STRATEGY_PRIVATE_KEY just the same.
    let mut defaulted = two_venue_runtime();
    for venue in defaulted["venues"].as_array_mut().unwrap() {
        venue.as_object_mut().unwrap().remove("private_key_env");
    }
    assert!(
        runtime_error_paths(&defaulted)
            .iter()
            .any(|(path, message)| path == "venues[1].private_key_env"
                && message.contains("STRATEGY_PRIVATE_KEY")),
    );

    // Through Relay, KURU2 only signs intents, so it may share Perpl's key.
    let mut relay = defaulted.clone();
    relay["venues"][0]["order_entry"] = Value::from("relay");
    relay["venues"][0]["account_id"] = Value::from(12);
    let config = RuntimeConfig::from_json(&relay.to_string()).unwrap();
    assert_eq!(
        config
            .venues
            .iter()
            .map(VenueConfig::key_use)
            .collect::<Vec<_>>(),
        [KeyUse::RelayIntents, KeyUse::AccountNonce]
    );

    let mut invalid = two_venue_runtime();
    invalid["venues"][0]["private_key_env"] = Value::from("KURU2-KEY");
    assert!(
        runtime_error_paths(&invalid)
            .iter()
            .any(|(path, _)| path == "venues[0].private_key_env"),
    );
}

#[test]
fn a_key_shares_one_account_nonce_sender_and_one_relay_signer_at_most() {
    use KeyUse::{AccountNonce, RelayIntents, Unshared};
    assert!(KeyUse::can_share(&[Unshared]));
    assert!(KeyUse::can_share(&[RelayIntents, AccountNonce]));
    assert!(!KeyUse::can_share(&[AccountNonce, AccountNonce]));
    assert!(!KeyUse::can_share(&[RelayIntents, RelayIntents]));
    assert!(!KeyUse::can_share(&[Unshared, RelayIntents]));
}

/// Every actor trades on some venue, each instrument on one, and every venue
/// is traded.
#[test]
fn actors_and_venues_match_one_to_one_by_instrument() {
    let mut untraded = two_venue_runtime();
    untraded["strategy"]["actors"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    assert!(
        runtime_error_paths(&untraded)
            .iter()
            .any(|(path, message)| path == "venues[1].instrument"
                && message.contains("no actor trades PERPL.BTCAUSDP")),
    );

    let mut orphan = two_venue_runtime();
    orphan["strategy"]["actors"][1]["instrument"] = Value::from("PERPL.ETHAUSDP");
    orphan["strategy"]["feeds"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"instrument": "PERPL.ETHAUSDP"}));
    assert!(
        runtime_error_paths(&orphan)
            .iter()
            .any(|(path, message)| path == "strategy.actors[1].instrument"
                && message.contains("not traded by any venue")),
    );

    let mut duplicate = two_venue_runtime();
    duplicate["venues"][1] = serde_json::json!({
        "type": "Kuru2",
        "instrument": "KURU2.CBBTCUSDC",
        "tick_size": 0.1,
        "market_address": "0xother",
        "order_entry": "direct",
        "private_key_env": "OTHER_PRIVATE_KEY"
    });
    assert!(
        runtime_error_paths(&duplicate)
            .iter()
            .any(|(path, message)| path == "venues[1].instrument"
                && message.contains("already traded by venues[0]")),
    );
}

/// The post-only and modify rules follow each actor's own venue, which the
/// strategy's own checks read from the actor's instrument.
#[test]
fn venue_rules_apply_to_the_actors_on_that_venue() {
    let mut json = two_venue_runtime();
    // A modify Quoter that is not post-only: KURU2 refuses it, while the
    // same on Perpl is refused only for not being post-only.
    json["strategy"]["actors"][0]["price_change_mode"] = Value::from("modify");
    json["strategy"]["actors"][0]["post_only"] = Value::from(false);
    json["strategy"]["actors"][1]["post_only"] = Value::from(false);

    let paths: Vec<_> = runtime_error_paths(&json)
        .into_iter()
        .map(|(path, _)| path)
        .collect();

    assert!(
        paths.contains(&"actors[0].price_change_mode".to_owned()),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&"actors[0].post_only".to_owned()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"actors[1].post_only".to_owned()),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&"actors[1].price_change_mode".to_owned()),
        "{paths:?}"
    );
}

#[test]
fn kraken_venue_config_validates_fields_and_rejects_fees_and_modify() {
    let valid = serde_json::json!({
        "strategy_id": "Strategy:kraken_btc",
        "venue": {
            "type": "Kraken",
            "instrument": "KRAKEN.BTCUSD",
            "tick_size": 0.1,
            "native_id": "BTC/USD",
            "target_base_quantity": 0.05,
            "max_order_quantity": 0.01,
            "max_order_quote_notional": 1000
        },
        "strategy": {
            "actors": [{
                "id": "Quoter:q",
                "type": "Quoter",
                "valuation": "Midpoint:fair",
                "instrument": "KRAKEN.BTCUSD",
                "quantity": 0.001,
                "iterations_widen": 2,
                "iterations_max": 4,
                "baseline_edge_bps": 4,
                "prop_skew_entry": 0.3,
                "prop_skew_exit": 0.15,
                "prop_maintain": 0.4,
                "price_change_mode": "cancel_and_submit"
            }],
            "signals": [{
                "id": "Midpoint:fair",
                "type": "Midpoint",
                "instrument": "KRAKEN.BTCUSD"
            }],
            "feeds": [{"instrument": "KRAKEN.BTCUSD"}],
            "pnl_monitor_params": {"drawdown_reduce": 2, "drawdown_shutdown": 5}
        }
    });
    let parsed = RuntimeConfig::from_json(&valid.to_string()).unwrap();
    let kraken = parsed.venues[0].as_kraken().unwrap();
    assert_eq!(kraken.native_id.as_deref(), Some("BTC/USD"));
    assert_eq!(kraken.api_key_env(), DEFAULT_KRAKEN_API_KEY_ENV);
    assert_eq!(parsed.venues[0].key_use(), KeyUse::Unshared);
    assert_eq!(parsed.venues[0].target_base_quantity(), Some(0.05));

    // Rejects modify mode on Kraken.
    let mut with_modify = valid.clone();
    with_modify["strategy"]["actors"][0]["price_change_mode"] = Value::from("modify");
    assert!(
        runtime_error_paths(&with_modify)
            .iter()
            .any(|(path, _)| path == "actors[0].price_change_mode")
    );

    // Rejects fee overrides because Kraken fills report fees.
    let mut with_fee = valid.clone();
    with_fee["venue"]["maker_fee_bps"] = serde_json::json!(2.0);
    assert!(RuntimeConfig::from_json(&with_fee.to_string()).is_err());

    // Rejects malformed native_id (missing slash).
    let mut bad_pair = valid.clone();
    bad_pair["venue"]["native_id"] = Value::from("BTCUSD");
    assert!(
        runtime_error_paths(&bad_pair)
            .iter()
            .any(|(path, _)| path == "venue.native_id")
    );
}

#[test]
fn okx_spot_and_perp_venue_validation() {
    let build = |venue: Value, instrument: &str| {
        serde_json::json!({
            "strategy_id": "Strategy:okx_test",
            "venue": venue,
            "strategy": {
                "actors": [{
                    "id": "Quoter:q",
                    "type": "Quoter",
                    "valuation": "Midpoint:fair",
                    "instrument": instrument,
                    "quantity": 0.001,
                    "iterations_widen": 2,
                    "iterations_max": 4,
                    "baseline_edge_bps": 4,
                    "prop_skew_entry": 0.3,
                    "prop_skew_exit": 0.15,
                    "prop_maintain": 0.4,
                    "price_change_mode": "modify"
                }],
                "signals": [{"id": "Midpoint:fair", "type": "Midpoint", "instrument": instrument}],
                "feeds": [{"instrument": instrument}],
                "pnl_monitor_params": {"drawdown_reduce": 2, "drawdown_shutdown": 5}
            }
        })
    };

    // Valid OKX perp config.
    let perp = build(
        serde_json::json!({
            "type": "Okx",
            "instrument": "OKX.BTCUSDTP",
            "native_id": "BTC-USDT-SWAP",
            "tick_size": 0.1,
            "leverage": 5,
            "network": "testnet"
        }),
        "OKX.BTCUSDTP",
    );
    let parsed = RuntimeConfig::from_json(&perp.to_string()).unwrap();
    let okx = parsed.venues[0].as_okx().unwrap();
    assert!(okx.is_perp());
    assert!(!parsed.venues[0].signs_with_key());
    assert_eq!(okx.api_key_env(), "OKX_API_KEY");
    assert_eq!(okx.api_secret_env(), "OKX_API_SECRET");
    assert_eq!(okx.api_passphrase_env(), "OKX_API_PASSPHRASE");

    // Valid OKX spot config.
    let spot = build(
        serde_json::json!({
            "type": "Okx",
            "instrument": "OKX.BTCUSDT",
            "native_id": "BTC-USDT",
            "tick_size": 0.1,
            "target_base_quantity": 0.05
        }),
        "OKX.BTCUSDT",
    );
    let parsed_spot = RuntimeConfig::from_json(&spot.to_string()).unwrap();
    assert!(!parsed_spot.venues[0].as_okx().unwrap().is_perp());
    assert_eq!(parsed_spot.venues[0].target_base_quantity(), Some(0.05));

    // Perp missing leverage is refused; spot with leverage is refused; kind mismatch is refused.
    let bad_perp = build(
        serde_json::json!({
            "type": "Okx",
            "instrument": "OKX.BTCUSDTP",
            "native_id": "BTC-USDT-SWAP",
            "tick_size": 0.1,
            "target_base_quantity": 0.1
        }),
        "OKX.BTCUSDTP",
    );
    let errs = runtime_error_paths(&bad_perp);
    assert!(errs.iter().any(|(p, _)| p == "venue.leverage"), "{errs:?}");
    assert!(
        errs.iter().any(|(p, _)| p == "venue.target_base_quantity"),
        "{errs:?}"
    );

    let bad_spot = build(
        serde_json::json!({
            "type": "Okx",
            "instrument": "OKX.BTCUSDT",
            "native_id": "BTC-USDT-SWAP",
            "tick_size": 0.1,
            "leverage": 5
        }),
        "OKX.BTCUSDT",
    );
    let errs2 = runtime_error_paths(&bad_spot);
    assert!(errs2.iter().any(|(p, _)| p == "venue.native_id"), "{errs2:?}");

    // Fee overrides are refused because OKX fills report fees.
    let with_fees = build(
        serde_json::json!({
            "type": "Okx",
            "instrument": "OKX.BTCUSDT",
            "native_id": "BTC-USDT",
            "tick_size": 0.1,
            "maker_fee_bps": 1.0
        }),
        "OKX.BTCUSDT",
    );
    let err = RuntimeConfig::from_json(&with_fees.to_string()).unwrap_err();
    assert!(err.to_string().contains("fills report their own fee"), "{err}");

    // Two OKX venues in one runtime cannot share the same api_key_env.
    let shared_okx = serde_json::json!({
        "strategy_id": "Strategy:okx_multi",
        "venues": [
            {
                "type": "Okx",
                "instrument": "OKX.BTCUSDTP",
                "native_id": "BTC-USDT-SWAP",
                "tick_size": 0.1,
                "leverage": 5
            },
            {
                "type": "Okx",
                "instrument": "OKX.ETHUSDTP",
                "native_id": "ETH-USDT-SWAP",
                "tick_size": 0.01,
                "leverage": 5
            }
        ],
        "strategy": {
            "actors": [
                {
                    "id": "Quoter:btc",
                    "type": "Quoter",
                    "valuation": "Midpoint:btc",
                    "instrument": "OKX.BTCUSDTP",
                    "quantity": 0.001,
                    "iterations_widen": 2,
                    "iterations_max": 4,
                    "baseline_edge_bps": 4,
                    "prop_skew_entry": 0.3,
                    "prop_skew_exit": 0.15,
                    "prop_maintain": 0.4,
                    "price_change_mode": "modify"
                },
                {
                    "id": "Quoter:eth",
                    "type": "Quoter",
                    "valuation": "Midpoint:eth",
                    "instrument": "OKX.ETHUSDTP",
                    "quantity": 0.01,
                    "iterations_widen": 2,
                    "iterations_max": 4,
                    "baseline_edge_bps": 4,
                    "prop_skew_entry": 0.3,
                    "prop_skew_exit": 0.15,
                    "prop_maintain": 0.4,
                    "price_change_mode": "modify"
                }
            ],
            "signals": [
                {"id": "Midpoint:btc", "type": "Midpoint", "instrument": "OKX.BTCUSDTP"},
                {"id": "Midpoint:eth", "type": "Midpoint", "instrument": "OKX.ETHUSDTP"}
            ],
            "feeds": [{"instrument": "OKX.BTCUSDTP"}, {"instrument": "OKX.ETHUSDTP"}],
            "pnl_monitor_params": {"drawdown_reduce": 2, "drawdown_shutdown": 5}
        }
    });
    let errs3 = runtime_error_paths(&shared_okx);
    assert!(
        errs3.iter().any(|(p, m)| p == "venues[1].api_key_env" && m.contains("OKX_API_KEY")),
        "{errs3:?}"
    );
}

#[test]
fn bybit_spot_and_linear_configs_validate_category_specific_fields() {
    let linear = serde_json::json!({
        "strategy_id": "Strategy:bybit_perp",
        "venue": {
            "type": "Bybit",
            "instrument": "BYBIT.BTCUSDTP",
            "tick_size": 0.1,
            "category": "linear",
            "symbol": "BTCUSDT",
            "leverage": 5,
            "network": "testnet",
            "api_key_env": "MY_BYBIT_KEY",
            "api_secret_env": "MY_BYBIT_SECRET",
            "shutdown_grace_secs": 15
        },
        "strategy": {
            "actors": [{
                "id": "Quoter:q",
                "type": "Quoter",
                "valuation": "Midpoint:fair",
                "instrument": "BYBIT.BTCUSDTP",
                "quantity": 0.001,
                "iterations_widen": 2,
                "iterations_max": 4,
                "baseline_edge_bps": 4,
                "prop_skew_entry": 0.3,
                "prop_skew_exit": 0.15,
                "prop_maintain": 0.4,
                "price_change_mode": "cancel_and_submit"
            }],
            "signals": [{"id": "Midpoint:fair", "type": "Midpoint", "instrument": "BYBIT.BTCUSDTP"}],
            "feeds": [{"instrument": "BYBIT.BTCUSDTP"}],
            "pnl_monitor_params": {"drawdown_reduce": 2, "drawdown_shutdown": 5}
        }
    });
    let parsed = RuntimeConfig::from_json(&linear.to_string()).unwrap();
    let bybit = parsed.venues[0].as_bybit().unwrap();
    assert_eq!(bybit.api_key_env(), "MY_BYBIT_KEY");
    assert_eq!(bybit.api_secret_env(), "MY_BYBIT_SECRET");
    assert!(!parsed.venues[0].signs_with_key());

    // Spot config with target_base_quantity and no leverage.
    let mut spot = linear.clone();
    spot["venue"] = serde_json::json!({
        "type": "Bybit",
        "instrument": "BYBIT.BTCUSDT",
        "tick_size": 0.1,
        "category": "spot",
        "symbol": "BTCUSDT",
        "target_base_quantity": 0.5
    });
    spot["strategy"]["actors"][0]["instrument"] = Value::from("BYBIT.BTCUSDT");
    spot["strategy"]["signals"][0]["instrument"] = Value::from("BYBIT.BTCUSDT");
    spot["strategy"]["feeds"][0]["instrument"] = Value::from("BYBIT.BTCUSDT");
    let parsed_spot = RuntimeConfig::from_json(&spot.to_string()).unwrap();
    assert_eq!(parsed_spot.venues[0].target_base_quantity(), Some(0.5));
    assert_eq!(
        parsed_spot.venues[0].as_bybit().unwrap().api_key_env(),
        "BYBIT_API_KEY"
    );

    // Spot with leverage is rejected; linear without leverage or with target_base_quantity is rejected.
    let mut spot_with_lev = spot.clone();
    spot_with_lev["venue"]["leverage"] = Value::from(3);
    assert!(
        runtime_error_paths(&spot_with_lev)
            .iter()
            .any(|(path, _)| path == "venue.leverage")
    );

    let mut linear_with_target = linear.clone();
    linear_with_target["venue"]["target_base_quantity"] = Value::from(0.5);
    assert!(
        runtime_error_paths(&linear_with_target)
            .iter()
            .any(|(path, _)| path == "venue.target_base_quantity")
    );

    // Mismatched instrument/category is rejected.
    let mut mismatch = linear.clone();
    mismatch["venue"]["category"] = Value::from("spot");
    assert!(
        runtime_error_paths(&mismatch)
            .iter()
            .any(|(path, _)| path == "venue.instrument")
    );

    // Native modify mode is rejected on Bybit.
    let mut modify = linear.clone();
    modify["strategy"]["actors"][0]["price_change_mode"] = Value::from("modify");
    assert!(
        runtime_error_paths(&modify)
            .iter()
            .any(|(path, _)| path == "actors[0].price_change_mode")
    );

    // Fee config is rejected on Bybit (fills report fees).
    let mut with_fees = linear.clone();
    with_fees["venue"]["maker_fee_bps"] = Value::from(2.0);
    assert!(RuntimeConfig::from_json(&with_fees.to_string()).is_err());

    // Whitespace in symbol and leverage < 1.0 are rejected.
    let mut bad_sym = linear.clone();
    bad_sym["venue"]["symbol"] = Value::from(" BTCUSDT ");
    assert!(
        runtime_error_paths(&bad_sym)
            .iter()
            .any(|(path, _)| path == "venue.symbol")
    );
    let mut low_lev = linear;
    low_lev["venue"]["leverage"] = Value::from(0.5);
    assert!(
        runtime_error_paths(&low_lev)
            .iter()
            .any(|(path, _)| path == "venue.leverage")
    );
}

#[test]
fn two_bybit_venues_cannot_share_api_key_env() {
    let mut config = serde_json::json!({
        "strategy_id": "Strategy:bybit_multi",
        "venues": [
            {
                "type": "Bybit",
                "instrument": "BYBIT.BTCUSDTP",
                "tick_size": 0.1,
                "category": "linear",
                "symbol": "BTCUSDT",
                "leverage": 5
            },
            {
                "type": "Bybit",
                "instrument": "BYBIT.ETHUSDTP",
                "tick_size": 0.01,
                "category": "linear",
                "symbol": "ETHUSDT",
                "leverage": 5
            }
        ],
        "strategy": {
            "actors": [
                {
                    "id": "Quoter:btc",
                    "type": "Quoter",
                    "valuation": "Midpoint:btc",
                    "instrument": "BYBIT.BTCUSDTP",
                    "quantity": 0.001,
                    "iterations_widen": 2,
                    "iterations_max": 4,
                    "baseline_edge_bps": 4,
                    "prop_skew_entry": 0.3,
                    "prop_skew_exit": 0.15,
                    "prop_maintain": 0.4,
                    "price_change_mode": "cancel_and_submit"
                },
                {
                    "id": "Quoter:eth",
                    "type": "Quoter",
                    "valuation": "Midpoint:eth",
                    "instrument": "BYBIT.ETHUSDTP",
                    "quantity": 0.01,
                    "iterations_widen": 2,
                    "iterations_max": 4,
                    "baseline_edge_bps": 4,
                    "prop_skew_entry": 0.3,
                    "prop_skew_exit": 0.15,
                    "prop_maintain": 0.4,
                    "price_change_mode": "cancel_and_submit"
                }
            ],
            "signals": [
                {"id": "Midpoint:btc", "type": "Midpoint", "instrument": "BYBIT.BTCUSDTP"},
                {"id": "Midpoint:eth", "type": "Midpoint", "instrument": "BYBIT.ETHUSDTP"}
            ],
            "feeds": [
                {"instrument": "BYBIT.BTCUSDTP"},
                {"instrument": "BYBIT.ETHUSDTP"}
            ],
            "pnl_monitor_params": {"drawdown_reduce": 2, "drawdown_shutdown": 5}
        }
    });
    assert!(
        runtime_error_paths(&config)
            .iter()
            .any(|(path, msg)| path == "venues[1].api_key_env" && msg.contains("BYBIT_API_KEY")),
        "expected duplicate api_key_env error, got {:?}",
        runtime_error_paths(&config)
    );

    // Distinct api_key_env names succeed.
    config["venues"][1]["api_key_env"] = Value::from("BYBIT_ETH_KEY");
    config["venues"][1]["api_secret_env"] = Value::from("BYBIT_ETH_SECRET");
    RuntimeConfig::from_json(&config.to_string()).unwrap();
}

#[test]
fn validates_coinbase_spot_venue_config() {
    let valid = serde_json::json!({
        "strategy_id": "Strategy:coinbase_mon",
        "venue": {
            "type": "Coinbase",
            "instrument": "COINBASE.MONUSD",
            "tick_size": 0.000001,
            "product_id": "MON-USD",
            "target_base_quantity": 1000,
            "max_order_quantity": 5000,
            "max_order_quote_notional": 100
        },
        "strategy": {
            "actors": [{
                "id": "Quoter:q",
                "type": "Quoter",
                "valuation": "Midpoint:fair",
                "instrument": "COINBASE.MONUSD",
                "quantity": 100,
                "iterations_widen": 2,
                "iterations_max": 4,
                "baseline_edge_bps": 4,
                "prop_skew_entry": 0.3,
                "prop_skew_exit": 0.15,
                "prop_maintain": 0.4,
                "price_change_mode": "cancel_then_submit",
                "post_only": true
            }],
            "signals": [{"id": "Midpoint:fair", "type": "Midpoint", "instrument": "COINBASE.MONUSD"}],
            "feeds": [{"instrument": "COINBASE.MONUSD"}],
            "pnl_monitor_params": {"drawdown_reduce": 2, "drawdown_shutdown": 5}
        }
    });
    let parsed = RuntimeConfig::from_json(&valid.to_string()).unwrap();
    assert_eq!(parsed.venues[0].venue_type(), "Coinbase");
    assert_eq!(parsed.venues[0].key_use(), KeyUse::Unshared);
    assert_eq!(parsed.venues[0].target_base_quantity(), Some(1000.0));
    assert_eq!(
        parsed.venues[0].as_coinbase().unwrap().api_key_name_env(),
        "COINBASE_API_KEY_NAME"
    );

    // Modify mode is refused on Coinbase.
    let mut with_modify = valid.clone();
    with_modify["strategy"]["actors"][0]["price_change_mode"] = Value::from("modify");
    assert!(
        runtime_error_paths(&with_modify)
            .iter()
            .any(|(path, _)| path.contains("price_change_mode"))
    );

    // Fee overrides are refused because Coinbase reports fees on fills.
    let mut with_fee = valid.clone();
    with_fee["venue"]["maker_fee_bps"] = serde_json::json!(10);
    let err = RuntimeConfig::from_json(&with_fee.to_string())
        .unwrap_err()
        .to_string();
    assert!(err.contains("fills report their own fee"), "{err}");

    // Perp product_id is refused.
    let mut perp = valid.clone();
    perp["venue"]["product_id"] = Value::from("BTC-PERP");
    assert!(
        runtime_error_paths(&perp)
            .iter()
            .any(|(path, _)| path == "venue.product_id")
    );
}
