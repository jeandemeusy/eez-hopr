//! Plain HTTP access to the untrusted beacon node and execution RPCs.

use std::time::Duration;

use alloy_primitives::{Address, B256};
use alloy_rpc_types_eth::EIP1186AccountProofResponse;
use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

use crate::lightclient::{Bootstrap, ChainSpec, Fork, Update};

pub fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("cannot build the HTTP client")
}

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}

pub struct Beacon {
    pub http: reqwest::Client,
    pub url: String,
}

impl Beacon {
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.url.trim_end_matches('/'));
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(|r| r.error_for_status());
        response
            .with_context(|| format!("GET {url}"))?
            .json()
            .await
            .with_context(|| format!("unexpected answer to GET {url}"))
    }

    pub async fn chain_spec(&self) -> Result<ChainSpec> {
        #[derive(Deserialize)]
        struct Genesis {
            genesis_validators_root: B256,
        }
        let genesis: Data<Genesis> = self.get("/eth/v1/beacon/genesis").await?;
        let forks: Data<Vec<Fork>> = self.get("/eth/v1/config/fork_schedule").await?;
        Ok(ChainSpec {
            genesis_validators_root: genesis.data.genesis_validators_root,
            forks: forks.data,
        })
    }

    pub async fn bootstrap(&self, root: B256) -> Result<Bootstrap> {
        let answer: Data<Bootstrap> = self
            .get(&format!("/eth/v1/beacon/light_client/bootstrap/{root}"))
            .await?;
        Ok(answer.data)
    }

    pub async fn updates(&self, start_period: u64, count: u64) -> Result<Vec<Update>> {
        let answer: Vec<Data<Update>> = self
            .get(&format!(
                "/eth/v1/beacon/light_client/updates?start_period={start_period}&count={count}"
            ))
            .await?;
        Ok(answer.into_iter().map(|u| u.data).collect())
    }

    pub async fn finality_update(&self) -> Result<Update> {
        let answer: Data<Update> = self
            .get("/eth/v1/beacon/light_client/finality_update")
            .await?;
        Ok(answer.data)
    }
}

pub struct Execution {
    pub http: reqwest::Client,
    pub url: String,
}

impl Execution {
    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let response = self.http.post(&self.url).json(&body).send().await;
        let mut answer: Value = response
            .and_then(|r| r.error_for_status())
            .with_context(|| format!("{method} on {}", self.url))?
            .json()
            .await
            .with_context(|| format!("unexpected answer to {method}"))?;
        if let Some(error) = answer.get("error") {
            bail!("{method} on {} failed: {error}", self.url);
        }
        match answer.get_mut("result").map(Value::take) {
            Some(result) if !result.is_null() => Ok(result),
            _ => bail!("{method} on {} returned nothing", self.url),
        }
    }

    pub async fn block_number(&self) -> Result<u64> {
        let number = self.call("eth_blockNumber", json!([])).await?;
        let number = number.as_str().context("block number is not a string")?;
        u64::from_str_radix(number.trim_start_matches("0x"), 16).context("invalid block number")
    }

    pub async fn block_by_hash(&self, hash: B256) -> Result<Value> {
        self.call("eth_getBlockByHash", json!([hash, false])).await
    }

    pub async fn proof(
        &self,
        address: Address,
        slots: &[B256],
        block: u64,
    ) -> Result<EIP1186AccountProofResponse> {
        let proof = self
            .call(
                "eth_getProof",
                json!([address, slots, format!("{block:#x}")]),
            )
            .await?;
        serde_json::from_value(proof).context("cannot parse the eth_getProof answer")
    }
}
