//! The venue every live run trades through: one or more venues, each trading
//! one instrument, behind one [`ExecutionVenue`] that routes each request to
//! its instrument's venue. A one-venue run passes every call straight
//! through, so it behaves as that venue alone.
//!
//! What is shared is the strategy, not the venues: each keeps its own signer,
//! nonces, order slots, and startup checks. A fatal error on either stops the
//! strategy, which then shuts down both; see [`MultiLiveVenue::begin_shutdown`]
//! for how a venue that has failed is kept from blocking the other's cancels.

use super::kuru_live::{KuruLiveVenue, kuru2_live_venue};
use super::live::{LiveRunner, LiveRuntime, LiveVenue};
use super::*;
use monte_config::KeyUse;
use monte_execution::LiveOrder;
use crate::venue_position::venue_starting_positions;
use crate::worker_venue::{WorkerLiveExecutionVenue, build_worker_live_venue};
use crate::{has_kuru2_fill_of, kuru2_unmatched_own_fills};
use monte_venues::strategy_key;

/// One venue of a live run, as built at startup.
pub(super) enum LiveVenueSlot {
    Kuru2(Box<KuruLiveVenue>),
    Worker(Box<WorkerLiveExecutionVenue>),
    /// A fake venue, named for the test's assertions.
    #[cfg(test)]
    Test {
        label: &'static str,
        venue: Box<dyn ExecutionVenue>,
    },
}

impl LiveVenueSlot {
    fn label(&self) -> String {
        match self {
            Self::Kuru2(_) => "kuru".to_owned(),
            Self::Worker(venue) => venue.inner().name().to_ascii_lowercase(),
            #[cfg(test)]
            Self::Test { label, .. } => (*label).to_owned(),
        }
    }

    fn gas_spent_mon(&self) -> f64 {
        match self {
            Self::Kuru2(venue) => venue.inner.client().inner().gas_spent().mon(),
            Self::Worker(venue) => venue.inner().gas_spent().mon(),
            #[cfg(test)]
            Self::Test { .. } => 0.0,
        }
    }

    fn venue(&mut self) -> &mut dyn ExecutionVenue {
        match self {
            Self::Kuru2(venue) => venue.as_mut(),
            Self::Worker(venue) => venue.as_mut(),
            #[cfg(test)]
            Self::Test { venue, .. } => venue.as_mut(),
        }
    }

    fn defers_action_records_until_timing(&self) -> bool {
        match self {
            Self::Kuru2(venue) => venue.defers_action_records_until_timing(),
            Self::Worker(venue) => venue.defers_action_records_until_timing(),
            #[cfg(test)]
            Self::Test { venue, .. } => venue.defers_action_records_until_timing(),
        }
    }

    /// Through Relay, sweep the KURU2 account's slots (see
    /// `KuruAsyncExecutionClient::sweep_after_shutdown`); other venues have
    /// nothing to sweep.
    fn sweep_after_shutdown(&mut self) -> Result<Option<String>, CliError> {
        let Self::Kuru2(venue) = self else {
            return Ok(None);
        };
        let swept = venue
            .inner
            .client_mut()
            .inner_mut()
            .sweep_after_shutdown()
            .map_err(|error| CliError::Live(format!("KURU2 shutdown sweep failed: {error}")))?;
        Ok(swept.map(|cancels| format!("kuru2_shutdown_sweep_cancels={cancels}")))
    }
}

struct RoutedVenue {
    instrument: InstrumentId,
    slot: LiveVenueSlot,
    /// Set once the venue has failed during shutdown: it is no longer polled
    /// for health or sent requests, so the other venues' cancels still go out.
    failed: Option<String>,
}

pub(super) struct MultiLiveVenue {
    venues: Vec<RoutedVenue>,
    shutting_down: bool,
}

impl MultiLiveVenue {
    /// Route each venue's instrument to it. Venues must agree on whether
    /// action records wait for timing: the runner asks once per batch, so a
    /// venue that disagreed would have its records written early or never.
    pub(super) fn new(venues: Vec<(InstrumentId, LiveVenueSlot)>) -> Result<Self, CliError> {
        let Some((_, first)) = venues.first() else {
            return Err(CliError::Live("a live run needs at least one venue".into()));
        };
        let defers = first.defers_action_records_until_timing();
        let mut seen = BTreeSet::new();
        for (instrument, slot) in &venues {
            if !seen.insert(instrument.clone()) {
                return Err(CliError::Live(format!(
                    "{instrument} is traded by two venues; each instrument has one"
                )));
            }
            if slot.defers_action_records_until_timing() != defers {
                return Err(CliError::Live(format!(
                    "{} reports action timing differently from {}; they cannot share a \
                     strategy",
                    slot.label(),
                    first.label()
                )));
            }
        }
        Ok(Self {
            venues: venues
                .into_iter()
                .map(|(instrument, slot)| RoutedVenue {
                    instrument,
                    slot,
                    failed: None,
                })
                .collect(),
            shutting_down: false,
        })
    }

    fn index_of(&self, instrument: &InstrumentId) -> Result<usize, ExecutionError> {
        self.venues
            .iter()
            .position(|venue| &venue.instrument == instrument)
            .ok_or_else(|| {
                ExecutionError::new(format!("no venue trades {instrument}; nothing sent"))
            })
    }

    fn route(&mut self, instrument: &InstrumentId) -> Result<&mut RoutedVenue, ExecutionError> {
        let index = self.index_of(instrument)?;
        Ok(&mut self.venues[index])
    }

    fn venues_mut(&mut self) -> impl Iterator<Item = &mut LiveVenueSlot> {
        self.venues.iter_mut().map(|venue| &mut venue.slot)
    }

    /// With several venues, from here on a venue that fails is set aside
    /// rather than failing the shutdown: each venue's cancels go out and are
    /// drained on their own, so one venue's dead worker does not leave the
    /// other's orders resting. One venue alone fails the shutdown as before.
    pub(super) fn begin_shutdown(&mut self) {
        for venue in &mut self.venues {
            if let LiveVenueSlot::Kuru2(kuru) = &mut venue.slot {
                kuru.stop_reconciler();
            }
        }
        self.shutting_down = self.venues.len() > 1;
        if !self.shutting_down {
            return;
        }
        // A venue that has already failed, often what stopped the run, is
        // set aside before the cancels: it would refuse them anyway.
        for venue in &mut self.venues {
            if venue.failed.is_none()
                && let Err(error) = venue.slot.venue().check_health()
            {
                Self::set_aside(venue, &error);
            }
        }
    }

    /// The venues set aside during shutdown, for its summary.
    pub(super) fn failed_venues(&self) -> Vec<String> {
        self.venues
            .iter()
            .filter_map(|venue| {
                venue
                    .failed
                    .as_ref()
                    .map(|error| format!("{}({error})", venue.slot.label()))
            })
            .collect()
    }

    fn set_aside(venue: &mut RoutedVenue, error: &ExecutionError) {
        if venue.failed.is_none() {
            eprintln!(
                "live shutdown: {} failed ({error}); continuing with the other venues' cancels",
                venue.slot.label()
            );
            venue.failed = Some(error.to_string());
        }
    }
}

impl ExecutionVenue for MultiLiveVenue {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<(), ExecutionError> {
        self.route(&request.instrument)?
            .slot
            .venue()
            .submit(request)
    }

    fn cancel(&mut self, request: CancelOrderRequest) -> Result<(), ExecutionError> {
        self.route(&request.instrument)?
            .slot
            .venue()
            .cancel(request)
    }

    fn replace(&mut self, request: ReplaceOrderRequest) -> Result<(), ExecutionError> {
        self.route(&request.submit.instrument)?
            .slot
            .venue()
            .replace(request)
    }

    fn poll(&mut self) -> Vec<OrderEvent> {
        self.poll_with_timing()
            .into_iter()
            .map(|timed_event| timed_event.event)
            .collect()
    }

    /// Each venue's events in its own order, venue after venue. Not sorted by
    /// time: KURU2 releases a held fill, which has no time, right behind the
    /// acceptance that names its order, and it must stay there.
    fn poll_with_timing(&mut self) -> Vec<TimedOrderEvent> {
        if let [venue] = self.venues.as_mut_slice() {
            return venue.slot.venue().poll_with_timing();
        }
        self.venues_mut()
            .flat_map(|slot| slot.venue().poll_with_timing())
            .collect()
    }

    fn defers_action_records_until_timing(&self) -> bool {
        // `new` makes every venue agree.
        self.venues
            .first()
            .is_some_and(|venue| venue.slot.defers_action_records_until_timing())
    }

    fn poll_action_lifecycle_timestamps(&mut self) -> Vec<TimedActionLifecycle> {
        if let [venue] = self.venues.as_mut_slice() {
            return venue.slot.venue().poll_action_lifecycle_timestamps();
        }
        self.venues_mut()
            .flat_map(|slot| slot.venue().poll_action_lifecycle_timestamps())
            .collect()
    }

    fn poll_venue_times(&mut self) -> Vec<monte_execution::VenueTime> {
        self.venues_mut()
            .flat_map(|slot| slot.venue().poll_venue_times())
            .collect()
    }

    /// Every venue's health, naming the one that failed. During shutdown a
    /// failed venue is set aside instead, so the others can still be drained.
    fn check_health(&mut self) -> Result<(), ExecutionError> {
        let shutting_down = self.shutting_down;
        let named = self.venues.len() > 1;
        for venue in &mut self.venues {
            if venue.failed.is_some() {
                continue;
            }
            if let Err(error) = venue.slot.venue().check_health() {
                if shutting_down {
                    Self::set_aside(venue, &error);
                    continue;
                }
                return Err(if named {
                    ExecutionError::new(format!("{}: {error}", venue.slot.label()))
                } else {
                    error
                });
            }
        }
        Ok(())
    }

    /// Each venue gets its own requests as one batch, in the order the
    /// strategy made them, so KURU2 still packs its cycle into one
    /// transaction. Every venue is sent its batch even when another's fails;
    /// the error is the first failure, and names every request that did go
    /// out, across venues.
    fn send_batch(&mut self, requests: &[OrderRequest]) -> Result<(), BatchSendError> {
        if let [venue] = self.venues.as_mut_slice()
            && venue.failed.is_none()
        {
            return venue.slot.venue().send_batch(requests);
        }
        let refused = |error| BatchSendError {
            error,
            sent_internal_order_ids: Vec::new(),
        };
        // Most cycles touch one instrument: hand that venue the batch as it
        // came, without copying it.
        let Some(first) = requests.first() else {
            return Ok(());
        };
        let first_index = self.index_of(first.instrument()).map_err(refused)?;
        let mut one_venue = true;
        for request in &requests[1..] {
            if self.index_of(request.instrument()).map_err(refused)? != first_index {
                one_venue = false;
            }
        }
        if one_venue {
            let shutting_down = self.shutting_down;
            let venue = &mut self.venues[first_index];
            if venue.failed.is_some() {
                // Its orders stay resting; the shutdown summary counts them.
                return Ok(());
            }
            return match venue.slot.venue().send_batch(requests) {
                Err(error) if shutting_down => {
                    Self::set_aside(venue, &error.error);
                    Ok(())
                }
                result => result,
            };
        }
        let mut batches: Vec<Vec<OrderRequest>> = vec![Vec::new(); self.venues.len()];
        for request in requests {
            let index = self.index_of(request.instrument()).map_err(refused)?;
            batches[index].push(request.clone());
        }
        let shutting_down = self.shutting_down;
        let mut sent_by_failed = Vec::new();
        let mut succeeded = Vec::new();
        let mut first_error = None;
        for (index, (venue, batch)) in self.venues.iter_mut().zip(&batches).enumerate() {
            if batch.is_empty() || venue.failed.is_some() {
                continue;
            }
            match venue.slot.venue().send_batch(batch) {
                Ok(()) => succeeded.push(index),
                Err(error) => {
                    sent_by_failed.extend(error.sent_internal_order_ids);
                    if shutting_down {
                        Self::set_aside(venue, &error.error);
                    } else if first_error.is_none() {
                        first_error = Some(error.error);
                    }
                }
            }
        }
        let Some(error) = first_error else {
            return Ok(());
        };
        // Only a failure needs the requests that did go out, so only then are
        // their ids collected.
        let mut sent_internal_order_ids: Vec<InternalOrderId> = succeeded
            .into_iter()
            .flat_map(|index| &batches[index])
            .map(|request| request.internal_order_id().clone())
            .collect();
        sent_internal_order_ids.extend(sent_by_failed);
        Err(BatchSendError {
            error,
            sent_internal_order_ids,
        })
    }
}

impl LiveVenue for MultiLiveVenue {
    fn venue_label(&self) -> String {
        self.venues
            .iter()
            .map(|venue| venue.slot.label())
            .collect::<Vec<_>>()
            .join("+")
    }

    fn gas_spent_mon(&self) -> f64 {
        self.venues
            .iter()
            .map(|venue| venue.slot.gas_spent_mon())
            .sum()
    }

    /// KURU2's bookkeeping: forget orders market data explicitly removes, so
    /// cancels of them are expired locally; hold fills of ours whose order
    /// has no acceptance yet; and turn trades against our orders into passive
    /// fills, which Kuru receipts do not report. Worker venues report their
    /// own fills, so they derive nothing here.
    fn on_market_data_packet(
        runner: &mut LiveRunner<Self>,
        packet: &MarketDataPacket,
    ) -> Result<Vec<StrategyEngineOrderEventCycle>, CliError> {
        let mut kuru2 = false;
        let wall_now_ns = now_timestamp_ns();
        for venue in &mut runner.venue.venues {
            let LiveVenueSlot::Kuru2(kuru) = &mut venue.slot else {
                continue;
            };
            kuru2 = true;
            kuru.apply_market_data_packet(packet);
            if let Some(account_id) = kuru.inner.client().kuru2_account_id()
                && has_kuru2_fill_of(packet, &venue.instrument, account_id)
            {
                // Matching is by instrument and venue order id, and the fills
                // are this account's, which no other venue of ours trades.
                let orders: Vec<&LiveOrder> =
                    runner.engine.order_manager.orders().values().collect();
                let unmatched =
                    kuru2_unmatched_own_fills(packet, &venue.instrument, &orders, account_id);
                kuru.hold_fills(unmatched, wall_now_ns);
            } else {
                kuru.prune_expired_held_fills(wall_now_ns);
            }
        }
        if !kuru2 {
            return Ok(Vec::new());
        }
        process_kuru_market_data_order_fills(runner, packet)
            .map_err(|error| CliError::Live(format!("{error:?}")))
    }

    fn sync_positions(&mut self, engine: &StrategyEngine) {
        let wall_now_ns = now_timestamp_ns();
        let orders = engine.order_manager.orders();
        for venue in &mut self.venues {
            if let LiveVenueSlot::Kuru2(kuru) = &mut venue.slot {
                kuru.prune_expired_held_fills(wall_now_ns);
                let position = engine.strategy.position_for_instrument(&venue.instrument);
                let open_ids: BTreeSet<u64> = orders
                    .values()
                    .filter(|order| order.instrument == venue.instrument && order.is_open())
                    .filter_map(|order| {
                        order
                            .venue_order_id
                            .as_ref()
                            .and_then(|id| id.as_str().parse::<u64>().ok())
                    })
                    .collect();
                kuru.sync_tracked_state(position, open_ids);
            }
        }
    }

    fn begin_shutdown(&mut self) {
        MultiLiveVenue::begin_shutdown(self);
    }

    fn shutdown_summary(&self) -> Option<String> {
        let failed = self.failed_venues();
        (!failed.is_empty()).then(|| format!("failed_venues=[{}]", failed.join(",")))
    }

    /// Every venue's sweep, even after one fails.
    fn sweep_after_shutdown(&mut self) -> Result<Option<String>, CliError> {
        let mut swept = Vec::new();
        let mut errors = Vec::new();
        for slot in self.venues_mut() {
            match slot.sweep_after_shutdown() {
                Ok(Some(summary)) => swept.push(summary),
                Ok(None) => {}
                Err(error) => errors.push(error.to_string()),
            }
        }
        if !errors.is_empty() {
            return Err(CliError::Live(errors.join("; ")));
        }
        Ok((!swept.is_empty()).then(|| swept.join(" ")))
    }
}

/// Build every configured venue, in config order, then the strategy. Each
/// venue runs its startup checks and cancels the orders its account already
/// rests before the next is built, and its starting position is read once its
/// cancels have left nothing resting. The strategy starts from those
/// positions, sizing each instrument's reducing orders by its venue's rules.
pub(super) fn live_runtime(
    config: &RuntimeConfig,
    sink: RuntimePostTradeSink,
    prod_strategy_id: u64,
    signal_registry: &SignalRegistry,
    disable_kuru2_reconcile: bool,
) -> Result<LiveRuntime<MultiLiveVenue>, CliError> {
    refuse_shared_signers(config)?;
    let mut venues = Vec::new();
    let mut starting_positions = BTreeMap::new();
    let mut order_rules = BTreeMap::new();
    let mut shutdown_grace = Duration::ZERO;
    for venue_config in &config.venues {
        let instrument = venue_config
            .instrument()
            .cloned()
            .ok_or_else(|| CliError::Live("every venue needs its instrument".into()))?;
        let (mut slot, rules, grace, kuru2_reconcile_meta) = match venue_config {
            VenueConfig::Kuru2(_) => {
                let (venue, rules, grace, primary_rpc, chain_id) = kuru2_live_venue(venue_config)?;
                (
                    LiveVenueSlot::Kuru2(Box::new(venue)),
                    rules,
                    grace,
                    Some((primary_rpc, chain_id)),
                )
            }
            VenueConfig::AftermathPerps(_)
            | VenueConfig::Atlas(_)
            | VenueConfig::Crystal(_)
            | VenueConfig::Perpl(_)
            | VenueConfig::HelloTrade(_)
            | VenueConfig::Hyperliquid(_)
            | VenueConfig::Extended(_)
            | VenueConfig::Kraken(_)
            | VenueConfig::Lighter(_)
            | VenueConfig::Okx(_)
            | VenueConfig::Binance(_)
            | VenueConfig::Bybit(_)
            | VenueConfig::Coinbase(_)
            | VenueConfig::Travix(_)
            | VenueConfig::Polymarket(_)
            | VenueConfig::Univ3(_)
            | VenueConfig::Univ4(_) => {
                let (venue, grace, rules) = build_worker_live_venue(venue_config)?;
                (LiveVenueSlot::Worker(Box::new(venue)), rules, grace, None)
            }
        };
        let venue_positions = venue_starting_positions(venue_config).map_err(CliError::Live)?;
        if let (LiveVenueSlot::Kuru2(kuru), Some((primary_rpc, chain_id))) =
            (&mut slot, kuru2_reconcile_meta)
        {
            if disable_kuru2_reconcile {
                eprintln!(
                    "WARNING: KURU2 in-run reconciliation disabled via --disable-kuru2-reconcile for {instrument}"
                );
            } else {
                let starting_position = venue_positions.get(&instrument).copied().unwrap_or(0.0);
                let params = kuru.inner.client().inner().params().clone();
                let reconciler = super::kuru_live::reconcile::Kuru2Reconciler::start(
                    venue_config,
                    &primary_rpc,
                    chain_id,
                    &params,
                    starting_position,
                )?;
                kuru.attach_reconciler(reconciler);
            }
        }
        starting_positions.extend(venue_positions);
        order_rules.insert(instrument.clone(), rules);
        shutdown_grace = shutdown_grace.max(grace);
        venues.push((instrument, slot));
    }
    let engine = build_strategy_engine_starting_at(
        config,
        signal_registry,
        prod_strategy_id,
        starting_positions,
        order_rules,
    )?;
    let venue = MultiLiveVenue::new(venues)?;
    LiveRuntime::new(
        StrategyRunner::new(engine, venue, sink),
        config,
        shutdown_grace,
    )
}

/// Venues signing with one key must not collide on its nonces: two that send
/// their own transactions would take each other's nonces, and Perpl stops when
/// that happens. Config validation applies the rule to key names; this
/// applies it to the keys they hold, before any venue claims a wallet or
/// reads the chain. A KURU2 venue through Relay sends no transaction, so it
/// may share its key with one that does.
fn refuse_shared_signers(config: &RuntimeConfig) -> Result<(), CliError> {
    if config.venues.len() < 2 {
        return Ok(());
    }
    let mut by_address: BTreeMap<String, Vec<&VenueConfig>> = BTreeMap::new();
    for venue in &config.venues {
        let address = match venue {
            VenueConfig::Kraken(_) => crate::kraken::kraken_account(venue)
                .map_err(|error| CliError::Live(format!("{}: {error}", venue.venue_type())))?,
            VenueConfig::Okx(okx) => {
                let key = strategy_key::from_env_named(okx.api_key_env())
                    .map_err(|error| CliError::Live(format!("Okx: {error}")))?;
                format!("okx:{}", strategy_key::api_key_fingerprint(&key))
            }
            VenueConfig::Binance(binance) => {
                let key = strategy_key::from_env_named(binance.api_key_env())
                    .map_err(|error| CliError::Live(format!("Binance: {error}")))?;
                format!("binance:{}", strategy_key::api_key_fingerprint(&key))
            }
            VenueConfig::Bybit(bybit) => {
                let key = strategy_key::from_env_named(bybit.api_key_env())
                    .map_err(|error| CliError::Live(format!("Bybit: {error}")))?;
                format!("bybit:{}", strategy_key::api_key_fingerprint(&key))
            }
            VenueConfig::AftermathPerps(af) => {
                let (signer, sender_alias) =
                    crate::aftermath_perps::load_sui_signer_for_venue(venue, af)
                        .map_err(|error| CliError::Live(format!("AftermathPerps: {error}")))?;
                let sender = monte_venues::sui::exec::Signer::address(&signer);
                if let Some((_, key_addr)) = sender_alias
                    && key_addr != sender
                {
                    by_address
                        .entry(format!("sui:{key_addr}"))
                        .or_default()
                        .push(venue);
                }
                format!("sui:{sender}")
            }
            VenueConfig::Coinbase(cb) => {
                strategy_key::from_env_named(venue.private_key_env())
                    .map_err(|error| CliError::Live(format!("{}: {error}", venue.venue_type())))?;
                let key_name = crate::coinbase::coinbase_api_key_name(cb)
                    .map_err(|error| CliError::Live(format!("{}: {error}", venue.venue_type())))?;
                format!("coinbase:{}", strategy_key::api_key_fingerprint(&key_name))
            }
            VenueConfig::Extended(ext) => {
                let api_key = strategy_key::from_env_named(ext.api_key_env())
                    .map_err(|error| CliError::Live(format!("Extended: {error}")))?;
                let stark_key = strategy_key::from_env_named(venue.private_key_env())
                    .map_err(|error| CliError::Live(format!("Extended: {error}")))?;
                let signer = monte_venues::extended::signing::StarkSigner::from_hex(&stark_key)
                    .map_err(|error| CliError::Live(format!("Extended: {error}")))?;
                let api_fp = format!("extended:api:{}", strategy_key::api_key_fingerprint(&api_key));
                by_address.entry(api_fp).or_default().push(venue);
                format!(
                    "extended:stark:{}",
                    strategy_key::api_key_fingerprint(&signer.public_key_hex())
                )
            }
            VenueConfig::Polymarket(pm) => {
                let api_key = strategy_key::from_env_named(pm.api_key_env())
                    .map_err(|error| CliError::Live(format!("Polymarket: {error}")))?;
                let priv_key = strategy_key::from_env_named(venue.private_key_env())
                    .map_err(|error| CliError::Live(format!("Polymarket: {error}")))?;
                let signer_addr = strategy_key::address(&priv_key)
                    .map_err(|error| CliError::Live(format!("Polymarket: {error}")))?;
                let api_fp = format!("polymarket:api:{}", strategy_key::api_key_fingerprint(&api_key));
                by_address.entry(api_fp).or_default().push(venue);
                let effective_funder = pm
                    .funder_address
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| signer_addr.to_ascii_lowercase());
                let funder_fp = format!("polymarket:funder:{effective_funder}");
                by_address.entry(funder_fp).or_default().push(venue);
                signer_addr
            }
            _ if venue.signs_with_key() => strategy_key::from_env_named(venue.private_key_env())
                .and_then(|key| strategy_key::address(&key))
                .map_err(|error| CliError::Live(format!("{}: {error}", venue.venue_type())))?,
            _ => continue,
        };
        by_address.entry(address).or_default().push(venue);
    }
    for (address, venues) in by_address {
        let uses: Vec<KeyUse> = venues.iter().map(|venue| venue.key_use()).collect();
        if !KeyUse::can_share(&uses) {
            let names: Vec<_> = venues
                .iter()
                .map(|venue| {
                    let key_env = match venue {
                        VenueConfig::Kraken(kraken) => kraken.api_key_env(),
                        VenueConfig::Okx(okx) => okx.api_key_env(),
                        VenueConfig::Binance(binance) => binance.api_key_env(),
                        VenueConfig::Bybit(bybit) => bybit.api_key_env(),
                        VenueConfig::Coinbase(cb) => cb.api_key_name_env(),
                        VenueConfig::Extended(_) if address.starts_with("extended:stark:") => {
                            venue.private_key_env()
                        }
                        VenueConfig::Extended(ext) => ext.api_key_env(),
                        VenueConfig::Polymarket(pm) if address.starts_with("polymarket:api:") => {
                            pm.api_key_env()
                        }
                        VenueConfig::Polymarket(_) if address.starts_with("polymarket:funder:") => {
                            "funder_address"
                        }
                        _ => venue.private_key_env(),
                    };
                    format!("{} ({key_env})", venue.venue_type())
                })
                .collect();
            return Err(CliError::Live(format!(
                "{} sign with the same key ({address}), and their nonces would collide; give \
                 each venue that sends its own transactions its own wallet",
                names.join(" and ")
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "multi_venue_tests.rs"]
mod tests;
