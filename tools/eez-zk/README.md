# eez-zk

Proves with SP1 that one EEZ L2 block was executed correctly. The guest runs the same stateless validation as the proof signer (the `stateless` crate with the EEZ EVM, native contracts included) and commits:

| Offset | Bytes | Value |
| ------ | ----- | ----- |
| 0 | 32 | parent hash |
| 32 | 32 | parent state root |
| 64 | 32 | block hash |
| 96 | 8 | block number, big-endian |
| 104 | 32 | post state root |
| 136 | 32 | `keccak256` of the genesis `config` object, serialized with sorted keys |

The block hash does not cover the chain configuration, so a verifier has to pin the last value as well as the program's verification key.

Blocks with native system transactions (type `0x45`) are refused.

## Known soundness gap

A proof does not yet show that native contract calls were executed correctly. `eez-prover-evm` turns a failed state read inside a native contract into an ordinary halt, so a block producer can leave a node out of the witness, let the call fail, and build a header to match. The proof signer runs the same code. The fix belongs in `eez-prover-evm` (`src/native.rs`): report `NativeError::Fatal` as `PrecompileError::Fatal`. `cargo test --release -p eez-zk-lib -- --ignored` reproduces it.

## Layout

- `lib`: inputs, public values and the validation itself
- `program`: the SP1 guest
- `script`: the host CLI
- `shims/quanta`: stand-in for a clock library that does not build for the zkVM
- `.cargo/config.toml`: skips the C build of `zstd-sys` for the guest
- `fixtures`: devnet blocks with their witnesses

The workspace builds against `../../repos/eez-rollup0`.

## Usage

Needs the SP1 toolchain (`cargo prove` in `~/.sp1/bin`) and `protoc` (on the `PATH` or in `PROTOC`).

```sh
export PATH="$HOME/.sp1/bin:$PATH"
cargo build --release -p eez-zk
./target/release/eez-zk execute --block 98            # cycle count, no proof
./target/release/eez-zk execute --block 98 --offline  # from the fixtures
./target/release/eez-zk execute --block 98 --tamper   # the guest must reject this
./target/release/eez-zk prove --block 98              # core proof on the CPU
cargo test --release -p eez-zk-lib
```

A core proof of block 98 (858k cycles) took 50 s on a 12 core Apple Silicon machine, with a peak memory footprint of 31 GB.
