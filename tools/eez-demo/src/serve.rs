//! The dashboard: keeps a verified view of the chain and serves it to one embedded page.

use std::{
    str::FromStr,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result};
use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header::CONTENT_TYPE},
    response::Html,
    routing::{get, post},
};
use blokli_client::{
    BlokliClientError, ErrorKind,
    eez::{BlockTag, EezClient, TrustedHeads},
};
use eez_hopr_rpc::types::ChannelStatus;
use eez_native::{ANNOUNCEMENTS_ADDRESS, CHANNELS_ADDRESS, TOKEN_ADDRESS};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{net::TcpListener, process::Command, time::sleep};

use crate::{
    Common, ServeArgs,
    actions_log::{self, Batch, Tx},
    amount::hopr,
    chain,
    explore::{self, Explorer},
    feed::{Book, Item, Kind, Log},
    keys,
    reads::{self, Snapshot, Stats},
    rpc::Rpc,
    signer_log::{self, Window},
    store::Store,
};

const PAGE: &str = include_str!("page.html");
const SCRIPT: &str = include_str!("explore.js");
/// Feed items kept.
const FEED: usize = 40;
/// Blocks asked for per log request.
const LOG_RANGE: u64 = 2000;

/// Which block the state is read at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Tier {
    #[default]
    Latest,
    /// Settled on L1, as the node says.
    Safe,
    /// The block committed in the L1 registry, verified against the hash read from L1.
    L1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Settings {
    tier: Tier,
    tamper: bool,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Commitment {
    hash: B256,
    /// The L2 block with that hash, `None` if the node has no such canonical block.
    block: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NodeView {
    key_id: u32,
    name: String,
    address: Address,
    packet_key: B256,
    multiaddr: Option<String>,
    balance: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChannelView {
    id: B256,
    source: u32,
    destination: u32,
    balance: String,
    /// For drawing only.
    weight: f64,
    ticket_index: u64,
    epoch: u32,
    closure_time: u32,
    status: ChannelStatus,
}

/// Everything here was checked against storage proofs.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Verified {
    block: u64,
    hash: B256,
    state_root: B256,
    /// The tier the block was actually taken from.
    tier: Tier,
    nodes: Vec<NodeView>,
    channels: Vec<ChannelView>,
    open_channels: usize,
    pending_channels: usize,
    locked: String,
    escrow: String,
    escrow_matches: bool,
    stats: Stats,
    total_millis: u128,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    chain_id: u64,
    tier: Tier,
    tamper: bool,
    l2_head: Option<u64>,
    l2_safe: Option<u64>,
    l1_head: Option<u64>,
    l1_error: Option<String>,
    commitment: Option<Commitment>,
    signer: Option<Window>,
    /// The last snapshot that passed verification.
    verified: Option<Verified>,
    /// Why the latest refresh failed, if it did.
    error: Option<String>,
    /// Whether the failure is a proof that did not verify.
    proof_failed: bool,
    /// Unix milliseconds of the last successful refresh.
    refreshed_at: u64,
    /// Redemptions on chain since the dashboard started, from logs.
    redeemed: u64,
    /// HOPR they paid to relays.
    earned: String,
    #[serde(skip)]
    earned_wei: U256,
    feed: Vec<Item>,
    actions: Vec<Tx>,
    /// Latest seconds of simulated packets, newest first.
    batches: Vec<Batch>,
}

struct App {
    view: Mutex<View>,
    settings: Mutex<Settings>,
    actions_log: std::path::PathBuf,
}

impl App {
    fn update(&self, change: impl FnOnce(&mut View)) {
        // A panic while holding the lock leaves a view that is still fine to serve.
        change(&mut self.view.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn view(&self) -> View {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn settings(&self) -> Settings {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn to_view(
    snapshot: Snapshot,
    tier: Tier,
    names: &[(Address, &str)],
    total_millis: u128,
) -> Verified {
    let key_id = |address| {
        snapshot
            .accounts
            .iter()
            .rev()
            .find(|a| a.chain_key == address)
            .map(|a| a.key_id)
    };
    let nodes = snapshot
        .accounts
        .iter()
        .map(|a| NodeView {
            key_id: a.key_id,
            name: names
                .iter()
                .find(|(address, _)| *address == a.chain_key)
                .map_or_else(String::new, |(_, name)| (*name).to_owned()),
            address: a.chain_key,
            packet_key: a.packet_key,
            multiaddr: a.multiaddr.clone(),
            balance: hopr(snapshot.balance(a.chain_key)),
        })
        .collect();
    let channels: Vec<ChannelView> = snapshot
        .channels
        .iter()
        .filter_map(|c| {
            Some(ChannelView {
                id: c.id,
                source: key_id(c.source)?,
                destination: key_id(c.destination)?,
                balance: hopr(c.balance),
                weight: f64::from(c.balance),
                ticket_index: c.ticket_index,
                epoch: c.epoch,
                closure_time: c.closure_time,
                status: c.status,
            })
        })
        .collect();
    let locked = snapshot.locked();
    Verified {
        block: snapshot.info.number,
        hash: snapshot.hash,
        state_root: snapshot.state_root,
        tier,
        nodes,
        open_channels: snapshot.open_channels(),
        pending_channels: channels
            .iter()
            .filter(|c| c.status == ChannelStatus::PendingToClose)
            .count(),
        channels,
        locked: hopr(locked),
        escrow: hopr(snapshot.escrow),
        escrow_matches: locked == snapshot.escrow,
        stats: snapshot.stats,
        total_millis,
    }
}

/// The block hash that L1's registry commits to, as the trust anchor of the L1 tier.
#[derive(Debug, Default)]
struct Committed(Mutex<Option<(u64, B256)>>);

impl Committed {
    fn set(&self, number: u64, hash: B256) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, hash));
    }
}

#[async_trait]
impl TrustedHeads for Committed {
    async fn trusted_hash(&self, number: u64) -> Result<[u8; 32], BlokliClientError> {
        match *self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            Some((committed, hash)) if committed == number => Ok(hash.0),
            _ => Err(ErrorKind::NoData.into()),
        }
    }
}

/// The clients the dashboard reads through, one per tier, so each counts its own verifications.
struct Clients {
    latest: EezClient,
    safe: EezClient,
    l1: EezClient,
    committed: Arc<Committed>,
    /// Only asks for head numbers, and is never tampered with.
    heads: [EezClient; 2],
}

impl Clients {
    fn new(common: &Common) -> Result<Self> {
        let committed = Arc::new(Committed::default());
        Ok(Self {
            latest: chain::client(common, BlockTag::Latest)?,
            safe: chain::client(common, BlockTag::Safe)?,
            l1: chain::client(common, BlockTag::Safe)?.with_trusted_heads(committed.clone()),
            committed,
            heads: [
                chain::client(common, BlockTag::Latest)?,
                chain::client(common, BlockTag::Safe)?,
            ],
        })
    }

    fn of(&self, tier: Tier) -> &EezClient {
        match tier {
            Tier::Latest => &self.latest,
            Tier::Safe => &self.safe,
            Tier::L1 => &self.l1,
        }
    }
}

/// Reads and verifies the state whenever its block or the settings change.
async fn state_loop(
    app: Arc<App>,
    clients: Clients,
    chain_id: u64,
    names: Vec<(Address, &'static str)>,
) {
    let mut done: Option<(Tier, u64, Settings)> = None;
    app.update(|v| v.chain_id = chain_id);
    loop {
        sleep(Duration::from_millis(250)).await;
        let settings = app.settings();
        for client in [&clients.latest, &clients.safe, &clients.l1] {
            client.set_tamper(settings.tamper);
        }
        let rejected = clients.of(settings.tier).verification_stats().rejected;
        let mut used = settings.tier;
        let result: Result<()> = async {
            let [latest, safe] = &clients.heads;
            let latest = reads::info(latest).await?.number;
            let safe = reads::info(safe).await.map_or(0, |info| info.number);
            app.update(|v| {
                v.l2_head = Some(latest);
                v.l2_safe = Some(safe);
            });
            // Falls back to the latest block while the tier has none.
            let commitment = app.view().commitment;
            let (tier, number) = match settings.tier {
                Tier::Safe if safe > 0 => (Tier::Safe, safe),
                Tier::L1 => match commitment {
                    Some(Commitment {
                        hash,
                        block: Some(number),
                    }) if number > 0 => {
                        clients.committed.set(number, hash);
                        (Tier::L1, number)
                    }
                    _ => (Tier::Latest, latest),
                },
                _ => (Tier::Latest, latest),
            };
            used = tier;
            if done == Some((tier, number, settings)) {
                app.update(|v| {
                    v.refreshed_at = now_millis();
                    // Clears an error of the node that has passed.
                    if !v.proof_failed {
                        v.error = None;
                    }
                });
                return Ok(());
            }
            let started = Instant::now();
            let snapshot = reads::snapshot(clients.of(tier), Some(number), &[]).await?;
            let verified = to_view(snapshot, tier, &names, started.elapsed().as_millis());
            done = Some((tier, number, settings));
            app.update(|v| {
                v.verified = Some(verified);
                v.error = None;
                v.proof_failed = false;
                v.refreshed_at = now_millis();
            });
            Ok(())
        }
        .await;
        if let Err(error) = result {
            done = None;
            let stats = clients.of(used).verification_stats();
            // A fallback tier has its own client, so its count is compared with zero.
            let proof_failed = stats.rejected > if used == settings.tier { rejected } else { 0 };
            let text = match stats.last_error {
                Some(last) if proof_failed => format!("proof verification failed: {last}"),
                _ => format!("{error:#}"),
            };
            app.update(|v| {
                v.error = Some(text);
                v.proof_failed = proof_failed;
            });
            sleep(Duration::from_millis(750)).await;
        }
    }
}

/// Follows the logs of the native contracts, from the first block to have the whole history.
async fn feed_loop(
    app: Arc<App>,
    l2: Rpc,
    names: Vec<(Address, &'static str)>,
    store: Arc<Mutex<Store>>,
) {
    let mut book = Book::new(names);
    let mut next = 0;
    let mut start = None;
    loop {
        let result: Result<bool> = async {
            let head = l2.number().await?;
            let start = *start.get_or_insert(head);
            if next > head {
                return Ok(false);
            }
            let to = head.min(next + LOG_RANGE - 1);
            let logs: Vec<Log> = l2
                .call(
                    "eth_getLogs",
                    json!([{
                        "fromBlock": format!("{next:#x}"),
                        "toBlock": format!("{to:#x}"),
                        "address": [CHANNELS_ADDRESS, TOKEN_ADDRESS, ANNOUNCEMENTS_ADDRESS],
                    }]),
                )
                .await?;
            let mut items = book.read(&logs);
            store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .add_events(&items)?;
            // Part of the history of a channel, not a line of its own.
            items.retain(|i| i.kind != Kind::Credit);
            next = to + 1;
            app.update(|v| {
                for item in items
                    .iter()
                    .filter(|i| i.kind == Kind::Redeem && i.block > start)
                {
                    v.redeemed += 1;
                    v.earned_wei += item.paid.unwrap_or_default();
                }
                v.earned = hopr(v.earned_wei);
                for item in items {
                    v.feed.insert(0, item);
                }
                v.feed.truncate(FEED);
            });
            Ok(to < head)
        }
        .await;
        match result {
            // More history to read.
            Ok(true) => {}
            Ok(false) => sleep(Duration::from_millis(500)).await,
            Err(error) => {
                eprintln!("feed: {error:#}");
                sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

/// Follows the L1 head and the L2 block hash the registry commits to.
async fn l1_loop(app: Arc<App>, l1: Rpc, l2: Rpc, registry: Address, slot: B256) {
    loop {
        let result: Result<()> = async {
            let head = l1.number().await?;
            let hash: B256 = l1
                .call("eth_getStorageAt", json!([registry, slot, "latest"]))
                .await?;
            let block: Option<Value> = l2.call("eth_getBlockByHash", json!([hash, false])).await?;
            let mut number = None;
            if let Some(block) = block {
                let found: U256 = serde_json::from_value(block["number"].clone())?;
                // A block by hash may be off the canonical chain.
                let canonical = l2.head(&format!("{found:#x}")).await?;
                if canonical.is_some_and(|c| c.hash == hash) {
                    number = Some(found.saturating_to());
                }
            }
            app.update(|v| {
                v.l1_head = Some(head);
                v.l1_error = None;
                v.commitment = Some(Commitment {
                    hash,
                    block: number,
                });
            });
            Ok(())
        }
        .await;
        if let Err(error) = result {
            app.update(|v| v.l1_error = Some(format!("{error:#}")));
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn signer_loop(app: Arc<App>, enclave: String) {
    loop {
        let mut command = Command::new("kurtosis");
        command
            .args(["service", "logs", &enclave, "eez-proof-signer", "-n", "200"])
            .kill_on_drop(true);
        let window = match tokio::time::timeout(Duration::from_secs(10), command.output()).await {
            Ok(Ok(output)) if output.status.success() => {
                signer_log::last_window(&String::from_utf8_lossy(&output.stdout))
            }
            _ => None,
        };
        app.update(|v| {
            // Kept if a read fails: the page shows its age by the block numbers.
            if window.is_some() {
                v.signer = window;
            }
        });
        sleep(Duration::from_secs(3)).await;
    }
}

async fn state(State(app): State<Arc<App>>) -> Json<View> {
    let settings = app.settings();
    let mut view = app.view();
    view.tier = settings.tier;
    view.tamper = settings.tamper;
    (view.actions, view.batches) = actions_log::tail(&app.actions_log, 20, 8);
    Json(view)
}

#[derive(Deserialize)]
struct Change {
    tier: Option<Tier>,
    tamper: Option<bool>,
}

/// A JSON body is required, so other web pages cannot send this without a preflight.
async fn change(State(app): State<Arc<App>>, Json(change): Json<Change>) -> StatusCode {
    let mut settings = app.settings.lock().unwrap_or_else(|e| e.into_inner());
    settings.tier = change.tier.unwrap_or(settings.tier);
    settings.tamper = change.tamper.unwrap_or(settings.tamper);
    StatusCode::NO_CONTENT
}

pub async fn run(common: Common, args: ServeArgs) -> Result<()> {
    let l2 = Rpc::new(&common.l2)?;
    let l1 = Rpc::new(&args.l1)?;
    let registry = Address::from_str(&args.registry).context("registry address")?;
    let slot = B256::from_str(&args.commitment_slot).context("commitment slot")?;
    let clients = Clients::new(&common)?;
    let names = keys::names()?;
    let app = Arc::new(App {
        view: Mutex::default(),
        settings: Mutex::default(),
        actions_log: common.actions_log.clone(),
    });

    let store = Store::open(&common.db)?;
    // Read again from the first block.
    store.clear_events()?;
    let store = Arc::new(Mutex::new(store));
    let explorer = Explorer::new(store.clone(), chain::client(&common, BlockTag::Latest)?);

    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("listen on {}", args.listen))?;
    tokio::spawn(state_loop(
        app.clone(),
        clients,
        common.chain_id,
        names.clone(),
    ));
    tokio::spawn(feed_loop(app.clone(), l2.clone(), names, store));
    tokio::spawn(l1_loop(app.clone(), l1, l2, registry, slot));
    if !args.enclave.is_empty() {
        tokio::spawn(signer_loop(app.clone(), args.enclave));
    }

    println!("dashboard on http://{}", args.listen);
    let router = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route("/api/state", get(state))
        .route("/api/settings", post(change))
        .route(
            "/explore.js",
            get(|| async { ([(CONTENT_TYPE, "text/javascript")], SCRIPT) }),
        )
        .with_state(app)
        .merge(explore::router(explorer));
    axum::serve(listener, router).await?;
    Ok(())
}
