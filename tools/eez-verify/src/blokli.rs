//! What blokli reports, to compare with the verified values.

use alloy_primitives::{utils::parse_units, Address, B256, U256};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

pub struct Blokli {
    pub http: reqwest::Client,
    pub url: String,
}

/// Blokli's answer and the block it had indexed when answering.
pub struct Answer {
    pub indexed_block: u64,
    pub value: Value,
}

impl Blokli {
    async fn query(&self, field: &str) -> Result<Answer> {
        let query =
            format!("{{ chainInfo {{ ... on ChainInfo {{ blockNumber }} }} answer: {field} }}");
        let mut body: Value = self
            .http
            .post(&self.url)
            .json(&json!({ "query": query }))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .with_context(|| format!("querying blokli at {}", self.url))?
            .json()
            .await
            .context("unexpected answer from blokli")?;
        if let Some(errors) = body.get("errors") {
            bail!("blokli returned errors: {errors}");
        }
        Ok(Answer {
            indexed_block: body["data"]["chainInfo"]["blockNumber"]
                .as_u64()
                .context("blokli did not report its block number")?,
            value: body["data"]["answer"].take(),
        })
    }

    pub async fn balance(&self, holder: Address) -> Result<Answer> {
        self.query(&format!(
            "hoprBalance(address: \"{holder}\") {{ ... on HoprBalance {{ balance }} }}"
        ))
        .await
    }

    pub async fn channel(&self, id: B256) -> Result<Answer> {
        self.query(&format!(
            "channels(concreteChannelId: \"{}\") {{ ... on ChannelsList {{ channels {{ \
             concreteChannelId balance status epoch ticketIndex closureTime }} }} }}",
            alloy_primitives::hex::encode(id)
        ))
        .await
    }
}

/// Parses a balance such as `"3 wxHOPR"` into its 18-decimal base units.
pub fn parse_hopr(balance: &str) -> Result<U256> {
    let amount = balance.split_whitespace().next().context("empty balance")?;
    Ok(parse_units(amount, 18)
        .with_context(|| format!("invalid balance {balance:?}"))?
        .get_absolute())
}
