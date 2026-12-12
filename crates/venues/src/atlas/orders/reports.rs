//! `stream.orders` on `/account/ws`: the account's order and fill reports,
//! numbered by `reportNo`, with heartbeats, snapshots and gap notices.
//!
//! The cursor keeps the highest report number applied, or passed over by
//! the type filter (a heartbeat's `scannedThrough`), so a resubscribe with
//! `afterReportNo` replays exactly what was missed. A frame `seq` that skips,
//! repeats or steps back means the subscription lost frames: the session
//! resubscribes. A `gapNotice` means the venue can no longer replay some
//! reports, and fills among them would be lost: fatal.

use super::AtlasOrders;
use crate::worker::VenueEvent;
use monte_core::Timestamp;
use monte_execution::ExecutionError;
use serde_json::Value;

/// Where the account's report stream stands.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReportCursor {
    /// The highest report number applied or scanned past.
    report_no: Option<u64>,
    /// The last frame `seq` of the current subscription.
    seq: Option<u64>,
    /// The current subscription, once its result came.
    subscription: Option<String>,
}

impl ReportCursor {
    /// `afterReportNo` for a resubscribe: `None` before any report.
    pub(crate) fn resume_after(&self) -> Option<u64> {
        self.report_no
    }

    /// A new subscription `id`: its frames start again at `seq` 1.
    pub(crate) fn subscribed(&mut self, id: String) {
        self.subscription = Some(id);
        self.seq = None;
    }

    fn advance(&mut self, report_no: u64) {
        self.report_no = Some(self.report_no.map_or(report_no, |last| last.max(report_no)));
    }
}

/// What a `stream.orders` frame asks of the session besides its events.
#[derive(Debug)]
pub(crate) enum OrdersFrame {
    Events(Vec<VenueEvent>),
    /// Frames were lost: resubscribe after the cursor.
    Resubscribe(String),
}

fn number(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => text.parse().ok(),
        other => other.as_u64(),
    }
}

impl AtlasOrders {
    /// One `stream.orders` notification's `params`.
    pub(crate) fn on_orders_frame(
        &mut self,
        params: &Value,
        now: Timestamp,
    ) -> Result<OrdersFrame, ExecutionError> {
        let subscription = params["subscriptionId"].as_str();
        let cursor = self.cursor_mut();
        if cursor.subscription.is_some() && subscription != cursor.subscription.as_deref() {
            // A frame of a subscription already replaced.
            return Ok(OrdersFrame::Events(Vec::new()));
        }
        let seq = number(&params["seq"]).ok_or_else(|| {
            ExecutionError::new(format!("ATLAS orders frame without seq: {params}"))
        })?;
        let expected = cursor.seq.map_or(1, |last| last + 1);
        if seq != expected {
            return Ok(OrdersFrame::Resubscribe(format!(
                "ATLAS orders stream seq {seq} after {:?}",
                cursor.seq
            )));
        }
        cursor.seq = Some(seq);
        let data = &params["data"];
        let report_no = number(&data["reportNo"]);
        let fresh = |cursor: &ReportCursor| match (report_no, cursor.report_no) {
            (Some(report_no), Some(last)) => report_no > last,
            _ => true,
        };
        let events = match data["type"].as_str().unwrap_or_default() {
            "fill" if fresh(self.cursor()) => {
                let events = self.on_fill(&data["fill"], now)?;
                if let Some(report_no) = report_no {
                    self.cursor_mut().advance(report_no);
                }
                events
            }
            "order" if fresh(self.cursor()) => {
                let events = self.on_order_report(&data["order"], now)?;
                if let Some(report_no) = report_no {
                    self.cursor_mut().advance(report_no);
                }
                events
            }
            "snapshot" => {
                let mut events = Vec::new();
                for order in data["openOrders"].as_array().into_iter().flatten() {
                    events.extend(self.on_order_report(order, now)?);
                }
                if let Some(report_no) = report_no {
                    self.cursor_mut().advance(report_no);
                }
                events
            }
            "heartbeat" => {
                if let Some(scanned) = number(&data["scannedThrough"]) {
                    self.cursor_mut().advance(scanned);
                }
                Vec::new()
            }
            "gapNotice" => {
                return Err(ExecutionError::new(format!(
                    "ATLAS can no longer replay order reports {}: fills may be lost",
                    data["missing"]
                )));
            }
            "reject" => {
                // The placement's or cancel's own answer carries the refusal.
                eprintln!("ATLAS rejected a transaction: {data}");
                Vec::new()
            }
            _ => Vec::new(),
        };
        Ok(OrdersFrame::Events(events))
    }
}
