//! `eez-verify`: check EEZ L2 data against a trusted L1 beacon checkpoint.

use std::{
    collections::BTreeMap,
    process::ExitCode,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use alloy_primitives::{address, utils::format_units, Address, B256, U256};
use alloy_rpc_types_eth::EIP1186AccountProofResponse;
use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use eez_verify::{
    blokli::{parse_hopr, Blokli},
    lightclient::{Finalized, LightClient, SLOTS_PER_PERIOD},
    proofs::{self, Channel},
    rpc::{self, Beacon, Execution},
};

const TOKEN: Address = address!("0x00000000000000000000000000000000000ee003");
const CHANNELS: Address = address!("0x00000000000000000000000000000000000ee002");
const MAX_UPDATES: u64 = 128;

#[derive(Parser)]
#[command(about = "Verify EEZ L2 data against a trusted L1 beacon block root")]
struct Args {
    /// Beacon node API (untrusted)
    #[arg(long)]
    beacon: String,
    /// L1 execution RPC (untrusted)
    #[arg(long)]
    l1: String,
    /// L2 RPC (untrusted)
    #[arg(long)]
    l2: String,
    /// Trusted L1 beacon block root
    #[arg(long)]
    checkpoint: B256,
    /// EEZ registry contract on L1
    #[arg(long)]
    eez: Address,
    #[arg(long)]
    rollup_id: u64,
    /// blokli GraphQL endpoint to compare with
    #[arg(long)]
    blokli: Option<String>,
    /// For RPCs that only serve proofs of the latest block: record proofs as blocks appear and
    /// wait up to this many seconds for one of them to be finalized
    #[arg(long, value_name = "SECONDS")]
    follow: Option<u64>,
    #[command(subcommand)]
    query: Query,
}

#[derive(Subcommand)]
enum Query {
    /// Native HOPR token balance
    Balance { address: Address },
    /// Channel from source to destination
    Channel {
        source: Address,
        destination: Address,
    },
    /// Channel by id
    ChannelId { id: B256 },
}

impl Query {
    /// The queried channel, `None` for a token balance.
    fn channel_id(&self) -> Option<B256> {
        match self {
            Query::Balance { .. } => None,
            Query::Channel {
                source,
                destination,
            } => Some(proofs::channel_id(*source, *destination)),
            Query::ChannelId { id } => Some(*id),
        }
    }

    fn target(&self) -> (Address, B256) {
        match self {
            Query::Balance { address } => (TOKEN, proofs::balance_slot(*address)),
            Query::Channel {
                source,
                destination,
            } => {
                let id = proofs::channel_id(*source, *destination);
                (CHANNELS, proofs::channel_slot(id))
            }
            Query::ChannelId { id } => (CHANNELS, proofs::channel_slot(*id)),
        }
    }
}

/// The verified result of one run.
struct Verified {
    l1: Finalized,
    l2_hash: B256,
    l2_number: u64,
    l2_timestamp: u64,
    l2_state_root: B256,
    value: U256,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("VERIFICATION FAILED: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<()> {
    let http = rpc::client()?;
    let beacon = Beacon {
        http: http.clone(),
        url: args.beacon.clone(),
    };
    let l1 = Execution {
        http: http.clone(),
        url: args.l1.clone(),
    };
    let l2 = Execution {
        http: http.clone(),
        url: args.l2.clone(),
    };

    let spec = beacon.chain_spec().await?;
    let bootstrap = beacon.bootstrap(args.checkpoint).await?;
    let mut client = LightClient::bootstrap(args.checkpoint, &bootstrap, spec)?;
    println!(
        "[1] checkpoint {} (slot {}, period {}): header and sync committee verified",
        args.checkpoint, client.checkpoint_slot, client.period
    );

    let verified = match args.follow {
        None => verify_now(&args, &beacon, &mut client, &l1, &l2).await?,
        Some(seconds) => follow(&args, &beacon, &mut client, &l1, &l2, seconds).await?,
    };
    report(&args, &verified);

    if let Some(url) = &args.blokli {
        let blokli = Blokli {
            http,
            url: url.clone(),
        };
        compare(&args.query, &verified, &blokli).await?;
    }
    Ok(())
}

/// Fetches a finality update, rotating the sync committee up to its period first.
async fn finalized(beacon: &Beacon, client: &mut LightClient) -> Result<Finalized> {
    let update = beacon.finality_update().await?;
    let target = update.signature_slot / SLOTS_PER_PERIOD;
    while client.period < target {
        let count = (target - client.period).min(MAX_UPDATES);
        let updates = beacon.updates(client.period, count).await?;
        ensure!(
            !updates.is_empty(),
            "no sync committee update for period {}",
            client.period
        );
        for next in updates.iter().take(count as usize) {
            client.rotate(next)?;
            println!("    sync committee rotated to period {}", client.period);
        }
    }
    client.verify_finality_update(&update)
}

/// Reads the settled L2 block hash out of a proof of the registry.
fn settled_hash(args: &Args, l1: &Finalized, proof: &EIP1186AccountProofResponse) -> Result<B256> {
    let slot = proofs::rollup_root_slot(args.rollup_id);
    let values = proofs::verify_storage(l1.header.execution.state_root, args.eez, &[slot], proof)?;
    let hash = B256::from(values[0]);
    ensure!(
        !hash.is_zero(),
        "rollup {} has no settled L2 block",
        args.rollup_id
    );
    Ok(hash)
}

fn verify_l2(
    args: &Args,
    l1: Finalized,
    l2_hash: B256,
    block: &serde_json::Value,
    proof: &EIP1186AccountProofResponse,
) -> Result<Verified> {
    let header = proofs::verify_header(block, l2_hash)?;
    let (contract, slot) = args.query.target();
    let values = proofs::verify_storage(header.state_root, contract, &[slot], proof)?;
    Ok(Verified {
        l1,
        l2_hash,
        l2_number: header.number,
        l2_timestamp: header.timestamp,
        l2_state_root: header.state_root,
        value: values[0],
    })
}

async fn verify_now(
    args: &Args,
    beacon: &Beacon,
    client: &mut LightClient,
    l1: &Execution,
    l2: &Execution,
) -> Result<Verified> {
    let trusted = finalized(beacon, client).await?;
    let number = trusted.header.execution.block_number;
    let slot = proofs::rollup_root_slot(args.rollup_id);
    let l1_proof = l1.proof(args.eez, &[slot], number).await.with_context(|| {
        format!(
            "no L1 proof at finalized block {number}; if the RPC only proves its latest block, \
             use --follow <seconds>"
        )
    })?;
    let l2_hash = settled_hash(args, &trusted, &l1_proof)?;
    let block = l2.block_by_hash(l2_hash).await?;
    let header = proofs::verify_header(&block, l2_hash)?;
    let (contract, slot) = args.query.target();
    let l2_proof = l2
        .proof(contract, &[slot], header.number)
        .await
        .with_context(|| {
            format!(
                "no L2 proof at settled block {}; if the RPC only proves its latest block, \
             use --follow <seconds>",
                header.number
            )
        })?;
    verify_l2(args, trusted, l2_hash, &block, &l2_proof)
}

/// Proofs recorded at the head of a chain, by block number.
type Recorded = BTreeMap<u64, EIP1186AccountProofResponse>;

async fn record(rpc: &Execution, contract: Address, slot: B256, into: &mut Recorded) {
    let Ok(head) = rpc.block_number().await else {
        return;
    };
    if into.contains_key(&head) {
        return;
    }
    // the head can move between the two calls; the next poll catches up
    if let Ok(proof) = rpc.proof(contract, &[slot], head).await {
        into.insert(head, proof);
    }
}

async fn follow(
    args: &Args,
    beacon: &Beacon,
    client: &mut LightClient,
    l1: &Execution,
    l2: &Execution,
    seconds: u64,
) -> Result<Verified> {
    let started = Instant::now();
    let registry_slot = proofs::rollup_root_slot(args.rollup_id);
    let (contract, slot) = args.query.target();
    let (mut l1_proofs, mut l2_proofs) = (Recorded::new(), Recorded::new());
    let mut trusted: Option<Finalized> = None;
    let mut last_poll: Option<Instant> = None;
    println!("    following both chains until a recorded L1 block is finalized");

    loop {
        record(l1, args.eez, registry_slot, &mut l1_proofs).await;
        record(l2, contract, slot, &mut l2_proofs).await;

        if last_poll.is_none_or(|t| t.elapsed() >= Duration::from_secs(12)) {
            last_poll = Some(Instant::now());
            let latest = finalized(beacon, client).await?;
            let number = latest.header.execution.block_number;
            if l1_proofs.contains_key(&number) {
                trusted = Some(latest);
            }
        }

        if let Some(l1_block) = &trusted {
            let number = l1_block.header.execution.block_number;
            let l1_proof = l1_proofs
                .get(&number)
                .context("recorded L1 proof is gone")?;
            let l2_hash = settled_hash(args, l1_block, l1_proof)?;
            let block = l2.block_by_hash(l2_hash).await?;
            let header = proofs::verify_header(&block, l2_hash)?;
            match l2_proofs.get(&header.number) {
                Some(proof) => {
                    return verify_l2(args, l1_block.clone(), l2_hash, &block, proof);
                }
                None => {
                    println!(
                        "    L2 block {} settled at L1 block {number} was not recorded, waiting",
                        header.number
                    );
                    trusted = None;
                }
            }
        }

        ensure!(
            started.elapsed() < Duration::from_secs(seconds),
            "no recorded block was finalized within {seconds} s ({} L1 and {} L2 proofs recorded)",
            l1_proofs.len(),
            l2_proofs.len()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

fn age(timestamp: u64) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs().saturating_sub(timestamp)
}

fn hopr(amount: U256) -> String {
    let text = format_units(amount, 18).unwrap_or_else(|_| amount.to_string());
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn report(args: &Args, v: &Verified) {
    let l1 = &v.l1.header;
    println!(
        "    finalized beacon slot {} signed by {}/512 (signature slot {}), finality and execution \
         branches verified",
        l1.beacon.slot, v.l1.participants, v.l1.signature_slot
    );
    println!(
        "    L1 execution block {} state root {} ({} s old)",
        l1.execution.block_number,
        l1.execution.state_root,
        age(l1.execution.timestamp)
    );
    println!(
        "[2] EEZ rollup {} root proven: L2 block hash {}",
        args.rollup_id, v.l2_hash
    );
    println!(
        "[3] L2 header verified: block {} state root {} ({} s old)",
        v.l2_number,
        v.l2_state_root,
        age(v.l2_timestamp)
    );
    match &args.query {
        Query::Balance { address } => {
            println!("[4] verified balance of {address}: {} HOPR", hopr(v.value));
        }
        Query::Channel { .. } | Query::ChannelId { .. } => match Channel::decode(v.value) {
            Ok(c) => println!(
                "[4] verified channel: status {} balance {} HOPR epoch {} ticketIndex {} \
                 closureTime {}",
                c.status_name(),
                hopr(c.balance),
                c.epoch,
                c.ticket_index,
                c.closure_time
            ),
            Err(error) => println!("[4] proven channel word {:#x}: {error}", v.value),
        },
    }
}

/// Prints how blokli's answer relates to the verified value. Differences are not proof failures.
async fn compare(query: &Query, v: &Verified, blokli: &Blokli) -> Result<()> {
    let (answer, matches, shown) = match query {
        Query::Balance { address } => {
            let answer = blokli.balance(*address).await?;
            let balance = answer.value["balance"]
                .as_str()
                .context("blokli returned no balance")?;
            let matches = parse_hopr(balance)? == v.value;
            let shown = balance.to_owned();
            (answer, matches, shown)
        }
        Query::Channel { .. } | Query::ChannelId { .. } => {
            let id = query.channel_id().context("not a channel query")?;
            let answer = blokli.channel(id).await?;
            let channels = answer.value["channels"]
                .as_array()
                .context("blokli returned no channel list")?;
            let chain = Channel::decode(v.value)?;
            let (matches, shown) = match channels.first() {
                None => (chain.status == 0, "no such channel".to_owned()),
                Some(c) => {
                    let balance = c["balance"].as_str().context("channel without balance")?;
                    let matches = parse_hopr(balance)? == chain.balance
                        && c["status"].as_str() == Some(chain.status_name())
                        && c["epoch"].as_u64() == Some(chain.epoch.into())
                        && c["ticketIndex"].as_str() == Some(&chain.ticket_index.to_string());
                    (matches, c.to_string())
                }
            };
            (answer, matches, shown)
        }
    };
    let verdict = match (matches, answer.indexed_block == v.l2_number) {
        (true, true) => "MATCH",
        (true, false) => "MATCH (at different heights)",
        (false, true) => "MISMATCH",
        (false, false) => "differs at different heights",
    };
    println!(
        "[5] blokli at L2 block {} vs verified block {}: {verdict}: {shown}",
        answer.indexed_block, v.l2_number
    );
    ensure!(
        matches || answer.indexed_block != v.l2_number,
        "blokli contradicts the proven state at block {}",
        v.l2_number
    );
    Ok(())
}
