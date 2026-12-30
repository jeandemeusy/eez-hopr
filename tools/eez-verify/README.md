# eez-verify

Checks data about the EEZ L2 while trusting only one L1 beacon block root. The beacon node, both execution RPCs and blokli are untrusted.

## Proof chain

1. Ethereum light client: bootstrap at the checkpoint, sync committee rotation, BLS sync aggregate, finality and execution branches. Yields the state root of a finalized L1 block.
2. `eth_getProof` on L1 for `rollups[rollupId].root` of the EEZ registry. Yields the settled L2 block hash.
3. The L2 header is rebuilt and hashed against it. Yields the L2 state root.
4. `eth_getProof` on L2 for the native token balance or the channel word.
5. Optional comparison with blokli (`--blokli`). A difference is an error only if blokli indexed exactly the verified block.

## Usage

```
eez-verify --beacon <url> --l1 <url> --l2 <url> --checkpoint <root> --eez <address> --rollup-id <id> [--blokli <url>] [--follow <seconds>] (balance <address> | channel <source> <destination> | channel-id <id>)
```

The proofs refer to finalized and settled blocks, which are many blocks behind the head. Without `--follow`, both RPCs must serve `eth_getProof` for those blocks (reth: `--rpc.eth-proof-window`). With `--follow`, the tool records proofs at the head of both chains and waits until one of the recorded L1 blocks is finalized, which takes about two to three epochs.

## Limits

- The result is as recent as the finalized header the beacon node chooses to serve. The age of both blocks is printed and not bounded.
- The checkpoint must be recent enough to be within the weak subjectivity period.
- L2 validity is not proven: the L2 block hash is whatever the EEZ registry accepted.
- Mainnet preset with the Electra and Fulu generalized indices only.
