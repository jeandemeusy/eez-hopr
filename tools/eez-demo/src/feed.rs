//! Turns the logs of the native contracts into lines a person can read.
//!
//! Logs are not proven. The feed is a hint of what happened; the state shown next to it is read
//! separately and verified.

use std::collections::HashMap;

use alloy_primitives::{Address, B256, Bytes, U64, U256};
use alloy_sol_types::SolEvent;
use eez_native::{
    announcements::IAnnouncements::{AddressAnnouncement, KeyBinding, RevokeAnnouncement},
    channels::{
        ChannelState,
        IChannels::{
            ChannelBalanceDecreased, ChannelBalanceIncreased, ChannelClosed, ChannelOpened,
            OutgoingChannelClosureInitiated, TicketRedeemed,
        },
    },
    token::IToken::Transfer,
};
use serde::{Deserialize, Serialize};

use crate::amount::hopr;

/// A log as `eth_getLogs` returns it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Log {
    pub topics: Vec<B256>,
    pub data: Bytes,
    pub block_number: U64,
    pub transaction_hash: B256,
    /// Not sent by every node.
    pub block_timestamp: Option<U64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Open,
    Fund,
    Redeem,
    Closure,
    Closed,
    Announce,
    Transfer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub block: u64,
    /// Unix seconds of the block, if the node tells.
    pub at: Option<u64>,
    pub tx: B256,
    pub kind: Kind,
    pub text: String,
    pub channel: Option<B256>,
    /// What a redemption paid out.
    #[serde(skip)]
    pub paid: Option<U256>,
}

/// What earlier logs told about channels, needed to turn new channel words into amounts.
#[derive(Default)]
pub struct Book {
    names: HashMap<Address, String>,
    parties: HashMap<B256, (Address, Address)>,
    balances: HashMap<B256, u128>,
}

impl Book {
    pub fn new(names: impl IntoIterator<Item = (Address, &'static str)>) -> Self {
        Self {
            names: names
                .into_iter()
                .map(|(address, name)| (address, name.to_owned()))
                .collect(),
            ..Self::default()
        }
    }

    pub fn name(&self, address: Address) -> String {
        self.names.get(&address).cloned().unwrap_or_else(|| {
            let full = address.to_string();
            format!("{}…{}", &full[..6], &full[full.len() - 4..])
        })
    }

    fn parties(&self, id: B256) -> (String, String) {
        match self.parties.get(&id) {
            Some((source, destination)) => (self.name(*source), self.name(*destination)),
            None => ("?".to_owned(), "?".to_owned()),
        }
    }

    /// Stores the new channel word and returns the decoded state and the balance before it.
    fn update(&mut self, id: B256, word: B256) -> (ChannelState, u128) {
        let state = ChannelState::unpack(U256::from_be_bytes(word.0));
        let before = self.balances.insert(id, state.balance).unwrap_or(0);
        (state, before)
    }

    /// Describes the logs of one transaction, in log order.
    fn transaction(&mut self, logs: &[Log]) -> Vec<Item> {
        let has = |signature: B256| logs.iter().any(|l| l.topics.first() == Some(&signature));
        let redeems = has(TicketRedeemed::SIGNATURE_HASH);
        let opens = has(ChannelOpened::SIGNATURE_HASH);
        let closes = has(ChannelClosed::SIGNATURE_HASH);
        // Token movements inside channel and announcement calls are not events of their own.
        let internal = redeems
            || opens
            || closes
            || has(ChannelBalanceIncreased::SIGNATURE_HASH)
            || has(KeyBinding::SIGNATURE_HASH)
            || has(AddressAnnouncement::SIGNATURE_HASH);

        let mut spent = HashMap::new();
        let mut items = Vec::new();
        for log in logs {
            let Some(&signature) = log.topics.first() else {
                continue;
            };
            let mut push = |kind, channel, text, paid| {
                items.push(Item {
                    block: log.block_number.to(),
                    at: log.block_timestamp.map(|t| t.to()),
                    tx: log.transaction_hash,
                    kind,
                    text,
                    channel,
                    paid,
                });
            };
            macro_rules! decode {
                ($event:ty) => {
                    match <$event>::decode_raw_log(log.topics.iter().copied(), &log.data) {
                        Ok(event) => event,
                        Err(_) => continue,
                    }
                };
            }

            if signature == ChannelOpened::SIGNATURE_HASH {
                let e = decode!(ChannelOpened);
                self.parties.insert(e.channelId, (e.source, e.destination));
                // The balance increase of the same call carries the amount.
            } else if signature == ChannelBalanceIncreased::SIGNATURE_HASH {
                let e = decode!(ChannelBalanceIncreased);
                let (state, before) = self.update(e.channelId, e.channel);
                // A redemption credits the reverse channel.
                if redeems {
                    continue;
                }
                let (source, destination) = self.parties(e.channelId);
                let amount = hopr(U256::from(state.balance.saturating_sub(before)));
                if opens {
                    push(
                        Kind::Open,
                        Some(e.channelId),
                        format!("{source} opened a channel to {destination} with {amount} HOPR"),
                        None,
                    );
                } else {
                    push(
                        Kind::Fund,
                        Some(e.channelId),
                        format!("{source} added {amount} HOPR to the channel to {destination}"),
                        None,
                    );
                }
            } else if signature == ChannelBalanceDecreased::SIGNATURE_HASH {
                let e = decode!(ChannelBalanceDecreased);
                let known = self.balances.contains_key(&e.channelId);
                let (state, before) = self.update(e.channelId, e.channel);
                if known {
                    spent.insert(e.channelId, before.saturating_sub(state.balance));
                }
            } else if signature == TicketRedeemed::SIGNATURE_HASH {
                let e = decode!(TicketRedeemed);
                let (state, _) = self.update(e.channelId, e.channel);
                let (source, destination) = self.parties(e.channelId);
                let amount = spent.get(&e.channelId).map_or_else(
                    || "a".to_owned(),
                    |wei| format!("a {} HOPR", hopr(U256::from(*wei))),
                );
                push(
                    Kind::Redeem,
                    Some(e.channelId),
                    format!(
                        "{destination} redeemed {amount} ticket #{} from {source}",
                        state.ticket_index.saturating_sub(1)
                    ),
                    spent.get(&e.channelId).map(|wei| U256::from(*wei)),
                );
            } else if signature == OutgoingChannelClosureInitiated::SIGNATURE_HASH {
                let e = decode!(OutgoingChannelClosureInitiated);
                self.update(e.channelId, e.channel);
                let (source, destination) = self.parties(e.channelId);
                push(
                    Kind::Closure,
                    Some(e.channelId),
                    format!("{source} started closing the channel to {destination}"),
                    None,
                );
            } else if signature == ChannelClosed::SIGNATURE_HASH {
                let e = decode!(ChannelClosed);
                let (_, before) = self.update(e.channelId, e.channel);
                let (source, destination) = self.parties(e.channelId);
                push(
                    Kind::Closed,
                    Some(e.channelId),
                    format!(
                        "channel {source} → {destination} closed, {} HOPR returned",
                        hopr(U256::from(before))
                    ),
                    None,
                );
            } else if signature == KeyBinding::SIGNATURE_HASH {
                let e = decode!(KeyBinding);
                push(
                    Kind::Announce,
                    None,
                    format!(
                        "{} bound a packet key as key id #{}",
                        self.name(e.chain_key),
                        e.key_id
                    ),
                    None,
                );
            } else if signature == AddressAnnouncement::SIGNATURE_HASH {
                let e = decode!(AddressAnnouncement);
                push(
                    Kind::Announce,
                    None,
                    format!("{} announced {}", self.name(e.node), e.baseMultiaddr),
                    None,
                );
            } else if signature == RevokeAnnouncement::SIGNATURE_HASH {
                let e = decode!(RevokeAnnouncement);
                push(
                    Kind::Announce,
                    None,
                    format!("{} revoked its announcement", self.name(e.node)),
                    None,
                );
            } else if signature == Transfer::SIGNATURE_HASH && !internal {
                let e = decode!(Transfer);
                push(
                    Kind::Transfer,
                    None,
                    format!(
                        "{} sent {} HOPR to {}",
                        self.name(e.from),
                        hopr(e.value),
                        self.name(e.to)
                    ),
                    None,
                );
            }
        }
        items
    }

    /// Describes logs ordered as the chain has them.
    pub fn read(&mut self, logs: &[Log]) -> Vec<Item> {
        logs.chunk_by(|a, b| a.transaction_hash == b.transaction_hash)
            .flat_map(|tx| self.transaction(tx))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{address, keccak256};
    use alloy_sol_types::private::IntoLogData;

    use super::*;
    use crate::amount::HOPR;

    const ALICE: Address = address!("f39Fd6e51aad88F6F4ce6aB8827279cffFb92266");
    const BOB: Address = address!("70997970C51812dc3A010C7d01b50e0d17dc79C8");

    fn word(balance: u128, index: u64) -> B256 {
        let word: U256 = U256::from(balance)
            | (U256::from(index) << 96)
            | (U256::from(1) << 176)
            | (U256::from(1) << 200);
        word.into()
    }

    fn log(tx: u8, event: impl IntoLogData) -> Log {
        let data = event.into_log_data();
        Log {
            topics: data.topics().to_vec(),
            data: data.data,
            block_number: U64::from(u64::from(tx)),
            block_timestamp: None,
            transaction_hash: keccak256([tx]),
        }
    }

    #[test]
    fn describes_open_redeem_and_close() {
        let id = eez_native::channels::channel_id(ALICE, BOB);
        let mut book = Book::new([(ALICE, "alice"), (BOB, "bob")]);
        let logs = [
            log(
                1,
                ChannelOpened {
                    channelId: id,
                    source: ALICE,
                    destination: BOB,
                    channel: word(10 * HOPR, 0),
                },
            ),
            log(
                1,
                ChannelBalanceIncreased {
                    channelId: id,
                    channel: word(10 * HOPR, 0),
                },
            ),
            log(
                1,
                Transfer {
                    from: ALICE,
                    to: eez_native::CHANNELS_ADDRESS,
                    value: U256::from(10 * HOPR),
                },
            ),
            log(
                2,
                ChannelBalanceDecreased {
                    channelId: id,
                    channel: word(88 * HOPR / 10, 6),
                },
            ),
            log(
                2,
                TicketRedeemed {
                    channelId: id,
                    channel: word(88 * HOPR / 10, 6),
                },
            ),
            log(
                3,
                ChannelClosed {
                    channelId: id,
                    channel: B256::ZERO,
                },
            ),
            log(
                4,
                Transfer {
                    from: ALICE,
                    to: BOB,
                    value: U256::from(5 * HOPR),
                },
            ),
        ];
        let texts: Vec<String> = book.read(&logs).into_iter().map(|i| i.text).collect();
        assert_eq!(
            texts,
            [
                "alice opened a channel to bob with 10 HOPR",
                "bob redeemed a 1.2 HOPR ticket #5 from alice",
                "channel alice → bob closed, 8.8 HOPR returned",
                "alice sent 5 HOPR to bob",
            ]
        );
    }
}
