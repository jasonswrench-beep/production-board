//! Things waiting on the owner: questions from work sessions and agents, and
//! proposed actions that need his yes before they happen.
//!
//! Both live in the board file beside the cards and sync through the server.
//! Unlike cards they are never merged field by field. What the asker wrote
//! never changes, and the owner's decision is settled by the server: the first
//! answer or decision to reach it counts, and every copy then shows that one.
//!
//! An approval only records the decision. Nothing in this module, or anywhere
//! in the board, carries out the proposed action.

use crate::store::Board;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A question still open this long is shown as stale: the session that asked
/// may have ended. It can still be answered.
pub const STALE_HOURS: i64 = 48;
/// An approval left this long without a decision expires, unless extended.
pub const APPROVAL_DAYS: i64 = 7;

const MAX_TEXT: usize = 20_000;
const MAX_SHORT: usize = 200;
const MAX_CHOICES: usize = 8;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Question {
    pub id: String,
    /// The card it belongs to, or empty for a general question.
    pub card_id: String,
    /// Who is asking: a work session or agent, by name.
    pub from: String,
    /// The question in full, exactly as asked.
    pub text: String,
    pub choices: Vec<String>,
    pub asked_at: String,
    /// "open" or "answered".
    pub status: String,
    pub answer: String,
    pub answered_at: String,
    /// "desktop" or "web".
    pub answered_where: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Action {
    /// What would be done, e.g. "schedule a post".
    pub tool: String,
    /// Where, e.g. which account.
    pub account: String,
    /// The full text exactly as it would go out.
    pub text: String,
    /// When it would happen, in words or as a date and time.
    pub when: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Approval {
    pub id: String,
    pub card_id: String,
    pub from: String,
    pub action: Action,
    /// The owner's edit of the text. When set, this is what would run.
    pub edited_text: String,
    /// "open", "approved" or "declined".
    pub status: String,
    /// The owner's note when declining, for the asker to learn from.
    pub note: String,
    pub created_at: String,
    pub expires_at: String,
    pub decided_at: String,
    pub decided_where: String,
}

pub fn now_stamp() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn parse(s: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(s).ok()
}

fn hours_since(s: &str) -> Option<i64> {
    parse(s).map(|t| (chrono::Local::now().fixed_offset() - t).num_hours())
}

pub(crate) fn new_id(prefix: &str, text: &str) -> String {
    use std::hash::{Hash, Hasher};
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (nanos, text, std::process::id()).hash(&mut h);
    format!("{prefix}-{:x}{:04x}", nanos / 1_000_000, h.finish() & 0xffff)
}

fn clip(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        t.to_string()
    } else {
        t.chars().take(n).collect()
    }
}

fn clean_where(w: &str) -> String {
    if w == "web" { "web".into() } else { "desktop".into() }
}

impl Question {
    pub fn is_open(&self) -> bool {
        self.status == "open"
    }
    pub fn is_stale(&self) -> bool {
        self.is_open() && hours_since(&self.asked_at).is_some_and(|h| h >= STALE_HOURS)
    }
    fn clean(mut self) -> Question {
        self.text = clip(&self.text, MAX_TEXT);
        self.from = clip(&self.from, MAX_SHORT);
        self.choices = self.choices.iter().map(|c| clip(c, MAX_SHORT)).filter(|c| !c.is_empty()).take(MAX_CHOICES).collect();
        self.answer = clip(&self.answer, MAX_TEXT);
        if self.status != "answered" {
            self.status = "open".into();
        }
        self
    }
}

impl Approval {
    pub fn is_expired(&self) -> bool {
        self.status == "open" && parse(&self.expires_at).is_some_and(|t| chrono::Local::now().fixed_offset() > t)
    }
    pub fn is_open(&self) -> bool {
        self.status == "open" && !self.is_expired()
    }
    /// The text that would go out: the owner's edit if there is one.
    pub fn final_text(&self) -> &str {
        if self.edited_text.trim().is_empty() { &self.action.text } else { &self.edited_text }
    }
    fn clean(mut self) -> Approval {
        self.from = clip(&self.from, MAX_SHORT);
        self.action.tool = clip(&self.action.tool, MAX_SHORT);
        self.action.account = clip(&self.action.account, MAX_SHORT);
        self.action.when = clip(&self.action.when, MAX_SHORT);
        self.action.text = clip(&self.action.text, MAX_TEXT);
        self.edited_text = clip(&self.edited_text, MAX_TEXT);
        self.note = clip(&self.note, MAX_TEXT);
        if !matches!(self.status.as_str(), "approved" | "declined") {
            self.status = "open".into();
        }
        self
    }
}

// ---------- asking (work sessions and agents) ----------

pub fn ask(b: &mut Board, card_id: &str, from: &str, text: &str, choices: Vec<String>) -> Result<Question, String> {
    if text.trim().is_empty() {
        return Err("The question is empty.".into());
    }
    if from.trim().is_empty() {
        return Err("Say who is asking (the session or agent name) in \"from\".".into());
    }
    // Asking the same thing twice while it is still open returns the first one.
    if let Some(q) = b.questions.iter().find(|q| q.is_open() && q.card_id == card_id && q.text.trim() == text.trim()) {
        return Ok(q.clone());
    }
    let q = Question { id: new_id("q", text), card_id: card_id.into(), from: from.into(), text: text.into(), choices, asked_at: now_stamp(), status: "open".into(), ..Default::default() }.clean();
    b.questions.push(q.clone());
    Ok(q)
}

pub fn request(b: &mut Board, card_id: &str, from: &str, action: Action) -> Result<Approval, String> {
    if card_id.is_empty() {
        return Err("An approval belongs on a card: give the card's id.".into());
    }
    if action.text.trim().is_empty() || action.tool.trim().is_empty() {
        return Err("Describe the action (\"tool\") and give its full text (\"text\").".into());
    }
    if from.trim().is_empty() {
        return Err("Say who is asking (the session or agent name) in \"from\".".into());
    }
    if let Some(a) = b.approvals.iter().find(|a| a.is_open() && a.card_id == card_id && a.action == action) {
        return Ok(a.clone());
    }
    let now = chrono::Local::now();
    let a = Approval {
        id: new_id("a", &action.text),
        card_id: card_id.into(),
        from: from.into(),
        action,
        status: "open".into(),
        created_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        expires_at: (now + chrono::Duration::days(APPROVAL_DAYS)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        ..Default::default()
    }
    .clean();
    b.approvals.push(a.clone());
    Ok(a)
}

// ---------- the owner's side ----------

pub fn answer(b: &mut Board, id: &str, text: &str, place: &str) -> Result<(), String> {
    let q = b.questions.iter_mut().find(|q| q.id == id).ok_or("That question is no longer on the board.")?;
    if !q.is_open() {
        return Err(format!("This question was already answered ({}).", if q.answered_where == "web" { "on the web board" } else { "on the desktop" }));
    }
    if text.trim().is_empty() {
        return Err("Write an answer, or choose one of the options.".into());
    }
    q.answer = clip(text, MAX_TEXT);
    q.status = "answered".into();
    q.answered_at = now_stamp();
    q.answered_where = clean_where(place);
    Ok(())
}

/// "approve", "decline" (with an optional note), "edit" (new text, still
/// waiting) or "extend" (seven more days).
pub fn decide(b: &mut Board, id: &str, decision: &str, text: &str, place: &str) -> Result<(), String> {
    let a = b.approvals.iter_mut().find(|a| a.id == id).ok_or("That approval is no longer on the board.")?;
    if a.status != "open" {
        return Err(format!("This was already {} ({}).", a.status, if a.decided_where == "web" { "on the web board" } else { "on the desktop" }));
    }
    match decision {
        "extend" => {
            let now = chrono::Local::now();
            a.expires_at = (now + chrono::Duration::days(APPROVAL_DAYS)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
            return Ok(());
        }
        _ if a.is_expired() => return Err("This approval has expired. Extend it first if you still want it.".into()),
        "edit" => {
            if text.trim().is_empty() {
                return Err("The edited text is empty.".into());
            }
            a.edited_text = if text.trim() == a.action.text.trim() { String::new() } else { clip(text, MAX_TEXT) };
            return Ok(());
        }
        "approve" => a.status = "approved".into(),
        "decline" => {
            a.status = "declined".into();
            a.note = clip(text, MAX_TEXT);
        }
        other => return Err(format!("Unknown decision \"{other}\".")),
    }
    a.decided_at = now_stamp();
    a.decided_where = clean_where(place);
    // The card shows the decision too. Approving only records it: nothing
    // outside the board happens here.
    let (card, note) = (a.card_id.clone(), mark_text(a));
    let status = if a.status == "approved" { "Approved; waiting to be carried out." } else { "Declined." };
    if let Some(c) = b.get_mut(&card) {
        c.push_log(&crate::today(), &note);
        c.status = status.to_string();
        c.touched = crate::today();
    }
    Ok(())
}

fn mark_text(a: &Approval) -> String {
    let what = [a.action.tool.as_str(), a.action.account.as_str()].iter().filter(|s| !s.trim().is_empty()).cloned().collect::<Vec<_>>().join(", ");
    let place = if a.decided_where == "web" { "on the web" } else { "on the desktop" };
    let verb = if a.status == "approved" { if a.edited_text.is_empty() { "Approved" } else { "Approved with edits" } } else { "Declined" };
    let mut t = format!("{verb} {place}: {}", if what.is_empty() { "the proposed action".to_string() } else { what });
    if a.status == "declined" && !a.note.trim().is_empty() {
        t.push_str(&format!(". Note: {}", clip(&a.note, 300)));
    }
    t
}

// ---------- sync rules ----------

/// The server's copy after an incoming copy arrives. What was asked never
/// changes; a decision counts only if the server's copy is still open.
pub fn settle_question(server: &Question, incoming: &Question) -> Question {
    let mut out = server.clone();
    if server.is_open() && incoming.status == "answered" {
        out.status = "answered".into();
        out.answer = incoming.answer.clone();
        out.answered_at = incoming.answered_at.clone();
        out.answered_where = clean_where(&incoming.answered_where);
    }
    out.clean()
}

pub fn settle_approval(server: &Approval, incoming: &Approval) -> Approval {
    let mut out = server.clone();
    if server.status == "open" {
        match incoming.status.as_str() {
            "approved" | "declined" => {
                out.status = incoming.status.clone();
                out.edited_text = incoming.edited_text.clone();
                out.note = incoming.note.clone();
                out.decided_at = incoming.decided_at.clone();
                out.decided_where = clean_where(&incoming.decided_where);
            }
            _ => {
                // Still waiting: take an edit or an extension.
                out.edited_text = incoming.edited_text.clone();
                if incoming.expires_at > out.expires_at {
                    out.expires_at = incoming.expires_at.clone();
                }
            }
        }
    }
    out.clean()
}

/// Bring in records pushed by a client. Returns nothing; the server's board
/// is changed in place.
pub fn absorb_pushed(b: &mut Board, questions: &[Question], approvals: &[Approval]) {
    for q in questions {
        match b.questions.iter().position(|x| x.id == q.id) {
            Some(i) => b.questions[i] = settle_question(&b.questions[i], q),
            None if !q.id.is_empty() => b.questions.push(q.clone().clean()),
            None => {}
        }
    }
    for a in approvals {
        match b.approvals.iter().position(|x| x.id == a.id) {
            Some(i) => b.approvals[i] = settle_approval(&b.approvals[i], a),
            None if !a.id.is_empty() => b.approvals.push(a.clone().clean()),
            None => {}
        }
    }
}

pub fn parse_list<T: for<'de> Deserialize<'de>>(v: Option<&Value>) -> Vec<T> {
    v.and_then(|x| serde_json::from_value(x.clone()).ok()).unwrap_or_default()
}

/// A short form for tool replies.
pub fn question_json(q: &Question, b: &Board) -> Value {
    serde_json::json!({
        "id": q.id, "card": b.get(&q.card_id).map(|c| c.title.clone()).unwrap_or_default(), "cardId": q.card_id,
        "from": q.from, "question": q.text, "choices": q.choices, "askedAt": q.asked_at,
        "status": if q.is_stale() { "stale" } else { q.status.as_str() },
        "answer": q.answer, "answeredAt": q.answered_at, "answeredWhere": q.answered_where,
    })
}

pub fn approval_json(a: &Approval, b: &Board) -> Value {
    serde_json::json!({
        "id": a.id, "card": b.get(&a.card_id).map(|c| c.title.clone()).unwrap_or_default(), "cardId": a.card_id,
        "from": a.from, "action": a.action, "finalText": a.final_text(), "edited": !a.edited_text.is_empty(),
        "status": if a.is_expired() { "expired" } else { a.status.as_str() },
        "note": a.note, "createdAt": a.created_at, "expiresAt": a.expires_at, "decidedAt": a.decided_at, "decidedWhere": a.decided_where,
    })
}
