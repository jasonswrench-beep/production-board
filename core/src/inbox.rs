//! Things waiting on the owner: questions from work sessions and agents, and
//! proposed actions that need his yes before they happen.
//!
//! Both live in the board file beside the cards and sync through the server.
//! Unlike cards they are never merged field by field. What the asker wrote
//! never changes, and the owner's decision is settled by the server: the first
//! answer or decision to reach it counts, and every copy then shows that one.
//!
//! An approval records the decision. Nothing in the board itself carries out
//! the proposed action. The agent runner is the one program that may, and
//! only for a post to schedule: it reads approved ones here, sends each once
//! with the approved text and images at the approved time, and reports back
//! (see "carrying out" below). Only the runner can mark one sent or failed.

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
    /// For a notice about an agent (a missed run): the agent to run when the
    /// owner answers RUN_NOW. Set only by the board, never by an asker.
    pub run_agent: String,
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
    /// The exact moment, for an action that will be carried out: an ISO
    /// date and time with its offset, e.g. 2026-11-17T09:00:00-05:00.
    pub at: String,
    /// Images from the board's library to go with it, by id.
    pub images: Vec<String>,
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
    /// The owner's choice of images, replacing the asker's, when he changed them.
    pub edited_images: Option<Vec<String>>,
    /// What happened when it was carried out, in plain words.
    pub result: String,
    /// The scheduler's id for what was created.
    pub external_id: String,
    pub sent_at: String,
    /// The public link once it was published.
    pub posted_url: String,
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
        self.run_agent = clip(&self.run_agent, MAX_SHORT);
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
    /// The images that would go out: the owner's choice if he made one.
    pub fn final_images(&self) -> Vec<String> {
        self.edited_images.clone().unwrap_or_else(|| self.action.images.clone())
    }
    fn clean(mut self) -> Approval {
        self.from = clip(&self.from, MAX_SHORT);
        self.action.tool = clip(&self.action.tool, MAX_SHORT);
        self.action.account = clip(&self.action.account, MAX_SHORT);
        self.action.when = clip(&self.action.when, MAX_SHORT);
        self.action.text = clip(&self.action.text, MAX_TEXT);
        self.edited_text = clip(&self.edited_text, MAX_TEXT);
        self.note = clip(&self.note, MAX_TEXT);
        self.action.at = clip(&self.action.at, 40);
        self.action.images = clean_images(&self.action.images);
        self.edited_images = self.edited_images.as_ref().map(|v| clean_images(v));
        self.result = clip(&self.result, 1000);
        self.external_id = clip(&self.external_id, 200);
        self.posted_url = clip(&self.posted_url, 500);
        if !matches!(self.status.as_str(), "approved" | "declined" | "sending" | "done" | "failed") {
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

/// The answers to a notice about an agent's missed run.
pub const RUN_NOW: &str = "Run it now";
pub const RUN_SKIP: &str = "Skip it";

/// A notice from the runner about an agent, which the owner can answer with
/// RUN_NOW to queue a run of it.
pub fn ask_to_run(b: &mut Board, card_id: &str, from: &str, text: &str, agent_id: &str) -> Result<Question, String> {
    if !b.agents.iter().any(|a| a.id == agent_id && a.is_live()) {
        return Err("That agent isn't on the board.".into());
    }
    let q = ask(b, card_id, from, text, vec![RUN_NOW.into(), RUN_SKIP.into()])?;
    let stored = b.questions.iter_mut().find(|x| x.id == q.id).expect("just asked");
    stored.run_agent = agent_id.into();
    Ok(stored.clone())
}

fn clean_images(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in v.iter().map(|s| clip(s, 100)).filter(|s| !s.is_empty()) {
        if !out.contains(&i) && out.len() < MAX_IMAGES {
            out.push(i);
        }
    }
    out
}

/// Most images on one post.
pub const MAX_IMAGES: usize = 4;
/// The action an approval may be carried out for, by the runner.
pub const SCHEDULE_TOOL: &str = "schedule post";

pub fn request(b: &mut Board, card_id: &str, from: &str, action: Action) -> Result<Approval, String> {
    if !action.at.trim().is_empty() && parse(action.at.trim()).is_none() {
        return Err("\"at\" must be an exact date and time with its offset, e.g. 2026-11-17T09:00:00-05:00.".into());
    }
    if action.tool.trim() == SCHEDULE_TOOL && action.at.trim().is_empty() {
        return Err("A post to schedule needs \"at\": the exact date and time it should go out.".into());
    }
    if action.images.len() > MAX_IMAGES {
        return Err(format!("At most {MAX_IMAGES} images."));
    }
    for i in &action.images {
        if !b.media.iter().any(|m| m.id == *i && !m.deleted) {
            return Err(format!("There's no image \"{i}\" in the board's library. Use list_media to see them."));
        }
    }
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

/// Whether this answer would start an agent run.
pub fn starts_run(b: &Board, id: &str, text: &str) -> bool {
    b.questions.iter().any(|q| q.id == id && !q.run_agent.is_empty()) && clip(text, MAX_TEXT) == RUN_NOW
}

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
    let run = (q.answer == RUN_NOW).then(|| q.run_agent.clone()).filter(|a| !a.is_empty());
    if let Some(agent) = run {
        // A run already waiting or under way does the same job; an agent
        // removed since has nothing to run. Either way the answer stands.
        let _ = crate::agents::ask_run(b, &agent, place);
    }
    Ok(())
}

/// "approve", "decline" (with an optional note), "edit" (new text, still
/// waiting) or "extend" (seven more days).
/// The owner chooses the images for an open approval (an empty list: none).
pub fn set_images(b: &mut Board, id: &str, images: &[String]) -> Result<(), String> {
    let imgs = clean_images(images);
    for i in &imgs {
        if !b.media.iter().any(|m| m.id == *i && !m.deleted) {
            return Err("That image is no longer in the library.".into());
        }
    }
    let a = b.approvals.iter_mut().find(|a| a.id == id).ok_or("That approval is no longer on the board.")?;
    if a.status != "open" {
        return Err("This was already decided, so its images can't change.".into());
    }
    a.edited_images = if imgs == a.action.images { None } else { Some(imgs) };
    Ok(())
}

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
        // Declining needs no extension: nothing goes out either way.
        "decline" => {
            a.status = "declined".into();
            a.note = clip(text, MAX_TEXT);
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

/// What a dismissed question is answered with, and a dismissed approval's note.
pub const DISMISSED: &str = "Dismissed";

/// Everything still waiting on the owner, questions first, by id.
pub fn waiting_ids(b: &Board) -> Vec<String> {
    let qs = b.questions.iter().filter(|q| q.is_open()).map(|q| q.id.clone());
    qs.chain(b.approvals.iter().filter(|a| a.status == "open").map(|a| a.id.clone())).collect()
}

/// Take one thing off "Waiting on you" without deciding it. A question is
/// answered DISMISSED (which never starts a run); an approval, expired or not,
/// is declined, so nothing goes out. The card's log notes it; its status
/// stays as it was. Returns a line saying what was dismissed.
pub fn dismiss(b: &mut Board, id: &str, place: &str) -> Result<String, String> {
    if let Some(q) = b.questions.iter().find(|q| q.id == id) {
        if !q.is_open() {
            return Err("That question was already answered.".into());
        }
        let line = format!("Dismiss the question from {}: {}", q.from, clip(&q.text, 120));
        answer(b, id, DISMISSED, place)?;
        return Ok(line);
    }
    let a = b.approvals.iter_mut().find(|a| a.id == id).ok_or("That's no longer waiting on the board.")?;
    if a.status != "open" {
        return Err(format!("That approval was already {}.", a.status));
    }
    a.status = "declined".into();
    a.note = DISMISSED.into();
    a.decided_at = now_stamp();
    a.decided_where = clean_where(place);
    let what = [a.action.tool.as_str(), a.action.account.as_str()].iter().filter(|s| !s.trim().is_empty()).cloned().collect::<Vec<_>>().join(", ");
    let line = format!("Dismiss {}{}", if what.is_empty() { "the proposed action".to_string() } else { what }, if a.action.when.trim().is_empty() { String::new() } else { format!(" ({})", a.action.when.trim()) });
    let (card, place) = (a.card_id.clone(), if a.decided_where == "web" { "on the web" } else { "on the desktop" });
    if let Some(c) = b.get_mut(&card) {
        c.push_log(&crate::today(), &format!("Dismissed {place} without approving, so it wasn't sent: {}", line.trim_start_matches("Dismiss ")));
    }
    Ok(line)
}

/// Dismiss several, or with no ids everything waiting. Returns how many.
pub fn dismiss_many(b: &mut Board, ids: &[String], place: &str) -> Result<usize, String> {
    let ids = if ids.is_empty() { waiting_ids(b) } else { ids.to_vec() };
    let mut n = 0;
    for id in &ids {
        if dismiss(b, id, place).is_ok() {
            n += 1;
        }
    }
    if n == 0 && !ids.is_empty() {
        return Err("Nothing there was still waiting.".into());
    }
    Ok(n)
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
                out.edited_images = incoming.edited_images.clone();
                out.note = incoming.note.clone();
                out.decided_at = incoming.decided_at.clone();
                out.decided_where = clean_where(&incoming.decided_where);
            }
            _ => {
                // Still waiting: take an edit or an extension.
                out.edited_text = incoming.edited_text.clone();
                out.edited_images = incoming.edited_images.clone();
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
            None if !a.id.is_empty() => {
                let mut a = a.clone().clean();
                // Only the runner reports a send.
                if matches!(a.status.as_str(), "sending" | "done" | "failed") {
                    a.status = "failed".into();
                    a.result = "Not sent: this copy didn't come from the runner.".into();
                }
                b.approvals.push(a);
            }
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
        "images": a.final_images(), "imagesEdited": a.edited_images.is_some(),
        "result": a.result, "externalId": a.external_id, "sentAt": a.sent_at, "postedUrl": a.posted_url,
        "status": if a.is_expired() { "expired" } else { a.status.as_str() },
        "note": a.note, "createdAt": a.created_at, "expiresAt": a.expires_at, "decidedAt": a.decided_at, "decidedWhere": a.decided_where,
    })
}

// ---------- carrying out (the runner only) ----------

/// Approved posts for the runner: to send, being sent (a send that never
/// reported back), or sent and not yet seen published.
pub fn runner_sends(b: &Board) -> Vec<Value> {
    b.approvals
        .iter()
        .filter(|a| a.action.tool.trim() == SCHEDULE_TOOL)
        .filter(|a| matches!(a.status.as_str(), "approved" | "sending") || (a.status == "done" && a.posted_url.is_empty() && b.get(&a.card_id).is_some_and(|c| c.stage == "scheduled")))
        .map(|a| {
            serde_json::json!({
                "id": a.id, "cardId": a.card_id, "from": a.from, "account": a.action.account, "at": a.action.at,
                "text": a.final_text(), "images": a.final_images(), "status": a.status, "externalId": a.external_id,
                "decidedAt": a.decided_at,
            })
        })
        .collect()
}

/// The runner reports on one approved post. `event` is "sending",
/// "scheduled", "failed", "posted" or "post_failed". The card follows.
pub fn runner_report(b: &mut Board, id: &str, event: &str, result: &str, external_id: &str, url: &str) -> Result<(), String> {
    let a = b.approvals.iter_mut().find(|a| a.id == id).ok_or("That approval isn't on the board.")?;
    if a.action.tool.trim() != SCHEDULE_TOOL {
        return Err("That approval isn't a post to schedule.".into());
    }
    let ok = match event {
        "sending" => a.status == "approved",
        "scheduled" | "failed" => matches!(a.status.as_str(), "approved" | "sending"),
        "posted" | "post_failed" => a.status == "done",
        _ => false,
    };
    if !ok {
        return Err(format!("Can't report \"{event}\" on an approval that is {}.", a.status));
    }
    let now = now_stamp();
    match event {
        "sending" => {
            a.status = "sending".into();
            a.sent_at = now.clone();
        }
        "scheduled" => {
            a.status = "done".into();
            a.external_id = clip(external_id, 200);
            a.result = clip(result, 1000);
        }
        "failed" => {
            a.status = "failed".into();
            a.result = clip(result, 1000);
        }
        "posted" => {
            a.posted_url = clip(if url.is_empty() { "(published)" } else { url }, 500);
            a.result = clip(result, 1000);
        }
        _ => a.result = clip(result, 1000),
    }
    let (card, account) = (a.card_id.clone(), a.action.account.clone());
    let at = if a.action.when.trim().is_empty() { a.action.at.clone() } else { a.action.when.clone() };
    let (stage, status, log) = match event {
        "sending" => return Ok(()),
        "scheduled" => (Some("scheduled"), "Scheduled.".to_string(), format!("Scheduled for {account}, {at}.")),
        "failed" => (None, format!("Not scheduled: {}", clip(result, 200)), format!("Couldn't schedule for {account}: {}", clip(result, 300))),
        "posted" => (Some("posted"), "Posted.".to_string(), format!("Posted on {account}{}", if url.is_empty() { ".".to_string() } else { format!(": {url}") })),
        _ => (None, format!("Didn't publish: {}", clip(result, 200)), format!("The post for {account} didn't publish: {}", clip(result, 300))),
    };
    if let Some(c) = b.get_mut(&card) {
        if let Some(st) = stage {
            if c.track_def().find_stage(st) == Some(st) {
                c.stage = st.to_string();
            }
        }
        c.status = status;
        c.push_log(&crate::today(), &log);
        c.touched = crate::today();
    }
    // A post that didn't go out is something he needs to see, but as one
    // running notice rather than one per post.
    if matches!(event, "failed" | "post_failed") {
        let title = b.get(&card).map(|c| c.title.clone()).unwrap_or_default();
        note_failed_post(b, &if title.is_empty() { log } else { format!("{title}: {log}") });
    }
    Ok(())
}

/// Who posts the failed-posts notice, and how it starts.
pub const RUNNER: &str = "Agent runner";
const FAILED_HEAD: &str = "Posts that didn't go out:";
const FAILED_TAIL: &str = "Nothing else was sent. Each card's log has the details. If you still want one of these posts, ask the agent for a new draft or post it yourself.";
/// Lines kept in the notice; older ones stay in the cards' logs.
const FAILED_LINES: usize = 30;

/// Add one failed post to the open failed-posts notice, or start one. The
/// runner is its asker, so it may add to its own notice while it is open.
fn note_failed_post(b: &mut Board, line: &str) {
    let line = format!("- {}", clip(line, 400).replace('\n', " "));
    if let Some(q) = b.questions.iter_mut().find(|q| q.is_open() && q.from == RUNNER && q.text.starts_with(FAILED_HEAD)) {
        let mut lines: Vec<String> = q.text.lines().filter(|l| l.starts_with("- ")).map(str::to_string).collect();
        lines.push(line);
        let skip = lines.len().saturating_sub(FAILED_LINES);
        let more = q.text.lines().find_map(|l| l.strip_prefix("(and ").and_then(|r| r.split(' ').next()).and_then(|n| n.parse::<usize>().ok())).unwrap_or(0) + skip;
        q.text = failed_text(&lines[skip..], more);
        q.asked_at = now_stamp();
        return;
    }
    let _ = ask(b, "", RUNNER, &failed_text(&[line], 0), vec!["OK".into()]);
}

fn failed_text(lines: &[String], more: usize) -> String {
    let mut t = format!("{FAILED_HEAD}\n{}", lines.join("\n"));
    if more > 0 {
        t.push_str(&format!("\n(and {more} earlier, in their cards' logs)"));
    }
    format!("{t}\n\n{FAILED_TAIL}")
}
