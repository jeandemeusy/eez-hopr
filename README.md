# eez: HOPR on an EEZ L2 (prototype)

Prototype of running HOPR's contracts and a blokli-like API on an EEZ synchronous rollup. Every blocker met on the way, and how it was resolved, was recorded while building it.

## Layout

- `repos/eez-core-protocol`: EEZ L1/L2 protocol contracts (clone of eez-association/eez-core-protocol).
- `repos/eez-rollup0`: EEZ rollup node, composer, follower, proof signer (clone of eez-association/eez-rollup0).
- `repos/blokli`: clone of hoprnet/blokli, branch `eez/step0`, local only.
- `work/`: our own tools and configuration. `work/.env` holds the test-only deployer key (never commit it).

## Steps

- Step 0: deploy HOPR's existing Solidity contracts unchanged on the public EEZ-X testnet L2 and point a bloklid at it.
- Step 1: a native hello world (logic in the node instead of a contract).
- Later: native payment channels and proof of relay, verifiable API data, iroh, shielding.

## Public EEZ-X testnet

- Dashboard: https://chiadox.eez.dev/dashboard/ (config at `/dashboard/config.json`).
- L1: Chiado, chain id 10200. Read RPC `https://chiadox.eez.dev/rpc/l1`, wallet RPC `https://chiadox.eez.dev/composer/l1`.
- L2: EEZ-X, chain id 699169 (0xaab21), rollup id 2. Read RPC `https://chiadox.eez.dev/rpc/l2`, wallet RPC `https://chiadox.eez.dev/composer/l2`. Explorer https://eez.dev/explorer.
- Bridge (same address on L1 and L2): `0xe993715bE7a0F60d484C5D19c4f008Ba79df1D4E`, `bridgeEther(uint64 rollupId, address destination)` payable.
