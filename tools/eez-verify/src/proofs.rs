//! Ethereum state proofs, storage slot layout and L2 header checks.

use alloy_consensus::Header;
use alloy_primitives::{keccak256, Address, B256, U256};
use alloy_rpc_types_eth::EIP1186AccountProofResponse;
use alloy_trie::{proof::verify_proof, Nibbles, TrieAccount, EMPTY_ROOT_HASH, KECCAK_EMPTY};
use anyhow::{anyhow, ensure, Context, Result};

/// `mapping(uint64 => RollupConfig) rollups` of the EEZ registry.
const ROLLUPS_SLOT: u64 = 2;
/// Balance mapping of the native HOPR token.
const BALANCES_SLOT: u64 = 1;
/// Channel mapping of the native channels contract.
const CHANNELS_SLOT: u64 = 0;

fn mapping_slot(key: B256, slot: u64) -> B256 {
    let mut data = [0u8; 64];
    data[..32].copy_from_slice(key.as_slice());
    data[32..].copy_from_slice(&U256::from(slot).to_be_bytes::<32>());
    keccak256(data)
}

/// Slot of `rollups[rollup_id].root`.
pub fn rollup_root_slot(rollup_id: u64) -> B256 {
    let base = mapping_slot(B256::from(U256::from(rollup_id)), ROLLUPS_SLOT);
    B256::from(U256::from_be_bytes(base.0).wrapping_add(U256::from(1)))
}

pub fn balance_slot(holder: Address) -> B256 {
    mapping_slot(holder.into_word(), BALANCES_SLOT)
}

pub fn channel_slot(channel_id: B256) -> B256 {
    mapping_slot(channel_id, CHANNELS_SLOT)
}

pub fn channel_id(source: Address, destination: Address) -> B256 {
    keccak256([source.as_slice(), destination.as_slice()].concat())
}

/// Verifies an `eth_getProof` answer against `state_root` and returns the values of `slots`.
///
/// The address and slots are the ones asked for, never the ones echoed by the RPC.
pub fn verify_storage(
    state_root: B256,
    address: Address,
    slots: &[B256],
    proof: &EIP1186AccountProofResponse,
) -> Result<Vec<U256>> {
    let absent = proof.nonce == 0
        && proof.balance.is_zero()
        && (proof.code_hash == KECCAK_EMPTY || proof.code_hash.is_zero())
        && (proof.storage_hash == EMPTY_ROOT_HASH || proof.storage_hash.is_zero());
    let account = (!absent).then(|| {
        alloy_rlp::encode(TrieAccount {
            nonce: proof.nonce,
            balance: proof.balance,
            storage_root: proof.storage_hash,
            code_hash: proof.code_hash,
        })
    });
    verify_proof(
        state_root,
        Nibbles::unpack(keccak256(address)),
        account,
        &proof.account_proof,
    )
    .map_err(|e| anyhow!("account proof of {address} is invalid: {e}"))?;
    if absent {
        return Ok(vec![U256::ZERO; slots.len()]);
    }

    ensure!(
        proof.storage_proof.len() == slots.len(),
        "expected {} storage proofs, got {}",
        slots.len(),
        proof.storage_proof.len()
    );
    slots
        .iter()
        .zip(&proof.storage_proof)
        .map(|(slot, entry)| {
            let expected = (!entry.value.is_zero()).then(|| alloy_rlp::encode(entry.value));
            verify_proof(
                proof.storage_hash,
                Nibbles::unpack(keccak256(slot)),
                expected,
                &entry.proof,
            )
            .map_err(|e| anyhow!("storage proof of {address} slot {slot} is invalid: {e}"))?;
            Ok(entry.value)
        })
        .collect()
}

/// Rebuilds the L2 header from the RPC block and checks that it hashes to `expected`.
pub fn verify_header(block: &serde_json::Value, expected: B256) -> Result<Header> {
    let header: Header =
        serde_json::from_value(block.clone()).context("cannot parse the L2 block header")?;
    let hash = header.hash_slow();
    ensure!(
        hash == expected,
        "L2 header hashes to {hash}, expected {expected}"
    );
    Ok(header)
}

/// HoprChannels `Channel` struct, packed into one storage word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub balance: U256,
    pub ticket_index: u64,
    pub closure_time: u32,
    pub epoch: u32,
    pub status: u8,
}

impl Channel {
    pub fn decode(word: U256) -> Result<Self> {
        let bytes = word.to_be_bytes::<32>();
        let uint = |range: std::ops::Range<usize>| U256::from_be_slice(&bytes[range]).to::<u64>();
        let status = bytes[6];
        ensure!(status <= 2, "unknown channel status {status}");
        Ok(Self {
            balance: U256::from_be_slice(&bytes[20..32]),
            ticket_index: uint(14..20),
            closure_time: uint(10..14) as u32,
            epoch: uint(7..10) as u32,
            status,
        })
    }

    /// Status spelled as blokli's GraphQL enum.
    pub fn status_name(&self) -> &'static str {
        match self.status {
            1 => "OPEN",
            2 => "PENDINGTOCLOSE",
            _ => "CLOSED",
        }
    }
}
