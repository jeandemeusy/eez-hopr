//! Keeps the chain busy: announces the nodes, then opens, funds and closes channels and sends
//! simulated packets over them. Only the winning tickets of the relays reach the chain.
//!
//! Packets go out once a second. Transactions are sent without waiting for them, so a slow block
//! does not slow the packets down; their receipts are collected in the following seconds.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy_consensus::{SignableTransaction, TxEip1559, TxEnvelope};
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{Address, B256, Bytes, TxKind, U64, U256, utils::parse_ether};
use alloy_signer::SignerSync;
use alloy_signer_local::PrivateKeySigner;
use alloy_sol_types::SolCall;
use anyhow::{Context, Result, anyhow, bail};
use eez_hopr_rpc::types::ChannelStatus;
use eez_native::{
    ANNOUNCEMENTS_ADDRESS, CHANNELS_ADDRESS, TOKEN_ADDRESS,
    announcements::KEY_BINDING_FEE,
    channels::IChannels::{
        closeIncomingChannelCall, finalizeOutgoingChannelClosureCall, fundChannelCall,
        initiateOutgoingChannelClosureCall, updateDomainSeparatorCall,
        updateLedgerDomainSeparatorCall,
    },
    token::IToken::transferCall,
};
use hopr_bindings::ContractAddresses;
use hopr_types::{
    chain::payload::{BasicPayloadGenerator, PayloadGenerator},
    crypto::prelude::{ChainKeypair, HalfKey, Hash, Keypair, OffchainKeypair, Response},
    internal::prelude::{
        AcknowledgedTicket, AnnouncementData, KeyBinding, TicketBuilder, WinningProbability,
    },
    primitive::prelude::HoprBalance,
};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{Instant, sleep};

use crate::{
    Common, TrafficArgs,
    actions_log::{self, Batch, Entry, Packet, Totals, Tx},
    amount::hopr,
    keys,
    packets::{Book, Pair, TicketParams},
    plan::{Action, Channel, NODE_FUNDS, World},
    reads::{self, Snapshot},
    rpc::{Head, Rpc},
};

/// Unused gas is not charged, so one limit covers every call.
const GAS_LIMIT: u64 = 1_000_000;
/// Seconds between two changes of the channels, once enough are open.
const CHANGE_EVERY: u64 = 4;
/// Packets of a batch the dashboard gets to draw.
const SAMPLE: usize = 24;
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    status: U64,
    block_number: U64,
    gas_used: U64,
}

struct Node {
    name: String,
    signer: PrivateKeySigner,
}

impl Node {
    fn address(&self) -> Address {
        self.signer.address()
    }

    fn chain_key(&self) -> Result<ChainKeypair> {
        Ok(ChainKeypair::from_secret(
            self.signer.to_bytes().as_slice(),
        )?)
    }
}

/// A winning ticket a relay still has to redeem.
struct Winner {
    pair: Pair,
    epoch: u32,
    index: u64,
    input: Bytes,
}

/// What a sent transaction is for.
enum Purpose {
    Redeem(Pair),
    /// A change of the channels, and the channel it closes.
    Change(Option<Pair>),
}

struct InFlight {
    hash: B256,
    text: String,
    sent: Instant,
    purpose: Purpose,
}

struct Generator {
    rpc: Rpc,
    chain_id: u64,
    nodes: Vec<Node>,
    rng: StdRng,
    log: std::path::PathBuf,
    count: u64,
    /// Next nonce of each sender, ahead of the node while transactions are pending.
    nonces: HashMap<usize, u64>,
    params: TicketParams,
    packets_per_sec: u32,
    book: Book,
    winners: VecDeque<Winner>,
    in_flight: Vec<InFlight>,
    totals: Totals,
    /// Unix milliseconds of the start.
    run: u64,
    second: u64,
}

fn unix_millis() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn payload_input(tx: hopr_types::chain::payload::TransactionRequest) -> Result<Bytes> {
    let input = tx.input.input().context("payload without calldata")?;
    Ok(Bytes::copy_from_slice(input))
}

fn contracts() -> ContractAddresses {
    ContractAddresses {
        channels: CHANNELS_ADDRESS,
        token: TOKEN_ADDRESS,
        announcements: ANNOUNCEMENTS_ADDRESS,
        ..Default::default()
    }
}

/// The ticket the sender issues to the relay, already acknowledged by the next hop.
fn issue_ticket(
    sender: &ChainKeypair,
    relay: Address,
    domain_separator: &Hash,
    params: &TicketParams,
    index: u64,
    epoch: u32,
    rng: &mut StdRng,
) -> Result<AcknowledgedTicket> {
    let mut half_key = || HalfKey::try_from(rng.random::<[u8; 32]>().as_ref());
    let response = Response::from_half_keys(&half_key()?, &half_key()?)?;
    Ok(TicketBuilder::default()
        .counterparty(relay.0.0)
        .amount(params.value)
        .index(index)
        .channel_epoch(epoch)
        .win_prob(WinningProbability::try_from_f64(params.win_prob)?)
        .challenge(response.to_challenge()?)
        .build_signed(sender, domain_separator)?
        .into_acknowledged(response))
}

/// The `redeemTicket` calldata hoprd would send. Fails for a losing ticket.
fn redeem_input(
    ticket: AcknowledgedTicket,
    relay: &ChainKeypair,
    domain_separator: &Hash,
) -> Result<Bytes> {
    let generator = BasicPayloadGenerator::new(relay.public().to_address(), contracts());
    payload_input(generator.redeem_ticket(ticket.into_redeemable(relay, domain_separator)?)?)
}

/// The key binding and multiaddress announcement hoprd would send for node `index`.
fn announce_input(chain_key: &ChainKeypair, index: u8) -> Result<Bytes> {
    let packet_key = OffchainKeypair::from_secret(&[index + 1; 32])?;
    let me = chain_key.public().to_address();
    let multiaddr = format!("/ip4/10.0.0.{}/tcp/9091", index + 1).parse()?;
    let announcement = AnnouncementData::new(KeyBinding::new(me, &packet_key), Some(multiaddr))?;
    let generator = BasicPayloadGenerator::new(me, contracts());
    payload_input(generator.announce(announcement, HoprBalance::from(KEY_BINDING_FEE))?)
}

impl Generator {
    async fn head(&self) -> Result<Head> {
        self.rpc.head("latest").await?.context("no latest block")
    }

    /// The verified state at the latest block, and that block.
    async fn state(&self) -> Result<(Snapshot, Head)> {
        let head = self.head().await?;
        let addresses: Vec<Address> = self.nodes.iter().map(Node::address).collect();
        let snapshot = reads::snapshot(
            &self.rpc,
            self.chain_id,
            head.number.to(),
            head.hash,
            &addresses,
            false,
        )
        .await?;
        Ok((snapshot, head))
    }

    fn world(&self, snapshot: &Snapshot, now: u64) -> World {
        let index = |address| self.nodes.iter().position(|n| n.address() == address);
        World {
            now,
            balances: self
                .nodes
                .iter()
                .map(|n| snapshot.balance(n.address()).saturating_to())
                .collect(),
            channels: snapshot
                .channels
                .iter()
                .filter_map(|c| {
                    Some(Channel {
                        source: index(c.source)?,
                        destination: index(c.destination)?,
                        status: c.data.status,
                        balance: c.data.balance.saturating_to(),
                        ticket_index: c.data.ticket_index,
                        epoch: c.data.epoch,
                        closure_time: c.data.closure_time,
                    })
                })
                .collect(),
        }
    }

    /// Signs and sends a call from node `from` without waiting for it.
    async fn submit(&mut self, from: usize, to: Address, input: Bytes) -> Result<B256> {
        let signer = &self.nodes[from].signer;
        let pending: U64 = self
            .rpc
            .call(
                "eth_getTransactionCount",
                json!([signer.address(), "pending"]),
            )
            .await?;
        let nonce = self
            .nonces
            .get(&from)
            .map_or(pending.to(), |&next| next.max(pending.to()));
        let base_fee: u128 = self
            .head()
            .await?
            .base_fee_per_gas
            .unwrap_or_default()
            .saturating_to();
        let tip = 1_000_000_000;
        let tx = TxEip1559 {
            chain_id: self.chain_id,
            nonce,
            gas_limit: GAS_LIMIT,
            max_fee_per_gas: base_fee * 2 + tip,
            max_priority_fee_per_gas: tip,
            to: TxKind::Call(to),
            value: U256::ZERO,
            access_list: Default::default(),
            input,
        };
        let signature = self.nodes[from]
            .signer
            .sign_hash_sync(&tx.signature_hash())?;
        let raw = Bytes::from(TxEnvelope::from(tx.into_signed(signature)).encoded_2718());
        match self.rpc.call("eth_sendRawTransaction", json!([raw])).await {
            Ok(hash) => {
                self.nonces.insert(from, nonce + 1);
                Ok(hash)
            }
            Err(error) => {
                // Ask the node again next time.
                self.nonces.remove(&from);
                Err(error)
            }
        }
    }

    async fn receipt(&self, hash: B256) -> Result<Option<Receipt>> {
        self.rpc
            .call("eth_getTransactionReceipt", json!([hash]))
            .await
    }

    /// Prints one line and records it for the dashboard. A revert is logged, not an error.
    fn record(&mut self, hash: B256, text: String, receipt: &Receipt) -> Result<()> {
        self.count += 1;
        let ok = receipt.status == U64::from(1);
        let tx = Tx {
            at: unix_millis()? / 1000,
            text,
            tx: hash.to_string(),
            block: receipt.block_number.to(),
            gas: receipt.gas_used.to(),
            ok,
        };
        println!(
            "#{} {} | tx {} block {} gas {} {}",
            self.count,
            tx.text,
            tx.tx,
            tx.block,
            tx.gas,
            if ok { "ok" } else { "REVERTED" }
        );
        actions_log::append(&self.log, &Entry::Tx(tx))
    }

    /// Sends a call and waits for it, for the setup.
    async fn act(&mut self, from: usize, to: Address, input: Bytes, text: String) -> Result<()> {
        let hash = self
            .submit(from, to, input)
            .await
            .map_err(|error| anyhow!("{text}: {error:#}"))?;
        let deadline = Instant::now() + RECEIPT_TIMEOUT;
        loop {
            if let Some(receipt) = self.receipt(hash).await? {
                return self.record(hash, text, &receipt);
            }
            if Instant::now() > deadline {
                bail!("{text}: no receipt for {hash}");
            }
            sleep(Duration::from_millis(250)).await;
        }
    }

    /// Records the transactions that made it into a block.
    async fn collect(&mut self) -> Result<()> {
        let mut waiting = Vec::new();
        for tx in std::mem::take(&mut self.in_flight) {
            let receipt = self.receipt(tx.hash).await.unwrap_or_default();
            if receipt.is_none() && tx.sent.elapsed() < RECEIPT_TIMEOUT {
                waiting.push(tx);
                continue;
            }
            match tx.purpose {
                Purpose::Redeem(pair) => self.book.settled(pair, self.params.value),
                Purpose::Change(Some(pair)) => self.book.hold(pair, false),
                Purpose::Change(None) => {}
            }
            match receipt {
                Some(receipt) => self.record(tx.hash, tx.text, &receipt)?,
                None => {
                    eprintln!("no receipt for {}: {}", tx.hash, tx.text);
                    self.nonces.clear();
                }
            }
        }
        self.in_flight = waiting;
        Ok(())
    }

    /// Redeems the winning tickets, in the order they were issued, which keeps the indices of each
    /// channel ascending. A ticket that cannot be sent stays for the next second.
    async fn redeem(&mut self) -> Result<()> {
        while let Some(winner) = self.winners.front() {
            let (pair, epoch, index) = (winner.pair, winner.epoch, winner.index);
            let input = winner.input.clone();
            let (source, relay) = pair;
            let text = format!(
                "{} redeems ticket #{index} of {} HOPR from {}",
                self.nodes[relay].name,
                hopr(U256::from(self.params.value)),
                self.nodes[source].name
            );
            if self.book.redeemable(pair, epoch, index) {
                let hash = self
                    .submit(relay, CHANNELS_ADDRESS, input)
                    .await
                    .map_err(|error| anyhow!("{text}: {error:#}"))?;
                self.in_flight.push(InFlight {
                    hash,
                    text,
                    sent: Instant::now(),
                    purpose: Purpose::Redeem(pair),
                });
            } else {
                eprintln!("dropped: {text}, the channel no longer takes it");
                self.book.settled(pair, self.params.value);
            }
            self.winners.pop_front();
        }
        Ok(())
    }

    /// Sends one second of packets and keeps the winning tickets of the relays.
    fn send_packets(&mut self, domain_separator: B256) -> Result<()> {
        let domain_separator = Hash::from(domain_separator.0);
        let (mut relayed, mut winning) = (0, 0);
        let mut sample = Vec::new();
        for i in 0..self.packets_per_sec {
            let path = self
                .book
                .path(self.nodes.len(), &self.params, &mut self.rng);
            let mut won = false;
            if let Some(relay) = path.relay {
                let pair = (path.source, relay);
                let (index, epoch) = self.book.issue(pair).context("relay without a channel")?;
                let relay_key = self.nodes[relay].chain_key()?;
                let ticket = issue_ticket(
                    &self.nodes[path.source].chain_key()?,
                    self.nodes[relay].address(),
                    &domain_separator,
                    &self.params,
                    index,
                    epoch,
                    &mut self.rng,
                )?;
                won = ticket.is_winning(&relay_key, &domain_separator);
                if won {
                    self.book.won(pair, self.params.value);
                    self.winners.push_back(Winner {
                        pair,
                        epoch,
                        index,
                        input: redeem_input(ticket, &relay_key, &domain_separator)?,
                    });
                }
                relayed += 1;
                winning += u32::from(won);
            }
            // Evenly spread over the second, and every winner.
            let step = (self.packets_per_sec as usize / SAMPLE).max(1);
            if won || (i as usize).is_multiple_of(step) {
                sample.push(Packet {
                    path: [Some(path.source), path.relay, Some(path.destination)]
                        .into_iter()
                        .flatten()
                        .map(|node| self.nodes[node].address())
                        .collect(),
                    winning: won,
                });
            }
        }
        self.totals.direct += u64::from(self.packets_per_sec - relayed);
        self.totals.relayed += u64::from(relayed);
        self.totals.tickets += u64::from(relayed);
        self.totals.winners += u64::from(winning);
        let pending = self.winners.len()
            + self
                .in_flight
                .iter()
                .filter(|t| matches!(t.purpose, Purpose::Redeem(_)))
                .count();
        if self.second.is_multiple_of(10) {
            let t = self.totals;
            println!(
                "packets: direct {} relayed {} tickets {} winners {} pending {pending}",
                t.direct, t.relayed, t.tickets, t.winners
            );
        }
        actions_log::append(
            &self.log,
            &Entry::Packets(Batch {
                at: unix_millis()? / 1000,
                run: self.run,
                seq: self.second,
                ticket_price: hopr(U256::from(self.params.price)),
                win_prob: self.params.win_prob,
                ticket_value: hopr(U256::from(self.params.value)),
                sent: self.packets_per_sec,
                relayed,
                winning,
                pending,
                totals: self.totals,
                sample,
            }),
        )
    }

    /// Sets the domain separators, funds the nodes and announces them. Skips what exists.
    async fn setup(&mut self) -> Result<()> {
        let (snapshot, _) = self.state().await?;
        if snapshot.domain_separator.is_zero() {
            for input in [
                updateDomainSeparatorCall {}.abi_encode(),
                updateLedgerDomainSeparatorCall {}.abi_encode(),
            ] {
                self.act(
                    0,
                    CHANNELS_ADDRESS,
                    input.into(),
                    "set a domain separator".to_owned(),
                )
                .await?;
            }
        }
        for index in 0..self.nodes.len() {
            let address = self.nodes[index].address();
            let name = self.nodes[index].name.clone();
            if index > 0 && snapshot.balance(address) < U256::from(NODE_FUNDS / 2) {
                let (input, text) = self.refill(index);
                self.act(0, TOKEN_ADDRESS, input, text).await?;
            }
            if snapshot.accounts.iter().all(|a| a.chain_key != address) {
                let input = announce_input(&self.nodes[index].chain_key()?, u8::try_from(index)?)?;
                self.act(
                    index,
                    TOKEN_ADDRESS,
                    input,
                    format!("{name} announces itself"),
                )
                .await?;
            }
        }
        Ok(())
    }

    fn refill(&self, node: usize) -> (Bytes, String) {
        let input = transferCall {
            to: self.nodes[node].address(),
            amount: U256::from(NODE_FUNDS),
        }
        .abi_encode();
        let text = format!(
            "{} sends {} HOPR to {}",
            self.nodes[0].name,
            hopr(U256::from(NODE_FUNDS)),
            self.nodes[node].name
        );
        (input.into(), text)
    }

    /// Picks the next change of the channels and sends it.
    async fn change_channels(&mut self, world: &World) -> Result<()> {
        let Some(action) = world.choose(&mut self.rng) else {
            return Ok(());
        };
        // A ticket redeemed after its channel closed would revert.
        let closes = match action {
            Action::FinalizeClosure {
                source,
                destination,
            }
            | Action::CloseIncoming {
                source,
                destination,
            } => {
                if self.book.owed((source, destination)) > 0 {
                    return Ok(());
                }
                Some((source, destination))
            }
            _ => None,
        };
        let name = |i: usize| self.nodes[i].name.clone();
        let (from, to, input, text) = match action {
            Action::Refill { node } => {
                let (input, text) = self.refill(node);
                (0, TOKEN_ADDRESS, input, text)
            }
            Action::Fund {
                source,
                destination,
                amount,
            } => (
                source,
                CHANNELS_ADDRESS,
                Bytes::from(
                    fundChannelCall {
                        account: self.nodes[destination].address(),
                        amount: alloy_primitives::aliases::U96::from(amount),
                    }
                    .abi_encode(),
                ),
                format!(
                    "{} funds the channel to {} with {} HOPR",
                    name(source),
                    name(destination),
                    hopr(U256::from(amount))
                ),
            ),
            Action::InitiateClosure {
                source,
                destination,
            } => (
                source,
                CHANNELS_ADDRESS,
                initiateOutgoingChannelClosureCall {
                    destination: self.nodes[destination].address(),
                }
                .abi_encode()
                .into(),
                format!(
                    "{} starts closing the channel to {}",
                    name(source),
                    name(destination)
                ),
            ),
            Action::FinalizeClosure {
                source,
                destination,
            } => (
                source,
                CHANNELS_ADDRESS,
                finalizeOutgoingChannelClosureCall {
                    destination: self.nodes[destination].address(),
                }
                .abi_encode()
                .into(),
                format!(
                    "{} finalizes the closure of the channel to {}",
                    name(source),
                    name(destination)
                ),
            ),
            Action::CloseIncoming {
                source,
                destination,
            } => (
                destination,
                CHANNELS_ADDRESS,
                closeIncomingChannelCall {
                    source: self.nodes[source].address(),
                }
                .abi_encode()
                .into(),
                format!(
                    "{} closes the incoming channel from {}",
                    name(destination),
                    name(source)
                ),
            ),
        };
        let hash = self
            .submit(from, to, input)
            .await
            .map_err(|error| anyhow!("{text}: {error:#}"))?;
        if let Some(pair) = closes {
            self.book.hold(pair, true);
        }
        self.in_flight.push(InFlight {
            hash,
            text,
            sent: Instant::now(),
            purpose: Purpose::Change(closes),
        });
        Ok(())
    }

    /// One second of traffic.
    async fn step(&mut self) -> Result<()> {
        // Before reading the state, which then includes what is collected here.
        self.collect().await?;
        let (snapshot, head) = self.state().await?;
        // A node whose announcement failed earlier is retried before it takes part.
        if self
            .nodes
            .iter()
            .any(|n| snapshot.accounts.iter().all(|a| a.chain_key != n.address()))
        {
            return self.setup().await;
        }
        let world = self.world(&snapshot, head.timestamp.to());
        self.book.sync(&world.channels);
        self.second += 1;

        let few_open = world
            .channels
            .iter()
            .filter(|c| c.status == ChannelStatus::Open)
            .count()
            < self.nodes.len();
        let changing = self
            .in_flight
            .iter()
            .any(|t| matches!(t.purpose, Purpose::Change(_)));
        if !changing && (few_open || self.second.is_multiple_of(CHANGE_EVERY)) {
            self.change_channels(&world).await?;
        }
        self.send_packets(snapshot.domain_separator)?;
        self.redeem().await
    }
}

pub async fn run(common: Common, args: TrafficArgs) -> Result<()> {
    let price = parse_ether(&args.ticket_price).context("ticket price")?;
    let params = TicketParams::new(price.to(), args.win_prob)?;
    let rpc = Rpc::new(&common.l2)?;
    let nodes = keys::names()?
        .into_iter()
        .zip(0..args.nodes)
        .map(|((_, name), index)| {
            Ok(Node {
                name: name.to_owned(),
                signer: keys::signer(index)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let chain_id = loop {
        match rpc.call::<U64>("eth_chainId", json!([])).await {
            Ok(id) => break id.to(),
            Err(error) => eprintln!("waiting for the L2 node: {error:#}"),
        }
        sleep(Duration::from_secs(2)).await;
    };
    let mut generator = Generator {
        rpc,
        chain_id,
        nodes,
        rng: StdRng::seed_from_u64(args.seed),
        log: common.actions_log,
        count: 0,
        nonces: HashMap::new(),
        params,
        packets_per_sec: args.packets_per_sec,
        book: Book::default(),
        winners: VecDeque::new(),
        in_flight: Vec::new(),
        totals: Totals::default(),
        run: unix_millis()?,
        second: 0,
    };
    println!(
        "ticket price {} HOPR, winning probability {}, winning ticket {} HOPR, {} packets/s",
        hopr(U256::from(params.price)),
        params.win_prob,
        hopr(U256::from(params.value)),
        args.packets_per_sec
    );
    while let Err(error) = generator.setup().await {
        eprintln!("setup failed, retrying: {error:#}");
        sleep(Duration::from_secs(3)).await;
    }

    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = generator.step().await {
            eprintln!("step failed: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::HOPR;

    fn key(index: u8) -> ChainKeypair {
        ChainKeypair::from_secret(keys::signer(index).unwrap().to_bytes().as_slice()).unwrap()
    }

    #[test]
    fn builds_the_hoprd_payloads() {
        let (alice, bob) = (key(0), key(1));
        let dst = Hash::from(eez_native::channels::compute_domain_separator(6290).0);
        let params = TicketParams::new(HOPR / 100, 0.1).unwrap();
        let relay = keys::signer(1).unwrap().address();
        let mut rng = StdRng::seed_from_u64(1);
        let mut winners = 0;
        for index in 0..500 {
            let ticket = issue_ticket(&alice, relay, &dst, &params, index, 1, &mut rng).unwrap();
            assert_eq!(
                ticket.verified_ticket().amount,
                HoprBalance::from(params.value)
            );
            assert_eq!(ticket.verified_ticket().index, index);
            let winning = ticket.is_winning(&bob, &dst);
            let input = redeem_input(ticket, &bob, &dst);
            // Only a winning ticket can be turned into a redemption.
            assert_eq!(input.is_ok(), winning);
            if let Ok(input) = input {
                winners += 1;
                assert_eq!(
                    input[..4],
                    eez_native::channels::IChannels::redeemTicketCall::SELECTOR
                );
            }
        }
        // About one in ten.
        assert!((25..=80).contains(&winners), "{winners}");

        let announce = announce_input(&alice, 0).unwrap();
        assert_eq!(announce[..4], eez_native::token::IToken::sendCall::SELECTOR);
    }
}
