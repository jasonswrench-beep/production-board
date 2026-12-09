//! The board commands behind the board's own screens, shared by the desktop
//! window and the web page so both behave identically.

use crate::{agents, inbox, media};
use crate::model::{self, Item};
use crate::ops::Op;
use crate::store::Store;
use crate::{lists, today, today_date};
use serde_json::{json, Value};

pub fn board_payload(store: &Store) -> Result<Value, String> {
    let b = store.load()?;
    let summary = lists::summary(&b, today_date());
    let questions: Vec<Value> = b.questions.iter().map(|q| inbox::question_json(q, &b)).collect();
    let approvals: Vec<Value> = b.approvals.iter().map(|a| inbox::approval_json(a, &b)).collect();
    Ok(json!({ "projects": b.projects, "summary": summary, "exists": store.exists(), "today": today(), "questions": questions, "approvals": approvals, "agents": agents::payload(&b), "media": media::payload(&b) }))
}

/// The Agents screen's commands. Each writes the board file, which syncs.
pub fn agent_command(store: &Store, cmd: &str, a: &Value, place: &str) -> Result<Value, String> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let out = store.modify(|b| {
        Ok(match cmd {
            "save_agent" => json!(agents::save(b, a.get("agent").unwrap_or(&Value::Null))?),
            "remove_agent" => {
                agents::remove(b, &s("id"))?;
                Value::Null
            }
            "add_agent_note" => {
                agents::add_note(b, &s("id"), &s("text"), "owner")?;
                Value::Null
            }
            "forget_agent_note" => {
                agents::forget_note(b, &s("id"), &s("note"))?;
                Value::Null
            }
            "set_agent_cap" => {
                agents::set_monthly_cap(b, a.get("monthlyCap").and_then(Value::as_f64).unwrap_or(-1.0))?;
                Value::Null
            }
            "run_agent" => json!(agents::ask_run(b, &s("id"), place)?),
            "add_summary_helper" => json!(agents::add_summary_helper(b)?),
            "add_cold_check_helper" => json!(agents::add_cold_check_helper(b)?),
            "update_media" => {
                media::update(b, &s("id"), &s("name"), &crate::model::str_list(a.get("tags")))?;
                Value::Null
            }
            "remove_media" => {
                media::remove(b, &s("id"))?;
                Value::Null
            }
            "set_approval_images" => {
                inbox::set_images(b, &s("id"), &crate::model::str_list(a.get("images")))?;
                Value::Null
            }
            other => return Err(format!("Unknown agent command \"{other}\".")),
        })
    })?;
    if let Ok(b) = store.load() {
        agents::write_mirrors(&store.dir, &b);
    }
    Ok(out)
}

const NOT_STARTED: &str = "Not started: helpers run on the server, and this computer can't sync with it right now.";

/// Run now on a computer that syncs. It syncs first, and if that fails nothing
/// is queued, so a request can't wait unseen and start a run days later. If
/// the request itself can't be sent afterwards, it's taken back.
pub fn run_agent_synced(store: &Store, id: &str, sync: &mut dyn FnMut() -> Result<(), String>) -> Result<Value, String> {
    sync().map_err(|e| format!("{NOT_STARTED} {e}"))?;
    let rid = agent_command(store, "run_agent", &json!({ "id": id }), "desktop")?;
    if let Err(e) = sync() {
        let gone = rid.as_str().unwrap_or("").to_string();
        store.modify(|b| {
            agents::withdraw_run(b, &gone);
            Ok(())
        })?;
        return Err(format!("{NOT_STARTED} {e}"));
    }
    Ok(rid)
}

/// Answer a question on a computer that syncs. An answer that would start a
/// run needs a working sync first, as Run now does; any other is just saved.
pub fn answer_synced(store: &Store, id: &str, text: &str, sync: &mut dyn FnMut() -> Result<(), String>) -> Result<(), String> {
    if inbox::starts_run(&store.load()?, id, text) {
        sync().map_err(|e| format!("{NOT_STARTED} {e}"))?;
    }
    answer_question(store, id, text, "desktop")
}

pub const AGENT_COMMANDS: &[&str] = &["save_agent", "remove_agent", "add_agent_note", "forget_agent_note", "set_agent_cap", "run_agent", "add_summary_helper", "add_cold_check_helper", "update_media", "remove_media", "set_approval_images"];

/// The owner answers a question. `place` is "desktop" or "web".
pub fn answer_question(store: &Store, id: &str, answer: &str, place: &str) -> Result<(), String> {
    store.modify(|b| inbox::answer(b, id, answer, place))
}

/// The owner decides an approval: approve, decline, edit or extend.
pub fn decide_approval(store: &Store, id: &str, decision: &str, text: &str, place: &str) -> Result<(), String> {
    store.modify(|b| inbox::decide(b, id, decision, text, place))
}

/// The owner takes things off "Waiting on you" without deciding them: the
/// ids given, or everything waiting when there are none. Returns how many.
pub fn dismiss_waiting(store: &Store, ids: &[String], place: &str) -> Result<usize, String> {
    store.modify(|b| inbox::dismiss_many(b, ids, place))
}

/// Save an item from the edit dialog. The dialog sends the whole record.
pub fn save_item(store: &Store, item: &Value, is_new: bool) -> Result<String, String> {
    store.modify(|b| {
        let mut id = item.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if is_new || id.is_empty() {
            let base = model::slug(item.get("title").and_then(Value::as_str).unwrap_or("project"));
            id = b.unique_id(&base);
        } else if b.get(&id).is_none() {
            return Err("That item is no longer on the board.".into());
        }
        b.put(Item::from_value(&id, item));
        Ok(id)
    })
}

pub fn move_item(store: &Store, id: &str, track: &str, stage: &str) -> Result<(), String> {
    store.modify(|b| Op::Move { id: id.to_string(), track: Some(track.to_string()), stage: stage.to_string() }.apply(b, &today()).map(|_| ()))
}

pub fn delete_item(store: &Store, id: &str) -> Result<(), String> {
    store.modify(|b| b.remove(id).map(|_| ()).ok_or_else(|| "That item is no longer on the board.".to_string()))
}

pub fn export_json(store: &Store) -> Result<String, String> {
    let b = store.load()?;
    Ok(serde_json::to_string_pretty(&b.to_json("exported")).unwrap())
}
