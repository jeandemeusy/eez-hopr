//! Keeps the chain busy: announces the nodes, then opens, funds, redeems and closes channels.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alloy_consensus::{SignableTransaction, TxEip1559, TxEnvelope};
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{Address, B256, Bytes, TxKind, U64, U256};
use alloy_signer::SignerSync;
use alloy_signer_local::PrivateKeySigner;
use alloy_sol_types::SolCall;
use anyhow::{Context, Result, anyhow, bail};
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
    crypto::{
        prelude::{ChainKeypair, HalfKey, Hash, Keypair, OffchainKeypair, Response},
        vrf::derive_vrf_parameters,
    },
    internal::prelude::{
        AnnouncementData, KeyBinding, RedeemableTicket, TicketBuilder, WinningProbability,
    },
    primitive::prelude::HoprBalance,
};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{Instant, sleep};

use crate::{
    Common, TrafficArgs,
    actions_log::{self, Entry},
    amount::hopr,
    keys,
    plan::{Action, Channel, NODE_FUNDS, World},
    reads::{self, Snapshot},
    rpc::{Head, Rpc},
};

/// Unused gas is not charged, so one limit covers every call.
const GAS_LIMIT: u64 = 1_000_000;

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

struct Sent {
    tx: B256,
    receipt: Receipt,
}

struct Generator {
    rpc: Rpc,
    chain_id: u64,
    nodes: Vec<Node>,
    rng: StdRng,
    log: std::path::PathBuf,
    count: u64,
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

/// The `redeemTicket` calldata hoprd would send for a winning ticket.
fn redeem_input(
    issuer: &ChainKeypair,
    redeemer: &ChainKeypair,
    domain_separator: B256,
    amount: u128,
    index: u64,
    epoch: u32,
    rng: &mut StdRng,
) -> Result<Bytes> {
    let domain_separator = Hash::from(domain_separator.0);
    let mut half_key = || HalfKey::try_from(rng.random::<[u8; 32]>().as_ref());
    let response = Response::from_half_keys(&half_key()?, &half_key()?)?;
    let ack = TicketBuilder::default()
        .counterparty(redeemer.public().to_address())
        .amount(amount)
        .index(index)
        .channel_epoch(epoch)
        .win_prob(WinningProbability::ALWAYS)
        .challenge(response.to_challenge()?)
        .build_signed(issuer, &domain_separator)?
        .into_acknowledged(response);
    let vrf_params = derive_vrf_parameters(
        ack.ticket.verified_hash(),
        redeemer,
        domain_separator.as_ref(),
    )?;
    let ticket = RedeemableTicket {
        ticket: ack.ticket,
        response: ack.response,
        vrf_params,
        channel_dst: domain_separator,
    };
    let generator = BasicPayloadGenerator::new(redeemer.public().to_address(), contracts());
    payload_input(generator.redeem_ticket(ticket)?)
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

    /// Signs and sends a call from node `from` and waits for its receipt.
    async fn send(&self, from: usize, to: Address, input: Bytes) -> Result<Sent> {
        let signer = &self.nodes[from].signer;
        let nonce: U64 = self
            .rpc
            .call(
                "eth_getTransactionCount",
                json!([signer.address(), "pending"]),
            )
            .await?;
        let base_fee: u128 = self
            .head()
            .await?
            .base_fee_per_gas
            .unwrap_or_default()
            .saturating_to();
        let tip = 1_000_000_000;
        let tx = TxEip1559 {
            chain_id: self.chain_id,
            nonce: nonce.to(),
            gas_limit: GAS_LIMIT,
            max_fee_per_gas: base_fee * 2 + tip,
            max_priority_fee_per_gas: tip,
            to: TxKind::Call(to),
            value: U256::ZERO,
            access_list: Default::default(),
            input,
        };
        let signature = signer.sign_hash_sync(&tx.signature_hash())?;
        let raw = Bytes::from(TxEnvelope::from(tx.into_signed(signature)).encoded_2718());
        let hash: B256 = self
            .rpc
            .call("eth_sendRawTransaction", json!([raw]))
            .await?;

        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let receipt: Option<Receipt> = self
                .rpc
                .call("eth_getTransactionReceipt", json!([hash]))
                .await?;
            if let Some(receipt) = receipt {
                return Ok(Sent { tx: hash, receipt });
            }
            if Instant::now() > deadline {
                bail!("no receipt for {hash} after 60 s");
            }
            sleep(Duration::from_millis(250)).await;
        }
    }

    /// Sends, prints one line and records it for the dashboard. A revert is logged, not an error.
    async fn act(&mut self, from: usize, to: Address, input: Bytes, text: String) -> Result<()> {
        let sent = self
            .send(from, to, input)
            .await
            .map_err(|error| anyhow!("{text}: {error:#}"))?;
        self.count += 1;
        let ok = sent.receipt.status == U64::from(1);
        let entry = Entry {
            at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            text,
            tx: sent.tx.to_string(),
            block: sent.receipt.block_number.to(),
            gas: sent.receipt.gas_used.to(),
            ok,
        };
        println!(
            "#{} {} | tx {} block {} gas {} {}",
            self.count,
            entry.text,
            entry.tx,
            entry.block,
            entry.gas,
            if ok { "ok" } else { "REVERTED" }
        );
        actions_log::append(&self.log, &entry)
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
                self.refill(index).await?;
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

    async fn refill(&mut self, node: usize) -> Result<()> {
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
        self.act(0, TOKEN_ADDRESS, input.into(), text).await
    }

    async fn step(&mut self) -> Result<()> {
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
        let Some(action) = world.choose(&mut self.rng) else {
            return Ok(());
        };
        let name = |i: usize| self.nodes[i].name.clone();
        let h = |wei: u128| hopr(U256::from(wei));
        let (from, input, text) = match action {
            Action::Refill { node } => return self.refill(node).await,
            Action::Fund {
                source,
                destination,
                amount,
            } => (
                source,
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
                    h(amount)
                ),
            ),
            Action::Redeem {
                source,
                destination,
                amount,
                index,
                epoch,
            } => {
                let text = format!(
                    "{} redeems a {} HOPR ticket #{index} from {}",
                    name(destination),
                    h(amount),
                    name(source)
                );
                let input = redeem_input(
                    &self.nodes[source].chain_key()?,
                    &self.nodes[destination].chain_key()?,
                    snapshot.domain_separator,
                    amount,
                    index,
                    epoch,
                    &mut self.rng,
                )?;
                (destination, input, text)
            }
            Action::InitiateClosure {
                source,
                destination,
            } => (
                source,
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
        self.act(from, CHANNELS_ADDRESS, input, text).await
    }
}

pub async fn run(common: Common, args: TrafficArgs) -> Result<()> {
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
    };
    while let Err(error) = generator.setup().await {
        eprintln!("setup failed, retrying: {error:#}");
        sleep(Duration::from_secs(3)).await;
    }

    let mut ticks = tokio::time::interval(Duration::from_millis(args.pace_ms.max(1)));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = generator.step().await {
            eprintln!("action failed: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_hoprd_payloads() {
        let alice =
            ChainKeypair::from_secret(keys::signer(0).unwrap().to_bytes().as_slice()).unwrap();
        let bob =
            ChainKeypair::from_secret(keys::signer(1).unwrap().to_bytes().as_slice()).unwrap();
        let mut rng = StdRng::seed_from_u64(1);
        let redeem = redeem_input(
            &alice,
            &bob,
            eez_native::channels::compute_domain_separator(6290),
            10,
            0,
            1,
            &mut rng,
        )
        .unwrap();
        assert_eq!(
            redeem[..4],
            eez_native::channels::IChannels::redeemTicketCall::SELECTOR
        );
        let announce = announce_input(&alice, 0).unwrap();
        assert_eq!(announce[..4], eez_native::token::IToken::sendCall::SELECTOR);
    }
}
