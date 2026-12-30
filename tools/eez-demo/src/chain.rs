//! The `blokli-client` backend of the EEZ node, as a HOPR node would configure it.

use anyhow::{Context, Result};
use blokli_client::eez::{BlockTag, EezClient, EezClientConfig};

use crate::Common;

/// A client that reads the block of `tag` and counts a transaction as confirmed once it is in the
/// latest block.
pub fn config(common: &Common, tag: BlockTag) -> Result<EezClientConfig> {
    let url = common.l2.parse().context("L2 RPC URL")?;
    let mut config = EezClientConfig::new(url, common.chain_id);
    config.block_tag = tag;
    config.confirmation_tag = BlockTag::Latest;
    Ok(config)
}

pub fn client(common: &Common, tag: BlockTag) -> Result<EezClient> {
    Ok(EezClient::new(config(common, tag)?)?)
}
