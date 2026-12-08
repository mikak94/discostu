//! discostu broker: where friends groups meet.
//!
//! Each app keeps one QUIC connection here. The broker tells every member of
//! a group who else is online and at which addresses (including the public
//! address it sees them at, which is what lets two apps behind home routers
//! punch through to each other), and it keeps the group's name and channels. Audio and
//! video never pass through: peers connect to each other directly, or not
//! at all.
//!
//! Configuration (environment):
//! - `BROKER_BIND`: listen address, default `0.0.0.0:47900`. On Fly.io UDP
//!   must bind `fly-global-services:47900`.
//! - `BROKER_DATA`: directory for the identity key (`identity.bin`) and
//!   `broker.db`, the SQLite database of groups' names and channels (see
//!   [`store`]). Default `./broker-data`.

mod store;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use discostu_proto::broker::{
    ChannelEntry, FromBroker, MAX_ADDRS, MAX_CHANNELS, MAX_MEMBERS, MAX_MESSAGE, MAX_NAME, Member, Presence, ToBroker,
};
use discostu_proto::identity::{Group, GroupId, Identity};
use discostu_proto::tls;
use discostu_proto::wire::{self, Channel, PeerId};
use store::{Store, StoreError, Stored};
use tokio::sync::mpsc;

const MAX_CONNECTIONS: usize = 2000;
/// Connections from one address (an IPv4 address, or an IPv6 /64, which one
/// user typically controls), so nobody can fill the broker with throwaway
/// identities. A household behind one router stays far below it.
const MAX_PER_ADDRESS: usize = 16;
/// Messages per connection per 10 s before it's dropped as abusive.
const MAX_RATE: u32 = 200;

struct Online {
    presence: Presence,
    observed: SocketAddr,
    tx: mpsc::UnboundedSender<FromBroker>,
    serial: u64,
    conn: quinn::Connection,
}

/// A group with someone online. Groups nobody is in aren't kept in memory;
/// their name and channels wait in the store.
#[derive(Default)]
struct GroupState {
    members: HashMap<PeerId, Online>,
    stored: Stored,
    /// `stored` came from the store. False if reading it failed when the
    /// group was opened; the next join tries again.
    loaded: bool,
}

/// Who's online where. Only in memory: it's rebuilt as apps reconnect.
#[derive(Default)]
struct Broker {
    groups: HashMap<GroupId, GroupState>,
    next_serial: u64,
    connections: usize,
    /// Open connections per address ([`address_key`]).
    per_address: HashMap<IpAddr, usize>,
}

/// What [`MAX_PER_ADDRESS`] counts by: the address itself for IPv4, its /64
/// for IPv6.
fn address_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !(u64::MAX as u128)).into()),
        v4 => v4,
    }
}

/// One connection counted against its address; released when dropped, so
/// every way out of [`serve`] gives the slot back.
struct AddressSlot {
    shared: Arc<Shared>,
    key: IpAddr,
}

impl AddressSlot {
    fn take(shared: &Arc<Shared>, ip: IpAddr) -> Option<Self> {
        let key = address_key(ip);
        let mut b = shared.lock();
        let n = b.per_address.entry(key).or_default();
        if *n >= MAX_PER_ADDRESS {
            return None;
        }
        *n += 1;
        Some(Self { shared: shared.clone(), key })
    }
}

impl Drop for AddressSlot {
    fn drop(&mut self) {
        let mut b = self.shared.lock();
        if let Some(n) = b.per_address.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                b.per_address.remove(&self.key);
            }
        }
    }
}

impl Broker {
    /// Sends the group's current state to all its members.
    fn broadcast(&self, group: &GroupId) {
        let Some(g) = self.groups.get(group) else { return };
        let members: Vec<Member> = g
            .members
            .iter()
            .map(|(id, m)| {
                let mut addrs = vec![m.observed];
                addrs.extend(m.presence.addrs.iter().filter(|a| **a != m.observed));
                Member { id: *id, name: m.presence.name.clone(), addrs, channel: m.presence.channel }
            })
            .collect();
        // Every channel, owner online or not: a sleeping PC mustn't empty a
        // channel everyone else is talking in.
        let state = FromBroker::State { name: g.stored.name.clone(), members, channels: g.stored.channels.clone() };
        for m in g.members.values() {
            let _ = m.tx.send(state.clone());
        }
    }
}

struct Shared {
    broker: Mutex<Broker>,
    store: Store,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Broker> {
        self.broker.lock().expect("broker lock")
    }

    /// Shows the outcome of a change to the group's name or channels: the
    /// group as the store now has it, or why the change was refused.
    fn settle(&self, group: &GroupId, outcome: Result<Stored, StoreError>, tx: &mpsc::UnboundedSender<FromBroker>) {
        match outcome {
            Ok(stored) => {
                let mut b = self.lock();
                let Some(g) = b.groups.get_mut(group) else { return };
                if g.loaded && g.stored == stored {
                    return;
                }
                g.stored = stored;
                g.loaded = true;
                b.broadcast(group);
            }
            Err(StoreError::TooManyChannels) => {
                let _ = tx.send(FromBroker::Error("this group has too many channels".into()));
            }
            Err(e) => {
                eprintln!("storing a change in {}: {e}", &to_hex(group)[..8]);
                let _ = tx.send(FromBroker::Error("the broker couldn't save that; try again in a moment".into()));
            }
        }
    }
}

fn clip(name: &str) -> String {
    name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect()
}

fn sanitize(mut p: Presence) -> Presence {
    p.name = clip(&p.name);
    if p.name.is_empty() {
        p.name = "stu".into();
    }
    p.addrs.retain(|a| a.port() != 0 && !a.ip().is_unspecified() && !a.ip().is_multicast());
    p.addrs.truncate(MAX_ADDRS);
    p
}

/// A dual-stack socket reports IPv4 peers as `::ffff:a.b.c.d`.
fn unmap(a: SocketAddr) -> SocketAddr {
    match a {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(v4.into(), v6.port()),
            None => a,
        },
        v4 => v4,
    }
}

async fn serve(shared: Arc<Shared>, incoming: quinn::Incoming, open_group: GroupId) {
    let Ok(conn) = incoming.await else { return };
    let Some(me) = tls::remote_id(&conn) else { return };
    let observed = unmap(conn.remote_address());
    // Counted once the handshake is done: by then the client has shown it
    // receives at this address, so a forged source address can't use up
    // someone else's allowance.
    let Some(_slot) = AddressSlot::take(&shared, observed.ip()) else {
        conn.close(1u32.into(), b"too many connections from your address");
        return;
    };
    let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await else {
        return;
    };
    let Some(ToBroker::Join { group, presence, name }) = wire::recv_msg(&mut recv, MAX_MESSAGE).await else { return };
    if group == open_group {
        let _ = wire::send_msg(&mut send, &FromBroker::Error("set a group code to use the internet".into())).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        return;
    }

    // The group's name and channels, from the store unless already in
    // memory; and its name, if it has none and this member brings one.
    let cached = shared.lock().groups.get(&group).filter(|g| g.loaded).map(|g| g.stored.name.is_some());
    let mut fresh = None;
    if cached.is_none() {
        match shared.store.group(&group) {
            Ok(s) => fresh = Some(s),
            Err(e) => eprintln!("loading {}: {e}", &to_hex(&group)[..8]),
        }
    }
    // ONE-TIME (delete with migrate-json): channels copied from groups.json
    // under this member's old 64-bit id become theirs again.
    match shared.store.claim_legacy(&group, me) {
        Ok(true) => fresh = shared.store.group(&group).ok().or(fresh),
        Ok(false) => {}
        Err(e) => eprintln!("claiming legacy channels in {}: {e}", &to_hex(&group)[..8]),
    }
    let has_name = cached.or(fresh.as_ref().map(|s| s.name.is_some())).unwrap_or(false);
    if let Some(n) = name.as_deref().map(clip).filter(|n| !n.is_empty() && !has_name) {
        // On failure the creator's app sends the name again next time.
        match shared.store.name_group(&group, &n) {
            Ok(s) => fresh = Some(s),
            Err(e) => eprintln!("naming {}: {e}", &to_hex(&group)[..8]),
        }
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    let _ = tx.send(FromBroker::Welcome { observed });
    let serial = {
        let mut b = shared.lock();
        if b.connections >= MAX_CONNECTIONS {
            conn.close(1u32.into(), b"broker full");
            return;
        }
        if b.groups.get(&group).is_some_and(|g| g.members.len() >= MAX_MEMBERS && !g.members.contains_key(&me)) {
            conn.close(1u32.into(), b"group full");
            return;
        }
        let serial = b.next_serial;
        b.next_serial += 1;
        let g = b.groups.entry(group).or_default();
        if let Some(s) = fresh {
            g.stored = s;
            g.loaded = true;
        }
        let online = Online { presence: sanitize(presence), observed, tx: tx.clone(), serial, conn: conn.clone() };
        if let Some(old) = g.members.insert(me, online) {
            // Same identity reconnected (new network, restart): the old
            // connection is stale.
            old.conn.close(0u32.into(), b"replaced");
        }
        b.connections += 1;
        b.broadcast(&group);
        serial
    };
    println!("+ {:032x} in {} from {observed}", me, &to_hex(&group)[..8]);

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if wire::send_msg(&mut send, &msg).await.is_err() {
                break;
            }
        }
    });
    let mut window = (Instant::now(), 0u32);
    while let Some(msg) = wire::recv_msg::<ToBroker>(&mut recv, MAX_MESSAGE).await {
        if window.0.elapsed() > Duration::from_secs(10) {
            window = (Instant::now(), 0);
        }
        window.1 += 1;
        if window.1 > MAX_RATE {
            conn.close(2u32.into(), b"too many messages");
            break;
        }
        match msg {
            ToBroker::Join { .. } => {}
            ToBroker::Presence(p) => {
                let mut b = shared.lock();
                if let Some(m) = b.groups.get_mut(&group).and_then(|g| g.members.get_mut(&me)) {
                    m.presence = sanitize(p);
                }
                b.broadcast(&group);
            }
            ToBroker::CreateChannel(c) => {
                let name = clip(&c.name);
                if name.is_empty() {
                    let _ = tx.send(FromBroker::Error("a channel needs a name".into()));
                    continue;
                }
                let entry = ChannelEntry { owner: me, channel: Channel { id: c.id, name } };
                let outcome = shared.store.create_channel(&group, &entry, MAX_CHANNELS);
                shared.settle(&group, outcome, &tx);
            }
            ToBroker::DeleteChannel(id) => {
                let outcome = shared.store.delete_channel(&group, me, id);
                shared.settle(&group, outcome, &tx);
            }
        }
    }
    writer.abort();

    let mut b = shared.lock();
    b.connections -= 1;
    if let Some(g) = b.groups.get_mut(&group) {
        if g.members.get(&me).is_some_and(|m| m.serial == serial) {
            g.members.remove(&me);
            println!("- {:032x} in {}", me, &to_hex(&group)[..8]);
        }
        if g.members.is_empty() {
            b.groups.remove(&group);
        } else {
            b.broadcast(&group);
        }
    }
}

fn bind_addr() -> SocketAddr {
    let spec = std::env::var("BROKER_BIND").unwrap_or_else(|_| format!("0.0.0.0:{}", tls::DEFAULT_BROKER_PORT));
    let addrs: Vec<SocketAddr> = spec
        .to_socket_addrs()
        .unwrap_or_else(|e| panic!("BROKER_BIND {spec}: {e}"))
        .collect();
    addrs.iter().find(|a| a.is_ipv4()).or(addrs.first()).copied().unwrap_or_else(|| panic!("BROKER_BIND {spec}: no address"))
}

/// Resolves on Ctrl-C, or on SIGTERM (how Docker and Kubernetes stop things).
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() {
    let data = PathBuf::from(std::env::var("BROKER_DATA").unwrap_or_else(|_| "broker-data".into()));
    std::fs::create_dir_all(&data).expect("data directory");

    let identity = Identity::load_or_create(&data.join("identity.bin")).expect("broker identity");
    let db = data.join("broker.db");
    let store = Store::open(&db).unwrap_or_else(|e| panic!("{}: {e}", db.display()));
    let addr = bind_addr();
    let mut config = tls::server_config(&identity, tls::BROKER_ALPN.to_vec(), tls::broker_transport());
    config.max_incoming(MAX_CONNECTIONS);
    let endpoint = quinn::Endpoint::server(config, addr).expect("bind broker socket");
    println!("discostu broker on {addr}, fingerprint {}", identity.fingerprint());

    let shared = Arc::new(Shared { broker: Mutex::new(Broker { next_serial: 1, ..Default::default() }), store });
    let open_group = Group::from_code("").id;
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            incoming = endpoint.accept() => match incoming {
                Some(i) => { tokio::spawn(serve(shared.clone(), i, open_group)); }
                None => break,
            },
            _ = &mut shutdown => break,
        }
    }
    println!("shutting down");
    endpoint.close(0u32.into(), b"broker restarting");
    let _ = tokio::time::timeout(Duration::from_secs(2), endpoint.wait_idle()).await;
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_counts_by_prefix() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:bbbb::2".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(address_key(a), address_key(b), "same /64");
        assert_ne!(address_key(a), address_key(c));
        let v4: IpAddr = "203.0.113.7".parse().unwrap();
        assert_eq!(address_key(v4), v4);
    }

    #[test]
    fn address_slots_are_capped_and_given_back() {
        let dir = std::env::temp_dir().join(format!("discostu-broker-test-{}", discostu_proto::identity::random_u64()));
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Arc::new(Shared { broker: Mutex::new(Broker::default()), store: Store::open(&dir.join("b.db")).unwrap() });
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let slots: Vec<_> = (0..MAX_PER_ADDRESS).map(|_| AddressSlot::take(&shared, ip).unwrap()).collect();
        assert!(AddressSlot::take(&shared, ip).is_none(), "full");
        assert!(AddressSlot::take(&shared, "203.0.113.8".parse().unwrap()).is_some(), "other addresses unaffected");
        drop(slots);
        assert!(shared.lock().per_address.is_empty(), "every slot given back");
        assert!(AddressSlot::take(&shared, ip).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
