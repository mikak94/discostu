//! ONE-TIME MIGRATION, delete after it has run in production (this file, the
//! `serde_json` dependency, and its line in `broker/Dockerfile`).
//!
//! Copies `groups.json` (or the older `channels.json`) from `BROKER_DATA`
//! into `broker.db`, then renames the file to `*.migrated` so it never runs
//! twice. Safe to repeat after a failure: names stick and channels that are
//! already there are skipped. Owners in the file are old 64-bit peer ids;
//! their channels are marked legacy until the owner next connects (see
//! `Store::claim_legacy`, also to be deleted).

#[allow(dead_code)]
#[path = "../store.rs"]
mod store;

use std::collections::HashMap;
use std::path::PathBuf;

use discostu_proto::wire::Channel;
use serde::Deserialize;

/// A channel as older brokers kept it: owned by a 64-bit peer id.
#[derive(Deserialize)]
struct ChannelEntry {
    owner: u64,
    channel: Channel,
}

#[derive(Deserialize)]
struct Group {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    channels: Vec<ChannelEntry>,
}

fn main() {
    let data = PathBuf::from(std::env::var("BROKER_DATA").unwrap_or_else(|_| "broker-data".into()));
    let Some((file, groups)) = read(&data) else {
        println!("migrate-json: nothing to migrate in {}", data.display());
        return;
    };
    let store = store::Store::open(&data.join("broker.db")).unwrap_or_else(|e| fail(&e.to_string()));
    let (mut named, mut channels) = (0, 0);
    for (hex, g) in &groups {
        let Some(id) = from_hex(hex) else { fail(&format!("bad group id {hex:?}")) };
        if let Some(name) = &g.name {
            store.name_group(&id, name).unwrap_or_else(|e| fail(&e.to_string()));
            named += 1;
        }
        for e in &g.channels {
            store.import_legacy_channel(&id, e.owner, &e.channel).unwrap_or_else(|e| fail(&e.to_string()));
            channels += 1;
        }
    }
    let done = file.with_extension("json.migrated");
    std::fs::rename(&file, &done).unwrap_or_else(|e| fail(&format!("renaming {}: {e}", file.display())));
    println!(
        "migrate-json: {} groups ({named} named, {channels} channels) copied into broker.db; {} is now {}",
        groups.len(),
        file.display(),
        done.display()
    );
}

/// `groups.json` (group id hex → name and channels), else the older
/// `channels.json` (group id hex → channels).
fn read(data: &std::path::Path) -> Option<(PathBuf, HashMap<String, Group>)> {
    let path = data.join("groups.json");
    if let Ok(bytes) = std::fs::read(&path) {
        let groups = serde_json::from_slice(&bytes).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())));
        return Some((path, groups));
    }
    let path = data.join("channels.json");
    let bytes = std::fs::read(&path).ok()?;
    let old: HashMap<String, Vec<ChannelEntry>> =
        serde_json::from_slice(&bytes).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())));
    Some((path, old.into_iter().map(|(id, channels)| (id, Group { name: None, channels })).collect()))
}

fn from_hex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..64).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect();
    bytes?.try_into().ok()
}

/// Leaves the JSON file in place, so the next start tries again.
fn fail(why: &str) -> ! {
    eprintln!("migrate-json failed, groups.json left in place: {why}");
    std::process::exit(1);
}
