//! JSON endpoints of the explorer, served from the packet and event history. State is not here:
//! the page takes it from the verified snapshot.

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use blokli_client::{BlokliQueryClient, eez::EezClient};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::store::{Filter, Store};

/// Events listed on an account or channel page.
const EVENTS: u32 = 100;
/// Points of the balance and activity charts.
const POINTS: usize = 120;

#[derive(Clone)]
pub struct Explorer {
    store: Arc<Mutex<Store>>,
    /// Only for gas balances, which are not part of the proven state.
    client: EezClient,
}

type Answer = Result<Json<Value>, (StatusCode, String)>;

fn failed(error: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
}

impl Explorer {
    pub fn new(store: Arc<Mutex<Store>>, client: EezClient) -> Self {
        Self { store, client }
    }

    /// Runs a query off the async threads.
    async fn query(
        &self,
        run: impl FnOnce(&Store) -> anyhow::Result<Value> + Send + 'static,
    ) -> Answer {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || run(&store.lock().unwrap_or_else(|e| e.into_inner())))
            .await
            .map_err(failed)?
            .map(Json)
            .map_err(failed)
    }
}

async fn packets(State(app): State<Explorer>, Query(filter): Query<Filter>) -> Answer {
    app.query(move |store| Ok(serde_json::to_value(store.packets(&filter)?)?))
        .await
}

async fn packet(State(app): State<Explorer>, Path(id): Path<i64>) -> Answer {
    app.query(move |store| {
        let packet = store.packet(id)?;
        let events = match packet.as_ref().and_then(|p| p.tx.as_deref()) {
            Some(tx) => store.tx_events(tx)?,
            None => Vec::new(),
        };
        Ok(json!({"packet": packet, "events": events}))
    })
    .await
}

fn role(address: &str, set: impl FnOnce(&mut Filter, String)) -> Filter {
    let mut filter = Filter::default();
    set(&mut filter, address.to_owned());
    filter
}

async fn account(State(app): State<Explorer>, Path(address): Path<String>) -> Answer {
    let parsed: alloy_primitives::Address = address
        .parse()
        .map_err(|_| (StatusCode::BAD_REQUEST, "not an address".to_owned()))?;
    let gas = app
        .client
        .query_native_balance(&parsed.into_array())
        .await
        .map(|balance| balance.balance.0)
        .ok();
    app.query(move |store| {
        let sent = role(&address, |f, a| f.sender = Some(a));
        let mut direct = sent.clone();
        direct.kind = Some("direct".to_owned());
        let (redemptions, earned) = store.redemptions_of(&address)?;
        Ok(json!({
            "gas": gas,
            "sent": store.sums(&sent)?,
            "sentDirect": store.sums(&direct)?.packets,
            "relayed": store.sums(&role(&address, |f, a| f.relay = Some(a)))?,
            "received": store.sums(&role(&address, |f, a| f.recipient = Some(a)))?,
            "chain": {"redemptions": redemptions, "earned": earned},
            "events": store.account_events(&address, EVENTS)?,
        }))
    })
    .await
}

async fn channel(State(app): State<Explorer>, Path(id): Path<String>) -> Answer {
    app.query(move |store| {
        let filter = role(&id, |f, c| f.channel = Some(c));
        Ok(json!({
            "events": store.channel_events(&id, EVENTS)?,
            "balances": store.balances(&id, POINTS)?,
            "tickets": store.sums(&filter)?,
        }))
    })
    .await
}

#[derive(Deserialize)]
struct Route {
    sender: String,
    /// `-` for direct packets, absent for any path between the two.
    relay: Option<String>,
    recipient: String,
}

async fn path(State(app): State<Explorer>, Query(route): Query<Route>) -> Answer {
    app.query(move |store| {
        let filter = Filter {
            sender: Some(route.sender),
            relay: route.relay,
            recipient: Some(route.recipient),
            ..Filter::default()
        };
        Ok(json!({
            "sums": store.sums(&filter)?,
            "all": store.count()?,
            "carriers": store.grouped(&filter, "relay")?,
            "buckets": store.buckets(&filter, 60)?,
        }))
    })
    .await
}

/// Counters of every account and channel, for the lists.
async fn summary(State(app): State<Explorer>) -> Answer {
    app.query(|store| Ok(serde_json::to_value(store.summary()?)?))
        .await
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

/// Finds packets, channels and transactions. Accounts are matched by the page, from the verified
/// state.
async fn search(State(app): State<Explorer>, Query(search): Query<Search>) -> Answer {
    app.query(move |store| {
        let q = search.q.trim().to_lowercase();
        let mut hits = Vec::new();
        let mut hit = |label: String, route: String| {
            hits.push(json!({"label": label, "route": route}));
        };
        if let Ok(id) = q.trim_start_matches('#').parse::<i64>()
            && store.packet(id)?.is_some()
        {
            hit(format!("packet #{id}"), format!("#/packet/{id}"));
        }
        if q.len() >= 64 {
            let word = format!("0x{}", q.trim_start_matches("0x"));
            if !store.channel_events(&word, 1)?.is_empty() {
                hit("channel".to_owned(), format!("#/channel/{word}"));
            }
            let events = store.tx_events(&word)?;
            if let Some(id) = store.packet_of_tx(&word)? {
                hit(
                    format!("packet #{id} redeemed by this transaction"),
                    format!("#/packet/{id}"),
                );
            }
            for event in events {
                if let Some(channel) = event.channel {
                    hit(event.text, format!("#/channel/{channel}"));
                }
            }
        }
        Ok(Value::Array(hits))
    })
    .await
}

pub fn router(explorer: Explorer) -> Router {
    Router::new()
        .route("/api/packets", get(packets))
        .route("/api/packet/{id}", get(packet))
        .route("/api/account/{address}", get(account))
        .route("/api/channel/{id}", get(channel))
        .route("/api/path", get(path))
        .route("/api/summary", get(summary))
        .route("/api/search", get(search))
        .with_state(explorer)
}
