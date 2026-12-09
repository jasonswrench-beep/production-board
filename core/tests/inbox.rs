//! Questions and approvals: asking through the board tools, answering on
//! either side, and the server settling who decided first.

use board_core::commands::{answer_question, decide_approval, dismiss_waiting};
use board_core::sync::{sync_with, Hub};
use board_core::store::Store;
use board_core::tools::{Ctx, Scope};
use serde_json::{json, Value};
use std::sync::Mutex;

const SERVER: &str = "https://board.test";

fn temp(name: &str) -> Store {
    // Tests run in parallel; a counter keeps two folders made at the same instant apart.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = format!("{}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let d = std::env::temp_dir().join(format!("pb-inbox-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Store { dir: d }
}

struct World {
    hub: Mutex<Hub>,
}

impl World {
    fn new() -> World {
        World { hub: Mutex::new(Hub::open(temp("server")).unwrap()) }
    }
    fn sync(&self, client: &Store) {
        sync_with(client, SERVER, &mut |req| self.hub.lock().unwrap().handle(req)).unwrap();
    }
    fn server(&self) -> Store {
        self.hub.lock().unwrap().store.clone()
    }
}

fn call(store: &Store, scope: Scope, tool: &str, args: Value) -> Result<String, String> {
    Ctx::scoped(store.clone(), scope).call(tool, &args)
}

fn id_in(text: &str, prefix: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c == '.').find(|w| w.starts_with(prefix)).unwrap().to_string()
}

/// A desktop with two cards on different tracks, synced to the server.
fn setup() -> (World, Store) {
    let w = World::new();
    let pc = temp("pc");
    call(&pc, Scope::full(), "add_item", json!({"title": "Prism Statistics", "track": "software"})).unwrap();
    call(&pc, Scope::full(), "add_item", json!({"title": "Spring schedule", "track": "chair"})).unwrap();
    w.sync(&pc);
    (w, pc)
}

#[test]
fn question_asked_at_home_answered_on_the_web() {
    let (w, pc) = setup();
    // A work session on the home PC asks through the local tools.
    let out = call(&pc, Scope::full(), "ask_owner", json!({"question": "Ship the beta today or wait for the chart fix?\nThe fix is half done.", "from": "Prism build session", "id": "prism-statistics", "choices": ["Ship today", "Wait"]})).unwrap();
    let qid = id_in(&out, "q-");
    // Asking the same thing again doesn't make a second question.
    let again = call(&pc, Scope::full(), "ask_owner", json!({"question": "Ship the beta today or wait for the chart fix?\nThe fix is half done.", "from": "Prism build session", "id": "prism-statistics"})).unwrap();
    assert_eq!(id_in(&again, "q-"), qid);
    w.sync(&pc);

    // The server has it word for word; he answers on the web board.
    let srv = w.server();
    let q = srv.load().unwrap().questions[0].clone();
    assert_eq!(q.text, "Ship the beta today or wait for the chart fix?\nThe fix is half done.");
    assert_eq!(q.choices, vec!["Ship today", "Wait"]);
    answer_question(&srv, &qid, "Wait", "web").unwrap();
    w.hub.lock().unwrap().reconcile().unwrap();

    // The session sees nothing yet, then the answer after the next sync.
    let before: Value = serde_json::from_str(&call(&pc, Scope::full(), "get_answers", json!({"ids": [qid]})).unwrap()).unwrap();
    assert_eq!(before["questions"][0]["status"], "open");
    w.sync(&pc);
    let after: Value = serde_json::from_str(&call(&pc, Scope::full(), "get_answers", json!({"from": "prism build session"})).unwrap()).unwrap();
    assert_eq!(after["questions"][0]["status"], "answered");
    assert_eq!(after["questions"][0]["answer"], "Wait");
    assert_eq!(after["questions"][0]["card"], "Prism Statistics");
    assert_eq!(pc.load().unwrap().questions[0].answered_where, "web");
    // Answering twice is refused.
    assert!(answer_question(&pc, &qid, "Ship today", "desktop").unwrap_err().contains("already answered"));
}

#[test]
fn answer_on_desktop_reaches_server() {
    let (w, pc) = setup();
    let qid = id_in(&call(&pc, Scope::full(), "ask_owner", json!({"question": "Which cover?", "from": "Design session"})).unwrap(), "q-");
    answer_question(&pc, &qid, "The blue one", "desktop").unwrap();
    w.sync(&pc);
    let q = w.server().load().unwrap().questions.into_iter().find(|q| q.id == qid).unwrap();
    assert_eq!((q.status.as_str(), q.answer.as_str(), q.answered_where.as_str()), ("answered", "The blue one", "desktop"));
}

#[test]
fn first_decision_wins() {
    let (w, pc) = setup();
    let out = call(&pc, Scope::full(), "request_approval", json!({"id": "prism-statistics", "from": "Social agent", "tool": "schedule a post", "account": "author page", "text": "New release out now.", "when": "Mon 9 AM"})).unwrap();
    let aid = id_in(&out, "a-");
    w.sync(&pc);
    // Approved on the web first, then declined on the desktop before it synced.
    decide_approval(&w.server(), &aid, "approve", "", "web").unwrap();
    w.hub.lock().unwrap().reconcile().unwrap();
    decide_approval(&pc, &aid, "decline", "Not this week", "desktop").unwrap();
    w.sync(&pc);
    let srv = w.server().load().unwrap().approvals[0].clone();
    let home = pc.load().unwrap().approvals[0].clone();
    assert_eq!(srv.status, "approved");
    assert_eq!(home, srv, "the desktop shows the decision that counted");
    assert_eq!(home.decided_where, "web");
}

#[test]
fn edit_then_approve_and_expiry() {
    let (w, pc) = setup();
    let aid = id_in(&call(&pc, Scope::full(), "request_approval", json!({"id": "prism-statistics", "from": "Social agent", "tool": "schedule a post", "text": "Draft one"})).unwrap(), "a-");
    decide_approval(&pc, &aid, "edit", "Draft one, tightened", "desktop").unwrap();
    w.sync(&pc);
    let srv = w.server();
    assert_eq!(srv.load().unwrap().approvals[0].edited_text, "Draft one, tightened");
    decide_approval(&srv, &aid, "approve", "", "web").unwrap();
    w.hub.lock().unwrap().reconcile().unwrap();
    w.sync(&pc);
    let ans: Value = serde_json::from_str(&call(&pc, Scope::full(), "get_answers", json!({"ids": [aid]})).unwrap()).unwrap();
    assert_eq!(ans["approvals"][0]["status"], "approved");
    assert_eq!(ans["approvals"][0]["finalText"], "Draft one, tightened");

    // An expired approval can't be approved until it is extended.
    let bid = id_in(&call(&pc, Scope::full(), "request_approval", json!({"id": "prism-statistics", "from": "Social agent", "tool": "send", "text": "Other"})).unwrap(), "a-");
    pc.modify(|b| {
        b.approvals.iter_mut().find(|a| a.id == bid).unwrap().expires_at = "2020-01-01T00:00:00+00:00".into();
        Ok(())
    })
    .unwrap();
    assert!(decide_approval(&pc, &bid, "approve", "", "desktop").unwrap_err().contains("expired"));
    decide_approval(&pc, &bid, "extend", "", "desktop").unwrap();
    decide_approval(&pc, &bid, "approve", "", "desktop").unwrap();
}

#[test]
fn limited_keys_stay_in_their_tracks() {
    let (_w, pc) = setup();
    let software = Scope { read_only: false, tracks: Some(vec!["software".into()]), ..Default::default() };
    let reader = Scope { read_only: true, tracks: None, ..Default::default() };
    // A read-only key can check answers but not ask.
    assert!(call(&pc, reader, "ask_owner", json!({"question": "x", "from": "y"})).unwrap_err().contains("only read"));
    // A track-limited key must name a card, and only one on its tracks.
    assert!(call(&pc, software.clone(), "ask_owner", json!({"question": "x", "from": "y"})).unwrap_err().contains("give the card"));
    assert!(call(&pc, software.clone(), "ask_owner", json!({"question": "x", "from": "y", "id": "spring-schedule"})).is_err());
    call(&pc, software.clone(), "ask_owner", json!({"question": "Okay?", "from": "Helper", "id": "prism-statistics"})).unwrap();
    // It can't see questions on other tracks.
    call(&pc, Scope::full(), "ask_owner", json!({"question": "Room booking?", "from": "Chair helper", "id": "spring-schedule"})).unwrap();
    let seen: Value = serde_json::from_str(&call(&pc, software, "get_answers", json!({"from": "Chair helper"})).unwrap()).unwrap();
    assert_eq!(seen["questions"].as_array().unwrap().len(), 0);
}

#[test]
fn records_survive_the_board_file_and_old_files_still_load() {
    let pc = temp("file");
    std::fs::write(pc.board_path(), r#"{"format":"production-board","version":1,"projects":[{"id":"x","title":"X","track":"fiction"}]}"#).unwrap();
    let b = pc.load().unwrap();
    assert_eq!((b.projects.len(), b.questions.len()), (1, 0));
    call(&pc, Scope::full(), "ask_owner", json!({"question": "Still there after saving?", "from": "Test"})).unwrap();
    let text = std::fs::read_to_string(pc.board_path()).unwrap();
    assert!(text.contains("\"version\": 2") && text.contains("Still there after saving?"));
    assert_eq!(pc.load().unwrap().questions.len(), 1);
}

#[test]
fn waiting_on_you_can_be_dismissed_and_cleared() {
    let (w, pc) = setup();
    let q = id_in(&call(&pc, Scope::full(), "ask_owner", json!({"question": "Which title?", "from": "Helper", "choices": ["A", "B"]})).unwrap(), "q-");
    let live = id_in(&call(&pc, Scope::full(), "request_approval", json!({"id": "prism-statistics", "from": "Social agent", "tool": "schedule a post", "text": "One"})).unwrap(), "a-");
    let old = id_in(&call(&pc, Scope::full(), "request_approval", json!({"id": "prism-statistics", "from": "Social agent", "tool": "schedule a post", "text": "Two"})).unwrap(), "a-");
    pc.modify(|b| {
        b.approvals.iter_mut().find(|a| a.id == old).unwrap().expires_at = "2020-01-01T00:00:00+00:00".into();
        b.get_mut("prism-statistics").unwrap().status = "Drafting.".into();
        Ok(())
    })
    .unwrap();
    w.sync(&pc);

    // An expired approval can be declined without extending it first.
    decide_approval(&pc, &old, "decline", "", "desktop").unwrap();
    pc.modify(|b| {
        b.get_mut("prism-statistics").unwrap().status = "Drafting.".into();
        Ok(())
    })
    .unwrap();
    // Clearing the rest: the question is dismissed, the live post declined.
    assert_eq!(dismiss_waiting(&pc, &[q.clone(), live.clone()], "desktop").unwrap(), 2);
    assert!(dismiss_waiting(&pc, &[q.clone()], "desktop").is_err(), "nothing left to dismiss");
    w.sync(&pc);

    let b = w.server().load().unwrap();
    assert!(b.questions.iter().all(|x| x.status == "answered" && x.answer == "Dismissed"));
    assert!(b.approvals.iter().all(|a| a.status == "declined"));
    assert_eq!(b.get("prism-statistics").unwrap().status, "Drafting.", "dismissing leaves the card's status alone");
    assert!(board_core::inbox::waiting_ids(&b).is_empty());
}

#[test]
fn the_assistant_panel_clears_waiting_only_with_confirmation() {
    let (_w, pc) = setup();
    call(&pc, Scope::full(), "ask_owner", json!({"question": "Notice", "from": "Agent runner", "choices": ["OK"]})).unwrap();
    call(&pc, Scope::full(), "request_approval", json!({"id": "prism-statistics", "from": "Social agent", "tool": "schedule a post", "text": "One"})).unwrap();
    // Outside the panel, agents can't clear the owner's list.
    assert!(call(&pc, Scope::full(), "clear_waiting", json!({"all": true})).is_err());

    let mut ctx = Ctx::staged(pc.clone(), None).unwrap();
    let listed: Value = serde_json::from_str(&ctx.call("list_waiting", &json!({})).unwrap()).unwrap();
    assert_eq!(listed["count"], 2);
    assert!(ctx.call("clear_waiting", &json!({"ids": ["q-nope"]})).is_err());
    ctx.call("clear_waiting", &json!({"all": true})).unwrap();
    // Staged: nothing has changed on disk yet, and the owner must confirm.
    assert_eq!(board_core::inbox::waiting_ids(&pc.load().unwrap()).len(), 2);
    let ops: Vec<board_core::ops::Op> = ctx.staged.as_ref().unwrap().pending.iter().map(|p| p.op.clone()).collect();
    assert!(board_core::ops::needs_confirmation(&ops));
    let applied = pc.modify(|b| Ok(board_core::ops::apply_all(b, &ops, "2026-12-09"))).unwrap();
    assert!(applied.failed.is_empty(), "{:?}", applied.failed);
    assert!(applied.snapshot.is_empty());
    let b = pc.load().unwrap();
    assert!(board_core::inbox::waiting_ids(&b).is_empty());
    assert!(b.approvals.iter().all(|a| a.status == "declined"), "clearing never approves");
}
