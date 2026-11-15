//! Extra access keys, made from the desktop app for other tools.
//!
//! The server's main key (PB_KEY_SHA256) has full access: sync, the web
//! password, and managing these keys. Each extra key is limited: it can be
//! read-only, and it can be limited to some tracks. A limited key reaches the
//! board's agent tools (/mcp), the change feed (/api/changes) and /api/ping,
//! and nothing else.
//!
//! Only the SHA-256 of each key is kept, in access-keys.json in the data
//! folder. The key itself is shown once, when it's made.
//!
//! Each helper agent also gets a key of its own, made here and handed to the
//! agent runner once. It covers only the agent's tracks, tools and cards, and
//! is replaced whenever those change.

use board_core::model::{self, TRACKS};
use board_core::tools::Scope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

pub const MAX_KEYS: usize = 50;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyEntry {
    pub id: String,
    pub name: String,
    pub sha256: String,
    /// Can add, change and move cards. False means read-only.
    pub write: bool,
    /// Track keys this key covers; empty means every track.
    pub tracks: Vec<String>,
    pub created: String,
    pub last_used: String,
    /// For an agent's key: the agent's id, and the cards and tools it's
    /// limited to.
    pub agent: String,
    pub cards: Vec<String>,
    pub tools: Vec<String>,
    pub write_tracks: Vec<String>,
    pub accounts: Vec<String>,
    pub media_tags: Vec<String>,
}

impl KeyEntry {
    pub fn scope(&self) -> Scope {
        if !self.agent.is_empty() {
            return self.agent_scope().scope();
        }
        Scope { read_only: !self.write, tracks: if self.tracks.is_empty() { None } else { Some(self.tracks.clone()) }, ..Default::default() }
    }

    fn agent_scope(&self) -> board_core::agents::KeyScope {
        board_core::agents::KeyScope { write: self.write, tracks: self.tracks.clone(), cards: self.cards.clone(), tools: self.tools.clone(), write_tracks: self.write_tracks.clone(), accounts: self.accounts.clone(), media_tags: self.media_tags.clone() }
    }

    /// The entry as shown to the owner: everything but the hash.
    pub fn public(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "write": self.write, "tracks": self.tracks,
            "created": self.created, "lastUsed": self.last_used,
        })
    }
}

pub struct Keys {
    path: PathBuf,
    pub list: Vec<KeyEntry>,
}

impl Keys {
    pub fn load(dir: &std::path::Path) -> Keys {
        let path = dir.join("access-keys.json");
        let list = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Keys { path, list }
    }

    fn save(&self) -> Result<(), String> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.list).unwrap()).map_err(|e| format!("Couldn't save the access keys: {e}"))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("Couldn't save the access keys: {e}"))
    }

    /// Find the entry whose hash matches, and note today as its last use.
    pub fn find(&mut self, hash_hex: &str, today: &str) -> Option<KeyEntry> {
        let i = self.list.iter().position(|k| crate::same(k.sha256.as_bytes(), hash_hex.as_bytes()))?;
        if self.list[i].last_used != today {
            self.list[i].last_used = today.to_string();
            let _ = self.save();
        }
        Some(self.list[i].clone())
    }

    /// Make a new key. Returns the entry and the key itself, which isn't kept.
    pub fn create(&mut self, args: &Value, today: &str) -> Result<(KeyEntry, String), String> {
        let name = args.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if name.is_empty() {
            return Err("Give the key a name, such as the tool that will use it.".into());
        }
        if name.chars().count() > 60 {
            return Err("Keep the key's name to 60 characters.".into());
        }
        if self.list.len() >= MAX_KEYS {
            return Err(format!("There are already {MAX_KEYS} access keys. Revoke one you no longer use first."));
        }
        let write = args.get("write").and_then(Value::as_bool).unwrap_or(false);
        let mut tracks = Vec::new();
        for t in args.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default() {
            let t = t.as_str().unwrap_or("");
            let def = model::find_track(t).ok_or_else(|| format!("Unknown track \"{t}\". Tracks: {}", TRACKS.iter().map(|t| t.key).collect::<Vec<_>>().join(", ")))?;
            if !tracks.iter().any(|x| x == def.key) {
                tracks.push(def.key.to_string());
            }
        }
        // Every track listed is the same as no limit.
        if tracks.len() == TRACKS.len() {
            tracks.clear();
        }
        let key = format!("pbk_{}", crate::random_token());
        let entry = KeyEntry {
            id: format!("k{}", &crate::random_token()[..10]),
            name,
            sha256: crate::hex(&crate::sha256(key.as_bytes())),
            write,
            tracks,
            created: today.to_string(),
            ..Default::default()
        };
        self.list.push(entry.clone());
        self.save()?;
        Ok((entry, key))
    }

    /// Make sure each agent has one key matching its access, making new ones
    /// where needed. `have` is the key id the runner holds for each agent.
    /// Returns the new keys, (agent id, key id, key), and whether anything changed.
    pub fn sync_agents(&mut self, agents: &[board_core::agents::Agent], have: &std::collections::HashMap<String, String>, today: &str) -> Result<Vec<(String, String, String)>, String> {
        let mut out = Vec::new();
        let before = self.list.len();
        let live: Vec<&str> = agents.iter().filter(|a| a.is_live()).map(|a| a.id.as_str()).collect();
        self.list.retain(|k| k.agent.is_empty() || live.contains(&k.agent.as_str()));
        let mut changed = self.list.len() != before;
        for a in agents.iter().filter(|a| a.is_live()) {
            let want = board_core::agents::key_scope(a);
            let wanted = |k: &KeyEntry| k.agent == a.id && k.agent_scope() == want;
            let held = have.get(&a.id);
            if self.list.iter().any(|k| wanted(k) && held == Some(&k.id)) {
                // The runner holds the current key; drop any older ones.
                let n = self.list.len();
                self.list.retain(|k| k.agent != a.id || held == Some(&k.id));
                changed |= self.list.len() != n;
                continue;
            }
            self.list.retain(|k| k.agent != a.id);
            let key = format!("pbk_{}", crate::random_token());
            let entry = KeyEntry {
                id: format!("k{}", &crate::random_token()[..10]),
                name: format!("Agent: {}", a.name),
                sha256: crate::hex(&crate::sha256(key.as_bytes())),
                write: want.write,
                tracks: want.tracks.clone(),
                created: today.to_string(),
                last_used: String::new(),
                agent: a.id.clone(),
                cards: want.cards.clone(),
                tools: want.tools.clone(),
                write_tracks: want.write_tracks.clone(),
                accounts: want.accounts.clone(),
                media_tags: want.media_tags.clone(),
            };
            out.push((a.id.clone(), entry.id.clone(), key));
            self.list.push(entry);
            changed = true;
        }
        if changed {
            self.save()?;
        }
        Ok(out)
    }

    pub fn revoke(&mut self, id: &str) -> Result<(), String> {
        let before = self.list.len();
        self.list.retain(|k| k.id != id);
        if self.list.len() == before {
            return Err("That access key isn't on the server.".into());
        }
        self.save()
    }
}
