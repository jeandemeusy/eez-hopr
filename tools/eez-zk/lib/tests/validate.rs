//! Runs the guest's validation natively on the saved devnet blocks.

use alloy_primitives::{B256, Bytes, U256, keccak256};
use alloy_rpc_types_debug::ExecutionWitness;
use eez_primitives::{Block, EEZL2_ADDRESS, SystemTransaction};
use eez_zk_lib::{Input, PublicValues, validate};
use serde_json::Value;

fn json(name: &str) -> Value {
    let path = format!("{}/../fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn input(number: u64) -> (Input, Value) {
    let block = json(&format!("block-{number}.json"));
    let rlp: Bytes = serde_json::from_value(block["rlp"].clone()).unwrap();
    let witness: ExecutionWitness = serde_json::from_value(block["witness"].clone()).unwrap();
    let input = Input {
        block_rlp: rlp.to_vec(),
        witness,
        chain_config: serde_json::to_vec(&json("l2-genesis.json")["config"]).unwrap(),
    };
    (input, block["header"].clone())
}

#[test]
fn saved_blocks_are_valid() {
    for number in [1, 98, 104, 105, 326] {
        let (input, header) = input(number);
        let values = validate(input).unwrap();
        let reported =
            |name: &str| -> B256 { serde_json::from_value(header[name].clone()).unwrap() };
        assert_eq!(values.block_number, number);
        assert_eq!(values.block_hash, reported("hash"));
        assert_eq!(values.parent_hash, reported("parentHash"));
        assert_eq!(values.post_state_root, reported("stateRoot"));
        assert_eq!(values.parent_state_root, reported("parentStateRoot"));
        assert_eq!(PublicValues::decode(&values.encode()), Some(values));
    }
}

/// A witness may carry nodes the block never reads, so altering one of those
/// changes nothing. Altering any other node must make the block invalid.
#[test]
fn a_tampered_state_node_never_changes_the_result() {
    let (valid, header) = input(105);
    let expected = validate(valid.clone()).unwrap();
    let root: B256 = serde_json::from_value(header["parentStateRoot"].clone()).unwrap();
    for index in 0..valid.witness.state.len() {
        let mut input = valid.clone();
        let mut node = input.witness.state[index].to_vec();
        let is_root = keccak256(&node) == root;
        let middle = node.len() / 2;
        node[middle] ^= 1;
        input.witness.state[index] = node.into();
        if let Ok(values) = validate(input) {
            assert!(!is_root, "tampered root accepted");
            assert_eq!(values, expected, "state node {index}");
        }
    }
}

#[test]
fn native_system_transactions_are_refused() {
    let (mut input, _) = input(98);
    let mut block: Block = alloy_rlp::decode_exact(&input.block_rlp).unwrap();
    block.body.transactions.push(
        SystemTransaction {
            chain_id: 6290,
            source_hash: Default::default(),
            gas_limit: 100_000,
            to: EEZL2_ADDRESS,
            value: U256::ZERO,
            input: Default::default(),
        }
        .into(),
    );
    input.block_rlp = alloy_rlp::encode(&block);
    assert!(
        validate(input)
            .unwrap_err()
            .contains("native system transactions")
    );
}

/// Edit the header until it matches what the execution produces, as a dishonest
/// block producer would. Returns the public values if the block is then accepted.
fn accept_with_a_matching_header(mut input: Input) -> Option<PublicValues> {
    let mut block: Block = alloy_rlp::decode_exact(&input.block_rlp).unwrap();
    // Each round corrects the one header field the previous error names.
    for _ in 0..8 {
        input.block_rlp = alloy_rlp::encode(&block);
        let error = match validate(input.clone()) {
            Ok(values) => return Some(values),
            Err(error) => error,
        };
        // The computed value comes first in each mismatch message.
        let computed = error
            .split(|c: char| !c.is_ascii_alphanumeric())
            .find_map(|word| word.parse::<B256>().ok().filter(|_| word.len() == 66));
        if let Some(gas) = error.split("gas used mismatch: got ").nth(1) {
            block.header.gas_used = gas.split(',').next().unwrap().parse().unwrap();
        } else if let Some(root) = computed.filter(|_| error.contains("receipt root mismatch")) {
            block.header.receipts_root = root;
        } else if let Some(root) = computed.filter(|_| error.contains("state root")) {
            block.header.state_root = root;
        } else if error.contains("bloom") {
            // A failed native call emits no logs.
            block.header.logs_bloom = Default::default();
        } else {
            return None;
        }
    }
    None
}

/// `eez-prover-evm` turns a failed state read inside a native contract into an
/// ordinary halt, so leaving a node out of the witness makes the native call
/// fail instead of making the block unprovable.
#[test]
#[ignore = "fails: eez-prover-evm must report NativeError::Fatal as PrecompileError::Fatal"]
fn a_withheld_state_node_cannot_fail_a_native_call() {
    let (valid, _) = input(105);
    let expected = validate(valid.clone()).unwrap();
    for index in 0..valid.witness.state.len() {
        let mut input = valid.clone();
        input.witness.state.remove(index);
        if let Some(values) = accept_with_a_matching_header(input) {
            assert_eq!(
                values.post_state_root, expected.post_state_root,
                "a different result was accepted without state node {index}"
            );
        }
    }
}
