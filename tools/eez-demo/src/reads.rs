//! Native HOPR state at one block, read through `blokli-client`. The client checks every answer
//! against its storage proofs and the trusted block hash before it returns it.

use std::time::Duration;

use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, anyhow};
use blokli_client::{
    AccountSelector, BlokliQueryClient, ChannelFilter, ChannelSelector,
    eez::{EezClient, VerificationStats},
    types::{Channel as ApiChannel, ChannelStatus as ApiStatus, Token},
};
use eez_hopr_rpc::types::ChannelStatus;
use eez_native::CHANNELS_ADDRESS;
use futures::{StreamExt, TryStreamExt, stream};
use hopr_types::primitive::prelude::{HoprBalance, IntoEndian};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Queries in flight at once.
const PARALLEL: usize = 8;

/// What it took to verify a snapshot.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    /// Decoded state fields that were compared with proven slots.
    pub values: u64,
    pub storage_proofs: u64,
    pub account_proofs: u64,
    pub answers: u64,
    /// Time spent checking proofs, without fetching them.
    pub verify_micros: u128,
}

impl Stats {
    /// What was verified between two snapshots of the statistics of a client.
    fn between(before: &VerificationStats, after: &VerificationStats) -> Self {
        Self {
            values: after.values - before.values,
            storage_proofs: after.storage_proofs - before.storage_proofs,
            account_proofs: after.account_proofs - before.account_proofs,
            answers: after.reads - before.reads,
            verify_micros: after
                .duration
                .saturating_sub(before.duration)
                .max(Duration::ZERO)
                .as_micros(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Account {
    pub key_id: u32,
    pub chain_key: Address,
    pub packet_key: B256,
    pub multiaddr: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Channel {
    pub id: B256,
    pub source: Address,
    pub destination: Address,
    pub balance: U256,
    pub ticket_index: u64,
    pub epoch: u32,
    /// Unix seconds, zero unless the channel is closing.
    pub closure_time: u32,
    pub status: ChannelStatus,
}

/// The chain parameters and fee estimates.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub number: u64,
    pub domain_separator: B256,
    pub max_fee_per_gas: u128,
    pub max_priority_fee_per_gas: u128,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub info: Info,
    pub hash: B256,
    pub state_root: B256,
    pub accounts: Vec<Account>,
    /// Every channel ever opened.
    pub channels: Vec<Channel>,
    /// HOPR balances of the account holders and of the extra addresses asked for.
    pub balances: Vec<(Address, U256)>,
    /// HOPR held by the channels contract.
    pub escrow: U256,
    pub stats: Stats,
}

impl Snapshot {
    pub fn balance(&self, address: Address) -> U256 {
        self.balances
            .iter()
            .find(|(a, _)| *a == address)
            .map_or(U256::ZERO, |(_, balance)| *balance)
    }

    pub fn open_channels(&self) -> usize {
        self.channels
            .iter()
            .filter(|c| c.status != ChannelStatus::Closed)
            .count()
    }

    pub fn locked(&self) -> U256 {
        self.channels.iter().map(|c| c.balance).sum()
    }
}

fn wei(amount: &str) -> Result<U256> {
    let amount: HoprBalance = amount
        .parse()
        .map_err(|e| anyhow!("amount {amount}: {e}"))?;
    Ok(U256::from_be_bytes(amount.amount().to_be_bytes()))
}

fn bytes32(hex: &str) -> Result<B256> {
    hex.parse().with_context(|| format!("not 32 bytes: {hex}"))
}

/// The chain info of the block the client reads.
pub async fn info(client: &EezClient) -> Result<Info> {
    let info = client.query_chain_info().await?;
    let fee = |fee: Option<String>| {
        fee.context("no fee estimate")?
            .parse::<u128>()
            .context("fee")
    };
    Ok(Info {
        number: u64::try_from(info.block_number)?,
        domain_separator: bytes32(&info.channel_dst.context("no domain separator")?)?,
        max_fee_per_gas: fee(info.max_fee_per_gas)?,
        max_priority_fee_per_gas: fee(info.max_priority_fee_per_gas)?,
    })
}

fn channel(c: ApiChannel, accounts: &[Account]) -> Result<Channel> {
    let chain_key = |key_id: i32| {
        accounts
            .iter()
            .find(|a| i64::from(a.key_id) == i64::from(key_id))
            .map(|a| a.chain_key)
            .with_context(|| format!("no account with key id {key_id}"))
    };
    let closure_time = match c.closure_time {
        Some(time) => OffsetDateTime::parse(&time.0, &Rfc3339)?.unix_timestamp(),
        None => 0,
    };
    Ok(Channel {
        id: bytes32(&c.concrete_channel_id)?,
        source: chain_key(c.source)?,
        destination: chain_key(c.destination)?,
        balance: wei(&c.balance.0)?,
        ticket_index: c.ticket_index.0.parse()?,
        epoch: u32::try_from(c.epoch)?,
        closure_time: u32::try_from(closure_time)?,
        status: match c.status {
            ApiStatus::Closed => ChannelStatus::Closed,
            ApiStatus::Open => ChannelStatus::Open,
            ApiStatus::PendingToClose => ChannelStatus::PendingToClose,
            _ => anyhow::bail!("unknown channel status"),
        },
    })
}

/// Reads the state at the block of the client's tag. All queries read that one block.
///
/// `block` overrides the block, for a tier that the client has no tag for.
pub async fn snapshot(
    client: &EezClient,
    block: Option<u64>,
    extra: &[Address],
) -> Result<Snapshot> {
    let before = client.verification_stats();
    let number = match block {
        Some(number) => number,
        None => info(client).await?.number,
    };
    let client = client.at_block(number);
    let info = info(&client).await?;

    let count = client.count_accounts(AccountSelector::Any).await?;
    let accounts: Vec<Account> = stream::iter(0..count)
        .map(|key_id| {
            let client = client.clone();
            async move { client.query_accounts(AccountSelector::KeyId(key_id)).await }
        })
        .buffered(PARALLEL)
        .map_err(anyhow::Error::from)
        .and_then(|found| async move {
            let account = found.into_iter().next().context("account is missing")?;
            Ok(Account {
                key_id: u32::try_from(account.keyid)?,
                chain_key: account.chain_key.parse().context("chain key")?,
                packet_key: bytes32(&account.packet_key)?,
                multiaddr: account.multi_addresses.into_iter().next(),
            })
        })
        .try_collect()
        .await?;

    // The API lists channels by one of their parties.
    let key_ids: Vec<u32> = accounts.iter().map(|a| a.key_id).collect();
    let lists: Vec<_> = stream::iter(key_ids)
        .map(|key_id| {
            let client = client.clone();
            async move {
                client
                    .query_channels(ChannelSelector {
                        filter: Some(ChannelFilter::SourceKeyId(key_id)),
                        ..Default::default()
                    })
                    .await
            }
        })
        .buffered(PARALLEL)
        .try_collect()
        .await?;
    let channels = lists
        .into_iter()
        .flat_map(|list| list.channels)
        .map(|c| channel(c, &accounts))
        .collect::<Result<Vec<_>>>()?;

    let mut holders: Vec<Address> = accounts
        .iter()
        .map(|a| a.chain_key)
        .chain(extra.iter().copied())
        .chain([CHANNELS_ADDRESS])
        .collect();
    holders.sort_unstable();
    holders.dedup();
    // Owned by each query, which borrows it.
    let answers: Vec<_> = stream::iter(holders.clone())
        .map(|address| {
            let client = client.clone();
            async move {
                client
                    .query_token_balance(&address.into_array(), Token::WxHOPR)
                    .await
            }
        })
        .buffered(PARALLEL)
        .try_collect()
        .await?;
    let balances = holders
        .into_iter()
        .zip(answers)
        .map(|(address, answer)| Ok((address, wei(&answer.balance.0)?)))
        .collect::<Result<Vec<_>>>()?;
    let escrow = balances
        .iter()
        .find(|(a, _)| *a == CHANNELS_ADDRESS)
        .map_or(U256::ZERO, |(_, b)| *b);

    let after = client.verification_stats();
    let last = after.last_read.context("nothing was verified")?;
    Ok(Snapshot {
        info,
        hash: B256::from(last.block_hash),
        state_root: B256::from(last.state_root),
        accounts,
        channels,
        balances,
        escrow,
        stats: Stats::between(&before, &after),
    })
}
