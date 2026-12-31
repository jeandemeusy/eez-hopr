# eez-demo

A live demo of an EEZ L2 rollup that runs HOPR payment channels and proof of relay as native state. There is no indexer: like a HOPR node, the demo reaches the chain through `blokli-client` (its `EezClient` backend), which reads `hopr_*` and checks every state value against its storage proofs before returning it.

- `traffic` keeps the chain busy: it funds and announces the nodes (the Anvil development accounts), opens, tops up and closes channels, and sends simulated packets over them. See the traffic model below.
- `serve` is the dashboard: a verification pill, heads, the L1 commitment, the proof signer window, a channel graph (hover for balances), the nodes, the events and the generator's transactions, a tamper switch, and the explorer described below.

## Traffic model

Packets are simulated off chain; only winning tickets reach the chain.

- A packet goes from A to C directly, without a ticket, or through one relay B, which needs an open channel A to B with enough balance. A then issues B a ticket on that channel. About 70% of packets are relayed. Paths with two or more relays are not simulated.
- A ticket is worth `ticket price / winning probability`, by default 0.01 / 10% = 0.1 HOPR. Tickets are built, signed and checked for a win with `hopr-types`, which decides as the contract does; a losing ticket is dropped.
- Every ticket takes the next index of its channel, winning or not. The contract accepts any index at or above the channel's, and moves it past the redeemed one, so gaps are fine and winners are redeemed in issue order. A new channel epoch starts at zero. The indices are stored with the packets, so a restart continues after them, as hoprd does with its own.
- A relay redeems each winning ticket at once. A channel with a ticket waiting to be redeemed is not closed.

`--packets-per-sec` (default 30, so about two redemptions per second), `--ticket-price` (HOPR) and `--win-prob` change the model.

## Explorer

The overview is the home page. The other pages have their own hash routes, so they can be shared and reloaded, and back and forward work.

| Route | Shows |
| ----- | ----- |
| `#/accounts`, `#/account/<address>` | keys, balances, channels, packet and ticket counts, recent packets and events |
| `#/channels`, `#/channel/<id>` | verified state, event history, balance over time, tickets with their outcome |
| `#/packets?…`, `#/packet/<id>` | packets filtered by sender, relay, recipient, kind, outcome, time and block, paged; a packet with its ticket and redemption |
| `#/tickets?state=…` | winning tickets: pending, redeemed, failed or dropped |
| `#/path/<sender>/<relay>/<recipient>` | history of a path. A relay of `-` means direct, `#/path/<sender>/<recipient>` takes any relay, and `#/path/<sender>/<relay>/*` every recipient |
| `#/tx/<hash>` | leads to the packet or channel of a transaction |

The search box takes a name, address, key id, packet key, channel id, packet id or transaction hash.

Every value is labelled by where it comes from:

- **verified**: checked against storage proofs (keys, balances, channel state).
- **logs**: from on-chain event logs, which are not proven (history, balance over time, redemption blocks).
- **simulated**: packets and tickets, which exist only off chain, in the traffic generator.
- **node**: as the node reports it (gas balances).

### The store

Packets and events are kept in SQLite, `work/logs/eez-demo.db` (`--db`). The generator writes the packets, the dashboard reads the events from the logs again at every start. The latest 200000 packets are kept (`--keep-packets`), so counts on the pages cover that window. A winning ticket is linked to its redemption by channel, epoch and ticket index. After a restart the generator continues the ticket indices it stored, and marks what it had pending as dropped until an event shows it was redeemed.

**On a new chain, delete `work/logs/eez-demo.db*` before starting**, or the history of two chains is mixed.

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

It needs a devnet with the native contracts, `eez-rollup0.worktrees/hopr-rpc` next to this directory's repository (`../../repos/`) and the `blokli-client.worktrees/eez-rpc-backend` checkout next to the workspace (`../../../`). `kurtosis` has to be on the `PATH` for the proof signer tile.

Other endpoints:

```sh
cargo run --release -- all \
  --l2 http://127.0.0.1:8545 --l1 http://127.0.0.1:8546 \
  --registry 0x… --commitment-slot 0x… --enclave my-enclave \
  --listen 127.0.0.1:9000 --nodes 12 --packets-per-sec 60 --seed 7
```

`--l2` and `--l1` also read `L2_RPC` and `L1_RPC`. `--enclave ""` skips the proof signer logs. The default commitment slot is that of rollup id 1. Run one traffic generator per chain: two would use the same accounts and nonces.

## What goes through blokli-client

| What | How |
| ---- | --- |
| Accounts, channels (with ticket index and epoch), balances | `BlokliQueryClient` queries, all pinned to one block with `EezClient::at_block` |
| Domain separators, chain id, fee estimates, L2 head and safe head | `query_chain_info` |
| Nonces | `query_transaction_count` |
| Sending and confirming transactions | `BlokliTransactionClient`; they are signed locally |
| Verification counts and the tamper switch | `verification_stats` and, with the client's `demo` feature, `set_tamper` |
| L1-committed tier | a `TrustedHeads` that returns the hash from L1's registry |

Raw JSON-RPC remains where the client has no equivalent: `eth_getLogs` and `eth_blockNumber` for the event feed, the L1 reads of the registry commitment, and `eth_getBlockByHash`/`eth_getBlockByNumber` to find the L2 block with the committed hash. The chain id is configured (`--chain-id`, default 6290), as it is not part of the state.

## What is proven

Proven, against the state root of the block named in the status line under the header: accounts (key id, chain key, packet key, multiaddress), every channel (parties, balance, ticket index, epoch, closure time, status), HOPR balances, the channels contract's balance, and domain separators. The verification pill turns red if any answer fails; the page then keeps the last verified values, greyed out.

"Tamper" flips one byte of one storage proof value before verification, to show that the check is real.

Not proven:

- **The trust anchor.** For `latest` and `safe` the trusted block hash is the one in the node's own header, so the check only shows that the answers are consistent with that header. `L1-committed` takes the hash from the EEZ registry on L1, which is independent of the L2 node, but the L1 RPC is itself trusted. `tools/eez-verify` shows how to verify L1 reads from a beacon checkpoint; it is not plugged in here.
- Which block is the head, and whether `safe` is what L1 settled.
- Event logs, which drive the feed and the redeemed ticket count. A node can withhold them.
- The proof signer window, parsed from its service logs.
- The traffic generator's packets, tickets, winners and list of sent transactions, and so the packet counts of the explorer.
