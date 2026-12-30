//! Minimal JSON-RPC over HTTP, for what `blokli-client` has no equivalent of: logs, L1 and
//! lookups of a block by hash.

use std::time::Duration;

use alloy_primitives::{B256, U64};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Rpc {
    client: reqwest::Client,
    url: String,
}

/// The fields of a block the demo reads.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Head {
    pub hash: B256,
}

impl Rpc {
    pub fn new(url: &str) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            client,
            url: url.to_owned(),
        })
    }

    pub async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        let mut response: Value = self
            .client
            .post(&self.url)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("{method}: {} unreachable", self.url))?
            .json()
            .await?;
        if let Some(error) = response.get("error") {
            bail!("{method}: {error}");
        }
        serde_json::from_value(response["result"].take())
            .with_context(|| format!("{method}: unexpected answer"))
    }

    pub async fn number(&self) -> Result<u64> {
        Ok(self.call::<U64>("eth_blockNumber", json!([])).await?.to())
    }

    /// The block for a tag or hex number, `None` if the node has none.
    pub async fn head(&self, selector: &str) -> Result<Option<Head>> {
        self.call("eth_getBlockByNumber", json!([selector, false]))
            .await
    }
}
