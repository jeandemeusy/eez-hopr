//! Native HOPR state at one block, read through `hopr_*`. Every value in a [`Snapshot`] has been
//! checked against its storage proofs and the trusted block hash.

use std::{collections::BTreeSet, time::Instant};

use alloy_primitives::{Address, B256, U256};
use alloy_rpc_types_eth::EIP1186AccountProofResponse;
use anyhow::{Result, anyhow};
use eez_hopr_rpc::{
    types::{Account, Balance, ChainInfo, ChannelItem, ChannelStatus, List},
    verify::{
        Trusted, VerifyError, verify_account_list, verify_all_channels, verify_balance,
        verify_chain_info,
    },
};
use eez_native::CHANNELS_ADDRESS;
use futures::{StreamExt, TryStreamExt, stream};
use serde_json::json;

use crate::rpc::Rpc;

/// Entries asked for per list request, the most the node serves.
const PAGE: u64 = 100;

/// What it took to verify a snapshot.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    /// Decoded state fields that were compared with proven slots.
    pub values: usize,
    pub storage_proofs: usize,
    pub account_proofs: usize,
    pub answers: usize,
    /// Time spent checking proofs, without fetching them.
    pub verify_micros: u128,
}

impl Stats {
    fn check(
        &mut self,
        proofs: &[EIP1186AccountProofResponse],
        values: usize,
        verify: impl FnOnce() -> Result<(), VerifyError>,
    ) -> Result<()> {
        let started = Instant::now();
        verify().map_err(|error| anyhow!("verification failed: {error}"))?;
        self.verify_micros += started.elapsed().as_micros();
        self.values += values;
        self.answers += 1;
        self.account_proofs += proofs.len();
        self.storage_proofs += proofs.iter().map(|p| p.storage_proof.len()).sum::<usize>();
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub number: u64,
    pub hash: B256,
    pub state_root: B256,
    pub domain_separator: B256,
    pub total_supply: U256,
    pub accounts: Vec<Account>,
    /// Every channel ever opened.
    pub channels: Vec<ChannelItem>,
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
            .filter(|c| c.data.status != ChannelStatus::Closed)
            .count()
    }

    pub fn locked(&self) -> U256 {
        self.channels.iter().map(|c| c.data.balance).sum()
    }
}

/// Reads and verifies the state of block `number`, whose hash is trusted to be `hash`.
///
/// With `tamper`, one byte of one storage proof value is flipped before verification, which has to
/// make it fail.
pub async fn snapshot(
    rpc: &Rpc,
    chain_id: u64,
    number: u64,
    hash: B256,
    extra: &[Address],
    tamper: bool,
) -> Result<Snapshot> {
    let at = format!("{number:#x}");
    let trusted = Trusted::Hash(hash);
    let mut stats = Stats::default();

    let mut info: ChainInfo = rpc.call("hopr_chainInfo", json!([at])).await?;
    if tamper
        && let Some(slot) = info
            .proof
            .get_mut(1)
            .and_then(|p| p.storage_proof.get_mut(0))
    {
        slot.value ^= U256::from(1);
    }
    stats.check(&info.proof, 3, || {
        verify_chain_info(&info, trusted, chain_id)
    })?;

    let mut accounts = Vec::new();
    let mut from = 0;
    loop {
        let list: List<Account> = rpc
            .call("hopr_listAccounts", json!([from, PAGE, at]))
            .await?;
        // Key id, chain key, packet key and multiaddress of each.
        stats.check(&list.proof, 1 + 4 * list.items.len(), || {
            verify_account_list(&list, trusted, from, PAGE)
        })?;
        accounts.extend(list.items);
        from += PAGE;
        if from >= list.total {
            break;
        }
    }

    let mut channels = Vec::new();
    let mut from = 0;
    loop {
        let list: List<ChannelItem> = rpc
            .call("hopr_listAllChannels", json!([from, PAGE, at]))
            .await?;
        // Parties, balance, ticket index, closure time, epoch and status of each.
        stats.check(&list.proof, 1 + 7 * list.items.len(), || {
            verify_all_channels(&list, trusted, from, PAGE)
        })?;
        channels.extend(list.items);
        from += PAGE;
        if from >= list.total {
            break;
        }
    }

    let holders: BTreeSet<Address> = accounts
        .iter()
        .map(|a| a.chain_key)
        .chain(extra.iter().copied())
        .chain([CHANNELS_ADDRESS])
        .collect();
    let answers: Vec<(Address, Balance)> = stream::iter(holders)
        .map(|address| {
            let at = &at;
            async move {
                rpc.call("hopr_getBalance", json!([address, at]))
                    .await
                    .map(|balance| (address, balance))
            }
        })
        .buffered(4)
        .try_collect()
        .await?;
    let mut balances = Vec::with_capacity(answers.len());
    for (address, balance) in answers {
        stats.check(&balance.proof, 1, || {
            verify_balance(&balance, trusted, address)
        })?;
        balances.push((address, balance.balance));
    }
    let escrow = balances
        .iter()
        .find(|(a, _)| *a == CHANNELS_ADDRESS)
        .map_or(U256::ZERO, |(_, b)| *b);

    Ok(Snapshot {
        number,
        hash,
        state_root: info.block.state_root,
        domain_separator: info.domain_separator,
        total_supply: info.total_supply,
        accounts,
        channels,
        balances,
        escrow,
        stats,
    })
}
