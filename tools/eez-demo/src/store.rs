//! The history the explorer serves, in SQLite: the packets the generator simulated and the events
//! the dashboard read from the logs. A winning ticket and its redemption are linked by channel,
//! epoch and ticket index, which name exactly one ticket.

use std::{collections::BTreeMap, path::Path, time::Duration};

use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::feed::{Item, Kind};

/// Events kept, far more than a demo produces.
const KEEP_EVENTS: i64 = 1_000_000;
/// Wei per unit of the amounts stored, which are millionths of HOPR.
const MICRO: u128 = 10_u128.pow(12);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS packets (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    block INTEGER NOT NULL,
    sender TEXT NOT NULL,
    relay TEXT,
    recipient TEXT NOT NULL,
    channel TEXT,
    epoch INTEGER,
    ticket_index INTEGER,
    value INTEGER,
    winning INTEGER NOT NULL,
    state INTEGER NOT NULL,
    tx TEXT
);
DROP INDEX IF EXISTS packets_sender;
CREATE INDEX IF NOT EXISTS packets_relay ON packets(relay);
CREATE INDEX IF NOT EXISTS packets_recipient ON packets(recipient);
CREATE INDEX IF NOT EXISTS packets_ticket ON packets(channel, epoch, ticket_index);
CREATE INDEX IF NOT EXISTS packets_tx ON packets(tx);
CREATE INDEX IF NOT EXISTS packets_winning ON packets(id) WHERE winning = 1;
-- Covers the sums, which then never read the rows.
CREATE INDEX IF NOT EXISTS packets_sums ON packets(sender, relay, recipient, channel, winning, state, value, at);
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    block INTEGER NOT NULL,
    at INTEGER,
    tx TEXT NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    channel TEXT,
    source TEXT,
    destination TEXT,
    epoch INTEGER,
    ticket_index INTEGER,
    amount INTEGER,
    balance INTEGER
);
CREATE INDEX IF NOT EXISTS events_channel ON events(channel);
CREATE INDEX IF NOT EXISTS events_ticket ON events(channel, epoch, ticket_index) WHERE kind = 'redeem';
CREATE INDEX IF NOT EXISTS events_tx ON events(tx);
";

/// Packets with the redemption of their ticket, for its transaction and block. Whether it was
/// redeemed is in the packet itself, so counting needs no join.
const PACKETS: &str = "FROM packets p LEFT JOIN events e ON e.kind = 'redeem' \
    AND e.channel = p.channel AND e.epoch = p.epoch AND e.ticket_index = p.ticket_index \
    AND p.winning = 1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// No ticket, or one that lost.
    #[default]
    None,
    Pending,
    Redeemed,
    /// The redemption reverted.
    Failed,
    /// Never sent, or never seen on chain.
    Dropped,
}

impl State {
    fn code(self) -> i64 {
        self as i64
    }

    fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Pending,
            2 => Self::Redeemed,
            3 => Self::Failed,
            4 => Self::Dropped,
            _ => Self::None,
        }
    }
}

/// The ticket a relay got for a packet.
#[derive(Clone, Copy, Debug)]
pub struct Ticket {
    pub channel: B256,
    pub epoch: u32,
    pub index: u64,
    /// In wei.
    pub value: u128,
}

#[derive(Clone, Copy, Debug)]
pub struct NewPacket {
    /// Unix milliseconds.
    pub at: u64,
    /// L2 block of the state the generator had when it sent the packet.
    pub block: u64,
    pub sender: Address,
    pub relay: Option<Address>,
    pub recipient: Address,
    pub ticket: Option<Ticket>,
    pub winning: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Packet {
    pub id: i64,
    pub at: u64,
    pub block: u64,
    pub sender: String,
    pub relay: Option<String>,
    pub recipient: String,
    pub channel: Option<String>,
    pub epoch: Option<u32>,
    pub ticket_index: Option<u64>,
    /// HOPR.
    pub value: Option<f64>,
    pub winning: bool,
    pub state: State,
    /// The redemption, and its block once its event was read.
    pub tx: Option<String>,
    pub tx_block: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub block: u64,
    pub at: Option<u64>,
    pub tx: String,
    pub kind: String,
    pub text: String,
    pub channel: Option<String>,
    pub source: Option<String>,
    pub destination: Option<String>,
    pub epoch: Option<u32>,
    pub ticket_index: Option<u64>,
    /// HOPR moved.
    pub amount: Option<f64>,
    /// HOPR in the channel afterwards.
    pub balance: Option<f64>,
}

/// Which packets to look at. Every set field narrows the selection.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    pub sender: Option<String>,
    /// An address, or `-` for packets without a relay.
    pub relay: Option<String>,
    pub recipient: Option<String>,
    /// In any of the three roles.
    pub account: Option<String>,
    pub channel: Option<String>,
    /// `direct` or `relayed`.
    pub kind: Option<String>,
    pub winning: Option<bool>,
    pub state: Option<State>,
    /// Unix seconds.
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub from_block: Option<u64>,
    pub to_block: Option<u64>,
    /// Only packets older than this one, for paging.
    pub before: Option<i64>,
    pub limit: Option<u32>,
}

impl Filter {
    /// The `WHERE` clause and its parameters, without the paging.
    fn clause(&self) -> (String, Vec<Box<dyn ToSql>>) {
        let mut terms = vec!["1".to_owned()];
        let mut values: Vec<Box<dyn ToSql>> = Vec::new();
        let mut term = |sql: &str, value: Box<dyn ToSql>| {
            values.push(value);
            terms.push(sql.replace('?', &format!("?{}", values.len())));
        };
        let lower = |s: &str| Box::new(s.to_lowercase());
        if let Some(a) = &self.sender {
            term("p.sender = ?", lower(a));
        }
        match self.relay.as_deref() {
            Some("-") => term("p.relay IS NULL AND ?", Box::new(true)),
            Some(a) => term("p.relay = ?", lower(a)),
            None => {}
        }
        if let Some(a) = &self.recipient {
            term("p.recipient = ?", lower(a));
        }
        if let Some(a) = &self.account {
            term("(p.sender = ? OR p.relay = ? OR p.recipient = ?)", lower(a));
        }
        if let Some(c) = &self.channel {
            term("p.channel = ?", lower(c));
        }
        match self.kind.as_deref() {
            Some("direct") => term("p.relay IS NULL AND ?", Box::new(true)),
            Some("relayed") => term("p.relay IS NOT NULL AND ?", Box::new(true)),
            _ => {}
        }
        if let Some(winning) = self.winning {
            // Spelled out so that the partial index applies.
            let sql = if winning {
                "p.winning = 1 AND ?"
            } else {
                "p.winning = 0 AND ?"
            };
            term(sql, Box::new(true));
        }
        if let Some(state) = self.state {
            term("p.state = ?", Box::new(state.code()));
        }
        let int = |v: u64| Box::new(i64::try_from(v).unwrap_or(i64::MAX));
        if let Some(v) = self.from {
            term("p.at >= ?", int(v.saturating_mul(1000)));
        }
        if let Some(v) = self.to {
            term("p.at < ?", int(v.saturating_add(1).saturating_mul(1000)));
        }
        if let Some(v) = self.from_block {
            term("p.block >= ?", int(v));
        }
        if let Some(v) = self.to_block {
            term("p.block <= ?", int(v));
        }
        (terms.join(" AND "), values)
    }
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub items: Vec<Packet>,
    /// Matching packets, on every page together.
    pub total: u64,
    /// `before` of the next older page.
    pub next: Option<i64>,
}

/// What the packets of a selection add up to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sums {
    pub packets: u64,
    pub relayed: u64,
    pub winners: u64,
    pub redeemed: u64,
    pub pending: u64,
    /// HOPR paid by the redeemed tickets.
    pub paid: f64,
    pub first_at: Option<u64>,
    pub last_at: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Carrier {
    pub relay: Option<String>,
    #[serde(flatten)]
    pub sums: Sums,
}

#[derive(Debug, Serialize)]
pub struct Bucket {
    /// Unix seconds of its start.
    pub at: u64,
    pub packets: u64,
    pub winners: u64,
}

/// The columns behind [`Sums`], in its order. Their codes are those of [`State`].
const SUM_COLUMNS: &str = "COUNT(*), COUNT(p.relay), TOTAL(p.winning), TOTAL(p.state = 2), \
    TOTAL(p.state = 1), TOTAL(CASE WHEN p.state = 2 THEN p.value END), MIN(p.at), MAX(p.at)";

impl Sums {
    fn add(&mut self, other: &Self) {
        self.packets += other.packets;
        self.relayed += other.relayed;
        self.winners += other.winners;
        self.redeemed += other.redeemed;
        self.pending += other.pending;
        self.paid += other.paid;
        self.first_at = self.first_at.into_iter().chain(other.first_at).min();
        self.last_at = self.last_at.max(other.last_at);
    }
}

/// The sums of everything, and by each party and channel.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub all: Sums,
    pub senders: Vec<Carrier>,
    pub relays: Vec<Carrier>,
    pub recipients: Vec<Carrier>,
    pub channels: Vec<Carrier>,
}

fn sums(row: &Row, at: usize) -> rusqlite::Result<Sums> {
    let count = |i: usize| row.get::<_, f64>(at + i).map(|v| v as u64);
    let time = |i: usize| {
        row.get::<_, Option<i64>>(at + i)
            .map(|v| v.map(|ms| ms as u64 / 1000))
    };
    Ok(Sums {
        packets: row.get::<_, i64>(at)? as u64,
        relayed: row.get::<_, i64>(at + 1)? as u64,
        winners: count(2)?,
        redeemed: count(3)?,
        pending: count(4)?,
        paid: row.get::<_, f64>(at + 5)? / 1e6,
        first_at: time(6)?,
        last_at: time(7)?,
    })
}

fn micro(wei: u128) -> i64 {
    i64::try_from((wei + MICRO / 2) / MICRO).unwrap_or(i64::MAX)
}

fn hopr(micro: Option<i64>) -> Option<f64> {
    micro.map(|m| m as f64 / 1e6)
}

fn key(value: impl std::fmt::LowerHex) -> String {
    format!("{value:#x}")
}

pub struct Store(Connection);

impl Store {
    /// Opens the database, which the generator and the dashboard share.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self(db))
    }

    /// Records packets and returns their ids. A winning ticket starts as pending.
    pub fn add_packets(&mut self, packets: &[NewPacket]) -> Result<Vec<i64>> {
        let tx = self.0.transaction()?;
        let mut ids = Vec::with_capacity(packets.len());
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO packets (at, block, sender, relay, recipient, channel, epoch, \
                 ticket_index, value, winning, state) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for p in packets {
                let state = if p.winning {
                    State::Pending
                } else {
                    State::None
                };
                insert.execute(params![
                    p.at as i64,
                    p.block as i64,
                    key(p.sender),
                    p.relay.map(key),
                    key(p.recipient),
                    p.ticket.map(|t| key(t.channel)),
                    p.ticket.map(|t| t.epoch),
                    p.ticket.map(|t| t.index as i64),
                    p.ticket.map(|t| micro(t.value)),
                    p.winning,
                    state.code(),
                ])?;
                ids.push(tx.last_insert_rowid());
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Records the redemption of a packet's ticket, or what became of it.
    pub fn set_state(&self, id: i64, state: State, tx: Option<&str>) -> Result<()> {
        self.0.execute(
            // What an event of the chain showed as redeemed stays so.
            "UPDATE packets SET state = CASE state WHEN ?4 THEN state ELSE ?2 END, \
             tx = COALESCE(?3, tx) WHERE id = ?1",
            params![
                id,
                state.code(),
                tx.map(str::to_lowercase),
                State::Redeemed.code()
            ],
        )?;
        Ok(())
    }

    /// Gives up the tickets a previous run left pending: it kept them in memory only. Those that
    /// reached the chain still show as redeemed.
    pub fn drop_pending(&self) -> Result<()> {
        self.0.execute(
            "UPDATE packets SET state = ?1 WHERE state = ?2",
            params![State::Dropped.code(), State::Pending.code()],
        )?;
        Ok(())
    }

    /// The next ticket index of every channel and epoch that was ever used.
    pub fn next_indices(&self) -> Result<Vec<(B256, u32, u64)>> {
        let mut query = self.0.prepare(
            "SELECT channel, epoch, MAX(ticket_index) + 1 FROM packets \
             WHERE channel IS NOT NULL GROUP BY channel, epoch",
        )?;
        let rows = query.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get(1)?, row.get::<_, i64>(2)?))
        })?;
        rows.map(|row| {
            let (channel, epoch, next) = row?;
            Ok((channel.parse()?, epoch, u64::try_from(next)?))
        })
        .collect()
    }

    /// Keeps the latest `packets` packets.
    pub fn prune(&self, packets: u32) -> Result<()> {
        self.0.execute(
            "DELETE FROM packets WHERE id <= (SELECT MAX(id) FROM packets) - ?1",
            [packets],
        )?;
        self.0.execute(
            "DELETE FROM events WHERE id <= (SELECT MAX(id) FROM events) - ?1",
            [KEEP_EVENTS],
        )?;
        Ok(())
    }

    /// Forgets the events, before they are read again from the first block.
    pub fn clear_events(&self) -> Result<()> {
        self.0.execute("DELETE FROM events", [])?;
        Ok(())
    }

    pub fn add_events(&mut self, items: &[Item]) -> Result<()> {
        let tx = self.0.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO events (block, at, tx, kind, text, channel, source, destination, \
                 epoch, ticket_index, amount, balance) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            let mut redeem = tx.prepare_cached(
                "UPDATE packets SET state = ?4 \
                 WHERE channel = ?1 AND epoch = ?2 AND ticket_index = ?3 AND winning = 1",
            )?;
            let amount = |wei: Option<U256>| wei.map(|w| micro(w.saturating_to()));
            for i in items {
                insert.execute(params![
                    i.block as i64,
                    i.at.map(|at| at as i64),
                    key(i.tx),
                    i.kind.name(),
                    i.text,
                    i.channel.map(key),
                    i.source.map(key),
                    i.destination.map(key),
                    i.epoch,
                    i.ticket_index.map(|v| v as i64),
                    amount(i.paid),
                    amount(i.balance),
                ])?;
                if i.kind == Kind::Redeem {
                    redeem.execute(params![
                        i.channel.map(key),
                        i.epoch,
                        i.ticket_index.map(|v| v as i64),
                        State::Redeemed.code(),
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn select(&self, clause: &str, values: &[Box<dyn ToSql>], limit: u32) -> Result<Vec<Packet>> {
        let sql = format!(
            "SELECT p.id, p.at, p.block, p.sender, p.relay, p.recipient, p.channel, p.epoch, \
             p.ticket_index, p.value, p.winning, p.state, COALESCE(e.tx, p.tx), e.block \
             {PACKETS} WHERE {clause} ORDER BY p.id DESC LIMIT {limit}"
        );
        let mut query = self.0.prepare(&sql)?;
        let rows = query.query_map(params_from_iter(values), |row| {
            Ok(Packet {
                id: row.get(0)?,
                at: row.get::<_, i64>(1)? as u64,
                block: row.get::<_, i64>(2)? as u64,
                sender: row.get(3)?,
                relay: row.get(4)?,
                recipient: row.get(5)?,
                channel: row.get(6)?,
                epoch: row.get(7)?,
                ticket_index: row.get::<_, Option<i64>>(8)?.map(|v| v as u64),
                value: hopr(row.get(9)?),
                winning: row.get(10)?,
                state: State::from_code(row.get(11)?),
                tx: row.get(12)?,
                tx_block: row.get::<_, Option<i64>>(13)?.map(|v| v as u64),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The packet whose ticket a transaction redeemed.
    pub fn packet_of_tx(&self, tx: &str) -> Result<Option<i64>> {
        Ok(self
            .0
            .query_row(
                "SELECT id FROM packets WHERE tx = ?1",
                [tx.to_lowercase()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn packet(&self, id: i64) -> Result<Option<Packet>> {
        let values: [Box<dyn ToSql>; 1] = [Box::new(id)];
        Ok(self.select("p.id = ?1", &values, 1)?.pop())
    }

    /// Matching packets, newest first.
    pub fn packets(&self, filter: &Filter) -> Result<Page> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 500);
        let (mut clause, mut values) = filter.clause();
        let total: i64 = self.0.query_row(
            &format!("SELECT COUNT(*) FROM packets p WHERE {clause}"),
            params_from_iter(&values),
            |row| row.get(0),
        )?;
        if let Some(before) = filter.before {
            values.push(Box::new(before));
            clause = format!("{clause} AND p.id < ?{}", values.len());
        }
        // One more tells whether there is an older page.
        let mut items = self.select(&clause, &values, limit + 1)?;
        let more = items.len() > limit as usize;
        items.truncate(limit as usize);
        let next = items.last().filter(|_| more).map(|p| p.id);
        Ok(Page {
            items,
            total: total as u64,
            next,
        })
    }

    pub fn sums(&self, filter: &Filter) -> Result<Sums> {
        let (clause, values) = filter.clause();
        let sql = format!("SELECT {SUM_COLUMNS} FROM packets p WHERE {clause}");
        Ok(self
            .0
            .query_row(&sql, params_from_iter(&values), |row| sums(row, 0))?)
    }

    /// The sums of the selection by a column of the packets, which may be null.
    pub fn grouped(&self, filter: &Filter, column: &'static str) -> Result<Vec<Carrier>> {
        let (clause, values) = filter.clause();
        let sql = format!(
            "SELECT p.{column}, {SUM_COLUMNS} FROM packets p WHERE {clause} \
             GROUP BY p.{column} ORDER BY 2 DESC"
        );
        let mut query = self.0.prepare(&sql)?;
        let rows = query.query_map(params_from_iter(&values), |row| {
            Ok(Carrier {
                relay: row.get(0)?,
                sums: sums(row, 1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The sums behind the account and channel lists, from one pass over the sums index.
    pub fn summary(&self) -> Result<Summary> {
        let sql = format!(
            "SELECT p.sender, p.relay, p.recipient, p.channel, {SUM_COLUMNS} FROM packets p \
             GROUP BY p.sender, p.relay, p.recipient, p.channel"
        );
        let mut query = self.0.prepare(&sql)?;
        let mut all = Sums::default();
        let mut by: [BTreeMap<Option<String>, Sums>; 4] = Default::default();
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let group = sums(row, 4)?;
            all.add(&group);
            for (column, map) in by.iter_mut().enumerate() {
                map.entry(row.get(column)?).or_default().add(&group);
            }
        }
        let [senders, relays, recipients, channels] = by.map(|map| {
            map.into_iter()
                .map(|(relay, sums)| Carrier { relay, sums })
                .collect()
        });
        Ok(Summary {
            all,
            senders,
            relays,
            recipients,
            channels,
        })
    }

    /// Kept packets.
    pub fn count(&self) -> Result<u64> {
        let count: i64 = self
            .0
            .query_row("SELECT COUNT(*) FROM packets", [], |row| row.get(0))?;
        Ok(count as u64)
    }

    /// Packets and winners over time, in at most about `count` equal buckets.
    pub fn buckets(&self, filter: &Filter, count: u64) -> Result<Vec<Bucket>> {
        let span = self.sums(filter)?;
        let (Some(first), Some(last)) = (span.first_at, span.last_at) else {
            return Ok(Vec::new());
        };
        let width = ((last - first) / count.max(1) + 1) as i64 * 1000;
        let (clause, values) = filter.clause();
        let sql = format!(
            "SELECT (p.at / {width}) * {width}, COUNT(*), TOTAL(p.winning) FROM packets p \
             WHERE {clause} GROUP BY 1 ORDER BY 1"
        );
        let mut query = self.0.prepare(&sql)?;
        let rows = query.query_map(params_from_iter(&values), |row| {
            Ok(Bucket {
                at: row.get::<_, i64>(0)? as u64 / 1000,
                packets: row.get::<_, i64>(1)? as u64,
                winners: row.get::<_, f64>(2)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Events matching a condition with one parameter, newest first.
    fn events_where(&self, clause: &str, value: &str, limit: u32) -> Result<Vec<Event>> {
        let sql = format!(
            "SELECT block, at, tx, kind, text, channel, source, destination, epoch, ticket_index, \
             amount, balance FROM events WHERE {clause} ORDER BY id DESC LIMIT {limit}"
        );
        let mut query = self.0.prepare(&sql)?;
        let rows = query.query_map([value.to_lowercase()], |row| {
            Ok(Event {
                block: row.get::<_, i64>(0)? as u64,
                at: row.get::<_, Option<i64>>(1)?.map(|v| v as u64),
                tx: row.get(2)?,
                kind: row.get(3)?,
                text: row.get(4)?,
                channel: row.get(5)?,
                source: row.get(6)?,
                destination: row.get(7)?,
                epoch: row.get(8)?,
                ticket_index: row.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                amount: hopr(row.get(10)?),
                balance: hopr(row.get(11)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn channel_events(&self, channel: &str, limit: u32) -> Result<Vec<Event>> {
        self.events_where("channel = ?1", channel, limit)
    }

    pub fn account_events(&self, address: &str, limit: u32) -> Result<Vec<Event>> {
        self.events_where("(source = ?1 OR destination = ?1)", address, limit)
    }

    pub fn tx_events(&self, tx: &str) -> Result<Vec<Event>> {
        self.events_where("tx = ?1", tx, 20)
    }

    /// The balance of a channel after each event that changed it, oldest first, thinned out to at
    /// most `points`.
    pub fn balances(&self, channel: &str, points: usize) -> Result<Vec<(u64, f64)>> {
        let mut query = self.0.prepare(
            "SELECT block, balance FROM events WHERE channel = ?1 AND balance IS NOT NULL \
             ORDER BY id",
        )?;
        let all: Vec<(u64, f64)> = query
            .query_map([channel.to_lowercase()], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, i64>(1)? as f64 / 1e6,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let step = all.len().div_ceil(points.max(1)).max(1);
        let last = all.len().saturating_sub(1);
        Ok(all
            .into_iter()
            .enumerate()
            .filter(|(i, _)| i % step == 0 || *i == last)
            .map(|(_, point)| point)
            .collect())
    }

    /// How many redemptions paid an account on chain, and how much, over the whole history.
    pub fn redemptions_of(&self, address: &str) -> Result<(u64, f64)> {
        Ok(self.0.query_row(
            "SELECT COUNT(*), TOTAL(amount) FROM events WHERE kind = 'redeem' AND destination = ?1",
            [address.to_lowercase()],
            |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, f64>(1)? / 1e6)),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::HOPR;

    const A: Address = Address::repeat_byte(0xaa);
    const B: Address = Address::repeat_byte(0xbb);
    const C: Address = Address::repeat_byte(0xcc);
    const CHANNEL: B256 = B256::repeat_byte(1);

    fn packet(relay: Option<Address>, ticket: Option<(u32, u64)>, winning: bool) -> NewPacket {
        NewPacket {
            at: 5_000,
            block: 7,
            sender: A,
            relay,
            recipient: C,
            ticket: ticket.map(|(epoch, index)| Ticket {
                channel: CHANNEL,
                epoch,
                index,
                value: HOPR / 10,
            }),
            winning,
        }
    }

    fn redemption(epoch: u32, index: u64) -> Item {
        Item {
            block: 9,
            at: None,
            tx: B256::repeat_byte(2),
            kind: Kind::Redeem,
            text: "redeemed".to_owned(),
            channel: Some(CHANNEL),
            source: Some(A),
            destination: Some(B),
            epoch: Some(epoch),
            ticket_index: Some(index),
            paid: Some(U256::from(HOPR / 10)),
            balance: Some(U256::from(HOPR)),
        }
    }

    fn store() -> (Store, std::path::PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("eez-demo-{}-{n}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        (Store::open(&path).unwrap(), path)
    }

    fn filter(change: impl FnOnce(&mut Filter)) -> Filter {
        let mut filter = Filter::default();
        change(&mut filter);
        filter
    }

    #[test]
    fn filters_and_pages() {
        let (mut store, path) = store();
        let ids = store
            .add_packets(&[
                packet(None, None, false),
                packet(Some(B), Some((1, 0)), false),
                packet(Some(B), Some((1, 1)), true),
            ])
            .unwrap();
        let count = |f: Filter| store.packets(&f).unwrap().total;
        assert_eq!(count(Filter::default()), 3);
        assert_eq!(count(filter(|f| f.relay = Some("-".to_owned()))), 1);
        assert_eq!(count(filter(|f| f.relay = Some(B.to_string()))), 2);
        assert_eq!(count(filter(|f| f.account = Some(B.to_string()))), 2);
        assert_eq!(count(filter(|f| f.kind = Some("relayed".to_owned()))), 2);
        assert_eq!(count(filter(|f| f.winning = Some(true))), 1);
        assert_eq!(count(filter(|f| f.from_block = Some(8))), 0);
        assert_eq!(count(filter(|f| f.from = Some(5))), 3);
        assert_eq!(count(filter(|f| f.to = Some(4))), 0);

        let first = store.packets(&filter(|f| f.limit = Some(2))).unwrap();
        assert_eq!(first.items.len(), 2);
        assert_eq!(first.next, Some(ids[1]));
        let second = store
            .packets(&filter(|f| {
                f.limit = Some(2);
                f.before = first.next;
            }))
            .unwrap();
        assert_eq!((second.items.len(), second.next), (1, None));

        store.prune(1).unwrap();
        assert_eq!(store.packets(&Filter::default()).unwrap().total, 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn links_a_redemption_by_channel_epoch_and_index() {
        let (mut store, path) = store();
        let ids = store
            .add_packets(&[
                packet(Some(B), Some((1, 4)), true),
                packet(Some(B), Some((2, 4)), true),
                packet(Some(B), Some((2, 5)), false),
            ])
            .unwrap();
        store.add_events(&[redemption(2, 4)]).unwrap();

        let other = store.packet(ids[0]).unwrap().unwrap();
        assert_eq!((other.state, other.tx_block), (State::Pending, None));
        let linked = store.packet(ids[1]).unwrap().unwrap();
        assert_eq!((linked.state, linked.tx_block), (State::Redeemed, Some(9)));
        assert_eq!(linked.tx, Some(key(B256::repeat_byte(2))));
        assert_eq!(store.packet(ids[2]).unwrap().unwrap().state, State::None);

        let sums = store.sums(&Filter::default()).unwrap();
        assert_eq!(
            (sums.packets, sums.winners, sums.redeemed, sums.pending),
            (3, 2, 1, 1)
        );
        assert!((sums.paid - 0.1).abs() < 1e-9);
        let summary = store.summary().unwrap();
        assert_eq!(summary.all, sums);
        assert_eq!(summary.relays.len(), 1);
        assert_eq!(summary.channels[0].sums, sums);
        store.set_state(ids[1], State::Dropped, None).unwrap();
        assert_eq!(
            store.packet(ids[1]).unwrap().unwrap().state,
            State::Redeemed
        );
        let pending = filter(|f| f.state = Some(State::Pending));
        assert_eq!(store.packets(&pending).unwrap().total, 1);

        // A restart gives up what is pending and continues the indices.
        store.drop_pending().unwrap();
        assert_eq!(store.packet(ids[0]).unwrap().unwrap().state, State::Dropped);
        assert_eq!(
            store.packet(ids[1]).unwrap().unwrap().state,
            State::Redeemed
        );
        let mut next = store.next_indices().unwrap();
        next.sort_unstable();
        assert_eq!(next, [(CHANNEL, 1, 5), (CHANNEL, 2, 6)]);
        assert_eq!(store.balances(&key(CHANNEL), 10).unwrap(), [(9, 1.0)]);
        let _ = std::fs::remove_file(path);
    }
}
