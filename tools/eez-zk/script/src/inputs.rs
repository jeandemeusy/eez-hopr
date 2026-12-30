//! Guest inputs from the L2 RPC or from saved fixtures.

use std::fs;
use std::path::{Path, PathBuf};

use alloy_primitives::{B256, Bytes, keccak256};
use alloy_rpc_types_debug::ExecutionWitness;
use eez_zk_lib::{Input, PublicValues};
use eyre::{Result, WrapErr, ensure, eyre};
use serde_json::{Value, json};

pub struct Source<'a> {
    /// `None` reads the fixtures.
    pub rpc: Option<&'a str>,
    pub fixtures: &'a Path,
}

/// One block as the L2 node reports it. Saved as `block-<number>.json`.
pub struct Fixture(Value);

impl Source<'_> {
    pub fn block(&self, number: u64) -> Result<Fixture> {
        let path: PathBuf = self.fixtures.join(format!("block-{number}.json"));
        let Some(url) = self.rpc else {
            let text = fs::read_to_string(&path)
                .wrap_err_with(|| format!("no fixture {}", path.display()))?;
            return Ok(Fixture(serde_json::from_str(&text)?));
        };
        let tag = format!("0x{number:x}");
        let header = call(url, "eth_getBlockByNumber", json!([tag, false]))?;
        let parent_tag = format!(
            "0x{:x}",
            number.checked_sub(1).ok_or_else(|| eyre!("genesis"))?
        );
        let parent = call(url, "eth_getBlockByNumber", json!([parent_tag, false]))?;
        let fixture = Fixture(json!({
            "rlp": call(url, "debug_getRawBlock", json!([tag]))?,
            "witness": call(url, "debug_executionWitness", json!([tag]))?,
            "header": {
                "hash": header["hash"],
                "parentHash": header["parentHash"],
                "stateRoot": header["stateRoot"],
                "parentStateRoot": parent["stateRoot"],
            },
        }));
        fs::create_dir_all(self.fixtures)?;
        fs::write(&path, serde_json::to_string_pretty(&fixture.0)?)?;
        Ok(fixture)
    }
}

impl Fixture {
    pub fn input(&self, chain_config: Vec<u8>) -> Result<Input> {
        let rlp: Bytes = serde_json::from_value(self.0["rlp"].clone())?;
        let witness: ExecutionWitness = serde_json::from_value(self.0["witness"].clone())?;
        Ok(Input {
            block_rlp: rlp.to_vec(),
            witness,
            chain_config,
        })
    }

    /// A hash from the block's header, or `parentStateRoot` from its parent's.
    pub fn header(&self, name: &str) -> Result<B256> {
        Ok(serde_json::from_value(self.0["header"][name].clone())?)
    }

    /// Compare the committed values with the headers the node reported.
    pub fn check(&self, values: &PublicValues, chain_config: &[u8]) -> Result<()> {
        for (name, committed) in [
            ("hash", values.block_hash),
            ("parentHash", values.parent_hash),
            ("stateRoot", values.post_state_root),
            ("parentStateRoot", values.parent_state_root),
        ] {
            let reported = self.header(name)?;
            ensure!(
                committed == reported,
                "committed {name} {committed} differs from the node's {reported}"
            );
        }
        ensure!(
            values.chain_config_hash == keccak256(chain_config),
            "committed chain config hash differs from the input"
        );
        Ok(())
    }
}

/// The genesis `config` object, serialized with sorted keys so that its hash is stable.
pub fn chain_config(genesis: &Path) -> Result<Vec<u8>> {
    let text = fs::read_to_string(genesis)
        .wrap_err_with(|| format!("cannot read {}", genesis.display()))?;
    let genesis: Value = serde_json::from_str(&text)?;
    let config = genesis
        .get("config")
        .ok_or_else(|| eyre!("genesis without config"))?;
    Ok(serde_json::to_vec(config)?)
}

/// Flip one byte of the parent state trie's root node, which every block reads.
pub fn tamper(input: &mut Input, parent_state_root: B256) -> Result<()> {
    let node = input
        .witness
        .state
        .iter_mut()
        .find(|node| keccak256(node) == parent_state_root)
        .ok_or_else(|| eyre!("witness without the parent state root node"))?;
    let mut bytes = node.to_vec();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    *node = bytes.into();
    Ok(())
}

fn call(url: &str, method: &str, params: Value) -> Result<Value> {
    let response: Value = reqwest::blocking::Client::new()
        .post(url)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()?
        .error_for_status()?
        .json()?;
    ensure!(
        response.get("error").is_none(),
        "{method}: {}",
        response["error"]
    );
    match response.get("result") {
        Some(result) if !result.is_null() => Ok(result.clone()),
        _ => Err(eyre!("{method} returned nothing")),
    }
}
