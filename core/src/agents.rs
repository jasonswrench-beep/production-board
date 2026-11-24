//! The board's helper agents: their settings, what they remember between
//! runs, and the log of each run.
//!
//! The owner sets agents up on the desktop. The agent runner, a separate
//! program next to the board server, reads them, runs each one on its
//! schedule or when asked, and records every run here. Nothing in this
//! module runs an agent or spends money; it keeps the records and their
//! sync rules, and works out how much this month's runs have cost.
//!
//! Sync rules:
//! - An agent's settings: the most recent edit wins. Its memory notes merge
//!   like a card's log, keeping additions from both sides; a note the owner
//!   removed stays removed.
//! - A run: the server's copy is the record. A client can only ask for a run
//!   (a new run marked queued); only the runner fills in what happened.
//! - The spending settings: the most recent edit wins.

use crate::store::Board;
use chrono::{Datelike, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const RUNS_KEEP: usize = 200;
/// How far back the runner looks for scheduled runs that never happened.
pub const MISSED_LOOKBACK_DAYS: i64 = 7;
/// The cap for all agents together when the owner hasn't set one.
pub const DEFAULT_MONTHLY_CAP: f64 = 50.0;
pub const MAX_PER_RUN_CAP: f64 = 10.0;
pub const MAX_TURNS: u32 = 50;
const MAX_NAME: usize = 60;
const MAX_INSTRUCTIONS: usize = 20_000;
const MAX_NOTE: usize = 1_000;
const MAX_NOTES: usize = 100;
const MAX_OUTCOME: usize = 4_000;

/// Models an agent can use: (id, what it's for).
pub const MODELS: &[(&str, &str)] = &[
    ("claude-opus-5-5", "Most capable"),
    ("claude-sonnet-5-5", "Balanced"),
    ("claude-haiku-5-5", "Fastest and cheapest"),
];
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

/// Board tools an agent may be given. Anything outside the board isn't here.
pub const AGENT_TOOLS: &[&str] = &[
    "board_summary", "list_items", "get_item", "list_tracks", "get_answers", "list_media",
    "log_line", "log_activity", "update_item", "move_item", "add_item", "ask_owner", "request_approval",
];

pub const DAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Schedule {
    /// Days of the week it runs ("sun" to "sat"); empty means no schedule.
    pub days: Vec<String>,
    /// "HH:MM", Eastern time.
    pub time: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct MemoryNote {
    pub id: String,
    pub at: String,
    pub text: String,
    /// "agent" or "owner".
    pub by: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Agent {
    pub id: String,
    pub name: String,
    /// Tracks it can see; empty means every track.
    pub tracks: Vec<String>,
    /// Cards it may change; empty means any card on its tracks.
    pub write_cards: Vec<String>,
    /// Tracks it may change or add cards on; empty means every track it sees.
    pub write_tracks: Vec<String>,
    /// Accounts it may ask approval to act on (e.g. a pen name's pages);
    /// empty means any.
    pub accounts: Vec<String>,
    /// For each of its accounts, the scheduler account an approved post goes
    /// to. Set by the owner; an agent never chooses this.
    pub post_to: std::collections::BTreeMap<String, String>,
    /// Image library tags it may use (e.g. its pen name); empty means none.
    pub media_tags: Vec<String>,
    /// Board tools it may use (see AGENT_TOOLS).
    pub tools: Vec<String>,
    pub instructions: String,
    pub schedule: Schedule,
    pub model: String,
    pub per_run_cap: f64,
    pub monthly_cap: f64,
    pub max_turns: u32,
    pub enabled: bool,
    pub memory: Vec<MemoryNote>,
    /// Ids of memory notes the owner removed, so they stay removed.
    pub forgotten: Vec<String>,
    /// The id of the board key the server made for it (set by the server).
    pub key_id: String,
    pub created_at: String,
    pub updated_at: String,
    /// Removed agents stay as a marker so the removal syncs.
    pub deleted: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentRun {
    pub id: String,
    pub agent_id: String,
    pub agent_name: String,
    /// "schedule" or "manual".
    pub trigger: String,
    /// For a scheduled run, the slot it filled ("2026-11-16 07:00").
    pub slot: String,
    pub requested_at: String,
    /// Where it was asked for: "desktop", "web" or "runner".
    pub requested_where: String,
    pub started_at: String,
    pub ended_at: String,
    /// Where it ran: "cloud" (or, later, "desktop").
    #[serde(rename = "where")]
    pub place: String,
    /// "queued", "running", "done", "failed", "skipped" or "missed" (its
    /// scheduled time passed while the runner was offline).
    pub status: String,
    /// The agent's closing message, or why it failed or was skipped.
    pub outcome: String,
    pub tools_used: Vec<String>,
    pub approvals_created: Vec<String>,
    /// The runner's estimate, in US dollars.
    pub est_cost: f64,
    pub turns: u32,
    pub model: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentSettings {
    /// Most all agents together may spend in a calendar month, in US dollars.
    pub monthly_cap: f64,
    pub updated_at: String,
}

/// Edits are stamped to the millisecond, so two quick edits keep their order.
pub fn now_stamp() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

/// Whether stamp `a` is later than `b`, comparing the moments they name.
fn later(a: &str, b: &str) -> bool {
    match (chrono::DateTime::parse_from_rfc3339(a), chrono::DateTime::parse_from_rfc3339(b)) {
        (Ok(x), Ok(y)) => x > y,
        (Ok(_), Err(_)) => true,
        _ => false,
    }
}

fn clip(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n { t.to_string() } else { t.chars().take(n).collect() }
}

fn money(v: f64, max: f64) -> f64 {
    if v.is_finite() { (v.clamp(0.0, max) * 100.0).round() / 100.0 } else { 0.0 }
}

fn new_id(prefix: &str) -> String {
    crate::inbox::new_id(prefix, prefix)
}

fn valid_time(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 5 && b[2] == b':' && t[..2].parse::<u32>().is_ok_and(|h| h < 24) && t[3..].parse::<u32>().is_ok_and(|m| m < 60)
}

impl Agent {
    /// Keep every field within its limits.
    pub fn clean(mut self) -> Agent {
        self.name = clip(&self.name, MAX_NAME);
        let mut tracks: Vec<String> = Vec::new();
        for t in &self.tracks {
            if let Some(d) = crate::model::find_track(t) {
                if !tracks.iter().any(|x| x == d.key) {
                    tracks.push(d.key.to_string());
                }
            }
        }
        if tracks.len() == crate::model::TRACKS.len() {
            tracks.clear();
        }
        self.tracks = tracks;
        self.write_cards = self.write_cards.iter().map(|c| clip(c, 200)).filter(|c| !c.is_empty()).take(50).collect();
        self.write_cards.dedup();
        let mut wt: Vec<String> = Vec::new();
        for t in &self.write_tracks {
            if let Some(d) = crate::model::find_track(t) {
                if !wt.iter().any(|x| x == d.key) {
                    wt.push(d.key.to_string());
                }
            }
        }
        self.write_tracks = wt;
        self.accounts = self.accounts.iter().map(|a| clip(a, 120)).filter(|a| !a.is_empty()).take(20).collect();
        self.accounts.dedup();
        let accts = self.accounts.clone();
        self.post_to.retain(|k, v| accts.iter().any(|a| a == k) && !v.trim().is_empty() && v.len() <= 200);
        self.media_tags = crate::media::clean_tags(&self.media_tags);
        let mut tools: Vec<String> = Vec::new();
        for t in AGENT_TOOLS {
            if self.tools.iter().any(|x| x == t) {
                tools.push(t.to_string());
            }
        }
        self.tools = tools;
        self.instructions = clip(&self.instructions, MAX_INSTRUCTIONS);
        self.schedule.days = DAYS.iter().filter(|d| self.schedule.days.iter().any(|x| x.eq_ignore_ascii_case(d))).map(|d| d.to_string()).collect();
        if !valid_time(&self.schedule.time) {
            self.schedule.time = if self.schedule.days.is_empty() { String::new() } else { "08:00".into() };
        }
        if !MODELS.iter().any(|(m, _)| *m == self.model) {
            self.model = DEFAULT_MODEL.into();
        }
        self.per_run_cap = money(self.per_run_cap, MAX_PER_RUN_CAP);
        if self.per_run_cap <= 0.0 {
            self.per_run_cap = 0.5;
        }
        self.monthly_cap = money(self.monthly_cap, 1000.0);
        self.max_turns = self.max_turns.clamp(1, MAX_TURNS);
        let gone: Vec<&String> = self.forgotten.iter().collect();
        let mut seen = std::collections::HashSet::new();
        self.memory = self
            .memory
            .iter()
            .filter(|n| !n.id.is_empty() && !gone.contains(&&n.id) && seen.insert(n.id.clone()))
            .map(|n| MemoryNote { id: n.id.clone(), at: n.at.clone(), text: clip(&n.text, MAX_NOTE), by: if n.by == "owner" { "owner".into() } else { "agent".into() } })
            .filter(|n| !n.text.is_empty())
            .collect();
        self.memory.sort_by(|a, b| a.at.cmp(&b.at).then(a.id.cmp(&b.id)));
        if self.memory.len() > MAX_NOTES {
            let extra = self.memory.len() - MAX_NOTES;
            self.memory.drain(..extra);
        }
        self.forgotten.sort();
        self.forgotten.dedup();
        if self.deleted {
            self.enabled = false;
        }
        self
    }

    pub fn is_live(&self) -> bool {
        !self.deleted
    }
}

impl AgentRun {
    fn clean(mut self) -> AgentRun {
        self.outcome = clip(&self.outcome, MAX_OUTCOME);
        self.agent_name = clip(&self.agent_name, MAX_NAME);
        self.tools_used.truncate(100);
        self.approvals_created.truncate(50);
        self.est_cost = money(self.est_cost, 1000.0);
        if !["queued", "running", "done", "failed", "skipped", "missed"].contains(&self.status.as_str()) {
            self.status = "failed".into();
        }
        self
    }
}

// ---------- sync rules ----------

/// The server's copy after a client's copy arrives.
pub fn settle_agent(server: &Agent, incoming: &Agent) -> Agent {
    let mut out = if later(&incoming.updated_at, &server.updated_at) {
        Agent { memory: server.memory.clone(), forgotten: server.forgotten.clone(), key_id: server.key_id.clone(), created_at: server.created_at.clone(), ..incoming.clone() }
    } else {
        server.clone()
    };
    for n in &incoming.memory {
        if !out.memory.iter().any(|m| m.id == n.id) {
            out.memory.push(n.clone());
        }
    }
    for f in &incoming.forgotten {
        if !out.forgotten.contains(f) {
            out.forgotten.push(f.clone());
        }
    }
    out.clean()
}

/// The spending settings: the most recent edit wins.
pub fn settle_settings(server: &AgentSettings, incoming: &AgentSettings) -> AgentSettings {
    let mut out = if later(&incoming.updated_at, &server.updated_at) { incoming.clone() } else { server.clone() };
    out.monthly_cap = money(out.monthly_cap, 1000.0);
    out
}

/// Bring in what a client pushed. A client can add or edit agents and ask
/// for runs, nothing more.
pub fn absorb_pushed(b: &mut Board, agents: &[Agent], runs: &[AgentRun], settings: Option<&AgentSettings>) {
    for a in agents {
        if a.id.is_empty() {
            continue;
        }
        match b.agents.iter().position(|x| x.id == a.id) {
            Some(i) => b.agents[i] = settle_agent(&b.agents[i], a),
            None => b.agents.push(Agent { key_id: String::new(), ..a.clone() }.clean()),
        }
    }
    for r in runs {
        let known = b.runs.iter().any(|x| x.id == r.id);
        let agent_ok = b.agents.iter().any(|a| a.id == r.agent_id && a.is_live());
        if !known && agent_ok && !r.id.is_empty() && r.status == "queued" && r.trigger == "manual" {
            let asked = AgentRun {
                id: r.id.clone(),
                agent_id: r.agent_id.clone(),
                agent_name: r.agent_name.clone(),
                trigger: "manual".into(),
                requested_at: r.requested_at.clone(),
                requested_where: if r.requested_where == "web" { "web".into() } else { "desktop".into() },
                place: "cloud".into(),
                status: "queued".into(),
                ..Default::default()
            };
            add_run(b, asked);
        }
    }
    if let Some(s) = settings {
        let cur = b.agent_settings.clone().unwrap_or_default();
        b.agent_settings = Some(settle_settings(&cur, s));
    }
}

fn add_run(b: &mut Board, r: AgentRun) {
    b.runs.push(r.clean());
    if b.runs.len() > RUNS_KEEP {
        // Drop the oldest finished runs first.
        b.runs.sort_by(|a, b| a.requested_at.cmp(&b.requested_at).then(a.id.cmp(&b.id)));
        while b.runs.len() > RUNS_KEEP {
            match b.runs.iter().position(|x| x.status != "queued" && x.status != "running") {
                Some(i) => {
                    b.runs.remove(i);
                }
                None => break,
            }
        }
    }
}

// ---------- the owner's edits ----------

fn find_mut<'a>(b: &'a mut Board, id: &str) -> Result<&'a mut Agent, String> {
    b.agents.iter_mut().find(|a| a.id == id && a.is_live()).ok_or_else(|| "That agent is no longer on the board.".to_string())
}

/// Save an agent from the Agents screen. Its memory and board key are kept.
pub fn save(b: &mut Board, v: &Value) -> Result<String, String> {
    let mut incoming: Agent = serde_json::from_value(v.clone()).map_err(|e| format!("The agent couldn't be read: {e}"))?;
    incoming.name = clip(&incoming.name, MAX_NAME);
    if incoming.name.is_empty() {
        return Err("Give the agent a name.".into());
    }
    let now = now_stamp();
    match b.agents.iter().position(|a| a.id == incoming.id && a.is_live() && !incoming.id.is_empty()) {
        Some(i) => {
            let old = &b.agents[i];
            let next = Agent { memory: old.memory.clone(), forgotten: old.forgotten.clone(), key_id: old.key_id.clone(), created_at: old.created_at.clone(), updated_at: now, deleted: false, ..incoming };
            b.agents[i] = next.clean();
            Ok(b.agents[i].id.clone())
        }
        None => {
            let id = new_id("agent");
            let a = Agent { id: id.clone(), memory: vec![], forgotten: vec![], key_id: String::new(), created_at: now.clone(), updated_at: now, deleted: false, ..incoming };
            b.agents.push(a.clean());
            Ok(id)
        }
    }
}

pub fn remove(b: &mut Board, id: &str) -> Result<(), String> {
    let a = find_mut(b, id)?;
    *a = Agent { id: a.id.clone(), name: a.name.clone(), created_at: a.created_at.clone(), updated_at: now_stamp(), deleted: true, ..Default::default() }.clean();
    Ok(())
}

pub fn add_note(b: &mut Board, id: &str, text: &str, by: &str) -> Result<(), String> {
    let text = clip(text, MAX_NOTE);
    if text.is_empty() {
        return Err("Write the note first.".into());
    }
    let a = find_mut(b, id)?;
    a.memory.push(MemoryNote { id: new_id("note"), at: now_stamp(), text, by: by.to_string() });
    let cleaned = a.clone().clean();
    *a = cleaned;
    Ok(())
}

pub fn forget_note(b: &mut Board, id: &str, note: &str) -> Result<(), String> {
    let a = find_mut(b, id)?;
    if !a.forgotten.iter().any(|x| x == note) {
        a.forgotten.push(note.to_string());
    }
    let cleaned = a.clone().clean();
    *a = cleaned;
    Ok(())
}

pub fn set_monthly_cap(b: &mut Board, cap: f64) -> Result<(), String> {
    if !cap.is_finite() || cap < 0.0 {
        return Err("The monthly cap has to be zero or more.".into());
    }
    b.agent_settings = Some(AgentSettings { monthly_cap: money(cap, 1000.0), updated_at: now_stamp() });
    Ok(())
}

/// Ask for a run now. Returns the run's id.
pub fn ask_run(b: &mut Board, id: &str, place: &str) -> Result<String, String> {
    let a = find_mut(b, id)?.clone();
    if b.runs.iter().any(|r| r.agent_id == a.id && (r.status == "queued" || r.status == "running")) {
        return Err(format!("{} already has a run waiting or under way.", a.name));
    }
    let rid = new_id("run");
    let r = AgentRun {
        id: rid.clone(),
        agent_id: a.id.clone(),
        agent_name: a.name.clone(),
        trigger: "manual".into(),
        requested_at: now_stamp(),
        requested_where: if place == "web" { "web".into() } else { "desktop".into() },
        place: "cloud".into(),
        status: "queued".into(),
        ..Default::default()
    };
    add_run(b, r);
    Ok(rid)
}

/// Take back a run that hasn't started.
pub fn withdraw_run(b: &mut Board, rid: &str) {
    b.runs.retain(|r| r.id != rid || r.status != "queued");
}

pub const HELPERS_CARD: &str = "board-helpers";

/// Set up the first agent: a weekly summary of the board, written to the log
/// of a "Board helpers" card. It can read every track and write only there.
pub fn add_summary_helper(b: &mut Board) -> Result<String, String> {
    if let Some(a) = b.agents.iter().find(|a| a.is_live() && a.write_cards.iter().any(|c| c == HELPERS_CARD)) {
        return Ok(a.id.clone());
    }
    if b.get(HELPERS_CARD).is_none() {
        let mut card = crate::model::Item::from_value(HELPERS_CARD, &json!({
            "title": "Board helpers",
            "track": "software",
            "stage": "live",
            "kind": "Agents that work on this board",
            "status": "The weekly summary helper writes a short summary of the board here every Monday morning.",
            "next": "Read the first weekly summary and adjust the helper's instructions if needed.",
        }));
        card.touched = crate::today();
        b.put(card);
    }
    let v = json!({
        "name": "Weekly summary",
        "tracks": [],
        "writeCards": [HELPERS_CARD],
        "tools": ["board_summary", "list_items", "get_item", "list_tracks", "log_activity"],
        "instructions": "Once a week, read the whole board and write one short summary of it to the Board helpers card (id board-helpers) with log_activity. Only pass id and text to log_activity; leave next and status alone.\n\nThe summary, in plain sentences and under 120 words:\n- what moved or was worked on in the last 7 days,\n- what is due in the next 14 days or already late,\n- anything that has gone cold and may need a nudge.\n\nName cards by their titles. Don't change anything else on the board.",
        "schedule": {"days": ["mon"], "time": "07:00"},
        "model": DEFAULT_MODEL,
        "perRunCap": 0.5,
        "monthlyCap": 5.0,
        "maxTurns": 12,
        "enabled": true,
    });
    save(b, &v)
}

pub const COLD_CHECK_NAME: &str = "Cold card check";

/// Set up the cold card check: once a week it asks the owner, one question
/// per card on the Gone cold list, whether to keep it going, park it or drop
/// it. Its tools only read, ask, and add a line to a card's log (log_line), so
/// it can't remove, move or rewrite a card.
pub fn add_cold_check_helper(b: &mut Board) -> Result<String, String> {
    if let Some(a) = b.agents.iter().find(|a| a.is_live() && a.name == COLD_CHECK_NAME) {
        return Ok(a.id.clone());
    }
    let instructions = format!(
        "Once a week, ask the owner what to do about cards that have gone cold, and record his \"keep going\" answers. Use \"{n}\" as \"from\" whenever you ask.

1. Call get_answers with from \"{n}\" to see your earlier questions.
2. For each of them answered \"Keep going\" whose card is still on the Gone cold list: call log_line with its id and the text \"Kept going after the cold card check.\"
3. Call board_summary and take the Gone cold list, oldest first. Skip a card if you have a question on it that is still open, or one answered in the last 90 days with anything other than \"Keep going\".
4. For each remaining card, at most 5 in one run, call ask_owner with the card's id, from \"{n}\", the choices \"Keep going\", \"Park it\" and \"Drop it\", and a question like:
   \"<title> hasn't been worked on since <date> (<days> days). Keep it going, park it for 90 days, or drop it? If you drop it, remove the card yourself; this check never removes anything.\"
   Use the card's title as it is on the board, and its last worked-on date in words (\"Sep 2\").

Never remove, move or rename a card, and change nothing else. Answers other than the three choices: treat them as \"Park it\" and mention them in your final message. End with which cards you asked about and which you logged.",
        n = COLD_CHECK_NAME
    );
    let v = json!({
        "name": COLD_CHECK_NAME,
        "tracks": [],
        "writeCards": [],
        "tools": ["board_summary", "get_item", "ask_owner", "get_answers", "log_line"],
        "instructions": instructions,
        "schedule": {"days": ["mon"], "time": "07:30"},
        "model": DEFAULT_MODEL,
        "perRunCap": 0.5,
        "monthlyCap": 5.0,
        "maxTurns": 20,
        "enabled": true,
    });
    save(b, &v)
}

// ---------- what the runner sees and records ----------

/// The access an agent's board key should have.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyScope {
    pub write: bool,
    pub tracks: Vec<String>,
    pub cards: Vec<String>,
    pub tools: Vec<String>,
    pub write_tracks: Vec<String>,
    pub accounts: Vec<String>,
    pub media_tags: Vec<String>,
}

pub fn key_scope(a: &Agent) -> KeyScope {
    let write = a.tools.iter().any(|t| !crate::tools::READ_TOOLS.contains(&t.as_str()));
    KeyScope { write, tracks: a.tracks.clone(), cards: a.write_cards.clone(), tools: a.tools.clone(), write_tracks: a.write_tracks.clone(), accounts: a.accounts.clone(), media_tags: a.media_tags.clone() }
}

impl KeyScope {
    /// The board's tool scope for this access.
    pub fn scope(&self) -> crate::tools::Scope {
        let some = |v: &Vec<String>| if v.is_empty() { None } else { Some(v.clone()) };
        crate::tools::Scope { read_only: !self.write, tracks: some(&self.tracks), write_cards: some(&self.cards), tools: Some(self.tools.clone()), write_tracks: some(&self.write_tracks), accounts: some(&self.accounts), media_tags: Some(self.media_tags.clone()) }
    }
}

/// The runner records a run: a new scheduled one, or progress on any run.
/// Only the runner's fields change; the run's identity stays as it was.
pub fn runner_record(b: &mut Board, v: &Value) -> Result<(), String> {
    let r: AgentRun = serde_json::from_value(v.clone()).map_err(|e| format!("The run couldn't be read: {e}"))?;
    if r.id.is_empty() {
        return Err("The run has no id.".into());
    }
    match b.runs.iter().position(|x| x.id == r.id) {
        Some(i) => {
            let old = b.runs[i].clone();
            b.runs[i] = AgentRun { id: old.id, agent_id: old.agent_id, agent_name: old.agent_name, trigger: old.trigger, slot: old.slot, requested_at: old.requested_at, requested_where: old.requested_where, ..r }.clean();
        }
        None => {
            if !b.agents.iter().any(|a| a.id == r.agent_id) {
                return Err("That agent isn't on the board.".into());
            }
            add_run(b, AgentRun { requested_where: "runner".into(), ..r });
        }
    }
    Ok(())
}

/// The runner adds notes an agent asked to remember.
pub fn runner_notes(b: &mut Board, id: &str, notes: &[String]) -> Result<(), String> {
    for n in notes.iter().take(5) {
        add_note(b, id, n, "agent")?;
    }
    Ok(())
}

/// Everything the runner needs: live agents, waiting runs, and the runs that
/// count toward this month's spending.
pub fn runner_view(b: &Board) -> Value {
    let now = eastern_now();
    let month = now.format("%Y-%m").to_string();
    // A week and a day back, so the runner can tell which scheduled runs
    // were missed, even across the start of a month.
    let since = now - chrono::Duration::days(MISSED_LOOKBACK_DAYS + 1);
    let lately = |s: &str| chrono::DateTime::parse_from_rfc3339(s).is_ok_and(|t| t >= since);
    let recent: Vec<&AgentRun> = b.runs.iter().filter(|r| r.status == "queued" || r.status == "running" || r.started_at.starts_with(&month) || r.requested_at.starts_with(&month) || lately(&r.requested_at)).collect();
    json!({
        "agents": b.agents.iter().filter(|a| a.is_live()).collect::<Vec<_>>(),
        "runs": recent,
        "monthlyCap": monthly_cap(b),
        "month": month,
        "missedLookbackDays": MISSED_LOOKBACK_DAYS,
    })
}

pub fn monthly_cap(b: &Board) -> f64 {
    match &b.agent_settings {
        Some(s) if !s.updated_at.is_empty() => s.monthly_cap,
        _ => DEFAULT_MONTHLY_CAP,
    }
}

/// This month's estimated spending: (all agents, by agent id).
pub fn month_spend(b: &Board, month: &str) -> (f64, std::collections::BTreeMap<String, f64>) {
    let mut total = 0.0;
    let mut by = std::collections::BTreeMap::new();
    for r in b.runs.iter().filter(|r| r.started_at.starts_with(month)) {
        total += r.est_cost;
        *by.entry(r.agent_id.clone()).or_insert(0.0) += r.est_cost;
    }
    (money(total, 1e9), by.into_iter().map(|(k, v)| (k, money(v, 1e9))).collect())
}

/// The agents part of the board's payload, for the Agents screen.
pub fn payload(b: &Board) -> Value {
    let month = eastern_now().format("%Y-%m").to_string();
    let (total, by) = month_spend(b, &month);
    let mut runs: Vec<&AgentRun> = b.runs.iter().collect();
    runs.sort_by(|a, b| b.requested_at.cmp(&a.requested_at).then(b.id.cmp(&a.id)));
    runs.truncate(60);
    json!({
        "agents": b.agents.iter().filter(|a| a.is_live()).map(|a| {
            let mut v = serde_json::to_value(a).unwrap();
            v["spentThisMonth"] = json!(by.get(&a.id).copied().unwrap_or(0.0));
            v
        }).collect::<Vec<_>>(),
        "runs": runs,
        "monthlyCap": monthly_cap(b),
        "spentThisMonth": total,
        "month": month,
        "models": MODELS.iter().map(|(id, what)| json!({"id": id, "label": what})).collect::<Vec<_>>(),
        "tools": AGENT_TOOLS,
    })
}

/// Plain-text copies of each agent's memory, for reading outside the board:
/// <data folder>/agents/<agent id>/memory.md.
pub fn write_mirrors(dir: &std::path::Path, b: &Board) {
    for a in b.agents.iter().filter(|a| a.is_live()) {
        let d = dir.join("agents").join(crate::model::slug(&a.id));
        let mut text = format!("# {} memory\n\nWhat this agent has noted for its later runs. Edit it in the board's Agents screen; changes here are not read back.\n\n", a.name);
        for n in &a.memory {
            text.push_str(&format!("- {} ({}, {}): {}\n", n.at.get(..10).unwrap_or(&n.at), n.by, n.id, n.text.replace('\n', " ")));
        }
        let p = d.join("memory.md");
        if std::fs::read_to_string(&p).ok().as_deref() != Some(text.as_str()) && std::fs::create_dir_all(&d).is_ok() {
            let _ = std::fs::write(&p, text);
        }
    }
}

// ---------- Eastern time ----------

/// The offset of US Eastern time at a moment: daylight time from 2:00 AM on
/// the second Sunday in March to 2:00 AM on the first Sunday in November.
pub fn eastern_offset(utc: chrono::DateTime<chrono::Utc>) -> chrono::FixedOffset {
    let y = utc.year();
    let sunday = |month: u32, nth: u32| {
        let first = chrono::NaiveDate::from_ymd_opt(y, month, 1).unwrap();
        let to_sun = (7 - first.weekday().num_days_from_sunday()) % 7;
        first + chrono::Duration::days((to_sun + 7 * (nth - 1)) as i64)
    };
    let start = chrono::Utc.from_utc_datetime(&sunday(3, 2).and_hms_opt(7, 0, 0).unwrap());
    let end = chrono::Utc.from_utc_datetime(&sunday(11, 1).and_hms_opt(6, 0, 0).unwrap());
    let hours = if utc >= start && utc < end { -4 } else { -5 };
    chrono::FixedOffset::east_opt(hours * 3600).unwrap()
}

pub fn eastern_now() -> chrono::DateTime<chrono::FixedOffset> {
    let now = chrono::Utc::now();
    now.with_timezone(&eastern_offset(now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eastern_daylight_time() {
        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&chrono::Utc);
        assert_eq!(eastern_offset(at("2026-07-01T12:00:00Z")).local_minus_utc(), -4 * 3600);
        assert_eq!(eastern_offset(at("2026-12-01T12:00:00Z")).local_minus_utc(), -5 * 3600);
        // 2026: daylight time starts March 8 and ends November 1.
        assert_eq!(eastern_offset(at("2026-03-08T06:59:00Z")).local_minus_utc(), -5 * 3600);
        assert_eq!(eastern_offset(at("2026-03-08T07:00:00Z")).local_minus_utc(), -4 * 3600);
        assert_eq!(eastern_offset(at("2026-11-01T05:59:00Z")).local_minus_utc(), -4 * 3600);
        assert_eq!(eastern_offset(at("2026-11-01T06:00:00Z")).local_minus_utc(), -5 * 3600);
    }

    #[test]
    fn clean_keeps_limits() {
        let a = Agent { name: "x".into(), tools: vec!["move_item".into(), "send_email".into(), "get_item".into()], per_run_cap: 99.0, max_turns: 0, model: "other".into(), schedule: Schedule { days: vec!["MON".into(), "xyz".into()], time: "25:00".into() }, ..Default::default() }.clean();
        assert_eq!(a.tools, vec!["get_item", "move_item"]);
        assert_eq!(a.per_run_cap, MAX_PER_RUN_CAP);
        assert_eq!(a.max_turns, 1);
        assert_eq!(a.model, DEFAULT_MODEL);
        assert_eq!(a.schedule, Schedule { days: vec!["mon".into()], time: "08:00".into() });
    }
}
