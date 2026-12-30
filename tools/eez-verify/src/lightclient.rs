//! Altair light-client sync protocol, restricted to the Electra/Fulu forks with the mainnet preset.
//!
//! Everything received from the beacon node is untrusted; the only anchor is the checkpoint root.

use alloy_primitives::{Bytes, B256, U256};
use anyhow::{bail, ensure, Context, Result};
use blst::{min_pk, BLST_ERROR};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};

use crate::ssz::{bytes_root, merkleize, u64_chunk, verify_branch};

pub const SLOTS_PER_EPOCH: u64 = 32;
pub const SLOTS_PER_PERIOD: u64 = SLOTS_PER_EPOCH * 256;
pub const SYNC_COMMITTEE_SIZE: usize = 512;
pub const FINALIZED_ROOT_GINDEX: u64 = 169;
pub const CURRENT_SYNC_COMMITTEE_GINDEX: u64 = 86;
pub const NEXT_SYNC_COMMITTEE_GINDEX: u64 = 87;
pub const EXECUTION_PAYLOAD_GINDEX: u64 = 25;
const DOMAIN_SYNC_COMMITTEE: [u8; 4] = [7, 0, 0, 0];
const BLS_DST: &[u8] = b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_";

/// Decimal string, as the beacon API encodes integers.
mod dec {
    use super::*;

    pub fn deserialize<'de, D: Deserializer<'de>, T: std::str::FromStr>(d: D) -> Result<T, D::Error>
    where
        T::Err: std::fmt::Display,
    {
        String::deserialize(d)?.parse().map_err(D::Error::custom)
    }

    pub fn serialize<S: Serializer, T: std::fmt::Display>(v: &T, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(v)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BeaconHeader {
    #[serde(with = "dec")]
    pub slot: u64,
    #[serde(with = "dec")]
    pub proposer_index: u64,
    pub parent_root: B256,
    pub state_root: B256,
    pub body_root: B256,
}

impl BeaconHeader {
    pub fn root(&self) -> B256 {
        merkleize(&[
            u64_chunk(self.slot),
            u64_chunk(self.proposer_index),
            self.parent_root,
            self.state_root,
            self.body_root,
        ])
    }
}

/// Execution payload header with the Deneb field set.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionHeader {
    pub parent_hash: B256,
    pub fee_recipient: alloy_primitives::Address,
    pub state_root: B256,
    pub receipts_root: B256,
    pub logs_bloom: Bytes,
    pub prev_randao: B256,
    #[serde(with = "dec")]
    pub block_number: u64,
    #[serde(with = "dec")]
    pub gas_limit: u64,
    #[serde(with = "dec")]
    pub gas_used: u64,
    #[serde(with = "dec")]
    pub timestamp: u64,
    pub extra_data: Bytes,
    #[serde(with = "dec")]
    pub base_fee_per_gas: U256,
    pub block_hash: B256,
    pub transactions_root: B256,
    pub withdrawals_root: B256,
    #[serde(with = "dec")]
    pub blob_gas_used: u64,
    #[serde(with = "dec")]
    pub excess_blob_gas: u64,
}

impl ExecutionHeader {
    fn root(&self) -> Result<B256> {
        ensure!(self.logs_bloom.len() == 256, "logs_bloom is not 256 bytes");
        ensure!(
            self.extra_data.len() <= 32,
            "extra_data longer than 32 bytes"
        );
        let extra_data = crate::ssz::hash_pair(
            bytes_root(&self.extra_data),
            u64_chunk(self.extra_data.len() as u64),
        );
        Ok(merkleize(&[
            self.parent_hash,
            bytes_root(self.fee_recipient.as_slice()),
            self.state_root,
            self.receipts_root,
            bytes_root(&self.logs_bloom),
            self.prev_randao,
            u64_chunk(self.block_number),
            u64_chunk(self.gas_limit),
            u64_chunk(self.gas_used),
            u64_chunk(self.timestamp),
            extra_data,
            B256::from(self.base_fee_per_gas.to_le_bytes::<32>()),
            self.block_hash,
            self.transactions_root,
            self.withdrawals_root,
            u64_chunk(self.blob_gas_used),
            u64_chunk(self.excess_blob_gas),
        ]))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LightClientHeader {
    pub beacon: BeaconHeader,
    pub execution: ExecutionHeader,
    pub execution_branch: Vec<B256>,
}

impl LightClientHeader {
    /// Checks that the execution header is part of the beacon block.
    pub fn verify_execution(&self) -> Result<()> {
        ensure!(
            verify_branch(
                self.execution.root()?,
                &self.execution_branch,
                EXECUTION_PAYLOAD_GINDEX,
                self.beacon.body_root
            ),
            "execution branch does not match the beacon body root (slot {})",
            self.beacon.slot
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncCommittee {
    pub pubkeys: Vec<Bytes>,
    pub aggregate_pubkey: Bytes,
}

impl SyncCommittee {
    pub fn root(&self) -> Result<B256> {
        ensure!(
            self.pubkeys.len() == SYNC_COMMITTEE_SIZE,
            "sync committee has {} members, expected {SYNC_COMMITTEE_SIZE}",
            self.pubkeys.len()
        );
        ensure!(
            self.pubkeys
                .iter()
                .chain([&self.aggregate_pubkey])
                .all(|k| k.len() == 48),
            "sync committee public key is not 48 bytes"
        );
        let keys: Vec<B256> = self.pubkeys.iter().map(|k| bytes_root(k)).collect();
        Ok(merkleize(&[
            merkleize(&keys),
            bytes_root(&self.aggregate_pubkey),
        ]))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncAggregate {
    pub sync_committee_bits: Bytes,
    pub sync_committee_signature: Bytes,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bootstrap {
    pub header: LightClientHeader,
    pub current_sync_committee: SyncCommittee,
    pub current_sync_committee_branch: Vec<B256>,
}

/// A `LightClientUpdate`; a finality update is the same without the next sync committee.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Update {
    pub attested_header: LightClientHeader,
    #[serde(default)]
    pub next_sync_committee: Option<SyncCommittee>,
    #[serde(default)]
    pub next_sync_committee_branch: Option<Vec<B256>>,
    pub finalized_header: LightClientHeader,
    pub finality_branch: Vec<B256>,
    pub sync_aggregate: SyncAggregate,
    #[serde(with = "dec")]
    pub signature_slot: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fork {
    pub current_version: Bytes,
    #[serde(with = "dec")]
    pub epoch: u64,
}

/// Signing context. Taken from the untrusted node: a wrong value can only make verification fail.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChainSpec {
    pub genesis_validators_root: B256,
    pub forks: Vec<Fork>,
}

impl ChainSpec {
    fn domain(&self, signature_slot: u64) -> Result<B256> {
        let epoch = (signature_slot.max(1) - 1) / SLOTS_PER_EPOCH;
        // several forks can share an epoch; the schedule lists them in order, so the last wins
        let fork = self
            .forks
            .iter()
            .filter(|f| f.epoch <= epoch)
            .max_by_key(|f| f.epoch)
            .context("no fork scheduled for the signature epoch")?;
        ensure!(
            fork.current_version.len() == 4,
            "fork version is not 4 bytes"
        );
        let fork_data_root = merkleize(&[
            B256::right_padding_from(&fork.current_version),
            self.genesis_validators_root,
        ]);
        let mut domain = [0u8; 32];
        domain[..4].copy_from_slice(&DOMAIN_SYNC_COMMITTEE);
        domain[4..].copy_from_slice(&fork_data_root[..28]);
        Ok(domain.into())
    }
}

/// Verifies the aggregate signature over the attested header; returns the participant count.
pub fn verify_sync_aggregate(
    committee: &SyncCommittee,
    update: &Update,
    spec: &ChainSpec,
) -> Result<usize> {
    let aggregate = &update.sync_aggregate;
    let bits = &aggregate.sync_committee_bits;
    ensure!(
        bits.len() == SYNC_COMMITTEE_SIZE / 8,
        "sync committee bits have the wrong length"
    );
    ensure!(
        committee.pubkeys.len() == SYNC_COMMITTEE_SIZE,
        "wrong sync committee size"
    );

    let keys = committee
        .pubkeys
        .iter()
        .enumerate()
        .filter(|(i, _)| (bits[i / 8] >> (i % 8)) & 1 == 1)
        .map(|(_, k)| {
            min_pk::PublicKey::key_validate(k)
                .map_err(|e| anyhow::anyhow!("invalid sync committee public key: {e:?}"))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        keys.len() * 3 >= SYNC_COMMITTEE_SIZE * 2,
        "only {}/{SYNC_COMMITTEE_SIZE} sync committee members signed, need two thirds",
        keys.len()
    );

    let signing_root = merkleize(&[
        update.attested_header.beacon.root(),
        spec.domain(update.signature_slot)?,
    ]);
    let signature = min_pk::Signature::uncompress(&aggregate.sync_committee_signature)
        .map_err(|e| anyhow::anyhow!("invalid sync committee signature encoding: {e:?}"))?;
    let refs: Vec<&min_pk::PublicKey> = keys.iter().collect();
    let result = signature.fast_aggregate_verify(true, signing_root.as_slice(), BLS_DST, &refs);
    if result != BLST_ERROR::BLST_SUCCESS {
        bail!("sync committee signature does not verify: {result:?}");
    }
    Ok(keys.len())
}

fn verify_finality(update: &Update) -> Result<()> {
    let finalized = &update.finalized_header.beacon;
    let attested = &update.attested_header.beacon;
    ensure!(
        update.signature_slot > attested.slot && attested.slot >= finalized.slot,
        "update slots are inconsistent"
    );
    // the specs use a zero leaf while only genesis is finalized
    let leaf = if finalized.slot == 0 {
        B256::ZERO
    } else {
        finalized.root()
    };
    ensure!(
        verify_branch(
            leaf,
            &update.finality_branch,
            FINALIZED_ROOT_GINDEX,
            attested.state_root
        ),
        "finality branch does not match the attested state root"
    );
    Ok(())
}

/// The light-client store: a verified checkpoint and the sync committee of its current period.
#[derive(Clone, Debug)]
pub struct LightClient {
    pub checkpoint_slot: u64,
    pub period: u64,
    committee: SyncCommittee,
    spec: ChainSpec,
}

/// What a verified finality update establishes.
#[derive(Clone, Debug)]
pub struct Finalized {
    pub header: LightClientHeader,
    pub participants: usize,
    pub signature_slot: u64,
}

impl LightClient {
    /// Anchors the client at the trusted `checkpoint` block root.
    pub fn bootstrap(checkpoint: B256, bootstrap: &Bootstrap, spec: ChainSpec) -> Result<Self> {
        let header = &bootstrap.header.beacon;
        ensure!(
            header.root() == checkpoint,
            "bootstrap header hashes to {}, not to the checkpoint {checkpoint}",
            header.root()
        );
        ensure!(
            verify_branch(
                bootstrap.current_sync_committee.root()?,
                &bootstrap.current_sync_committee_branch,
                CURRENT_SYNC_COMMITTEE_GINDEX,
                header.state_root
            ),
            "current sync committee branch does not match the checkpoint state root"
        );
        Ok(Self {
            checkpoint_slot: header.slot,
            period: header.slot / SLOTS_PER_PERIOD,
            committee: bootstrap.current_sync_committee.clone(),
            spec,
        })
    }

    /// Moves to the next period with the update of the current one.
    pub fn rotate(&mut self, update: &Update) -> Result<()> {
        ensure!(
            update.attested_header.beacon.slot / SLOTS_PER_PERIOD == self.period
                && update.finalized_header.beacon.slot / SLOTS_PER_PERIOD == self.period
                && update.signature_slot / SLOTS_PER_PERIOD == self.period,
            "update does not belong to sync committee period {}",
            self.period
        );
        verify_sync_aggregate(&self.committee, update, &self.spec)?;
        verify_finality(update)?;
        let next = update
            .next_sync_committee
            .as_ref()
            .context("update has no next committee")?;
        let branch = update
            .next_sync_committee_branch
            .as_ref()
            .context("update has no next committee branch")?;
        ensure!(
            verify_branch(
                next.root()?,
                branch,
                NEXT_SYNC_COMMITTEE_GINDEX,
                update.attested_header.beacon.state_root
            ),
            "next sync committee branch does not match the attested state root"
        );
        self.committee = next.clone();
        self.period += 1;
        Ok(())
    }

    /// Verifies a finality update signed by the committee of the current period.
    pub fn verify_finality_update(&self, update: &Update) -> Result<Finalized> {
        ensure!(
            update.signature_slot / SLOTS_PER_PERIOD == self.period,
            "finality update is signed in period {}, the client is at period {}",
            update.signature_slot / SLOTS_PER_PERIOD,
            self.period
        );
        let participants = verify_sync_aggregate(&self.committee, update, &self.spec)?;
        verify_finality(update)?;
        ensure!(
            update.finalized_header.beacon.slot >= self.checkpoint_slot
                && update.finalized_header.beacon.slot > 0,
            "finalized slot {} is older than the checkpoint slot {}",
            update.finalized_header.beacon.slot,
            self.checkpoint_slot
        );
        update.finalized_header.verify_execution()?;
        Ok(Finalized {
            header: update.finalized_header.clone(),
            participants,
            signature_slot: update.signature_slot,
        })
    }
}
