# eez-demo

A live demo of an EEZ L2 rollup that runs HOPR payment channels and proof of relay as native state. There is no indexer: the dashboard reads the state from the node through `hopr_*` and checks every state value against its storage proofs before showing it.

- `traffic` keeps the chain busy: it funds and announces nodes (the Anvil development accounts), then opens and tops up channels, issues and redeems winning tickets built with `hopr-types` as hoprd builds them, and initiates, finalizes and reopens closures. It reads channel epochs and ticket indices from the chain, so it can be restarted at any time.
- `serve` is the dashboard: a verification pill, heads, the L1 commitment, the proof signer window, a channel graph (hover for balances), the nodes, the events and the generator's transactions, and a tamper switch.

## Run

```sh
cargo run --release -- all
```

or in two terminals:

```sh
cargo run --release -- traffic
cargo run --release -- serve
```

Then open <http://127.0.0.1:8090>.

It needs a devnet with the native contracts, and `eez-rollup0.worktrees/hopr-rpc` next to this directory's repository (`../../repos/`). `kurtosis` has to be on the `PATH` for the proof signer tile.

Other endpoints:

```sh
cargo run --release -- all \
  --l2 http://127.0.0.1:8545 --l1 http://127.0.0.1:8546 \
  --registry 0x… --commitment-slot 0x… --enclave my-enclave \
  --listen 127.0.0.1:9000 --nodes 12 --pace-ms 1000 --seed 7
```

`--l2` and `--l1` also read `L2_RPC` and `L1_RPC`. `--enclave ""` skips the proof signer logs. The default commitment slot is that of rollup id 1. Run one traffic generator per chain: two would use the same accounts and nonces.

## What is proven

Proven, against the state root of the block named in the status line under the header: accounts (key id, chain key, packet key, multiaddress), every channel (parties, balance, ticket index, epoch, closure time, status), HOPR balances, the channels contract's balance, domain separators and total supply. The verification pill turns red if any answer fails; the page then keeps the last verified values, greyed out.

"Tamper" flips one byte of one storage proof value before verification, to show that the check is real.

Not proven:

- **The trust anchor.** For `latest` and `safe` the trusted block hash is the one in the node's own header, so the check only shows that the answers are consistent with that header. `L1-committed` takes the hash from the EEZ registry on L1, which is independent of the L2 node, but the L1 RPC is itself trusted. `tools/eez-verify` shows how to verify L1 reads from a beacon checkpoint; it is not plugged in here.
- Which block is the head, and whether `safe` is what L1 settled.
- Event logs, which drive the feed and the redeemed ticket count. A node can withhold them.
- The proof signer window, parsed from its service logs.
- The traffic generator's list of sent transactions.
