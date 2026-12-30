//! Stateless validation of one EEZ L2 block, shared by the SP1 guest and the host.
//!
//! This follows the proof signer's path for blocks without native system
//! transactions: decode, recover signers, then `stateless_validation_recovered`
//! with the EEZ EVM configuration.

use std::sync::Arc;

use alloy_consensus::Typed2718;
use alloy_genesis::{ChainConfig, Genesis};
use alloy_primitives::{B256, keccak256};
use alloy_rpc_types_debug::ExecutionWitness;
use eez_l2_evm::EezEvmConfig;
use eez_primitives::{Block, SYSTEM_TX_TYPE};
use reth_chainspec::{ChainSpec, EthereumHardforks};
use reth_primitives_traits::RecoveredBlock;
use serde::{Deserialize, Serialize};
use stateless_reth::stateless_validation_recovered;

/// Private inputs of the guest program.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Input {
    /// Consensus RLP of the block, as returned by `debug_getRawBlock`.
    pub block_rlp: Vec<u8>,
    /// Result of `debug_executionWitness` for the block.
    pub witness: ExecutionWitness,
    /// The `config` object of the L2 genesis, as JSON.
    pub chain_config: Vec<u8>,
}

/// Values committed by the guest program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicValues {
    pub parent_hash: B256,
    pub parent_state_root: B256,
    pub block_hash: B256,
    pub block_number: u64,
    pub post_state_root: B256,
    /// `keccak256` of the chain configuration the block was executed under.
    /// The block hash does not cover it, so a verifier has to pin it.
    pub chain_config_hash: B256,
}

impl PublicValues {
    /// Length of the encoding: five 32 byte words and a big-endian `u64`.
    pub const LEN: usize = 5 * 32 + 8;

    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut out = [0; Self::LEN];
        out[..32].copy_from_slice(self.parent_hash.as_slice());
        out[32..64].copy_from_slice(self.parent_state_root.as_slice());
        out[64..96].copy_from_slice(self.block_hash.as_slice());
        out[96..104].copy_from_slice(&self.block_number.to_be_bytes());
        out[104..136].copy_from_slice(self.post_state_root.as_slice());
        out[136..].copy_from_slice(self.chain_config_hash.as_slice());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::LEN {
            return None;
        }
        let word = |at: usize| B256::from_slice(&bytes[at..at + 32]);
        Some(Self {
            parent_hash: word(0),
            parent_state_root: word(32),
            block_hash: word(64),
            block_number: u64::from_be_bytes(bytes[96..104].try_into().ok()?),
            post_state_root: word(104),
            chain_config_hash: word(136),
        })
    }
}

/// Re-execute the block against its witness and return the values to commit.
pub fn validate(input: Input) -> Result<PublicValues, String> {
    let block = alloy_rlp::decode_exact::<Block>(&input.block_rlp)
        .map_err(|e| format!("invalid block RLP: {e}"))?;
    let number = block.header.number;
    let parent_hash = block.header.parent_hash;
    if block
        .body
        .transactions
        .iter()
        .any(|tx| tx.ty() == SYSTEM_TX_TYPE)
    {
        return Err(format!(
            "block {number} has native system transactions (type {SYSTEM_TX_TYPE:#x}), \
             which this program does not support"
        ));
    }

    let config: ChainConfig = serde_json::from_slice(&input.chain_config)
        .map_err(|e| format!("invalid chain config: {e}"))?;
    let chain_spec = Arc::new(ChainSpec::from_genesis(Genesis {
        config,
        ..Default::default()
    }));
    let evm_config = EezEvmConfig::new_l2(Arc::clone(&chain_spec))
        .map_err(|e| format!("unsupported chain config: {e}"))?;

    let block = if chain_spec.is_homestead_active_at_block(number) {
        RecoveredBlock::try_recover(block)
    } else {
        RecoveredBlock::try_recover_unchecked(block)
    }
    .map_err(|e| format!("block {number} transaction recovery failed: {e}"))?;

    let output = stateless_validation_recovered(block, input.witness, chain_spec, evm_config)
        .map_err(|e| format!("block {number} is invalid: {e}"))?;

    Ok(PublicValues {
        parent_hash,
        parent_state_root: output.pre_state_root,
        block_hash: output.block_hash,
        block_number: number,
        post_state_root: output.post_state_root,
        chain_config_hash: keccak256(&input.chain_config),
    })
}
