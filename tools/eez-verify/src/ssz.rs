//! The few SSZ merkleization rules the light client needs.

use alloy_primitives::B256;
use sha2::{Digest, Sha256};

/// SHA-256 of two concatenated nodes.
pub fn hash_pair(left: B256, right: B256) -> B256 {
    let mut hasher = Sha256::new();
    hasher.update(left);
    hasher.update(right);
    B256::from(<[u8; 32]>::from(hasher.finalize()))
}

/// Root of `chunks`, padded with zero chunks to the next power of two.
pub fn merkleize(chunks: &[B256]) -> B256 {
    let mut layer = chunks.to_vec();
    layer.resize(chunks.len().max(1).next_power_of_two(), B256::ZERO);
    while layer.len() > 1 {
        layer = layer.chunks(2).map(|p| hash_pair(p[0], p[1])).collect();
    }
    layer[0]
}

/// Root of a fixed-length byte vector (also used for addresses and BLS public keys).
pub fn bytes_root(bytes: &[u8]) -> B256 {
    let chunks: Vec<B256> = bytes.chunks(32).map(B256::right_padding_from).collect();
    merkleize(&chunks)
}

/// Chunk of a `uint64`.
pub fn u64_chunk(value: u64) -> B256 {
    B256::right_padding_from(&value.to_le_bytes())
}

/// `is_valid_merkle_branch` of the consensus specs, addressed by generalized index.
pub fn verify_branch(leaf: B256, branch: &[B256], gindex: u64, root: B256) -> bool {
    if gindex == 0 || branch.len() != gindex.ilog2() as usize {
        return false;
    }
    let mut node = leaf;
    for (depth, sibling) in branch.iter().enumerate() {
        node = if (gindex >> depth) & 1 == 1 {
            hash_pair(*sibling, node)
        } else {
            hash_pair(node, *sibling)
        };
    }
    node == root
}
