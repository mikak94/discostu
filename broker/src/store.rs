//! Where each group's name and channels are kept: `broker.db`, an SQLite
//! database in the data directory.
//!
//! The broker caches the groups its members are in; every change goes
//! through here first and the broker shows what comes back. The rules
//! ("first name sticks", at most `max` channels, only the owner deletes) are
//! applied here, inside one transaction per change.

use std::path::Path;
use std::sync::Mutex;

use discostu_proto::broker::ChannelEntry;
use discostu_proto::identity::GroupId;
use discostu_proto::wire::{Channel, ChannelId, PeerId};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// A group's lasting state: what every member sees besides who's online.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stored {
    pub name: Option<String>,
    pub channels: Vec<ChannelEntry>,
}

#[derive(Debug, PartialEq)]
pub enum StoreError {
    TooManyChannels,
    /// SQLite failed (disk full, file damaged); the change wasn't made.
    Failed(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyChannels => f.write_str("too many channels"),
            Self::Failed(e) => write!(f, "storage failed: {e}"),
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

/// Schema versions, applied in order and recorded in `user_version`.
/// Owners (128-bit peer ids) are 16-byte big-endian blobs; channel ids are
/// u64 kept bit-for-bit in SQLite's signed integers. `legacy` marks channels
/// copied from `groups.json`, whose owner is only the old 64-bit id until
/// they next connect (see [`Store::claim_legacy`]).
const MIGRATIONS: &[&str] = &["
    create table groups (
        id         blob primary key,
        name       text,
        created_at integer not null default (unixepoch())
    );
    create table channels (
        seq        integer primary key autoincrement,
        group_id   blob    not null references groups (id) on delete cascade,
        owner      blob    not null,
        channel_id integer not null,
        name       text    not null,
        legacy     integer not null default 0,
        created_at integer not null default (unixepoch()),
        unique (group_id, owner, channel_id)
    );
"];

/// One connection: changes are rare and each takes well under a
/// millisecond, so callers simply take turns.
pub struct Store {
    db: Mutex<Connection>,
}

impl Store {
    /// Opens (or creates) the database at `path`, bringing its schema up to date.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let mut db = Connection::open(path)?;
        db.execute_batch("pragma journal_mode = wal; pragma synchronous = normal; pragma foreign_keys = on;")?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = db.query_row("pragma user_version", [], |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            let tx = db.transaction()?;
            tx.execute_batch(sql)?;
            tx.execute_batch(&format!("pragma user_version = {}", i + 1))?;
            tx.commit()?;
        }
        Ok(Self { db: Mutex::new(db) })
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().expect("store lock")
    }

    /// A group's name and channels; empty for a group never seen.
    pub fn group(&self, id: &GroupId) -> Result<Stored, StoreError> {
        Ok(fetch(&self.db(), id)?)
    }

    /// Names the group unless it already has a name; returns the group as
    /// it now stands.
    pub fn name_group(&self, id: &GroupId, name: &str) -> Result<Stored, StoreError> {
        let db = self.db();
        db.execute(
            "insert into groups (id, name) values (?1, ?2)
             on conflict (id) do update set name = coalesce(groups.name, excluded.name)",
            params![id.as_slice(), name],
        )?;
        Ok(fetch(&db, id)?)
    }

    /// Adds a channel unless its owner already has one with that id.
    pub fn create_channel(&self, id: &GroupId, entry: &ChannelEntry, max: usize) -> Result<Stored, StoreError> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (owner, cid) = (entry.owner.to_be_bytes(), entry.channel.id as i64);
        tx.execute("insert into groups (id) values (?1) on conflict do nothing", params![id.as_slice()])?;
        let exists = tx
            .query_row(
                "select 1 from channels where group_id = ?1 and owner = ?2 and channel_id = ?3",
                params![id.as_slice(), owner, cid],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !exists {
            let count: i64 =
                tx.query_row("select count(*) from channels where group_id = ?1", params![id.as_slice()], |r| r.get(0))?;
            if count as u64 >= max as u64 {
                return Err(StoreError::TooManyChannels);
            }
            tx.execute(
                "insert into channels (group_id, owner, channel_id, name) values (?1, ?2, ?3, ?4)",
                params![id.as_slice(), owner, cid, entry.channel.name],
            )?;
        }
        tx.commit()?;
        Ok(fetch(&db, id)?)
    }

    /// Removes `owner`'s channel `channel`; anyone else's stays.
    pub fn delete_channel(&self, id: &GroupId, owner: PeerId, channel: ChannelId) -> Result<Stored, StoreError> {
        let db = self.db();
        db.execute(
            "delete from channels where group_id = ?1 and owner = ?2 and channel_id = ?3 and legacy = 0",
            params![id.as_slice(), owner.to_be_bytes(), channel as i64],
        )?;
        Ok(fetch(&db, id)?)
    }

    /// ONE-TIME (delete with `migrate-json`): adds a channel from
    /// `groups.json`, owned by an old 64-bit id. Only migrate-json calls it.
    #[allow(dead_code)]
    pub fn import_legacy_channel(&self, id: &GroupId, old_owner: u64, channel: &Channel) -> Result<(), StoreError> {
        let db = self.db();
        db.execute("insert into groups (id) values (?1) on conflict do nothing", params![id.as_slice()])?;
        db.execute(
            "insert into channels (group_id, owner, channel_id, name, legacy) values (?1, ?2, ?3, ?4, 1)
             on conflict do nothing",
            params![id.as_slice(), (old_owner as PeerId).to_be_bytes(), channel.id as i64, channel.name],
        )?;
        Ok(())
    }

    /// ONE-TIME (delete with `migrate-json`): gives `owner` back the group's
    /// channels it made under its old 64-bit id (the low half of its new
    /// one). Returns whether any changed hands.
    pub fn claim_legacy(&self, id: &GroupId, owner: PeerId) -> Result<bool, StoreError> {
        let old = (owner as u64).max(1) as PeerId; // as peer_id() made it
        let n = self.db().execute(
            "update or ignore channels set owner = ?3, legacy = 0
             where group_id = ?1 and legacy = 1 and owner = ?2",
            params![id.as_slice(), old.to_be_bytes(), owner.to_be_bytes()],
        )?;
        Ok(n > 0)
    }
}

/// The group as the database has it, channels in the order they were made.
fn fetch(db: &Connection, id: &GroupId) -> rusqlite::Result<Stored> {
    let name = db
        .query_row("select name from groups where id = ?1", params![id.as_slice()], |r| r.get(0))
        .optional()?
        .flatten();
    let channels = db
        .prepare_cached("select owner, channel_id, name from channels where group_id = ?1 order by seq")?
        .query_map(params![id.as_slice()], |r| {
            Ok(ChannelEntry {
                owner: PeerId::from_be_bytes(r.get(0)?),
                channel: Channel { id: r.get::<_, i64>(1)? as u64, name: r.get(2)? },
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Stored { name, channels })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("discostu-broker-test-{}", discostu_proto::identity::random_u64()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("broker.db")
    }

    fn group(n: u8) -> GroupId {
        [n; 32]
    }

    fn entry(owner: PeerId, id: ChannelId, name: &str) -> ChannelEntry {
        ChannelEntry { owner, channel: Channel { id, name: name.into() } }
    }

    #[test]
    fn follows_the_rules() {
        let path = temp_db();
        let store = Store::open(&path).unwrap();
        let g = group(1);
        assert_eq!(store.group(&g).unwrap(), Stored::default());

        assert_eq!(store.name_group(&g, "friends").unwrap().name.as_deref(), Some("friends"));
        assert_eq!(store.name_group(&g, "later").unwrap().name.as_deref(), Some("friends"), "first name sticks");

        let s = store.create_channel(&g, &entry(1, 10, "jam"), 3).unwrap();
        assert_eq!(s.channels, vec![entry(1, 10, "jam")]);
        let s = store.create_channel(&g, &entry(1, 10, "again"), 3).unwrap();
        assert_eq!(s.channels, vec![entry(1, 10, "jam")], "same owner and id is a duplicate");
        store.create_channel(&g, &entry(2, 10, "other"), 3).unwrap();
        // Ids that need every bit survive: 128-bit owners, 64-bit channel ids.
        let s = store.create_channel(&g, &entry(PeerId::MAX, u64::MAX - 1, "big"), 3).unwrap();
        assert_eq!(s.channels.iter().map(|e| e.channel.name.as_str()).collect::<Vec<_>>(), ["jam", "other", "big"]);
        assert_eq!(s.channels[2], entry(PeerId::MAX, u64::MAX - 1, "big"));
        assert_eq!(store.create_channel(&g, &entry(3, 1, "one too many"), 3), Err(StoreError::TooManyChannels));
        assert_eq!(store.create_channel(&g, &entry(1, 10, "jam"), 3).unwrap().channels.len(), 3, "a duplicate isn't refused when full");

        assert!(store.create_channel(&group(3), &entry(1, 1, "no limit"), usize::MAX).is_ok(), "usize::MAX means no limit");

        assert_eq!(store.delete_channel(&g, 2, 10).unwrap().channels.len(), 2);
        let s = store.delete_channel(&g, 9, 10).unwrap();
        assert_eq!(s.channels.len(), 2, "only the owner deletes");

        assert_eq!(store.group(&g).unwrap(), s);
        assert_eq!(store.group(&group(2)).unwrap(), Stored::default(), "groups don't leak into each other");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn legacy_channels_go_to_their_owner() {
        let path = temp_db();
        let store = Store::open(&path).unwrap();
        let (g, other) = (group(1), group(2));
        // Someone whose old 64-bit id was the low half of their new id.
        let me: PeerId = (0xdead_beef << 64) | 0x1234;
        let jam = Channel { id: 5, name: "jam".into() };
        store.import_legacy_channel(&g, 0x1234, &jam).unwrap();
        store.import_legacy_channel(&other, 0x1234, &jam).unwrap();

        assert_eq!(store.delete_channel(&g, 0x1234, 5).unwrap().channels.len(), 1, "an old id can't delete");
        assert!(!store.claim_legacy(&g, 0x9999 << 64 | 0x4321).unwrap(), "someone else claims nothing");
        assert!(store.claim_legacy(&g, me).unwrap());
        assert_eq!(store.group(&g).unwrap().channels, vec![ChannelEntry { owner: me, channel: jam.clone() }]);
        assert!(!store.claim_legacy(&g, me).unwrap(), "only once");
        assert_eq!(store.group(&other).unwrap().channels[0].owner, 0x1234, "only in the group they joined");
        assert!(store.delete_channel(&g, me, 5).unwrap().channels.is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn survives_restarts() {
        let path = temp_db();
        let g = group(1);
        let store = Store::open(&path).unwrap();
        store.name_group(&g, "friends").unwrap();
        store.create_channel(&g, &entry(1, 2, "jam"), 8).unwrap();
        let before = store.group(&g).unwrap();
        drop(store);
        assert_eq!(Store::open(&path).unwrap().group(&g).unwrap(), before);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
