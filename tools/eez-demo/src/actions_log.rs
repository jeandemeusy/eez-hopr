//! What the traffic generator did, as JSON lines read by the dashboard.

use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

use alloy_primitives::Address;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Bytes read from the end of the log, enough for the entries the dashboard shows.
const TAIL: u64 = 256 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Entry {
    /// A transaction that reached the chain.
    Tx(Tx),
    /// The packets of one second, which stay off chain.
    Packets(Batch),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tx {
    /// Unix seconds.
    pub at: u64,
    pub text: String,
    pub tx: String,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    pub at: u64,
    /// Start of the generator in Unix milliseconds, which with `seq` identifies the batch.
    pub run: u64,
    pub seq: u64,
    pub ticket_price: String,
    pub win_prob: f64,
    pub ticket_value: String,
    pub sent: u32,
    pub relayed: u32,
    pub winning: u32,
    /// Winning tickets not yet redeemed on chain.
    pub pending: usize,
    /// Since the generator started.
    pub totals: Totals,
    /// Some of the packets, to draw.
    pub sample: Vec<Packet>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Totals {
    pub direct: u64,
    pub relayed: u64,
    pub tickets: u64,
    pub winners: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Packet {
    /// Its id in the packet store.
    pub id: i64,
    /// Sender, relay if any, destination.
    pub path: Vec<Address>,
    /// Whether the ticket of the relay won.
    pub winning: bool,
}

pub fn append(path: &Path, entry: &Entry) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?
        .write_all(line.as_bytes())?;
    Ok(())
}

fn read_end(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(TAIL);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The latest transactions and packet batches, newest first. Empty if there is no log.
pub fn tail(path: &Path, txs: usize, batches: usize) -> (Vec<Tx>, Vec<Batch>) {
    let bytes = read_end(path).unwrap_or_default();
    let (mut found_txs, mut found_batches) = (Vec::new(), Vec::new());
    for line in String::from_utf8_lossy(&bytes).lines().rev() {
        if found_txs.len() == txs && found_batches.len() == batches {
            break;
        }
        // The first line may be cut off.
        match serde_json::from_str(line) {
            Ok(Entry::Tx(tx)) if found_txs.len() < txs => found_txs.push(tx),
            Ok(Entry::Packets(batch)) if found_batches.len() < batches => found_batches.push(batch),
            _ => {}
        }
    }
    (found_txs, found_batches)
}
