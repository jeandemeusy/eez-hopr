# eez: HOPR on an EEZ L2 (prototype)

Prototype of running HOPR's payment channels, proof of relay and announcements as native state on an EEZ synchronous rollup, with a verified API in the rollup node instead of an indexer. [DEMO.md](DEMO.md) explains the setup and how to run the demo, [DEMO-UI.md](DEMO-UI.md) the demo's UI.

```sh
git clone --recurse-submodules https://github.com/jeandemeusy/eez-hopr.git
```

## Layout

- `vendor/eez-rollup0`: submodule, the fork `jeandemeusy/eez-rollup0` (branch `eez/hopr-api`) with the native HOPR modules, the genesis entries and the `hopr_*` API. Its `provers` submodule points to `jeandemeusy/provers` (branch `eez/native`), where the proof signer runs the same native code. The devnet is built from it, and `tools/eez-zk` builds against it.
- `tools/eez-demo`: traffic generator, live dashboard and explorer. It reads the chain through the `EezClient` backend of blokli-client (`hoprnet/blokli-client`, branch `eez/rpc-backend`), pinned by commit.
- `tools/eez-verify`: light client that verifies native state from an L1 beacon checkpoint down to the storage slots.
- `tools/eez-zk`: the stateless block validation as an SP1 zero-knowledge proof.
- `work/`: devnet configuration and scripts. `work/demo.sh` starts and stops the devnet and the demo.

## Stages

- Step 0: HOPR's existing Solidity contracts, unchanged, on an EEZ L2.
- Steps 1 and 2: native hello world, then native HOPR token, payment channels and announcements.
- Step 3a: verifying native state from L1 with a light client. Step 3b: proving block execution with SP1.
- The `hopr_*` API in the rollup node, blokli-client reading it with every value verified, and the demo.

## Public EEZ-X testnet

- Dashboard: https://chiadox.eez.dev/dashboard/ (config at `/dashboard/config.json`).
- L1: Chiado, chain id 10200. Read RPC `https://chiadox.eez.dev/rpc/l1`, wallet RPC `https://chiadox.eez.dev/composer/l1`.
- L2: EEZ-X, chain id 699169 (0xaab21), rollup id 2. Read RPC `https://chiadox.eez.dev/rpc/l2`, wallet RPC `https://chiadox.eez.dev/composer/l2`. Explorer https://eez.dev/explorer.
- Bridge (same address on L1 and L2): `0xe993715bE7a0F60d484C5D19c4f008Ba79df1D4E`, `bridgeEther(uint64 rollupId, address destination)` payable.
