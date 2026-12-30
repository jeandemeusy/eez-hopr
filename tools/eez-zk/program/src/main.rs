//! SP1 guest: validates one EEZ L2 block and commits its public values.
#![no_main]

use eez_zk_lib::Input;

sp1_zkvm::entrypoint!(main);

pub fn main() {
    let input = sp1_zkvm::io::read::<Input>();
    match eez_zk_lib::validate(input) {
        Ok(values) => sp1_zkvm::io::commit_slice(&values.encode()),
        Err(error) => panic!("{error}"),
    }
}
