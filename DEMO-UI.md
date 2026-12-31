# The demo UI

A guide to the dashboard at <http://127.0.0.1:8090>. See [DEMO.md](DEMO.md) for what the demo is and how to start it.

The UI has two parts: the **overview**, a live view of the chain, and the **explorer**, a set of pages to look into accounts, channels, packets, tickets and paths. Both read the chain only through `blokli-client`, which checks values against storage proofs before the page shows them.

## Header

Always visible at the top.

- **Title and chain label**: `EEZ L2 · HOPR native channels`, and a reminder that there is no indexer.
- **Verification pill**: the most important element on the page.
  - Green, `Verified · block N · P proofs · T ms`: every state value on the page was checked against the state root of block N, with P storage proofs, in T milliseconds.
  - Red, `Verification failed`: at least one proof did not match. The page keeps showing the last verified values, greyed out.
  - Grey, `Stale` or `Not verified yet`: no fresh verified block, for example while the chain starts. `Disconnected` means the dashboard server is down.
- **Tier switch** (Latest / Safe / L1-committed): which block the state is read and verified at.
  - **Latest**: the newest L2 block, as the node reports it.
  - **Safe**: the newest L2 block that L1 has settled, as the node reports it.
  - **L1-committed**: the L2 block whose hash is stored in the EEZ registry on L1. The hash is read from L1, not from the L2 node, so this is the tier where the L2 node can no longer pick what the client trusts.
- **Tamper switch**: corrupts one byte of one storage proof before verification. The pill turns red and the status line names the slot that failed. Turn it off and the next refresh is green again. It exists to show that the check is real.

The tier and tamper settings are kept by the dashboard server, so they are the same for everyone who has the page open.

## Navigation bar

- **Overview · Accounts · Channels · Packets · Tickets · Paths**: the pages. Each page has its own address (`#/…`), so it can be reloaded, shared, and the browser's back and forward buttons work.
- **Provenance legend**: what the small coloured labels on values mean (see below).
- **Search box**: takes a node name, address, key id, packet key, channel id, packet id or transaction hash, and lists the matches as you type.

## Status line

Under the navigation bar.

- On the left, the traffic model: ticket price, winning probability, and the value of a winning ticket (price divided by probability, by default 0.01 / 10% = 0.1 HOPR).
- On the right, what was verified: the number of state values, the tier, the block hash and state root (click to copy). When verification fails, the error is shown here instead.

## Provenance labels

Every page labels its values by where they come from.

| Label | Meaning |
| ----- | ------- |
| **verified** | checked against storage proofs at the block in the pill: keys, multiaddresses, HOPR balances, channel state, domain separators |
| **logs** | from on-chain event logs, which are not proven: channel history, balance over time, redemption blocks, the event feed |
| **simulated** | produced off chain by the traffic generator: packets and tickets, winning or not |
| **node** | as the node reports it, not proven: gas balances, head numbers |

Hover a label for its full explanation and, for verified values, the block they were checked at.

## Overview

### Key figures

| Tile | Shows |
| ---- | ----- |
| L2 head | the newest L2 block, as the node reports it |
| Settled on L1 | the L2 safe head, and how many blocks it is behind the head |
| L1 commitment | the L2 block committed in the L1 registry, and its hash |
| Proof signer | the range of blocks the proof signer has re-executed and signed |
| Open channels | open channels, plus how many are closing and how many ever existed (verified) |
| HOPR in channels | HOPR locked in channels, and whether it matches the channels module's own balance (verified) |
| Redeemed on chain | winning tickets redeemed and HOPR paid out since the dashboard started (logs) |

On a healthy devnet, settled and committed follow the head within a few blocks.

### Payment channels graph

- Each circle is a node, with its name and key id. Each arrow is a channel from source to destination; its width shows the balance. Closing channels are drawn in their own colour, and so are winning tickets.
- Moving dots are packets on their way, along the channel they use.
- Hover a node or channel to highlight it and see balances. Click a node to open its account page.
- Above the graph, the packet counters: relayed, direct, tickets issued, winning tickets (with the actual winning share) and tickets pending redemption. Packets are simulated; only winning tickets reach the chain.

### Nodes table

Key id, name, chain address, packet key, multiaddress and HOPR balance of each announced node, all verified. Click a row to open the account; click an address or key to copy it.

### Side panel

- **Events**: the on-chain events as they come (announcements, channel opened, funded, ticket redeemed, closure started, closed), with block and transaction. From logs, not proven.
- **Generator**: what the traffic generator does: packet batches, tickets, and each transaction it sends with its result and gas.

## Explorer pages

### Accounts and account

- **Accounts** lists every node with key id, chain key, HOPR balance, open channels out and in, packets sent, relayed and received, winning tickets and HOPR earned.
- **An account** shows its balances (HOPR verified, gas from the node), counts of packets sent and relayed, tickets and winners, HOPR earned as a relay, and then:
  - **Identity**: chain key, packet key, multiaddress, key id.
  - **Outgoing and incoming channels**, with links to each.
  - **Recent packets** it was part of, and **recent activity on chain**.

### Channels and channel

- **Channels** lists every channel with status, balance, next ticket index, epoch, tickets issued, winners, winning share and HOPR paid.
- **A channel** (titled `source → destination`) shows:
  - its verified state: status, balance, next ticket index, epoch;
  - tickets issued, the actual winning share next to the configured probability, redeemed and paid;
  - **Endpoints**: both nodes;
  - **Balance over time**: a small chart from the funding and redemption events;
  - **History**: every on-chain event of the channel;
  - **Tickets issued on this channel**, winning or not.

### Packets and packet

- **Packets** lists the packets, newest first, paged. Columns: id, time, path, hops, the ticket (channel and index), its value, the result, and the redemption transaction.
  - Filters: sender, relay (any, or none for direct packets), recipient, kind (direct or relayed), time window, block range, and winning only.
  - Results: `no ticket` (direct packet), `lost` (losing ticket, dropped), or for a winner its state.
- **A packet** shows its **path** as a small graph, its **ticket** (channel, index, epoch, value, outcome), and for a winning ticket **what the redemption did on chain**: the events of the redemption transaction, from logs.

### Tickets

The winning tickets, with tabs by state and a count on each:

- **pending**: won, redemption not yet seen on chain;
- **redeemed**: the redemption event was found, matched by channel, epoch and ticket index;
- **failed**: the redemption transaction failed;
- **dropped**: was pending when the generator restarted and never showed up on chain.

Each row links to the packet, the channel and the redemption transaction.

### Paths

Pick a sender, a relay (any, or none for direct) and a recipient, for example alice → bob → carol.

- Totals: packets, relayed, tickets, redeemed, HOPR paid, first and last packet.
- **Carried by**: which relays carried the path's packets, with their share, winners and HOPR earned. With "any" relay this shows how traffic spread over relays.
- **Packets over time**: a chart of packets and winners.
- **Latest packets** on the path.

The page draws the path as a small graph, with the chosen hops highlighted over the other channels.

### Transaction

Searching a transaction hash, or following a transaction link, leads to the packet or channel it belongs to.

## How the data stays consistent

- All verified values on a page come from one block, the one in the pill, so balances and channel states never mix two moments.
- Counts of packets and tickets cover the latest 200,000 packets, kept in `work/logs/eez-demo.db`.
- The page refreshes on its own. A list you scrolled keeps its position while new rows arrive.
