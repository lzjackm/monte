//! ATLAS's HTTP JSON-RPC for one account: reads on `/account/rpc`, and
//! signed writes on `/seq/tx` (startup's and shutdown's cancels, and
//! resending a write whose websocket answer was lost).

use super::super::orders::{Reply, send_raw_hex};
use super::super::{rpc_body, rpc_result};
use super::HANDSHAKE_TIMEOUT;
use crate::live_session::post_json;
use serde_json::{Value, json};

pub(crate) struct Rest {
    client: reqwest::Client,
    api_url: String,
    /// The account traded, `0x` and lowercase hex.
    pub(crate) account: String,
}

impl Rest {
    pub(crate) fn new(api_url: &str, account: String) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(HANDSHAKE_TIMEOUT)
            .build()
            .map_err(|error| format!("cannot build the ATLAS HTTP client: {error}"))?;
        Ok(Self {
            client,
            api_url: api_url.trim_end_matches('/').to_owned(),
            account,
        })
    }

    /// `method` on `/account/rpc` with named `params`: its result.
    pub(crate) async fn account_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let url = format!("{}/account/rpc", self.api_url);
        let reply = post_json(
            &self.client,
            &url,
            &format!("ATLAS {method}"),
            rpc_body(method, params),
        )
        .await?;
        rpc_result(method, reply)
    }

    /// Send a signed envelope over `/seq/tx`: the venue's answer.
    pub(crate) async fn send_tx(&self, envelope_hex: &str) -> Result<Reply, String> {
        let url = format!("{}/seq/tx", self.api_url);
        // Every answer but an edge limit is HTTP 200; a 429 or 503 still
        // carries the JSON-RPC error.
        let response = self
            .client
            .post(&url)
            .header("content-type", "application/json")
            .body(send_raw_hex(1, envelope_hex))
            .send()
            .await
            .map_err(|error| format!("ATLAS /seq/tx: {error}"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| format!("ATLAS /seq/tx: {error}"))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|error| format!("ATLAS /seq/tx answered {status} ({error}): {text}"))?;
        Reply::from_response(&body)
            .ok_or_else(|| format!("ATLAS /seq/tx answered {status} without a result: {text}"))
    }

    /// The instruction key's binding to the account, from `atlas.getKeys`:
    /// refused unless it is bound with the Full scope and increasing nonces.
    pub(crate) async fn check_key(&self, key: &str) -> Result<(), String> {
        let keys = self
            .account_rpc("atlas.getKeys", json!({"accountAddress": self.account}))
            .await?;
        let binding = keys["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|info| {
                info["instructionKey"]
                    .as_str()
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                    == Some(key)
            })
            .flat_map(|info| info["bindings"].as_array().into_iter().flatten())
            .find(|binding| {
                binding["accountAddress"]
                    .as_str()
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                    == Some(self.account.as_str())
            })
            .ok_or_else(|| {
                format!(
                    "ATLAS instruction key {key} is not bound to account {}; the owner binds it \
                     with setInstructionKey (see atlas_bind_key)",
                    self.account
                )
            })?;
        if binding["scope"] != "INSTRUCTION_KEY_SCOPE_FULL" {
            return Err(format!(
                "ATLAS key {key} is bound with scope {}, not INSTRUCTION_KEY_SCOPE_FULL",
                binding["scope"]
            ));
        }
        if binding["nonceMode"] != "INCREASING" {
            return Err(format!(
                "ATLAS key {key} is bound with nonce mode {}, not INCREASING",
                binding["nonceMode"]
            ));
        }
        Ok(())
    }

    /// Every order the account rests, on every market.
    pub(crate) async fn open_orders(&self) -> Result<Vec<Value>, String> {
        let mut orders = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = std::collections::HashSet::new();
        loop {
            let mut params = json!({"accountAddress": self.account, "limit": 500});
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let page = self.account_rpc("atlas.getOpenOrders", params).await?;
            let rows = page["rows"]
                .as_array()
                .ok_or_else(|| format!("ATLAS getOpenOrders: unexpected reply {page}"))?;
            orders.extend(rows.iter().cloned());
            match page["nextCursor"].as_str() {
                Some(next) if !next.is_empty() => {
                    if !seen_cursors.insert(next.to_owned()) {
                        return Err(format!(
                            "ATLAS getOpenOrders: repeated nextCursor {next}"
                        ));
                    }
                    cursor = Some(next.to_owned());
                }
                _ => return Ok(orders),
            }
        }
    }

    /// The account's signed position on `market_id`, as text; `"0"` when
    /// it holds none.
    pub(crate) async fn position(&self, market_id: u64) -> Result<String, String> {
        let positions = self
            .account_rpc(
                "atlas.getPositions",
                json!({"accountAddress": self.account, "marketId": market_id}),
            )
            .await?;
        let rows = positions
            .as_array()
            .ok_or_else(|| format!("ATLAS getPositions: unexpected reply {positions}"))?;
        let Some(row) = rows
            .iter()
            .find(|row| row["marketId"].as_u64() == Some(market_id))
        else {
            return Ok("0".to_owned());
        };
        row["size"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("ATLAS getPositions: position row without size: {row}"))
    }

    /// The newest order placed under client order ID `id`, or `None`.
    pub(crate) async fn order_by_client_order_id(&self, id: &str) -> Result<Option<Value>, String> {
        let order = self
            .account_rpc(
                "atlas.getOrderByClOrdId",
                json!({"accountAddress": self.account, "clOrdId": id}),
            )
            .await?;
        Ok((!order.is_null()).then_some(order))
    }
}
