//! Recovering a lost connection, an answer that never came, or fills that
//! did not arrive, without stopping the strategy.
//!
//! 1. Reconnect both sockets: the account stream resubscribes after the last
//!    report applied (`afterReportNo`), so the venue replays every order and
//!    fill report missed, once and in order; the trading socket handshakes
//!    again.
//! 2. Settle every write whose answer was lost. A placement is never
//!    resent: if it never reached the venue, a resend would place it now, at
//!    a price chosen for then. It is looked up by its client order ID
//!    instead until found, or until its nonce is too old for the venue to
//!    take, so that it can no longer apply. Found, it was placed; never
//!    found, it never ran and is refused as not sent. A cancel is resent as
//!    its identical bytes over HTTP (`/seq/tx`): the venue applies a
//!    transaction once, and a cancel that ran late cancels nothing it was
//!    not meant to. Writes of the batch never attempted were refused as not
//!    sent when the send failed.
//! 3. Wait for the fills every ended order still expects, from the replay.
//! 4. Check that the account's position is what the fills add up to. A
//!    mismatch means something was missed, and is fatal.
//!
//! While recovering, the strategy's requests are refused as not sent.

use super::super::orders::{Reply, Unanswered, client_order_id_hex, outcome_unknown};
use super::{Session, VENUE, open_account_stream, open_trading_socket};
use crate::live_session::{
    SessionEnd, drain_commands_during_recovery, fatal, position_confirmed,
    reject_command_during_recovery, retry_until_or_shutdown,
};
use crate::worker::now_timestamp_ns;
use futures_util::StreamExt;
use monte_execution::ExecutionError;
use std::time::Duration;
use tokio::time::Instant;

/// How long after its nonce's millisecond a placement may still apply: the
/// venue takes an increasing nonce until it falls 60 s behind its clock,
/// and the host's clock may run up to 10 s ahead; 5 s more for the account
/// reads to catch up. Short in tests, which cannot wait that long.
const NONCE_ADMISSION: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(75)
};

/// Nonce refusals: the transaction did not apply now, but one with its
/// nonce, or a later one, may have.
fn nonce_refusal(code: i64) -> bool {
    matches!(code, 20..=23 | 290)
}

impl Session {
    pub(super) async fn recover(&mut self, reason: String) -> Result<(), SessionEnd> {
        eprintln!("ATLAS connection lost ({reason}); reconnecting");
        let started = Instant::now();
        if drain_commands_during_recovery(&mut self.commands, &self.output, VENUE) {
            return Err(SessionEnd::Shutdown);
        }
        let deadline = started + self.limits.reconnect;
        let account = self.rest.account.clone();
        let reconnect_failed = |error| {
            fatal(ExecutionError::new(format!(
                "ATLAS could not reconnect: {error}"
            )))
        };
        self.account_socket = retry_until_or_shutdown(
            deadline,
            "ATLAS account stream",
            &mut self.commands,
            &self.output,
            VENUE,
            async || open_account_stream(&self.websocket_url, &mut self.orders, &account).await,
        )
        .await
        .ok_or(SessionEnd::Shutdown)?
        .map_err(reconnect_failed)?;
        self.trading_socket = retry_until_or_shutdown(
            deadline,
            "ATLAS trading socket",
            &mut self.commands,
            &self.output,
            VENUE,
            async || open_trading_socket(&self.websocket_url, &self.orders).await,
        )
        .await
        .ok_or(SessionEnd::Shutdown)?
        .map_err(reconnect_failed)?;
        self.account_heard = Instant::now();
        self.trading_heard = Instant::now();
        let unanswered_deadline = Instant::now() + self.limits.settle;
        self.settle_unanswered(unanswered_deadline).await?;
        let settle_deadline = Instant::now() + self.limits.settle;
        self.await_fills(settle_deadline).await?;
        self.confirm_position(settle_deadline).await?;
        self.account_heard = Instant::now();
        self.trading_heard = Instant::now();
        if drain_commands_during_recovery(&mut self.commands, &self.output, VENUE) {
            return Err(SessionEnd::Shutdown);
        }
        self.awaiting_fills_since = None;
        eprintln!(
            "ATLAS reconnected after {:.1}s; position {}",
            started.elapsed().as_secs_f64(),
            self.orders.position_text(self.orders.position())
        );
        Ok(())
    }

    /// Wait one poll while draining replayed account frames, answering
    /// trading-socket pings, and refusing strategy requests; the strategy
    /// dropping the venue ends recovery.
    async fn wait_poll(&mut self) -> Result<(), SessionEnd> {
        let wake = tokio::time::sleep(self.limits.poll);
        tokio::pin!(wake);
        loop {
            tokio::select! {
                biased;
                _ = &mut wake => return Ok(()),
                command = self.commands.recv() => {
                    let Some(command) = command else {
                        return Err(SessionEnd::Shutdown);
                    };
                    reject_command_during_recovery(command, &self.output, VENUE);
                }
                frame = self.account_socket.next() => {
                    match self.on_account_frame(frame).await {
                        Ok(()) => {}
                        Err(SessionEnd::Disconnected(reason)) => {
                            return Err(fatal(ExecutionError::new(format!(
                                "ATLAS account stream lost again while recovering: {reason}"
                            ))));
                        }
                        Err(end) => return Err(end),
                    }
                }
                frame = self.trading_socket.next() => {
                    match self.on_trading_frame(frame).await {
                        Ok(()) => {}
                        Err(SessionEnd::Disconnected(reason)) => {
                            return Err(fatal(ExecutionError::new(format!(
                                "ATLAS trading socket lost again while recovering: {reason}"
                            ))));
                        }
                        Err(end) => return Err(end),
                    }
                }
            }
        }
    }

    /// Settle each write whose answer was lost: a cancel from its resend's
    /// answer, a placement from the venue's record of it.
    async fn settle_unanswered(&mut self, deadline: Instant) -> Result<(), SessionEnd> {
        for unanswered in self.orders.unanswered() {
            match unanswered {
                Unanswered::Cancel {
                    rpc_id,
                    internal_order_id,
                    envelope,
                } => {
                    self.sent_at.remove(&rpc_id);
                    let reply = match self.rest.send_tx(&envelope).await {
                        Ok(reply) => reply,
                        Err(error) => {
                            eprintln!(
                                "ATLAS resend of {internal_order_id}'s cancel failed: {error}"
                            );
                            Reply::Error {
                                code: -10011,
                                message: error,
                            }
                        }
                    };
                    let unsettled = matches!(&reply, Reply::Error { code, .. }
                        if nonce_refusal(*code) || outcome_unknown(*code));
                    let now = now_timestamp_ns();
                    let events = if unsettled {
                        self.orders.settle_lost_cancel(&internal_order_id, now)
                    } else {
                        self.orders.on_reply(rpc_id, reply, now).map_err(fatal)?
                    };
                    self.output.emit_all(events);
                }
                Unanswered::Placement {
                    rpc_id,
                    internal_order_id,
                    client_order_id,
                    signed_ms,
                } => {
                    self.sent_at.remove(&rpc_id);
                    let now_ms = now_timestamp_ns() / 1_000_000;
                    let admitted_for =
                        (signed_ms + NONCE_ADMISSION.as_millis() as u64).saturating_sub(now_ms);
                    let until = deadline.max(Instant::now() + Duration::from_millis(admitted_for));
                    let id = client_order_id_hex(&client_order_id);
                    let record = self.find_order(&id, until).await?;
                    let events = self
                        .orders
                        .settle_lost_placement(
                            &internal_order_id,
                            record.as_ref(),
                            now_timestamp_ns(),
                        )
                        .map_err(fatal)?;
                    self.output.emit_all(events);
                }
            }
        }
        Ok(())
    }

    /// The venue's record of the order placed under `id`, read until it
    /// shows or `deadline` passes: the account read can trail the venue.
    async fn find_order(
        &mut self,
        id: &str,
        deadline: Instant,
    ) -> Result<Option<serde_json::Value>, SessionEnd> {
        loop {
            match self.rest.order_by_client_order_id(id).await {
                Ok(Some(order)) => return Ok(Some(order)),
                Ok(None) if Instant::now() >= deadline => return Ok(None),
                Err(error) if Instant::now() >= deadline => {
                    return Err(fatal(ExecutionError::new(format!(
                        "ATLAS could not read order {id}: {error}"
                    ))));
                }
                _ => self.wait_poll().await?,
            }
        }
    }

    /// Apply the replayed reports until no ended order waits for fills.
    async fn await_fills(&mut self, deadline: Instant) -> Result<(), SessionEnd> {
        while self.orders.awaiting_fills() {
            tokio::select! {
                command = self.commands.recv() => {
                    let Some(command) = command else {
                        return Err(SessionEnd::Shutdown);
                    };
                    reject_command_during_recovery(command, &self.output, VENUE);
                }
                frame = self.account_socket.next() => {
                    match self.on_account_frame(frame).await {
                        Ok(()) => {}
                        Err(SessionEnd::Disconnected(reason)) => {
                            return Err(fatal(ExecutionError::new(format!(
                                "ATLAS account stream lost again while recovering: {reason}"
                            ))));
                        }
                        Err(end) => return Err(end),
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Err(fatal(ExecutionError::new(
                        "ATLAS fills an order's ending promised never arrived",
                    )));
                }
            }
        }
        Ok(())
    }

    /// Check the position the fills add up to against the account's.
    async fn confirm_position(&mut self, deadline: Instant) -> Result<(), SessionEnd> {
        let market_id = self.orders.units().market_id;
        loop {
            let read = self
                .rest
                .position(market_id)
                .await
                .and_then(|text| self.orders.units().reported_quantity(&text));
            let past = Instant::now() >= deadline;
            let orders = &self.orders;
            let confirmed = position_confirmed(
                VENUE,
                read.map(i128::from),
                i128::from(orders.position()),
                past,
                |position| orders.position_text(position as i64),
            )
            .map_err(fatal)?;
            if confirmed {
                return Ok(());
            }
            self.wait_poll().await?;
        }
    }
}
