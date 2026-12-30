//! Checks against data recorded from the devnet, and tampered copies of it.

use alloy_primitives::{address, b256, Address, Bytes, B256, U256};
use alloy_rpc_types_eth::EIP1186AccountProofResponse;
use eez_verify::{
    blokli::parse_hopr,
    lightclient::{
        verify_sync_aggregate, BeaconHeader, Bootstrap, ChainSpec, LightClient, SyncAggregate,
        SyncCommittee, Update, SLOTS_PER_PERIOD,
    },
    proofs::{self, Channel},
    ssz::{hash_pair, merkleize, verify_branch},
};
use serde::Deserialize;
use serde_json::Value;

const ALICE: Address = address!("0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266");
const BOB: Address = address!("0x70997970C51812dc3A010C7d01b50e0d17dc79C8");
const EEZ: Address = address!("0x5fbdb2315678afecb367f032d93f642f64180aa3");
const TOKEN: Address = address!("0x00000000000000000000000000000000000ee003");
const CHANNELS: Address = address!("0x00000000000000000000000000000000000ee002");

#[derive(Deserialize)]
struct Recorded {
    checkpoint: B256,
    bootstrap: Bootstrap,
    finality_update: Update,
    spec: ChainSpec,
}

#[derive(Deserialize)]
struct Snapshot {
    block: Value,
    proof: EIP1186AccountProofResponse,
}

impl Snapshot {
    fn field(&self, name: &str) -> B256 {
        serde_json::from_value(self.block[name].clone()).unwrap()
    }

    fn verify(&self, address: Address, slot: B256) -> anyhow::Result<U256> {
        let values =
            proofs::verify_storage(self.field("stateRoot"), address, &[slot], &self.proof)?;
        Ok(values[0])
    }
}

fn light_client() -> Recorded {
    serde_json::from_str(include_str!("fixtures/light_client.json")).unwrap()
}

fn snapshot(json: &str) -> Snapshot {
    serde_json::from_str(json).unwrap()
}

fn l1() -> Snapshot {
    snapshot(include_str!("fixtures/l1_registry.json"))
}

fn l2_balance() -> Snapshot {
    snapshot(include_str!("fixtures/l2_balance.json"))
}

fn client(r: &Recorded) -> LightClient {
    LightClient::bootstrap(r.checkpoint, &r.bootstrap, r.spec.clone()).unwrap()
}

#[test]
fn bootstrap_header_and_committee_match_the_checkpoint() {
    let r = light_client();
    assert_eq!(r.bootstrap.header.beacon.root(), r.checkpoint);
    assert!(verify_branch(
        r.bootstrap.current_sync_committee.root().unwrap(),
        &r.bootstrap.current_sync_committee_branch,
        86,
        r.bootstrap.header.beacon.state_root,
    ));
    r.bootstrap.header.verify_execution().unwrap();
}

#[test]
fn wrong_checkpoint_or_committee_is_rejected() {
    let mut r = light_client();
    assert!(LightClient::bootstrap(B256::ZERO, &r.bootstrap, r.spec.clone()).is_err());
    r.bootstrap.current_sync_committee.pubkeys.swap(0, 1);
    assert!(LightClient::bootstrap(r.checkpoint, &r.bootstrap, r.spec.clone()).is_err());
}

#[test]
fn recorded_finality_update_verifies() {
    let r = light_client();
    let finalized = client(&r)
        .verify_finality_update(&r.finality_update)
        .unwrap();
    assert!(finalized.participants * 3 >= 512 * 2);
}

#[test]
fn tampered_finality_update_is_rejected() {
    let r = light_client();
    let client = client(&r);
    let rejects = |change: fn(&mut Update)| {
        let mut update = r.finality_update.clone();
        change(&mut update);
        assert!(client.verify_finality_update(&update).is_err());
    };
    rejects(|u| u.attested_header.beacon.state_root[0] ^= 1);
    rejects(|u| u.finalized_header.beacon.body_root[0] ^= 1);
    rejects(|u| u.finalized_header.execution.state_root[0] ^= 1);
    rejects(|u| u.finality_branch[0][0] ^= 1);
}

#[test]
fn tampered_sync_aggregate_fails_bls_verification() {
    let r = light_client();
    let committee = &r.bootstrap.current_sync_committee;
    let verify = |u: &Update| verify_sync_aggregate(committee, u, &r.spec);
    verify(&r.finality_update).unwrap();

    // one participant removed: still above two thirds, but the aggregate key differs
    let mut update = r.finality_update.clone();
    let mut bits = update.sync_aggregate.sync_committee_bits.to_vec();
    bits[0] ^= 1;
    update.sync_aggregate.sync_committee_bits = bits.into();
    let error = verify(&update).unwrap_err().to_string();
    assert!(error.contains("does not verify"), "{error}");

    let mut update = r.finality_update.clone();
    update.attested_header.beacon.proposer_index += 1;
    assert!(verify(&update).is_err());

    let mut update = r.finality_update.clone();
    update.sync_aggregate.sync_committee_bits = vec![0x0f; 64].into();
    let error = verify(&update).unwrap_err().to_string();
    assert!(error.contains("two thirds"), "{error}");
}

/// The devnet is still in its first sync committee period, so rotation is checked on an update
/// built and signed here.
#[test]
fn committee_rotates_only_on_a_signed_and_proven_update() {
    let r = light_client();
    let secret = blst::min_pk::SecretKey::key_gen(&[7; 32], &[]).unwrap();
    let key = Bytes::from(secret.sk_to_pk().compress().to_vec());
    let committee = SyncCommittee {
        pubkeys: vec![key.clone(); 512],
        aggregate_pubkey: key,
    };

    let mut bootstrap = r.bootstrap.clone();
    let branch: Vec<B256> = (1u8..=6).map(B256::repeat_byte).collect();
    let mut node = committee.root().unwrap();
    for (depth, sibling) in branch.iter().enumerate() {
        node = if (86u64 >> depth) & 1 == 1 {
            hash_pair(*sibling, node)
        } else {
            hash_pair(node, *sibling)
        };
    }
    bootstrap.current_sync_committee = committee.clone();
    bootstrap.current_sync_committee_branch = branch;
    bootstrap.header.beacon.state_root = node;
    let checkpoint = bootstrap.header.beacon.root();
    let spec = r.spec.clone();
    let mut client = LightClient::bootstrap(checkpoint, &bootstrap, spec.clone()).unwrap();

    // one state tree holding both the next committee (gindex 87) and the finalized root (169)
    let next = r.bootstrap.current_sync_committee.clone();
    let finalized = BeaconHeader {
        slot: 64,
        ..bootstrap.header.beacon.clone()
    };
    let [s168, s85, s86, s20, s11, s4, s3] = [1u8, 2, 3, 4, 5, 6, 7].map(B256::repeat_byte);
    let node42 = hash_pair(hash_pair(s168, finalized.root()), s85);
    let node43 = hash_pair(s86, next.root().unwrap());
    let node21 = hash_pair(node42, node43);
    let node10 = hash_pair(s20, node21);
    let node5 = hash_pair(node10, s11);
    let node2 = hash_pair(s4, node5);
    let state_root = hash_pair(node2, s3);

    let attested = BeaconHeader {
        slot: 128,
        state_root,
        ..bootstrap.header.beacon.clone()
    };
    let mut update = Update {
        attested_header: r.finality_update.attested_header.clone(),
        next_sync_committee: Some(next),
        next_sync_committee_branch: Some(vec![s86, node42, s20, s11, s4, s3]),
        finalized_header: r.finality_update.finalized_header.clone(),
        finality_branch: vec![s168, s85, node43, s20, s11, s4, s3],
        sync_aggregate: SyncAggregate {
            sync_committee_bits: vec![0xff; 64].into(),
            sync_committee_signature: Bytes::new(),
        },
        signature_slot: 129,
    };
    update.attested_header.beacon = attested.clone();
    update.finalized_header.beacon = finalized;

    // domain as in the spec: DOMAIN_SYNC_COMMITTEE ++ fork_data_root[..28]
    let fork = spec.forks.iter().max_by_key(|f| f.epoch).unwrap();
    let fork_data_root = merkleize(&[
        B256::right_padding_from(&fork.current_version),
        spec.genesis_validators_root,
    ]);
    let mut domain = B256::right_padding_from(&[7]);
    domain[4..].copy_from_slice(&fork_data_root[..28]);
    let message = merkleize(&[attested.root(), domain]);
    let signature = secret.sign(
        message.as_slice(),
        b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_",
        &[],
    );
    let aggregate =
        blst::min_pk::AggregateSignature::aggregate(&vec![&signature; 512], false).unwrap();
    update.sync_aggregate.sync_committee_signature =
        aggregate.to_signature().compress().to_vec().into();

    let mut forged = update.clone();
    forged.next_sync_committee = Some(committee);
    assert!(client.rotate(&forged).is_err());
    let mut late = update.clone();
    late.signature_slot += SLOTS_PER_PERIOD;
    assert!(client.rotate(&late).is_err());
    assert_eq!(client.period, 0);

    client.rotate(&update).unwrap();
    assert_eq!(client.period, 1);
}

#[test]
fn storage_slots_and_channel_ids() {
    assert_eq!(
        proofs::balance_slot(ALICE),
        b256!("0xa3c1274aadd82e4d12c8004c33fb244ca686dad4fcc8957fc5668588c11d9502")
    );
    assert_eq!(
        proofs::channel_id(BOB, ALICE),
        b256!("0x57c5f953caeb89e84f86eb06388e9c2823db25540a7a5ed098b392e8ca272132")
    );
}

#[test]
fn recorded_proofs_verify() {
    let l1 = l1();
    let hash = l1.verify(EEZ, proofs::rollup_root_slot(1)).unwrap();
    assert!(!hash.is_zero());

    let balance = l2_balance();
    proofs::verify_header(&balance.block, balance.field("hash")).unwrap();
    assert!(!balance
        .verify(TOKEN, proofs::balance_slot(ALICE))
        .unwrap()
        .is_zero());

    let channel = snapshot(include_str!("fixtures/l2_channel.json"));
    let slot = proofs::channel_slot(proofs::channel_id(BOB, ALICE));
    let decoded = Channel::decode(channel.verify(CHANNELS, slot).unwrap()).unwrap();
    assert_eq!(
        decoded,
        Channel {
            balance: parse_hopr("3 wxHOPR").unwrap(),
            ticket_index: 1,
            closure_time: 0,
            epoch: 1,
            status: 1,
        }
    );
}

#[test]
fn unset_slot_is_proven_zero() {
    let snapshot = snapshot(include_str!("fixtures/l2_unset.json"));
    let slot = proofs::balance_slot(Address::repeat_byte(0x42));
    assert!(snapshot.verify(TOKEN, slot).unwrap().is_zero());
}

#[test]
fn tampered_header_is_rejected() {
    let mut balance = l2_balance();
    let hash = balance.field("hash");
    balance.block["stateRoot"] = serde_json::json!(B256::repeat_byte(1));
    assert!(proofs::verify_header(&balance.block, hash).is_err());
}

#[test]
fn tampered_proofs_are_rejected() {
    let slot = proofs::balance_slot(ALICE);
    let rejects = |change: fn(&mut EIP1186AccountProofResponse)| {
        let mut snapshot = l2_balance();
        change(&mut snapshot.proof);
        assert!(snapshot.verify(TOKEN, slot).is_err());
    };
    rejects(|p| p.storage_proof[0].value += U256::from(1));
    rejects(|p| p.storage_proof[0].value = U256::ZERO);
    rejects(|p| p.storage_hash = B256::repeat_byte(1));
    rejects(|p| flip_last(&mut p.storage_proof[0].proof));
    rejects(|p| flip_last(&mut p.account_proof));
    rejects(|p| {
        p.storage_proof[0].proof.pop();
    });

    // a genuine proof does not serve another slot or another account
    let snapshot = l2_balance();
    assert!(snapshot.verify(TOKEN, proofs::balance_slot(BOB)).is_err());
    assert!(snapshot.verify(CHANNELS, slot).is_err());
}

fn flip_last(nodes: &mut [Bytes]) {
    let node = nodes.last_mut().unwrap();
    let mut bytes = node.to_vec();
    *bytes.last_mut().unwrap() ^= 1;
    *node = bytes.into();
}

#[test]
fn channel_word_decoding() {
    let mut word = [0u8; 32];
    word[6] = 2;
    word[7..10].copy_from_slice(&[0, 0, 5]);
    word[10..14].copy_from_slice(&0x1234_5678u32.to_be_bytes());
    word[14..20].copy_from_slice(&[0, 0, 0, 0, 1, 2]);
    word[20..32].copy_from_slice(&3_000_000_000_000_000_000u128.to_be_bytes()[4..]);
    let channel = Channel::decode(U256::from_be_bytes(word)).unwrap();
    assert_eq!(
        channel,
        Channel {
            balance: parse_hopr("3").unwrap(),
            ticket_index: 258,
            closure_time: 0x1234_5678,
            epoch: 5,
            status: 2,
        }
    );
    word[6] = 3;
    assert!(Channel::decode(U256::from_be_bytes(word)).is_err());
}

#[test]
fn merkle_branches() {
    let leaves = [1u8, 2, 3, 4].map(B256::repeat_byte);
    let root = merkleize(&leaves);
    let branch = [leaves[3], hash_pair(leaves[0], leaves[1])];
    assert!(verify_branch(leaves[2], &branch, 6, root));
    assert!(!verify_branch(leaves[2], &branch, 7, root));
    assert!(!verify_branch(leaves[1], &branch, 6, root));
    assert!(!verify_branch(leaves[2], &branch[..1], 6, root));
}
