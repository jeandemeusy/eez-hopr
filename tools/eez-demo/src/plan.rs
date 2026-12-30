//! Picks the next change of the channels from the current state, without reverting ones. Tickets
//! come from the packets, see [`crate::packets`].

use eez_hopr_rpc::types::ChannelStatus;
use rand::{Rng, RngExt};

use crate::amount::HOPR;

/// Smallest step of the random amounts.
const TENTH: u128 = HOPR / 10;
/// Nodes below this get new HOPR from the first account.
const LOW_BALANCE: u128 = 100 * HOPR;
/// HOPR a node starts with and is refilled by.
pub const NODE_FUNDS: u128 = 1000 * HOPR;
/// Closures that may be pending at once.
const MAX_PENDING: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub source: usize,
    pub destination: usize,
    pub status: ChannelStatus,
    pub balance: u128,
    pub ticket_index: u64,
    pub epoch: u32,
    pub closure_time: u32,
}

/// Nodes are numbered as the development accounts. The first one is the treasury.
#[derive(Clone, Debug, Default)]
pub struct World {
    /// Timestamp of the latest block.
    pub now: u64,
    pub balances: Vec<u128>,
    pub channels: Vec<Channel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Opens, reopens or tops up a channel.
    Fund {
        source: usize,
        destination: usize,
        amount: u128,
    },
    InitiateClosure {
        source: usize,
        destination: usize,
    },
    FinalizeClosure {
        source: usize,
        destination: usize,
    },
    CloseIncoming {
        source: usize,
        destination: usize,
    },
    Refill {
        node: usize,
    },
}

fn pick<T: Copy>(rng: &mut impl Rng, items: &[T]) -> Option<T> {
    (!items.is_empty()).then(|| items[rng.random_range(0..items.len())])
}

/// A multiple of a tenth of HOPR in `min..=max`, which have to be in that order.
fn amount(rng: &mut impl Rng, min: u128, max: u128) -> u128 {
    rng.random_range(min / TENTH..=max / TENTH) * TENTH
}

impl World {
    fn fundable(&self) -> Vec<(usize, usize)> {
        let nodes = self.balances.len();
        (0..nodes)
            .flat_map(|s| (0..nodes).map(move |d| (s, d)))
            .filter(|&(s, d)| s != d && self.balances[s] >= 5 * HOPR)
            .collect()
    }

    fn channel(&self, source: usize, destination: usize) -> Option<&Channel> {
        self.channels
            .iter()
            .find(|c| c.source == source && c.destination == destination)
    }

    fn with_status(&self, status: ChannelStatus) -> Vec<Channel> {
        self.channels
            .iter()
            .filter(|c| c.status == status)
            .copied()
            .collect()
    }

    pub fn choose(&self, rng: &mut impl Rng) -> Option<Action> {
        let nodes = self.balances.len();
        let open = self.with_status(ChannelStatus::Open);
        let pending = self.with_status(ChannelStatus::PendingToClose);
        // Few enough for the graph to stay readable.
        let target = (nodes * 3 / 2).min(nodes * nodes.saturating_sub(1));

        let (new, existing): (Vec<_>, Vec<_>) = self.fundable().into_iter().partition(|&(s, d)| {
            self.channel(s, d)
                .is_none_or(|c| c.status == ChannelStatus::Closed)
        });
        // A channel about to close cannot be funded.
        let top_up: Vec<_> = existing
            .into_iter()
            .filter(|&(s, d)| {
                self.channel(s, d)
                    .is_some_and(|c| c.status == ChannelStatus::Open && c.balance < 20 * HOPR)
            })
            .collect();
        let due: Vec<Channel> = pending
            .iter()
            .filter(|c| u64::from(c.closure_time) < self.now)
            .copied()
            .collect();
        let poor: Vec<usize> = (1..nodes)
            .filter(|&n| self.balances[n] < LOW_BALANCE)
            .collect();
        let treasury = self.balances.first().is_some_and(|b| *b >= NODE_FUNDS);

        let weight = |possible: bool, weight: u32| if possible { weight } else { 0 };
        let weights = [
            weight(!new.is_empty(), if open.len() < target { 30 } else { 1 }),
            weight(!top_up.is_empty(), 8),
            // Enough channels stay open for packets to have relays.
            weight(open.len() > target / 2 && pending.len() < MAX_PENDING, 5),
            weight(!due.is_empty(), 25),
            weight(open.len() > 4, if open.len() > target { 12 } else { 2 }),
            weight(treasury && !poor.is_empty(), 40),
        ];
        let total: u32 = weights.iter().sum();
        if total == 0 {
            return None;
        }
        let mut roll = rng.random_range(0..total);
        let kind = weights.iter().position(|w| {
            let hit = roll < *w;
            roll = roll.saturating_sub(*w);
            hit
        })?;

        match kind {
            0 | 1 => {
                let (source, destination) = pick(rng, if kind == 0 { &new } else { &top_up })?;
                let max = (50 * HOPR).min(self.balances[source]);
                Some(Action::Fund {
                    source,
                    destination,
                    amount: amount(rng, 5 * HOPR, max),
                })
            }
            2 => pick(rng, &open).map(|c| Action::InitiateClosure {
                source: c.source,
                destination: c.destination,
            }),
            3 => pick(rng, &due).map(|c| Action::FinalizeClosure {
                source: c.source,
                destination: c.destination,
            }),
            4 => pick(rng, &open).map(|c| Action::CloseIncoming {
                source: c.source,
                destination: c.destination,
            }),
            _ => pick(rng, &poor).map(|node| Action::Refill { node }),
        }
    }
}

#[cfg(test)]
mod tests {
    use rand::{SeedableRng, rngs::StdRng};

    use super::*;

    /// Applies an action as the native contracts would, and fails on one they would revert.
    fn apply(world: &mut World, action: Action) {
        let find = |world: &World, s, d| {
            world
                .channels
                .iter()
                .position(|c| c.source == s && c.destination == d)
        };
        match action {
            Action::Fund {
                source,
                destination,
                amount,
            } => {
                assert_ne!(source, destination);
                assert!(amount > 0 && world.balances[source] >= amount);
                world.balances[source] -= amount;
                let i = find(world, source, destination).unwrap_or_else(|| {
                    world.channels.push(Channel {
                        source,
                        destination,
                        status: ChannelStatus::Closed,
                        balance: 0,
                        ticket_index: 0,
                        epoch: 0,
                        closure_time: 0,
                    });
                    world.channels.len() - 1
                });
                let c = &mut world.channels[i];
                assert_ne!(c.status, ChannelStatus::PendingToClose);
                if c.status == ChannelStatus::Closed {
                    c.epoch += 1;
                    c.ticket_index = 0;
                    c.status = ChannelStatus::Open;
                }
                c.balance += amount;
            }
            Action::InitiateClosure {
                source,
                destination,
            } => {
                let i = find(world, source, destination).unwrap();
                assert_eq!(world.channels[i].status, ChannelStatus::Open);
                world.channels[i].status = ChannelStatus::PendingToClose;
                world.channels[i].closure_time = world.now as u32 + 300;
            }
            Action::FinalizeClosure {
                source,
                destination,
            }
            | Action::CloseIncoming {
                source,
                destination,
            } => {
                let i = find(world, source, destination).unwrap();
                let c = &mut world.channels[i];
                assert_ne!(c.status, ChannelStatus::Closed);
                if matches!(action, Action::FinalizeClosure { .. }) {
                    assert_eq!(c.status, ChannelStatus::PendingToClose);
                    assert!(u64::from(c.closure_time) < world.now);
                }
                world.balances[source] += c.balance;
                c.balance = 0;
                c.status = ChannelStatus::Closed;
            }
            Action::Refill { node } => {
                world.balances[0] -= NODE_FUNDS;
                world.balances[node] += NODE_FUNDS;
            }
        }
    }

    #[test]
    fn never_picks_an_invalid_action() {
        for seed in 0..20 {
            let mut rng = StdRng::seed_from_u64(seed);
            let mut world = World {
                now: 1000,
                balances: vec![900_000 * HOPR, 120 * HOPR, 0, 7 * HOPR, 1000 * HOPR],
                channels: Vec::new(),
            };
            let mut finalized = 0;
            for _ in 0..2000 {
                world.now += 2;
                // Nothing to do while enough channels are open and funded.
                let Some(action) = world.choose(&mut rng) else {
                    continue;
                };
                finalized += usize::from(matches!(action, Action::FinalizeClosure { .. }));
                apply(&mut world, action);
            }
            assert!(finalized > 0);
        }
    }
}
