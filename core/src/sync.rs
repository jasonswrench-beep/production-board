//! Two-way sync between a desktop board and the board server.
//!
//! The server is the hub. It numbers every change with a rising sequence
//! number and remembers, per item, the number of its latest change (deleted
//! items leave a numbered tombstone). A client remembers the last number it
//! has seen and, per item, the version it last agreed on with the server
//! (its "base").
//!
//! One round trip: the client sends every item that differs from its base,
//! each tagged with the base's number. The server accepts a change only if
//! the item hasn't changed on the server since that number; otherwise it
//! rejects it and the client merges. The reply also carries everything that
//! changed on the server since the client's last number.
//!
//! Merging is per field against the base: a field changed on one side only
//! takes that side's value; activity logs are combined; the later "touched"
//! date wins; decision lists combine additions and removals from both sides.
//! Only the same field changed differently on both sides, or a card edited
//! on one side and deleted on the other, becomes a conflict that waits for
//! the owner to choose. Nothing is ever overwritten silently.
//!
//! Questions and approvals (inbox.rs) travel in the same round trip and share
//! the same numbering, but follow a simpler rule: the server's copy is the
//! record. A client sends the ones it created or decided; the server keeps the
//! first decision it receives and sends its copy back, which the client takes.

use crate::agents::{self, Agent, AgentRun, AgentSettings};
use crate::inbox::{self, Approval, Question};
use crate::media::{self, MediaItem};
use crate::model::{Item, LogEntry, LOG_KEEP};
use crate::store::{Board, Store};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

// ---------- wire format ----------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PushChange {
    pub id: String,
    /// The server sequence number of the version this change was made from; 0 for a new item.
    pub base: u64,
    /// The new version, or null for a deletion.
    pub item: Option<Item>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SyncRequest {
    pub since: u64,
    pub push: Vec<PushChange>,
    /// Questions and approvals created or decided on this computer.
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub approvals: Vec<Approval>,
    /// Agents edited here, runs asked for here, and the spending settings.
    #[serde(default)]
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub runs: Vec<AgentRun>,
    #[serde(default)]
    pub agent_settings: Option<AgentSettings>,
    #[serde(default)]
    pub media: Vec<MediaItem>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Change {
    pub id: String,
    pub seq: u64,
    pub item: Option<Item>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Accepted {
    pub id: String,
    pub seq: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SyncResponse {
    pub seq: u64,
    pub changes: Vec<Change>,
    pub accepted: Vec<Accepted>,
    pub rejected: Vec<String>,
    /// The server's copy of every question and approval changed since the
    /// client's number, plus every one the client sent.
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub approvals: Vec<Approval>,
    #[serde(default)]
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub runs: Vec<AgentRun>,
    #[serde(default)]
    pub agent_settings: Option<AgentSettings>,
    #[serde(default)]
    pub media: Vec<MediaItem>,
}

/// A record kept whole rather than merged field by field: questions,
/// approvals, agents, runs and the agents' spending settings. Each is
/// numbered under "<prefix>:<id>".
pub trait Rec: Serialize + Clone + PartialEq {
    const P: &'static str;
    fn rid(&self) -> &str;
    fn key(&self) -> String {
        format!("{}:{}", Self::P, self.rid())
    }
}

impl Rec for Question {
    const P: &'static str = "q";
    fn rid(&self) -> &str {
        &self.id
    }
}
impl Rec for Approval {
    const P: &'static str = "a";
    fn rid(&self) -> &str {
        &self.id
    }
}
impl Rec for Agent {
    const P: &'static str = "g";
    fn rid(&self) -> &str {
        &self.id
    }
}
impl Rec for AgentRun {
    const P: &'static str = "r";
    fn rid(&self) -> &str {
        &self.id
    }
}
impl Rec for MediaItem {
    const P: &'static str = "m";
    fn rid(&self) -> &str {
        &self.id
    }
}
impl Rec for AgentSettings {
    const P: &'static str = "s";
    fn rid(&self) -> &str {
        "settings"
    }
}

fn keyed<T: Rec>(list: &[T]) -> impl Iterator<Item = (String, Value)> + '_ {
    list.iter().map(|x| (x.key(), serde_json::to_value(x).unwrap()))
}

// ---------- server side ----------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Index {
    pub seq: u64,
    pub items: BTreeMap<String, u64>,
    pub deleted: BTreeMap<String, u64>,
    /// The track each deleted item was on, so a change feed limited to some
    /// tracks can report its deletion. Older tombstones may lack one.
    #[serde(default)]
    pub deleted_tracks: BTreeMap<String, String>,
    /// Questions ("q:<id>") and approvals ("a:<id>") by their latest change.
    #[serde(default)]
    pub records: BTreeMap<String, u64>,
}

impl Index {
    pub fn seq_of(&self, id: &str) -> u64 {
        self.items.get(id).or_else(|| self.deleted.get(id)).copied().unwrap_or(0)
    }
}

/// The server's copy of the board plus its change numbering. Every change to
/// the server's board, whatever made it (sync, the web page, an agent
/// session), is numbered by `reconcile`, which compares the board with the
/// last version it numbered.
pub struct Hub {
    pub store: Store,
    pub index: Index,
    known: HashMap<String, Item>,
    known_records: HashMap<String, Value>,
}

fn record_keys(b: &Board) -> Vec<(String, Value)> {
    let settings: Vec<AgentSettings> = b.agent_settings.iter().cloned().collect();
    keyed(&b.questions).chain(keyed(&b.approvals)).chain(keyed(&b.agents)).chain(keyed(&b.runs)).chain(keyed(&settings)).chain(keyed(&b.media)).collect()
}

impl Hub {
    fn index_path(store: &Store) -> PathBuf {
        store.dir.join("sync-index.json")
    }

    pub fn open(store: Store) -> Result<Hub, String> {
        let index: Index = fs::read_to_string(Self::index_path(&store)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let board = store.load()?;
        // Items the index already numbers are taken as known, so a restart
        // doesn't renumber the whole board.
        let known_records = record_keys(&board).into_iter().filter(|(k, _)| index.records.contains_key(k)).collect();
        let known = board.projects.into_iter().filter(|it| index.items.contains_key(&it.id)).map(|it| (it.id.clone(), it)).collect();
        let mut hub = Hub { store, index, known, known_records };
        hub.reconcile()?;
        Ok(hub)
    }

    fn save_index(&self) -> Result<(), String> {
        let p = Self::index_path(&self.store);
        let tmp = p.with_extension("json.tmp");
        fs::create_dir_all(&self.store.dir).map_err(|e| e.to_string())?;
        fs::write(&tmp, serde_json::to_string(&self.index).unwrap()).map_err(|e| format!("Couldn't save the sync index: {e}"))?;
        fs::rename(&tmp, &p).map_err(|e| format!("Couldn't save the sync index: {e}"))
    }

    fn reconcile_board(&mut self, b: &Board) -> bool {
        let mut changed = false;
        for it in &b.projects {
            if self.known.get(&it.id) != Some(it) || !self.index.items.contains_key(&it.id) {
                self.index.seq += 1;
                self.index.items.insert(it.id.clone(), self.index.seq);
                self.index.deleted.remove(&it.id);
                self.index.deleted_tracks.remove(&it.id);
                self.known.insert(it.id.clone(), it.clone());
                changed = true;
            }
        }
        let present: HashSet<&str> = b.projects.iter().map(|p| p.id.as_str()).collect();
        let mut gone: Vec<String> = self.known.keys().filter(|k| !present.contains(k.as_str())).cloned().collect();
        gone.extend(self.index.items.keys().filter(|k| !present.contains(k.as_str()) && !self.known.contains_key(*k)).cloned());
        gone.sort();
        gone.dedup();
        for id in gone {
            self.index.seq += 1;
            self.index.items.remove(&id);
            self.index.deleted.insert(id.clone(), self.index.seq);
            match self.known.remove(&id) {
                Some(old) => {
                    self.index.deleted_tracks.insert(id.clone(), old.track);
                }
                None => {
                    self.index.deleted_tracks.remove(&id);
                }
            }
            changed = true;
        }
        for (k, v) in record_keys(b) {
            if self.known_records.get(&k) != Some(&v) || !self.index.records.contains_key(&k) {
                self.index.seq += 1;
                self.index.records.insert(k.clone(), self.index.seq);
                self.known_records.insert(k, v);
                changed = true;
            }
        }
        changed
    }

    /// Number any changes made to the board since the last call.
    pub fn reconcile(&mut self) -> Result<(), String> {
        let b = self.store.load()?;
        if self.reconcile_board(&b) {
            agents::write_mirrors(&self.store.dir, &b);
            self.save_index()?;
        }
        Ok(())
    }

    pub fn handle(&mut self, req: &SyncRequest) -> Result<SyncResponse, String> {
        self.reconcile()?;
        let seqs: HashMap<String, u64> = req.push.iter().map(|c| (c.id.clone(), self.index.seq_of(&c.id))).collect();
        let mut ok_ids = Vec::new();
        let mut rejected = Vec::new();
        self.store.modify_if_changed(|b| {
            for ch in &req.push {
                let incoming = ch.item.as_ref().map(|it| Item::from_value(&ch.id, &serde_json::to_value(it).unwrap()));
                if b.get(&ch.id) == incoming.as_ref() {
                    ok_ids.push(ch.id.clone());
                } else if seqs[&ch.id] == ch.base {
                    match incoming {
                        Some(it) => b.put(it),
                        None => {
                            b.remove(&ch.id);
                        }
                    }
                    ok_ids.push(ch.id.clone());
                } else {
                    rejected.push(ch.id.clone());
                }
            }
            inbox::absorb_pushed(b, &req.questions, &req.approvals);
            agents::absorb_pushed(b, &req.agents, &req.runs, req.agent_settings.as_ref());
            media::absorb_pushed(b, &req.media);
            Ok(())
        })?;
        self.reconcile()?;
        let board = self.store.load()?;
        let accepted = ok_ids.iter().map(|id| Accepted { id: id.clone(), seq: self.index.seq_of(id) }).collect();
        let mut ids: Vec<(&String, u64)> = self.index.items.iter().chain(self.index.deleted.iter()).filter(|(id, s)| **s > req.since || rejected.contains(id)).map(|(id, s)| (id, *s)).collect();
        ids.sort_by_key(|x| x.1);
        let changes = ids.into_iter().map(|(id, seq)| Change { id: id.clone(), seq, item: board.get(id).cloned() }).collect();
        let sent_q: HashSet<&str> = req.questions.iter().map(|q| q.id.as_str()).collect();
        let sent_a: HashSet<&str> = req.approvals.iter().map(|a| a.id.as_str()).collect();
        let newer = |k: String| self.index.records.get(&k).is_some_and(|s| *s > req.since);
        let questions = board.questions.iter().filter(|q| sent_q.contains(q.id.as_str()) || newer(format!("q:{}", q.id))).cloned().collect();
        let approvals = board.approvals.iter().filter(|a| sent_a.contains(a.id.as_str()) || newer(format!("a:{}", a.id))).cloned().collect();
        let sent_g: HashSet<&str> = req.agents.iter().map(|a| a.id.as_str()).collect();
        let sent_r: HashSet<&str> = req.runs.iter().map(|r| r.id.as_str()).collect();
        let agents = board.agents.iter().filter(|a| sent_g.contains(a.id.as_str()) || newer(a.key())).cloned().collect();
        let runs = board.runs.iter().filter(|r| sent_r.contains(r.id.as_str()) || newer(r.key())).cloned().collect();
        let agent_settings = board.agent_settings.clone().filter(|s| req.agent_settings.is_some() || newer(s.key()));
        let sent_m: HashSet<&str> = req.media.iter().map(|m| m.id.as_str()).collect();
        let media = board.media.iter().filter(|m| sent_m.contains(m.id.as_str()) || newer(m.key())).cloned().collect();
        Ok(SyncResponse { seq: self.index.seq, changes, accepted, rejected, questions, approvals, agents, runs, agent_settings, media })
    }

    /// Questions and approvals changed after `since` that `scope` may see.
    /// Ones not tied to a card are shown only to keys covering every track.
    pub fn records_since(&mut self, since: u64, scope: &crate::tools::Scope) -> Result<(Vec<Value>, Vec<Value>), String> {
        self.reconcile()?;
        let board = self.store.load()?;
        let visible = |card: &str| match board.get(card) {
            Some(c) => scope.allows(&c.track),
            None => scope.tracks.is_none(),
        };
        let newer = |k: String| self.index.records.get(&k).is_some_and(|s| *s > since);
        let qs = board.questions.iter().filter(|q| visible(&q.card_id) && newer(format!("q:{}", q.id))).map(|q| inbox::question_json(q, &board)).collect();
        let aps = board.approvals.iter().filter(|a| visible(&a.card_id) && newer(format!("a:{}", a.id))).map(|a| inbox::approval_json(a, &board)).collect();
        Ok((qs, aps))
    }

    /// Everything that changed after `since`, limited to what `scope` may
    /// see: changed items in full, deleted ones as null. A deletion whose
    /// track isn't known is left out unless the scope covers every track.
    pub fn changes_since(&mut self, since: u64, scope: &crate::tools::Scope) -> Result<(u64, Vec<Change>), String> {
        self.reconcile()?;
        let board = self.store.load()?;
        let mut out: Vec<Change> = Vec::new();
        for (id, seq) in self.index.items.iter().filter(|(_, s)| **s > since) {
            if let Some(it) = board.get(id) {
                if scope.allows(&it.track) {
                    out.push(Change { id: id.clone(), seq: *seq, item: Some(it.clone()) });
                }
            }
        }
        for (id, seq) in self.index.deleted.iter().filter(|(_, s)| **s > since) {
            let visible = match self.index.deleted_tracks.get(id) {
                Some(t) => scope.allows(t),
                None => scope.tracks.is_none(),
            };
            if visible {
                out.push(Change { id: id.clone(), seq: *seq, item: None });
            }
        }
        out.sort_by_key(|c| c.seq);
        Ok((self.index.seq, out))
    }
}

// ---------- merging ----------

fn to_map(it: &Item) -> Map<String, Value> {
    match serde_json::to_value(it) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn merge_log(l: &Value, s: &Value) -> Value {
    let parse = |v: &Value| serde_json::from_value::<Vec<LogEntry>>(v.clone()).unwrap_or_default();
    let mut out = parse(l);
    for e in parse(s) {
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out.sort_by(|a, b| a.d.cmp(&b.d));
    if out.len() > LOG_KEEP {
        out.drain(0..out.len() - LOG_KEEP);
    }
    serde_json::to_value(out).unwrap()
}

fn merge_list(b: Option<&Value>, l: &Value, s: &Value) -> Value {
    let list = |v: Option<&Value>| -> Vec<String> { v.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default() };
    let (bl, ll, sl) = (list(b), list(Some(l)), list(Some(s)));
    let mut out: Vec<String> = ll.iter().filter(|x| !(bl.contains(x) && !sl.contains(x))).cloned().collect();
    for x in sl {
        if !bl.contains(&x) && !out.contains(&x) {
            out.push(x);
        }
    }
    serde_json::to_value(out).unwrap()
}

/// Field-by-field merge of two edits of the same item. None means a real conflict.
pub fn merge_fields(base: &Item, local: &Item, server: &Item) -> Option<Item> {
    let (b, l, s) = (to_map(base), to_map(local), to_map(server));
    let mut keys: Vec<&String> = b.keys().chain(l.keys()).chain(s.keys()).collect();
    keys.sort();
    keys.dedup();
    let null = Value::Null;
    let mut out = Map::new();
    for k in keys {
        let (bv, lv, sv) = (b.get(k), l.get(k).unwrap_or(&null), s.get(k).unwrap_or(&null));
        let v = if lv == sv || Some(sv) == bv {
            lv.clone()
        } else if Some(lv) == bv {
            sv.clone()
        } else {
            match k.as_str() {
                "log" => merge_log(lv, sv),
                "touched" => std::cmp::max(lv.as_str().unwrap_or(""), sv.as_str().unwrap_or("")).into(),
                "open" | "decisions" | "links" => merge_list(bv, lv, sv),
                _ => return None,
            }
        };
        out.insert(k.clone(), v);
    }
    serde_json::from_value(Value::Object(out)).ok()
}

/// Three-way merge of an item that may have been created, edited or deleted
/// on either side. `Some(result)` is the merged outcome (None inside means
/// deleted); `None` is a conflict for the owner.
pub fn merge3(base: Option<&Item>, local: Option<&Item>, server: Option<&Item>) -> Option<Option<Item>> {
    if local == server || local == base {
        return Some(server.cloned());
    }
    if server == base {
        return Some(local.cloned());
    }
    match (base, local, server) {
        (Some(b), Some(l), Some(s)) => merge_fields(b, l, s).map(Some),
        _ => None,
    }
}

// ---------- client side ----------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Base {
    pub seq: u64,
    pub item: Option<Item>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Conflict {
    pub seq: u64,
    /// The server's version; null if it was deleted there.
    pub server: Option<Item>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ClientState {
    pub server: String,
    pub last_seq: u64,
    pub base: BTreeMap<String, Base>,
    pub conflicts: BTreeMap<String, Conflict>,
    pub last_sync: String,
    pub last_error: String,
    /// The server's last copy of each question ("q:<id>") and approval ("a:<id>").
    pub records: BTreeMap<String, Value>,
}

/// No sync for this long counts as not syncing.
pub const STALE_MINUTES: i64 = 15;
/// How long the computer must have been awake, with the app open, before a
/// late sync counts: a fresh start or a wake-up gets time to catch up.
pub const SETTLE_SECS: u64 = 180;

/// How long the app has been running without the computer sleeping, worked
/// out from regular ticks: a long gap between two means it slept.
#[derive(Clone, Debug)]
pub struct Awake {
    since: SystemTime,
    last: SystemTime,
}

impl Awake {
    pub fn new(now: SystemTime) -> Awake {
        Awake { since: now, last: now }
    }
    pub fn tick(&mut self, now: SystemTime) {
        let gap = now.duration_since(self.last).unwrap_or(Duration::MAX);
        if gap > Duration::from_secs(120) {
            self.since = now;
        }
        self.last = now;
    }
    pub fn secs(&self, now: SystemTime) -> u64 {
        now.duration_since(self.since).map(|d| d.as_secs()).unwrap_or(0)
    }
}

/// What the owner should be told about sync on this computer: "off" (it's
/// off, though it has synced before or the board has helpers, and the owner
/// didn't choose that), "key" (the access key is missing), "stale" (nothing
/// has synced for a while), or "" when all is well.
pub fn trouble(store: &Store, server: &str, has_key: bool, kept_off: bool, now: DateTime<Local>, awake_secs: u64) -> &'static str {
    if server.trim().is_empty() {
        let synced_before = ClientState::recorded(store).is_some_and(|s| !s.last_sync.is_empty());
        let has_helpers = store.load().is_ok_and(|b| !b.agents.is_empty());
        return if !kept_off && (synced_before || has_helpers) { "off" } else { "" };
    }
    if !has_key {
        return "key";
    }
    let last = DateTime::parse_from_rfc3339(&ClientState::load(store, server).last_sync);
    let fresh = last.is_ok_and(|t| now.signed_duration_since(t) < chrono::Duration::minutes(STALE_MINUTES));
    if !fresh && awake_secs >= SETTLE_SECS {
        "stale"
    } else {
        ""
    }
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub sent: usize,
    pub received: usize,
    pub merged: usize,
    pub conflicts: usize,
}

impl ClientState {
    fn path(store: &Store) -> PathBuf {
        store.dir.join(".sync-state.json")
    }

    /// The saved state, whichever server it belongs to.
    pub fn recorded(store: &Store) -> Option<ClientState> {
        fs::read_to_string(Self::path(store)).ok().and_then(|t| serde_json::from_str(&t).ok())
    }

    /// The saved state for this server. Pointing at a different server starts over.
    pub fn load(store: &Store, server: &str) -> ClientState {
        let st = Self::recorded(store).unwrap_or_default();
        if st.server == server {
            st
        } else {
            ClientState { server: server.to_string(), ..Default::default() }
        }
    }

    pub fn save(&self, store: &Store) -> Result<(), String> {
        let p = Self::path(store);
        fs::create_dir_all(&store.dir).map_err(|e| e.to_string())?;
        let tmp = p.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string(self).unwrap()).map_err(|e| format!("Couldn't save the sync state: {e}"))?;
        fs::rename(&tmp, &p).map_err(|e| format!("Couldn't save the sync state: {e}"))
    }

    /// Everything that differs from what the server last agreed to, except
    /// items waiting for the owner to settle a conflict.
    pub fn pending_push(&self, board: &Board) -> Vec<PushChange> {
        let mut out = Vec::new();
        for it in &board.projects {
            if self.conflicts.contains_key(&it.id) {
                continue;
            }
            match self.base.get(&it.id) {
                Some(b) if b.item.as_ref() == Some(it) => {}
                Some(b) => out.push(PushChange { id: it.id.clone(), base: b.seq, item: Some(it.clone()) }),
                None => out.push(PushChange { id: it.id.clone(), base: 0, item: Some(it.clone()) }),
            }
        }
        for (id, b) in &self.base {
            if b.item.is_some() && board.get(id).is_none() && !self.conflicts.contains_key(id) {
                out.push(PushChange { id: id.clone(), base: b.seq, item: None });
            }
        }
        out
    }

    /// Records that differ from the server's last copy.
    pub fn pending_records(&self, board: &Board) -> Records {
        let settings: Vec<AgentSettings> = board.agent_settings.iter().cloned().collect();
        Records {
            questions: pending_of(&self.records, &board.questions),
            approvals: pending_of(&self.records, &board.approvals),
            agents: pending_of(&self.records, &board.agents),
            runs: pending_of(&self.records, &board.runs),
            agent_settings: pending_of(&self.records, &settings).pop(),
            media: pending_of(&self.records, &board.media),
        }
    }

    /// Take the server's copies. A record changed here while the round trip
    /// was under way keeps its local change, to be sent next time.
    pub fn absorb_records(&mut self, b: &mut Board, sent: &Records, resp: &SyncResponse) -> bool {
        let mut more = absorb_of(&mut self.records, &mut b.questions, &sent.questions, &resp.questions);
        more |= absorb_of(&mut self.records, &mut b.approvals, &sent.approvals, &resp.approvals);
        more |= absorb_of(&mut self.records, &mut b.agents, &sent.agents, &resp.agents);
        more |= absorb_of(&mut self.records, &mut b.runs, &sent.runs, &resp.runs);
        more |= absorb_of(&mut self.records, &mut b.media, &sent.media, &resp.media);
        let mut settings: Vec<AgentSettings> = b.agent_settings.take().into_iter().collect();
        let sent_s: Vec<AgentSettings> = sent.agent_settings.iter().cloned().collect();
        let got_s: Vec<AgentSettings> = resp.agent_settings.iter().cloned().collect();
        more |= absorb_of(&mut self.records, &mut settings, &sent_s, &got_s);
        b.agent_settings = settings.pop();
        if b.runs.len() > agents::RUNS_KEEP {
            b.runs.sort_by(|x, y| y.requested_at.cmp(&x.requested_at).then(y.id.cmp(&x.id)));
            b.runs.truncate(agents::RUNS_KEEP);
        }
        more
    }

    fn set_base(&mut self, id: &str, seq: u64, item: Option<Item>) {
        self.base.insert(id.to_string(), Base { seq, item });
    }

    /// Take in the server's reply. Returns true if merging produced changes
    /// that still need to go to the server.
    pub fn absorb(&mut self, b: &mut Board, pushed: &[PushChange], resp: &SyncResponse, report: &mut Report) -> bool {
        let sent: HashMap<&str, &PushChange> = pushed.iter().map(|p| (p.id.as_str(), p)).collect();
        let mut done: HashMap<&str, u64> = HashMap::new();
        for a in &resp.accepted {
            if let Some(p) = sent.get(a.id.as_str()) {
                self.set_base(&a.id, a.seq, p.item.clone());
                self.conflicts.remove(&a.id);
                done.insert(a.id.as_str(), a.seq);
                report.sent += 1;
            }
        }
        let mut more = false;
        for ch in &resp.changes {
            if done.get(ch.id.as_str()) == Some(&ch.seq) {
                continue;
            }
            let local = b.get(&ch.id).cloned();
            if local == ch.item {
                self.set_base(&ch.id, ch.seq, ch.item.clone());
                self.conflicts.remove(&ch.id);
                continue;
            }
            if let Some(c) = self.conflicts.get_mut(&ch.id) {
                // Still waiting on the owner; keep their choice current.
                c.seq = ch.seq;
                c.server = ch.item.clone();
                self.set_base(&ch.id, ch.seq, ch.item.clone());
                continue;
            }
            let base = self.base.get(&ch.id).and_then(|x| x.item.clone());
            match merge3(base.as_ref(), local.as_ref(), ch.item.as_ref()) {
                Some(result) => {
                    if result == ch.item {
                        report.received += 1;
                    } else {
                        report.merged += 1;
                        more = true;
                    }
                    put_or_remove(b, &ch.id, result);
                    self.set_base(&ch.id, ch.seq, ch.item.clone());
                }
                None => {
                    self.conflicts.insert(ch.id.clone(), Conflict { seq: ch.seq, server: ch.item.clone() });
                    self.set_base(&ch.id, ch.seq, ch.item.clone());
                    report.conflicts += 1;
                }
            }
        }
        // Tombstones the client has caught up with need no base.
        self.base.retain(|id, x| x.item.is_some() || b.get(id).is_some());
        self.last_seq = self.last_seq.max(resp.seq);
        more
    }

    /// Settle a conflict: keep this computer's version ("mine") or take the
    /// other one ("theirs"). Either way the result syncs on the next round.
    pub fn resolve(&mut self, b: &mut Board, id: &str, keep_mine: bool) -> Result<(), String> {
        let c = self.conflicts.remove(id).ok_or("That conflict has already been settled.")?;
        if !keep_mine {
            put_or_remove(b, id, c.server);
        }
        Ok(())
    }
}

/// What a client sends besides cards.
#[derive(Clone, Debug, Default)]
pub struct Records {
    pub questions: Vec<Question>,
    pub approvals: Vec<Approval>,
    pub agents: Vec<Agent>,
    pub runs: Vec<AgentRun>,
    pub agent_settings: Option<AgentSettings>,
    pub media: Vec<MediaItem>,
}

fn pending_of<T: Rec>(records: &BTreeMap<String, Value>, list: &[T]) -> Vec<T> {
    list.iter().filter(|x| records.get(&x.key()) != Some(&serde_json::to_value(x).unwrap())).cloned().collect()
}

fn absorb_of<T: Rec>(records: &mut BTreeMap<String, Value>, local: &mut Vec<T>, sent: &[T], incoming: &[T]) -> bool {
    let mut more = false;
    for x in incoming {
        let k = x.key();
        let i = local.iter().position(|l| l.rid() == x.rid());
        let moved = i.is_some_and(|i| {
            let l = &local[i];
            sent.iter().find(|s| s.rid() == x.rid()) != Some(l) && records.get(&k) != Some(&serde_json::to_value(l).unwrap())
        });
        records.insert(k, serde_json::to_value(x).unwrap());
        match i {
            Some(_) if moved => more = true,
            Some(i) => local[i] = x.clone(),
            None => local.push(x.clone()),
        }
    }
    more
}

fn put_or_remove(b: &mut Board, id: &str, item: Option<Item>) {
    match item {
        Some(it) => b.put(it),
        None => {
            b.remove(id);
        }
    }
}

/// One full sync against any transport. Repeats while merges leave changes
/// to send (at most three round trips).
pub fn sync_with(store: &Store, server: &str, send: &mut dyn FnMut(&SyncRequest) -> Result<SyncResponse, String>) -> Result<Report, String> {
    let mut report = Report::default();
    for _ in 0..3 {
        let (since, push, recs) = {
            let st = ClientState::load(store, server);
            let board = store.load()?;
            (st.last_seq, st.pending_push(&board), st.pending_records(&board))
        };
        let resp = send(&SyncRequest {
            since,
            push: push.clone(),
            questions: recs.questions.clone(),
            approvals: recs.approvals.clone(),
            agents: recs.agents.clone(),
            runs: recs.runs.clone(),
            agent_settings: recs.agent_settings.clone(),
            media: recs.media.clone(),
        })?;
        let more = store.modify_if_changed(|b| {
            let mut st = ClientState::load(store, server);
            let more_records = st.absorb_records(b, &recs, &resp);
            let more = st.absorb(b, &push, &resp, &mut report) || more_records;
            st.last_sync = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
            st.last_error.clear();
            st.save(store)?;
            Ok(more)
        })?;
        if !more {
            break;
        }
    }
    if let Ok(b) = store.load() {
        agents::write_mirrors(&store.dir, &b);
    }
    Ok(report)
}

pub fn record_error(store: &Store, server: &str, err: &str) {
    let _ = store.with_lock(|| {
        let mut st = ClientState::load(store, server);
        st.last_error = err.to_string();
        st.save(store)
    });
}

/// Settle a conflict under the board lock.
pub fn resolve_conflict(store: &Store, server: &str, id: &str, keep_mine: bool) -> Result<(), String> {
    store.modify_if_changed(|b| {
        let mut st = ClientState::load(store, server);
        st.resolve(b, id, keep_mine)?;
        st.save(store)
    })
}

#[cfg(feature = "client")]
pub mod http {
    //! The sync client over HTTPS.

    use super::*;

    fn agent() -> ureq::Agent {
        ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(40)).build()
    }

    pub fn base_url(server: &str) -> String {
        let s = server.trim().trim_end_matches('/');
        if s.starts_with("http://") || s.starts_with("https://") {
            s.to_string()
        } else {
            format!("https://{s}")
        }
    }

    fn explain(e: ureq::Error) -> String {
        match e {
            ureq::Error::Status(401, _) | ureq::Error::Status(403, _) => "The server didn't accept the access key.".into(),
            ureq::Error::Status(code, r) => {
                let body = r.into_string().unwrap_or_default();
                let msg = serde_json::from_str::<Value>(&body).ok().and_then(|v| v.get("error").and_then(Value::as_str).map(String::from));
                msg.unwrap_or_else(|| format!("The server answered with an error ({code})."))
            }
            ureq::Error::Transport(_) => "Couldn't reach the server. This computer may be offline; changes will sync when it's back.".into(),
        }
    }

    pub fn post(server: &str, key: &str, path: &str, body: &Value) -> Result<Value, String> {
        let url = format!("{}{path}", base_url(server));
        let r = agent().post(&url).set("Authorization", &format!("Bearer {}", key.trim())).send_json(body).map_err(explain)?;
        r.into_json::<Value>().map_err(|e| format!("The server's reply couldn't be read: {e}"))
    }

    pub fn sync(store: &Store, server: &str, key: &str) -> Result<Report, String> {
        let url = format!("{}/api/sync", base_url(server));
        let a = agent();
        let auth = format!("Bearer {}", key.trim());
        let res = sync_with(store, server, &mut |req| {
            let r = a.post(&url).set("Authorization", &auth).send_json(req).map_err(explain)?;
            r.into_json::<SyncResponse>().map_err(|e| format!("The server's reply couldn't be read: {e}"))
        });
        if let Err(e) = &res {
            record_error(store, server, e);
        }
        res
    }
}
