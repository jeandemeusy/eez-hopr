//! Simulated mixnet traffic: which path a packet takes, and the tickets its relay earns.
//!
//! A packet goes to its destination directly, without a ticket, or through one relay `B`, which
//! needs an open channel from the sender to `B`. The sender then issues `B` a ticket on that
//! channel. Every ticket is worth `price / win probability` and takes the next index of the
//! channel, whether it wins or not.

use std::collections::HashMap;

use anyhow::{Result, ensure};
use eez_hopr_rpc::types::ChannelStatus;
use hopr_types::primitive::{prelude::HoprBalance, traits::UnitaryFloatOps};
use rand::{Rng, RngExt};

use crate::plan::Channel;

/// Share of packets that are relayed, where the channels allow it.
const RELAYED: f64 = 0.7;

#[derive(Clone, Copy, Debug)]
pub struct TicketParams {
    /// Expected payout of one ticket, in wei.
    pub price: u128,
    pub win_prob: f64,
    /// Face value of a ticket, paid if it wins.
    pub value: u128,
}

impl TicketParams {
    pub fn new(price: u128, win_prob: f64) -> Result<Self> {
        ensure!(price > 0, "the ticket price has to be positive");
        ensure!(
            win_prob > 0.0 && win_prob <= 1.0,
            "the winning probability has to be in (0, 1]"
        );
        // Computed as the ticket factory of hoprd does.
        let value = HoprBalance::from(price).div_f64(win_prob)?;
        Ok(Self {
            price,
            win_prob,
            value: value.amount().as_u128(),
        })
    }
}

/// Source and destination of a channel, as node numbers.
pub type Pair = (usize, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Path {
    pub source: usize,
    pub relay: Option<usize>,
    pub destination: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct Ledger {
    open: bool,
    balance: u128,
    epoch: u32,
    /// Index of the next ticket to issue.
    next_index: u64,
    /// Lowest index the contract still accepts.
    chain_index: u64,
    /// Value of winning tickets not yet redeemed.
    owed: u128,
    /// A closure is on its way to the chain.
    held: bool,
}

/// What senders and relays keep about the channels, off chain.
#[derive(Debug, Default)]
pub struct Book {
    channels: HashMap<Pair, Ledger>,
    /// Indices that earlier runs used, by channel and epoch.
    floors: HashMap<(Pair, u32), u64>,
}

impl Book {
    /// Continues after the indices an earlier run used, from the next call of [`Book::sync`].
    pub fn resume(&mut self, pair: Pair, epoch: u32, next_index: u64) {
        self.floors.insert((pair, epoch), next_index);
    }

    /// Takes over the chain state. A new epoch starts the indices again.
    pub fn sync(&mut self, channels: &[Channel]) {
        for c in channels {
            let ledger = self.channels.entry((c.source, c.destination)).or_default();
            if ledger.epoch != c.epoch {
                *ledger = Ledger {
                    epoch: c.epoch,
                    held: ledger.held,
                    ..Ledger::default()
                };
            }
            ledger.open = c.status == ChannelStatus::Open;
            ledger.balance = c.balance;
            ledger.chain_index = c.ticket_index;
            let floor = self.floors.get(&((c.source, c.destination), c.epoch));
            ledger.next_index = ledger
                .next_index
                .max(c.ticket_index)
                .max(floor.copied().unwrap_or_default());
        }
    }

    /// Balance of a usable channel that no unredeemed winning ticket claims.
    fn available(&self, pair: Pair) -> u128 {
        self.channels
            .get(&pair)
            .filter(|l| l.open && !l.held)
            .map_or(0, |l| l.balance.saturating_sub(l.owed))
    }

    /// The channels packets can be relayed over.
    pub fn usable(&self, nodes: usize, params: &TicketParams) -> Vec<Pair> {
        let mut usable: Vec<Pair> = self
            .channels
            .keys()
            .copied()
            .filter(|&pair| pair.0 < nodes && pair.1 < nodes)
            .filter(|&pair| self.available(pair) >= params.value)
            .collect();
        // The order of a hash map is not the same from run to run.
        usable.sort_unstable();
        usable
    }

    /// Picks a sender, a destination and, if the channels allow it, a relay.
    pub fn path(&self, nodes: usize, params: &TicketParams, rng: &mut impl Rng) -> Path {
        let usable = self.usable(nodes, params);
        if nodes > 2 && !usable.is_empty() && rng.random_bool(RELAYED) {
            let (source, relay) = usable[rng.random_range(0..usable.len())];
            Path {
                source,
                relay: Some(relay),
                destination: other(nodes, &[source, relay], rng),
            }
        } else {
            let source = rng.random_range(0..nodes);
            Path {
                source,
                relay: None,
                destination: other(nodes, &[source], rng),
            }
        }
    }

    /// Takes the index and epoch of the next ticket of a channel.
    pub fn issue(&mut self, pair: Pair) -> Option<(u64, u32)> {
        let ledger = self.channels.get_mut(&pair)?;
        let index = ledger.next_index;
        ledger.next_index += 1;
        Some((index, ledger.epoch))
    }

    /// Sets aside the value of a winning ticket until it is redeemed.
    pub fn won(&mut self, pair: Pair, value: u128) {
        if let Some(ledger) = self.channels.get_mut(&pair) {
            ledger.owed += value;
        }
    }

    /// Releases what [`Book::won`] set aside, once the ticket is redeemed or given up.
    pub fn settled(&mut self, pair: Pair, value: u128) {
        if let Some(ledger) = self.channels.get_mut(&pair) {
            ledger.owed = ledger.owed.saturating_sub(value);
        }
    }

    pub fn owed(&self, pair: Pair) -> u128 {
        self.channels.get(&pair).map_or(0, |l| l.owed)
    }

    /// Stops or resumes using a channel for packets.
    pub fn hold(&mut self, pair: Pair, held: bool) {
        if let Some(ledger) = self.channels.get_mut(&pair) {
            ledger.held = held;
        }
    }

    /// Whether the contract still takes a ticket of this epoch and index.
    pub fn redeemable(&self, pair: Pair, epoch: u32, index: u64) -> bool {
        self.channels.get(&pair).is_some_and(|l| {
            l.epoch == epoch && index >= l.chain_index && (l.open || l.balance > 0)
        })
    }
}

/// Any node but those in `taken`, of which there has to be one.
fn other(nodes: usize, taken: &[usize], rng: &mut impl Rng) -> usize {
    let free: Vec<usize> = (0..nodes).filter(|n| !taken.contains(n)).collect();
    free[rng.random_range(0..free.len())]
}

#[cfg(test)]
mod tests {
    use rand::{SeedableRng, rngs::StdRng};

    use super::*;
    use crate::amount::HOPR;

    fn channel(source: usize, destination: usize, balance: u128) -> Channel {
        Channel {
            source,
            destination,
            status: ChannelStatus::Open,
            balance,
            ticket_index: 0,
            epoch: 1,
            closure_time: 0,
        }
    }

    #[test]
    fn a_ticket_is_worth_price_over_probability() {
        let params = TicketParams::new(HOPR / 100, 0.1).unwrap();
        // hoprd divides in floating point, which is a few wei off.
        assert!(params.value.abs_diff(HOPR / 10) < 1000, "{}", params.value);
        assert_eq!(TicketParams::new(HOPR, 1.0).unwrap().value, HOPR);
        assert!(TicketParams::new(HOPR, 0.0).is_err());
    }

    #[test]
    fn relays_only_over_open_funded_channels() {
        let params = TicketParams::new(HOPR / 100, 0.1).unwrap();
        let mut closing = channel(3, 0, 10 * HOPR);
        closing.status = ChannelStatus::PendingToClose;
        let mut book = Book::default();
        // One usable channel, one too poor, one closing.
        book.sync(&[
            channel(0, 1, 10 * HOPR),
            channel(1, 2, params.value - 1),
            closing,
        ]);
        let mut rng = StdRng::seed_from_u64(1);
        let mut relayed = 0;
        for _ in 0..500 {
            let path = book.path(4, &params, &mut rng);
            assert_ne!(path.source, path.destination);
            if let Some(relay) = path.relay {
                relayed += 1;
                assert_eq!((path.source, relay), (0, 1));
                assert!(path.destination != 0 && path.destination != 1);
            }
        }
        assert!(relayed > 250, "{relayed}");

        book.hold((0, 1), true);
        assert!(book.usable(4, &params).is_empty());
        book.hold((0, 1), false);
        // Winning tickets use up the balance.
        book.won((0, 1), 10 * HOPR);
        assert!(book.usable(4, &params).is_empty());
        book.settled((0, 1), 10 * HOPR);
        assert_eq!(book.usable(4, &params), [(0, 1)]);
    }

    #[test]
    fn indices_advance_and_follow_the_chain() {
        let mut book = Book::default();
        let mut c = channel(0, 1, 10 * HOPR);
        book.sync(&[c]);
        assert_eq!(book.issue((0, 1)), Some((0, 1)));
        assert_eq!(book.issue((0, 1)), Some((1, 1)));
        // Losing tickets used their indices, although the chain has not seen them.
        book.sync(&[c]);
        assert_eq!(book.issue((0, 1)), Some((2, 1)));
        // Redeeming index 5 elsewhere leaves 6 as the lowest accepted one.
        c.ticket_index = 6;
        book.sync(&[c]);
        assert!(!book.redeemable((0, 1), 1, 2));
        assert_eq!(book.issue((0, 1)), Some((6, 1)));
        // Reopened.
        c.epoch = 2;
        c.ticket_index = 0;
        book.sync(&[c]);
        assert!(!book.redeemable((0, 1), 1, 6));
        assert_eq!(book.issue((0, 1)), Some((0, 2)));
        assert_eq!(book.issue((1, 0)), None);
    }

    #[test]
    fn continues_the_indices_of_an_earlier_run() {
        let mut book = Book::default();
        book.resume((0, 1), 1, 7);
        book.sync(&[channel(0, 1, HOPR)]);
        assert_eq!(book.issue((0, 1)), Some((7, 1)));
        // A new epoch starts again.
        let mut reopened = channel(0, 1, HOPR);
        reopened.epoch = 2;
        book.sync(&[reopened]);
        assert_eq!(book.issue((0, 1)), Some((0, 2)));
    }
}
