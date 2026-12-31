//! Live demo of an EEZ L2 that runs HOPR payment channels and proof of relay as native state.

mod actions_log;
mod amount;
mod chain;
mod explore;
mod feed;
mod keys;
mod packets;
mod plan;
mod reads;
mod rpc;
mod serve;
mod signer_log;
mod store;
mod traffic;

use std::{net::SocketAddr, path::PathBuf};

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(about = "HOPR native channels on an EEZ L2: traffic generator and verified dashboard")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Keeps the chain busy with announcements, channels, tickets and closures.
    Traffic {
        #[command(flatten)]
        common: Common,
        #[command(flatten)]
        traffic: TrafficArgs,
    },
    /// Serves the dashboard.
    Serve {
        #[command(flatten)]
        common: Common,
        #[command(flatten)]
        serve: ServeArgs,
    },
    /// Runs the traffic generator and the dashboard in one process.
    All {
        #[command(flatten)]
        common: Common,
        #[command(flatten)]
        traffic: TrafficArgs,
        #[command(flatten)]
        serve: ServeArgs,
    },
}

#[derive(Args, Clone)]
pub struct Common {
    /// L2 JSON-RPC endpoint.
    #[arg(long, env = "L2_RPC", default_value = "http://127.0.0.1:63040")]
    pub l2: String,
    /// Chain id of the L2. It is not part of the state, so the client is configured with it.
    #[arg(long, default_value_t = 6290)]
    pub chain_id: u64,
    /// File the traffic generator appends its actions to and the dashboard reads.
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../work/logs/eez-demo-actions.jsonl"))]
    pub actions_log: PathBuf,
    /// Database of packets and events, which the explorer shows. Delete it for a new devnet.
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../work/logs/eez-demo.db"))]
    pub db: PathBuf,
}

#[derive(Args, Clone)]
pub struct TrafficArgs {
    /// Number of HOPR nodes, the Anvil test accounts 0 onwards.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u8).range(2..=19))]
    pub nodes: u8,
    /// Simulated packets sent per second.
    #[arg(long, default_value_t = 30)]
    pub packets_per_sec: u32,
    /// Expected payout of a ticket, in HOPR.
    #[arg(long, default_value = "0.01")]
    pub ticket_price: String,
    /// Probability of a ticket to win. A winning ticket is worth the price divided by it.
    #[arg(long, default_value_t = 0.1)]
    pub win_prob: f64,
    /// Seed of the action selection.
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Packets the explorer keeps, the latest ones.
    #[arg(long, default_value_t = 200_000)]
    pub keep_packets: u32,
}

#[derive(Args, Clone)]
pub struct ServeArgs {
    /// Address the dashboard listens on.
    #[arg(long, default_value = "127.0.0.1:8090")]
    pub listen: SocketAddr,
    /// L1 JSON-RPC endpoint.
    #[arg(long, env = "L1_RPC", default_value = "http://127.0.0.1:61328")]
    pub l1: String,
    /// EEZ registry contract on L1.
    #[arg(long, default_value = "0x5fbdb2315678afecb367f032d93f642f64180aa3")]
    pub registry: String,
    /// L1 storage slot of the committed L2 block hash of this rollup.
    #[arg(
        long,
        default_value = "0xe90b7bceb6e7df5418fb78d8ee546e97c83a08bbccc01a0644d599ccd2a7c2e1"
    )]
    pub commitment_slot: String,
    /// Kurtosis enclave of the proof signer, empty to not read its logs.
    #[arg(long, default_value = "eez-dev")]
    pub enclave: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Traffic { common, traffic } => traffic::run(common, traffic).await,
        Command::Serve { common, serve } => serve::run(common, serve).await,
        Command::All {
            common,
            traffic,
            serve,
        } => {
            tokio::try_join!(
                serve::run(common.clone(), serve),
                traffic::run(common, traffic)
            )?;
            Ok(())
        }
    }
}
