//! The well-known Anvil and Hardhat development accounts. For devnets only.

use alloy_primitives::Address;
use alloy_signer_local::{MnemonicBuilder, PrivateKeySigner, coins_bip39::English};
use anyhow::Result;

const MNEMONIC: &str = "test test test test test test test test test test test junk";

const NAMES: [&str; 20] = [
    "alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi", "ivan", "judy", "mallory",
    "niaj", "olivia", "peggy", "quentin", "rupert", "sybil", "trent", "ursula", "victor",
];

pub fn signer(index: u8) -> Result<PrivateKeySigner> {
    Ok(MnemonicBuilder::<English>::default()
        .phrase(MNEMONIC)
        .index(u32::from(index))?
        .build()?)
}

/// Demo names of the development accounts.
pub fn names() -> Result<Vec<(Address, &'static str)>> {
    NAMES
        .iter()
        .zip(0u8..)
        .map(|(name, index)| Ok((signer(index)?.address(), *name)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_anvil_accounts() {
        let alice = signer(0).unwrap().address();
        assert_eq!(
            alice.to_string(),
            "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
        );
    }
}
