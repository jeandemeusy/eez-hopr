# HOPR on an EEZ rollup: demo recap

## What we wanted to achieve

HOPR's on-chain side today is a set of Solidity contracts on Gnosis Chain (token, channels, announcements, Safes), indexed by blokli, which HOPR nodes query and have to trust. The idea was to move this into an EEZ synchronous rollup and see how far that goes:

- **Payment channels and proof of relay as a native state transition.** The channel, ticket and announcement logic runs inside the rollup node as native code, not as EVM contracts.
- **Verifiable data instead of a trusted indexer.** Every value a node reads comes with a proof against a block's state root, so the node checks the answer instead of trusting whoever serves it. With the API in the rollup node itself, blokli is no longer needed.
- **A path to settlement on L1.** EEZ commits L2 blocks to L1 through its proof systems, so a client can anchor its trust in what L1 has accepted.
- Later steps, not part of this demo: iroh transport and native shielding.

The work was done as an implementation-first prototype: build it, hit the blockers, and record each blocker and how it was resolved.

## The setup

Everything runs locally on one machine, in Docker.

### The chain

A Kurtosis devnet started from the `eez-rollup0` repository:

- **L1**: a proof-of-stake Ethereum chain (chain id 7331) with the EEZ contracts, including the registry that stores the latest committed L2 block hash for rollup id 1.
- **L2**: the EEZ rollup (chain id 6290, about one block per second): the sequencer node, a follower, and the proof signer, which re-executes each block statelessly and signs the attestation that L1's proof system checks before the block counts as settled. An L2 block is `safe` once L1 has accepted it.

### HOPR as native state (`eez-rollup0`, crate `eez-native`)

| Address | Native module |
| ------- | ------------- |
| `0x…0ee001` | hello world, the first native call |
| `0x…0ee002` | payment channels: open, fund, redeem tickets, close |
| `0x…0ee003` | the HOPR token ledger |
| `0x…0ee004` | announcements: key bindings and multiaddresses |

- Tickets are the same as with `HoprChannels`: same encoding, same signature and winning check, built and signed with `hopr-types`.
- No Safes: nodes hold their funds directly.
- The announcement module checks the Ed25519 key binding signature on chain, which the Solidity contract never did.
- Each operation costs a fixed amount of gas. For example, opening and funding a channel takes about 242k gas, redeeming a ticket about 231k, and announcing about 424k.
- The same native code runs in the node (evm2) and in the stateless proof signer (revm). A missing state witness aborts the block in both instead of failing the call; this was a soundness bug found and fixed along the way.

### The API (`eez-rollup0`, crate `eez-hopr-rpc`)

The rollup node serves `hopr_*` JSON-RPC methods: chain info, balances, channels (by id, by pair, per node, all), accounts, and raw storage proofs. Every answer carries the block header (number, hash, state root) and EIP-1186 storage proofs for each value. Reads can target `latest`, `safe` or a given block, up to 10,000 blocks back.

### The client (`blokli-client`, `EezClient` backend, feature `eez`)

`blokli-client` gets a second backend that talks `hopr_*` instead of blokli's GraphQL. It implements the same query, subscription and transaction traits a HOPR node uses, and verifies every value against its proofs before returning it. The aim is that a HOPR node switches to it without other changes; the demo uses it the same way, with no indexer in between. Plugging it into a real hoprd has not been tried.

### The demo (`tools/eez-demo`)

- `traffic` simulates a HOPR network of 8 nodes: it funds and announces them, opens, tops up and closes channels, and sends packets. A packet goes A → C directly (no ticket), or A → B → C over a channel A → B, in which case A gives the relay B a ticket. A ticket is worth `ticket price / winning probability`, by default 0.01 / 10% = 0.1 HOPR. Losing tickets are dropped, winning ones are redeemed on chain at once.
- `serve` is the dashboard and explorer in the browser. It reads the chain only through `blokli-client`.

### Where the code is

All local, nothing pushed:

- `repos/eez-rollup0.worktrees/hopr-rpc`, branch `eez/hopr-api`: native modules, genesis, `hopr_*` API. The main checkout `repos/eez-rollup0` (branch `eez/hopr-predeploys`) is at the same commit and is what the devnet is built from.
- `../blokli-client.worktrees/eez-rpc-backend`, branch `eez/rpc-backend`: the `EezClient` backend.
- `tools/eez-demo`: the demo. `work/demo.sh`: starts and stops everything.
- Also built along the way: `tools/eez-verify`, a light client that verifies the chain from a beacon checkpoint down to the native storage, and `tools/eez-zk`, the same stateless validation as an SP1 zero-knowledge proof.

## What the demo shows

Open <http://127.0.0.1:8090>. [DEMO-UI.md](DEMO-UI.md) walks through every part of the UI.

### The overview

- **The verification pill**: green while every value on the page has passed its storage proof check, with the number of values and proofs checked and how long it took (about 2 ms for some 200 values).
- **Heads**: the L2 head, the L2 safe head (settled on L1), the L1 head, the block committed in the L1 registry, and the block range the proof signer has validated and signed.
- **The read tier**: which block the page is verified against.
  - `latest`: the newest block, as the node says.
  - `safe`: the newest block L1 has settled, as the node says.
  - `L1-committed`: the block whose hash is read from the registry on L1, so the trust anchor no longer comes from the L2 node.
- **Tamper**: flips one byte of one storage proof before it is checked. The pill turns red with the exact failing slot, and the page keeps the last verified values, greyed out. It shows that the check is real.
- **The channel graph and nodes**: who has channels with whom, balances, ticket indices; a live feed of on-chain events and of the generator's packets, tickets and redemptions.

### The explorer

| Page | Shows |
| ---- | ----- |
| Accounts / account | keys, multiaddress, balances, channels in and out, packets sent, relayed and received, tickets won and HOPR earned |
| Channels / channel | verified state, event history, balance over time, tickets issued on it and their outcome, actual vs expected win rate |
| Packets / packet | every packet, filtered by sender, relay, recipient, direct or relayed, winning only, time or block; one packet with its ticket and, for a winner, the redemption transaction |
| Tickets | winning tickets: pending, redeemed, failed or dropped |
| Path | the history of one path, for example alice → bob → carol: packets over time and the winners along it |

The search box takes a name, address, key id, packet key, channel id, packet id or transaction hash. Every value says where it comes from: **verified** (storage proofs), **logs** (on-chain events, not proven), **simulated** (packets and tickets, off chain) or **node** (as the node reports it).

### Not proven yet

- For `latest` and `safe`, the trust anchor is the L2 node's own header. For `L1-committed` it is the L1 registry, but the L1 RPC is still trusted; `tools/eez-verify` shows how to remove that with a beacon light client, and it is not plugged into the demo.
- Event logs (history, redemption counts) are not proven; a node could withhold them.
- Packets are simulated; only tickets and redemptions touch the chain.
- There is no bridge for HOPR between Gnosis and the rollup, no L1 verifier for the SP1 proof, and no security review of the native code.

## How to run the demo

### Requirements

- Docker running, with at least 16 GB of memory assigned.
- `kurtosis` and `cargo` on the `PATH`.
- This workspace layout: `repos/eez-rollup0` (the devnet is built from it), `repos/eez-rollup0.worktrees/hopr-rpc` and the `blokli-client.worktrees/eez-rpc-backend` worktree next to the workspace, as the demo builds against both.

### Start

```sh
cd ~/Documents/hopr/eez
bash work/demo.sh up
```

This removes any previous devnet, starts a fresh one from block 0, waits for both chains, clears the explorer's history, builds the demo, and starts the traffic generator and the dashboard. The first start compiles the node images in Docker and takes much longer; later starts take about 20 minutes, mostly for the L1 chain. `start.sh` exiting 1 is expected: the optional Blockscout verifier fails to start, which does not affect the rollup.

Then open <http://127.0.0.1:8090>. The demo announces its nodes and opens channels in its first minute; redemptions follow, about two per second.

### Check and stop

```sh
bash work/demo.sh status   # what runs, and the L1 and L2 endpoints (ports change at every start)
bash work/demo.sh down     # stops the demo and removes the devnet; nothing keeps running
```

### Showing it to the team

1. Overview: the green pill, the heads, and the safe and L1-committed blocks following the head.
2. Switch the tier to `L1-committed`: the page is now verified against the block L1 accepted.
3. Turn on Tamper: the pill turns red with the failing slot. Turn it off again.
4. Packets, filtered on winning: open one, follow it to its redemption transaction and its channel.
5. Open a path such as alice → bob → carol, and an account to see what a node earned as a relay.

### Logs

In `work/logs/`: `kurtosis-start-<n>.log` (devnet start), `eez-demo-build.log`, `eez-demo-traffic.log` (every packet batch, ticket and transaction), `eez-demo-serve.log`, and `eez-demo.db` (the explorer's store).
