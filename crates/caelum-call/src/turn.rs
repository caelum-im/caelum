// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A TURN client (RFC 8656): an address on a server that passes packets on,
//! for when the two sides of a call cannot reach each other directly.
//!
//! It does no input or output of its own, like str0m: what arrives goes in
//! through [`Turn::receive`], and what is to be sent comes out of
//! [`Turn::transmit`].

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use md5::{Digest as _, Md5};

use crate::stun::{self, Builder, Class, Message, Transaction};

/// The server forgets a permission after five minutes, a channel after ten.
const RENEW_PERMISSION: Duration = Duration::from_secs(4 * 60);
/// How long the relayed address is asked for, in seconds.
const LIFETIME: u32 = 600;
/// First wait for an answer; each later one is twice as long.
const FIRST_WAIT: Duration = Duration::from_millis(500);
const MOST_TRIES: u32 = 6;
/// Packets kept for someone the server does not let through yet.
const MOST_WAITING: usize = 32;
/// UDP, as the protocol number of IP.
const UDP: [u8; 4] = [17, 0, 0, 0];
const CHANNELS: std::ops::RangeInclusive<u16> = 0x4000..=0x4fff;

/// What came of a packet from the server.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Others reach this device at `relayed` now. `mapped` is where the
    /// server sees it.
    Ready {
        relayed: SocketAddr,
        mapped: Option<SocketAddr>,
    },
    /// Someone sent this to the relayed address.
    Data { from: SocketAddr, data: Vec<u8> },
}

#[derive(Clone, Debug)]
enum Request {
    Allocate,
    Refresh,
    Permission(IpAddr),
    Channel(SocketAddr, u16),
}

struct Pending {
    request: Request,
    bytes: Vec<u8>,
    again: Instant,
    tries: u32,
}

/// What the server lets someone do.
struct Peer {
    channel: u16,
    /// The channel stands, so that packets need no more than four bytes of
    /// address.
    bound: bool,
    renew: Instant,
}

enum Permission {
    /// Packets wait until the server agreed.
    Asked(Vec<(SocketAddr, Vec<u8>)>),
    Given,
}

pub struct Turn {
    username: String,
    password: String,
    realm: Vec<u8>,
    nonce: Vec<u8>,
    /// What messages are signed with, once the server named its realm.
    key: Option<[u8; 16]>,
    relayed: Option<SocketAddr>,
    refresh: Option<Instant>,
    pending: HashMap<Transaction, Pending>,
    permissions: HashMap<IpAddr, Permission>,
    peers: HashMap<SocketAddr, Peer>,
    out: VecDeque<Vec<u8>>,
    /// How often the server refused this for its credentials.
    refused: u32,
}

impl Turn {
    /// Asks for a relayed address. The first request goes without
    /// credentials, as the server names its realm in refusing it.
    pub fn new(username: String, password: String, now: Instant) -> Self {
        let mut turn = Self {
            username,
            password,
            realm: Vec::new(),
            nonce: Vec::new(),
            key: None,
            relayed: None,
            refresh: None,
            pending: HashMap::new(),
            permissions: HashMap::new(),
            peers: HashMap::new(),
            out: VecDeque::new(),
            refused: 0,
        };
        turn.request(Request::Allocate, now);
        turn
    }

    pub fn relayed(&self) -> Option<SocketAddr> {
        self.relayed
    }

    /// The next message for the server.
    pub fn transmit(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }

    fn request(&mut self, request: Request, now: Instant) {
        let id = stun::transaction();
        let message = match &request {
            Request::Allocate => Builder::new(stun::ALLOCATE, Class::Request, &id)
                .attribute(stun::REQUESTED_TRANSPORT, &UDP)
                .attribute(stun::LIFETIME, &LIFETIME.to_be_bytes()),
            Request::Refresh => Builder::new(stun::REFRESH, Class::Request, &id)
                .attribute(stun::LIFETIME, &LIFETIME.to_be_bytes()),
            Request::Permission(ip) => Builder::new(stun::CREATE_PERMISSION, Class::Request, &id)
                .address(stun::XOR_PEER_ADDRESS, SocketAddr::new(*ip, 0)),
            Request::Channel(peer, channel) => {
                let [high, low] = channel.to_be_bytes();
                Builder::new(stun::CHANNEL_BIND, Class::Request, &id)
                    .attribute(stun::CHANNEL_NUMBER, &[high, low, 0, 0])
                    .address(stun::XOR_PEER_ADDRESS, *peer)
            }
        };
        let bytes = self.sign(message);
        self.out.push_back(bytes.clone());
        self.pending.insert(
            id,
            Pending {
                request,
                bytes,
                again: now + FIRST_WAIT,
                tries: 1,
            },
        );
    }

    fn sign(&self, message: Builder) -> Vec<u8> {
        match &self.key {
            Some(key) => message
                .attribute(stun::USERNAME, self.username.as_bytes())
                .attribute(stun::REALM, &self.realm)
                .attribute(stun::NONCE, &self.nonce)
                .build(Some(key)),
            None => message.build(None),
        }
    }

    /// Sends `data` on to `to`, once the server lets it.
    pub fn send(&mut self, to: SocketAddr, data: &[u8], now: Instant) {
        if self.relayed.is_none() {
            return;
        }
        match self.permissions.get_mut(&to.ip()) {
            Some(Permission::Given) => self.forward(to, data, now),
            Some(Permission::Asked(waiting)) => {
                if waiting.len() < MOST_WAITING {
                    waiting.push((to, data.to_vec()));
                }
            }
            None => {
                self.permissions
                    .insert(to.ip(), Permission::Asked(vec![(to, data.to_vec())]));
                self.request(Request::Permission(to.ip()), now);
            }
        }
    }

    fn forward(&mut self, to: SocketAddr, data: &[u8], now: Instant) {
        if let Some(peer) = self.peers.get(&to) {
            if peer.bound {
                let mut packet = Vec::with_capacity(4 + data.len());
                packet.extend_from_slice(&peer.channel.to_be_bytes());
                packet.extend_from_slice(&(data.len() as u16).to_be_bytes());
                packet.extend_from_slice(data);
                self.out.push_back(packet);
                return;
            }
        } else {
            let channel = CHANNELS.start() + self.peers.len() as u16;
            if CHANNELS.contains(&channel) {
                self.peers.insert(
                    to,
                    Peer {
                        channel,
                        bound: false,
                        renew: now + RENEW_PERMISSION,
                    },
                );
                self.request(Request::Channel(to, channel), now);
            }
        }
        // Without a channel, or until it stands.
        self.out.push_back(
            Builder::new(stun::SEND, Class::Indication, &stun::transaction())
                .address(stun::XOR_PEER_ADDRESS, to)
                .attribute(stun::DATA_ATTRIBUTE, data)
                .build(None),
        );
    }

    /// Takes a packet from the server. An error means that there will be no
    /// relayed address, or that it is gone.
    pub fn receive(&mut self, data: &[u8], now: Instant) -> Result<Option<Event>> {
        if data.len() >= 4 && (0x40..0x50).contains(&data[0]) {
            let channel = u16::from_be_bytes([data[0], data[1]]);
            let length = usize::from(u16::from_be_bytes([data[2], data[3]]));
            let from = self.peers.iter().find(|(_, p)| p.channel == channel);
            return Ok(from
                .zip(data.get(4..4 + length))
                .map(|((from, _), data)| Event::Data {
                    from: *from,
                    data: data.to_vec(),
                }));
        }
        let Some(message) = Message::parse(data) else {
            return Ok(None);
        };
        if message.class == Class::Indication {
            let from = message.address(stun::XOR_PEER_ADDRESS);
            let data = message.attribute(stun::DATA_ATTRIBUTE);
            return Ok(from.zip(data).filter(|_| message.method == stun::DATA).map(
                |(from, data)| Event::Data {
                    from,
                    data: data.to_vec(),
                },
            ));
        }
        if message.class == Class::Success
            && let Some(key) = &self.key
            && !message.is_signed(key)
        {
            log::debug!("TURN: an answer that the server did not sign");
            return Ok(None);
        }
        let Some(pending) = self.pending.remove(&message.transaction) else {
            return Ok(None);
        };
        if message.class == Class::Error {
            let (code, text) = message.error().unwrap_or_default();
            return self.refused(&message, pending.request, code, &text, now);
        }
        self.refused = 0;
        match pending.request {
            Request::Allocate => {
                let Some(relayed) = message.address(stun::XOR_RELAYED_ADDRESS) else {
                    bail!("the TURN server gave no address");
                };
                self.relayed = Some(relayed);
                self.keep(&message, now);
                return Ok(Some(Event::Ready {
                    relayed,
                    mapped: message.address(stun::XOR_MAPPED_ADDRESS),
                }));
            }
            Request::Refresh => self.keep(&message, now),
            Request::Permission(ip) => {
                if let Some(Permission::Asked(waiting)) =
                    self.permissions.insert(ip, Permission::Given)
                {
                    for (to, data) in waiting {
                        self.forward(to, &data, now);
                    }
                }
            }
            Request::Channel(to, _) => {
                if let Some(peer) = self.peers.get_mut(&to) {
                    peer.bound = true;
                }
            }
        }
        Ok(None)
    }

    /// Notes when to ask for more time.
    fn keep(&mut self, message: &Message, now: Instant) {
        let lifetime = message.number(stun::LIFETIME).unwrap_or(LIFETIME);
        let early = lifetime.saturating_sub(60).max(lifetime / 2);
        self.refresh = Some(now + Duration::from_secs(early.into()));
    }

    fn refused(
        &mut self,
        message: &Message,
        request: Request,
        code: u16,
        text: &str,
        now: Instant,
    ) -> Result<Option<Event>> {
        // 401 asks for credentials, 438 for ones with a newer nonce.
        let asks = matches!(code, 401 | 438);
        if asks && let Some(nonce) = message.attribute(stun::NONCE) {
            let first = self.key.is_none();
            // Several requests may meet the same old nonce at once.
            if code == 401 && !first {
                self.refused += 1;
            }
            if self.refused < 2 {
                self.nonce = nonce.to_vec();
                if let Some(realm) = message.attribute(stun::REALM) {
                    self.realm = realm.to_vec();
                }
                let mut key = Md5::new();
                key.update(self.username.as_bytes());
                key.update(b":");
                key.update(&self.realm);
                key.update(b":");
                key.update(self.password.as_bytes());
                self.key = Some(key.finalize().into());
                self.request(request, now);
                return Ok(None);
            }
        }
        match request {
            Request::Allocate | Request::Refresh => {
                self.relayed = None;
                bail!("the TURN server refused: {code} {text}")
            }
            Request::Permission(ip) => {
                log::debug!("TURN: no permission: {code} {text}");
                // What is sent there next asks again.
                self.permissions.remove(&ip);
            }
            // Packets go on without the channel.
            Request::Channel(..) => log::debug!("TURN: no channel: {code} {text}"),
        }
        Ok(None)
    }

    /// When [`Self::on_time`] has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        let again = self.pending.values().map(|p| p.again);
        let renew = self.peers.values().map(|p| p.renew);
        again.chain(renew).chain(self.refresh).min()
    }

    /// Sends again what got no answer, and asks for more time.
    pub fn on_time(&mut self, now: Instant) -> Result<()> {
        let mut lost = Vec::new();
        for (id, pending) in &mut self.pending {
            if pending.again > now {
                continue;
            }
            if pending.tries == MOST_TRIES {
                lost.push(*id);
                continue;
            }
            pending.again = now + FIRST_WAIT * 2u32.pow(pending.tries);
            pending.tries += 1;
            self.out.push_back(pending.bytes.clone());
        }
        for id in lost {
            match self.pending.remove(&id).map(|p| p.request) {
                Some(Request::Allocate | Request::Refresh) => {
                    self.relayed = None;
                    bail!("the TURN server does not answer");
                }
                Some(Request::Permission(ip)) => {
                    self.permissions.remove(&ip);
                }
                _ => {}
            }
        }
        if self.refresh.is_some_and(|at| at <= now) {
            self.refresh = None;
            self.request(Request::Refresh, now);
        }
        let due: Vec<_> = self
            .peers
            .iter_mut()
            .filter(|(_, p)| p.renew <= now)
            .map(|(to, peer)| {
                peer.renew = now + RENEW_PERMISSION;
                (*to, peer.channel)
            })
            .collect();
        for (to, channel) in due {
            self.request(Request::Permission(to.ip()), now);
            self.request(Request::Channel(to, channel), now);
        }
        Ok(())
    }

    /// Gives the address back.
    pub fn close(&mut self) {
        self.pending.clear();
        if self.relayed.take().is_some() {
            let message = Builder::new(stun::REFRESH, Class::Request, &stun::transaction())
                .attribute(stun::LIFETIME, &0u32.to_be_bytes());
            let bytes = self.sign(message);
            self.out.push_back(bytes);
        }
    }
}

/// Splits what a TURN server sends over TCP or TLS into messages: there they
/// follow each other without a break.
#[derive(Default)]
pub struct Splitter(Vec<u8>);

impl Splitter {
    pub fn push(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }

    /// The next whole message, if it is all there.
    pub fn next_message(&mut self) -> Option<Vec<u8>> {
        let head = self.0.get(..4)?;
        let length = usize::from(u16::from_be_bytes([head[2], head[3]]));
        // STUN counts without its header; channels are padded.
        let (whole, padded) = if head[0] < 4 {
            (20 + length, 20 + length)
        } else {
            (4 + length, 4 + length.next_multiple_of(4))
        };
        if self.0.len() < padded {
            return None;
        }
        let mut message: Vec<u8> = self.0.drain(..padded).collect();
        message.truncate(whole);
        Some(message)
    }
}

/// A message as it goes over TCP or TLS.
pub fn pad(mut message: Vec<u8>) -> Vec<u8> {
    message.resize(message.len().next_multiple_of(4), 0);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    const REALM: &[u8] = b"example.org";

    /// The server's side of what a client asks for.
    struct Server {
        nonce: &'static [u8],
        key: [u8; 16],
    }

    impl Server {
        fn new() -> Self {
            Self {
                nonce: b"first",
                key: Md5::digest(b"user:example.org:secret").into(),
            }
        }

        fn answer(&self, request: &[u8]) -> Vec<u8> {
            let request = Message::parse(request).unwrap();
            let answer = |class| Builder::new(request.method, class, &request.transaction);
            let refuse = |code: u8| {
                answer(Class::Error)
                    .attribute(stun::ERROR_CODE, &[0, 0, 4, code])
                    .attribute(stun::REALM, REALM)
                    .attribute(stun::NONCE, self.nonce)
                    .build(None)
            };
            if !request.is_signed(&self.key) {
                return refuse(1);
            }
            if request.attribute(stun::NONCE) != Some(self.nonce) {
                return refuse(38);
            }
            assert_eq!(request.attribute(stun::USERNAME), Some(&b"user"[..]));
            let mut answer = answer(Class::Success);
            if request.method == stun::ALLOCATE {
                assert_eq!(request.attribute(stun::REQUESTED_TRANSPORT), Some(&UDP[..]));
                answer = answer
                    .address(stun::XOR_RELAYED_ADDRESS, relayed())
                    .address(stun::XOR_MAPPED_ADDRESS, "198.51.100.1:9".parse().unwrap())
                    .attribute(stun::LIFETIME, &600u32.to_be_bytes());
            }
            answer.build(Some(&self.key))
        }
    }

    fn relayed() -> SocketAddr {
        "203.0.113.5:50000".parse().unwrap()
    }

    /// Passes messages between the two until the client has no more, and
    /// gives what it made of the answers.
    fn talk(turn: &mut Turn, server: &Server, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(message) = turn.transmit() {
            let is_request = Message::parse(&message).is_some_and(|m| m.class == Class::Request);
            if is_request {
                events.extend(turn.receive(&server.answer(&message), now).unwrap());
            }
        }
        events
    }

    fn ready(now: Instant) -> (Turn, Server) {
        let server = Server::new();
        let mut turn = Turn::new("user".into(), "secret".into(), now);
        assert_eq!(
            talk(&mut turn, &server, now),
            [Event::Ready {
                relayed: relayed(),
                mapped: Some("198.51.100.1:9".parse().unwrap()),
            }]
        );
        (turn, server)
    }

    #[test]
    fn packets_wait_for_permission_then_use_a_channel() {
        let now = Instant::now();
        let (mut turn, server) = ready(now);
        let peer: SocketAddr = "192.0.2.7:1234".parse().unwrap();
        turn.send(peer, b"one", now);
        let ask = turn.transmit().unwrap();
        assert!(turn.transmit().is_none(), "nothing goes before permission");
        turn.receive(&server.answer(&ask), now).unwrap();

        let bind = turn.transmit().unwrap();
        let sent = turn.transmit().unwrap();
        let sent = Message::parse(&sent).unwrap();
        assert_eq!(sent.method, stun::SEND);
        assert_eq!(sent.address(stun::XOR_PEER_ADDRESS), Some(peer));
        assert_eq!(sent.attribute(stun::DATA_ATTRIBUTE), Some(&b"one"[..]));

        turn.receive(&server.answer(&bind), now).unwrap();
        turn.send(peer, b"two", now);
        assert_eq!(turn.transmit().unwrap(), b"\x40\x00\x00\x03two");
        assert_eq!(
            turn.receive(b"\x40\x00\x00\x02hi", now).unwrap(),
            Some(Event::Data {
                from: peer,
                data: b"hi".to_vec()
            })
        );
        // Longer than it is.
        assert_eq!(turn.receive(b"\x40\x00\x00\x09hi", now).unwrap(), None);
    }

    #[test]
    fn asks_again_and_gives_up() {
        let mut now = Instant::now();
        let mut turn = Turn::new("user".into(), "secret".into(), now);
        let first = turn.transmit().unwrap();
        for _ in 1..MOST_TRIES {
            now = turn.deadline().unwrap();
            turn.on_time(now).unwrap();
            assert_eq!(turn.transmit().as_ref(), Some(&first));
        }
        now = turn.deadline().unwrap();
        assert!(turn.on_time(now).is_err());
    }

    #[test]
    fn a_wrong_password_ends_it() {
        let now = Instant::now();
        let server = Server::new();
        let mut turn = Turn::new("user".into(), "wrong".into(), now);
        let mut failed = false;
        for _ in 0..5 {
            let Some(message) = turn.transmit() else {
                break;
            };
            failed |= turn.receive(&server.answer(&message), now).is_err();
        }
        assert!(failed);
    }

    #[test]
    fn the_address_is_kept_over_a_new_nonce() {
        let now = Instant::now();
        let (mut turn, mut server) = ready(now);
        server.nonce = b"second";
        let later = turn.deadline().unwrap();
        assert!(later > now + Duration::from_secs(300) && later < now + Duration::from_secs(600));
        turn.on_time(later).unwrap();
        talk(&mut turn, &server, later);
        assert_eq!(turn.relayed(), Some(relayed()));
        assert!(turn.deadline().unwrap() > later);
    }

    #[test]
    fn unsigned_answers_do_not_count() {
        let now = Instant::now();
        let (mut turn, server) = ready(now);
        turn.send("192.0.2.7:1".parse().unwrap(), b"x", now);
        let ask = turn.transmit().unwrap();
        let id = Message::parse(&ask).unwrap().transaction;
        let forged = Builder::new(stun::CREATE_PERMISSION, Class::Success, &id).build(None);
        turn.receive(&forged, now).unwrap();
        assert!(turn.transmit().is_none());
        turn.receive(&server.answer(&ask), now).unwrap();
        assert!(turn.transmit().is_some());
    }

    #[test]
    fn a_stream_splits_into_messages() {
        let mut splitter = Splitter::default();
        let one = Builder::new(stun::BINDING, Class::Request, &[1; 12]).build(None);
        let mut stream = one.clone();
        stream.extend(pad(b"\x40\x00\x00\x03two".to_vec()));
        stream.extend(&one);
        let mut got = Vec::new();
        for piece in stream.chunks(5) {
            splitter.push(piece);
            while let Some(message) = splitter.next_message() {
                got.push(message);
            }
        }
        assert_eq!(got, [one.clone(), b"\x40\x00\x00\x03two".to_vec(), one]);
    }
}
