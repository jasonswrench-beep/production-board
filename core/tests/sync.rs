//! Two desktop boards syncing through one server, all in one process.

use board_core::model::Item;
use board_core::ops::Op;
use board_core::store::{read_board_file, Store};
use board_core::commands::{agent_command, answer_synced, run_agent_synced};
use board_core::inbox::{Question, RUN_NOW};
use board_core::sync::{record_error, resolve_conflict, sync_with, trouble, Awake, ClientState, Hub, Report, SETTLE_SECS, STALE_MINUTES};
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use std::sync::Mutex;

const SERVER: &str = "https://board.test";

fn temp(name: &str) -> Store {
    let d = std::env::temp_dir().join(format!("pb-sync-{}-{}-{name}", std::process::id(), rand_suffix()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Store { dir: d }
}

/// Tests run in parallel; a counter keeps two folders made at the same instant apart.
fn rand_suffix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("{n}-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

fn seed() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src-tauri/tests/fixtures/seed.json")
}

struct World {
    hub: Mutex<Hub>,
}

impl World {
    fn new() -> World {
        World { hub: Mutex::new(Hub::open(temp("server")).unwrap()) }
    }
    fn sync(&self, client: &Store) -> Report {
        sync_with(client, SERVER, &mut |req| self.hub.lock().unwrap().handle(req)).unwrap()
    }
    fn server(&self) -> Store {
        self.hub.lock().unwrap().store.clone()
    }
}

fn item(s: &Store, id: &str) -> Option<Item> {
    s.load().unwrap().get(id).cloned()
}

fn edit(s: &Store, id: &str, f: impl FnOnce(&mut Item)) {
    s.modify(|b| {
        f(b.get_mut(id).unwrap());
        Ok(())
    })
    .unwrap();
}

/// Pc A imports the seed and syncs; pc B starts empty and pulls it all.
fn setup() -> (World, Store, Store) {
    let w = World::new();
    let a = temp("a");
    let b = temp("b");
    let incoming = read_board_file(&seed()).unwrap();
    a.modify(|bd| {
        for it in incoming.projects {
            bd.put(it);
        }
        Ok(())
    })
    .unwrap();
    let r = w.sync(&a);
    assert_eq!(r.sent, 67);
    let r = w.sync(&b);
    assert_eq!(r.received, 67);
    assert_eq!(b.load().unwrap().projects.len(), 67);
    (w, a, b)
}

#[test]
fn first_sync_copies_the_whole_board_both_ways() {
    let (w, a, b) = setup();
    assert_eq!(w.server().load().unwrap().projects.len(), 67);
    assert_eq!(a.load().unwrap().projects, {
        let mut p = b.load().unwrap().projects;
        let order: Vec<String> = a.load().unwrap().projects.iter().map(|x| x.id.clone()).collect();
        p.sort_by_key(|x| order.iter().position(|o| *o == x.id));
        p
    });
    // Nothing left to do on a second round.
    assert_eq!(w.sync(&a), Report::default());
    assert_eq!(w.sync(&b), Report::default());
}

#[test]
fn a_move_on_one_computer_reaches_the_other() {
    let (w, a, b) = setup();
    a.modify(|bd| Op::Move { id: "ichabod".into(), track: None, stage: "edit".into() }.apply(bd, "2026-11-10").map(|_| ())).unwrap();
    assert_eq!(w.sync(&a).sent, 1);
    assert_eq!(w.sync(&b).received, 1);
    let it = item(&b, "ichabod").unwrap();
    assert_eq!(it.stage, "edit");
    assert_eq!(it.touched, "2026-11-10");
    assert_eq!(it.log.last().unwrap().t, "Stage: Revising to Editing");
}

#[test]
fn different_fields_edited_on_each_side_merge_without_asking() {
    let (w, a, b) = setup();
    edit(&a, "ichabod", |it| {
        it.status = "Edited on A".into();
        it.push_log("2026-11-10", "Worked on A");
    });
    edit(&b, "ichabod", |it| {
        it.next = "Next step from B".into();
        it.push_log("2026-11-11", "Worked on B");
        it.open.push("New question from B".into());
    });
    w.sync(&a);
    let r = w.sync(&b);
    assert_eq!(r.merged, 1);
    assert_eq!(r.conflicts, 0);
    w.sync(&a);
    for s in [&a, &b, &w.server()] {
        let it = item(s, "ichabod").unwrap();
        assert_eq!(it.status, "Edited on A");
        assert_eq!(it.next, "Next step from B");
        assert!(it.open.contains(&"New question from B".to_string()));
        let texts: Vec<&str> = it.log.iter().map(|l| l.t.as_str()).collect();
        assert!(texts.contains(&"Worked on A") && texts.contains(&"Worked on B"), "{texts:?}");
    }
}

#[test]
fn the_same_field_edited_both_ways_waits_for_the_owner() {
    let (w, a, b) = setup();
    edit(&a, "ichabod", |it| it.status = "Status from A".into());
    edit(&b, "ichabod", |it| it.status = "Status from B".into());
    w.sync(&a);
    let r = w.sync(&b);
    assert_eq!(r.conflicts, 1);
    // B keeps its own version until the owner decides, and doesn't push it.
    assert_eq!(item(&b, "ichabod").unwrap().status, "Status from B");
    assert_eq!(item(&w.server(), "ichabod").unwrap().status, "Status from A");
    assert_eq!(w.sync(&b), Report::default());
    let st = ClientState::load(&b, SERVER);
    assert_eq!(st.conflicts["ichabod"].server.as_ref().unwrap().status, "Status from A");

    resolve_conflict(&b, SERVER, "ichabod", true).unwrap();
    assert_eq!(w.sync(&b).sent, 1);
    w.sync(&a);
    assert_eq!(item(&a, "ichabod").unwrap().status, "Status from B");
    assert_eq!(item(&w.server(), "ichabod").unwrap().status, "Status from B");
}

#[test]
fn taking_the_other_version_settles_a_conflict() {
    let (w, a, b) = setup();
    edit(&a, "ichabod", |it| it.status = "Status from A".into());
    edit(&b, "ichabod", |it| it.status = "Status from B".into());
    w.sync(&a);
    w.sync(&b);
    resolve_conflict(&b, SERVER, "ichabod", false).unwrap();
    assert_eq!(item(&b, "ichabod").unwrap().status, "Status from A");
    assert_eq!(w.sync(&b), Report::default());
    assert!(ClientState::load(&b, SERVER).conflicts.is_empty());
}

#[test]
fn deletes_sync_and_stay_deleted() {
    let (w, a, b) = setup();
    a.modify(|bd| bd.remove("ichabod").map(|_| ()).ok_or("missing".into())).unwrap();
    w.sync(&a);
    w.sync(&b);
    assert!(item(&b, "ichabod").is_none());
    assert!(item(&w.server(), "ichabod").is_none());
    // Later rounds don't bring it back.
    w.sync(&a);
    w.sync(&b);
    assert!(item(&a, "ichabod").is_none() && item(&b, "ichabod").is_none());
}

#[test]
fn edit_against_delete_is_a_conflict_not_a_loss() {
    let (w, a, b) = setup();
    a.modify(|bd| bd.remove("ichabod").map(|_| ()).ok_or("missing".into())).unwrap();
    edit(&b, "ichabod", |it| it.next = "Still working on it".into());
    w.sync(&a);
    assert_eq!(w.sync(&b).conflicts, 1);
    assert_eq!(item(&b, "ichabod").unwrap().next, "Still working on it");
    resolve_conflict(&b, SERVER, "ichabod", true).unwrap();
    w.sync(&b);
    w.sync(&a);
    assert_eq!(item(&a, "ichabod").unwrap().next, "Still working on it");
}

#[test]
fn new_items_from_both_sides_all_arrive() {
    let (w, a, b) = setup();
    let today = "2026-11-10";
    let add = |s: &Store, title: &str, track: &str| {
        s.modify(|bd| {
            let fields = serde_json::json!({"title": title, "track": track});
            let it = board_core::ops::new_item(bd, fields.as_object().unwrap(), today)?;
            Op::Add { item: it }.apply(bd, today).map(|_| ())
        })
        .unwrap()
    };
    add(&a, "Added on A", "fiction");
    add(&b, "Added on B", "social");
    w.sync(&a);
    w.sync(&b);
    w.sync(&a);
    for s in [&a, &b, &w.server()] {
        let bd = s.load().unwrap();
        assert_eq!(bd.projects.len(), 69);
        assert!(bd.get("added-on-a").is_some() && bd.get("added-on-b").is_some());
    }
}

#[test]
fn changes_made_on_the_server_reach_clients() {
    let (w, a, _b) = setup();
    // The web page and remote agent sessions edit the server's board directly.
    w.server().modify(|bd| Op::Move { id: "ichabod".into(), track: None, stage: "edit".into() }.apply(bd, "2026-11-10").map(|_| ())).unwrap();
    assert_eq!(w.sync(&a).received, 1);
    assert_eq!(item(&a, "ichabod").unwrap().stage, "edit");
}

#[test]
fn the_server_numbering_survives_a_restart() {
    let (w, a, _b) = setup();
    let seq = w.hub.lock().unwrap().index.seq;
    let store = w.server();
    drop(w);
    let w2 = World { hub: Mutex::new(Hub::open(store).unwrap()) };
    assert_eq!(w2.hub.lock().unwrap().index.seq, seq);
    assert_eq!(w2.sync(&a), Report::default());
}

// ---------- telling the owner this computer isn't syncing ----------

const LONG: u64 = 3600;

#[test]
fn sync_switched_off_by_something_else_is_reported() {
    let (w, a, _) = setup();
    w.sync(&a);
    let now = chrono::Local::now();
    // It has synced before and the address is gone: say so, however short the time.
    assert_eq!(trouble(&a, "", true, false, now, 0), "off");
    assert_eq!(trouble(&a, "  ", false, false, now, 0), "off");
    // Turned off on purpose, or accepted: say nothing.
    assert_eq!(trouble(&a, "", true, true, now, LONG), "");
    // A board that never synced and has no helpers is simply a local board.
    let local = temp("local");
    local.create_empty().unwrap();
    assert_eq!(trouble(&local, "", false, false, now, LONG), "");
    // With helpers on it, it isn't: they only run on the server.
    agent_command(&local, "add_summary_helper", &json!({}), "desktop").unwrap();
    assert_eq!(trouble(&local, "", false, false, now, LONG), "off");
    assert_eq!(trouble(&local, "", false, true, now, LONG), "");
}

#[test]
fn a_missing_key_and_a_late_sync_are_reported() {
    let (w, a, _) = setup();
    w.sync(&a);
    let now = chrono::Local::now();
    assert_eq!(trouble(&a, SERVER, false, false, now, 0), "key");
    assert_eq!(trouble(&a, SERVER, true, false, now, LONG), "");
    let late = now + chrono::Duration::minutes(STALE_MINUTES + 1);
    assert_eq!(trouble(&a, SERVER, true, false, late, LONG), "stale");
    // Just opened, or just woken: it gets time to catch up first.
    assert_eq!(trouble(&a, SERVER, true, false, late, SETTLE_SECS - 1), "");
    // Choosing "keep sync off" doesn't hide a sync that is on and failing.
    assert_eq!(trouble(&a, SERVER, true, true, late, LONG), "stale");
    // Failed attempts don't count as syncs.
    record_error(&a, SERVER, "Couldn't reach the server.");
    assert_eq!(trouble(&a, SERVER, true, false, late, LONG), "stale");
    // Set up but never synced.
    assert_eq!(trouble(&temp("new"), SERVER, true, false, now, LONG), "stale");
    assert_eq!(trouble(&temp("new"), SERVER, true, false, now, 10), "");
    w.sync(&a);
    assert_eq!(trouble(&a, SERVER, true, false, chrono::Local::now(), LONG), "");
}

#[test]
fn time_asleep_does_not_count_as_time_awake() {
    let t0 = SystemTime::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let mut k = Awake::new(t0);
    for s in 1..=300 {
        k.tick(at(s));
    }
    assert_eq!(k.secs(at(300)), 300);
    // Nine hours asleep, then awake again.
    k.tick(at(33_000));
    assert_eq!(k.secs(at(33_000)), 0);
    k.tick(at(33_060));
    assert_eq!(k.secs(at(33_060)), 60);
    // A clock set back starts the count again rather than breaking it.
    k.tick(at(100));
    assert_eq!(k.secs(at(100)), 0);
}

// ---------- Run now waits for a working sync ----------

fn with_helper() -> (World, Store, String) {
    let (w, a, _) = setup();
    let id = agent_command(&a, "add_summary_helper", &json!({}), "desktop").unwrap().as_str().unwrap().to_string();
    w.sync(&a);
    (w, a, id)
}

#[test]
fn run_now_reaches_the_server_or_is_not_queued() {
    let (w, a, id) = with_helper();
    let offline = || Err("Couldn't reach the server.".to_string());

    // No sync: refused, with nothing left waiting to be sent later.
    let e = run_agent_synced(&a, &id, &mut || offline()).unwrap_err();
    assert!(e.starts_with("Not started") && e.contains("Couldn't reach"), "{e}");
    assert!(a.load().unwrap().runs.is_empty());

    // The connection drops between the check and the request: taken back.
    let mut n = 0;
    let e = run_agent_synced(&a, &id, &mut || {
        n += 1;
        if n == 1 { w.sync(&a); Ok(()) } else { offline() }
    });
    assert!(e.is_err() && n == 2);
    assert!(a.load().unwrap().runs.is_empty());
    w.sync(&a);
    assert!(w.server().load().unwrap().runs.is_empty(), "nothing reached the server later");

    // A working sync: on the server straight away.
    let rid = run_agent_synced(&a, &id, &mut || { w.sync(&a); Ok(()) }).unwrap();
    let runs = w.server().load().unwrap().runs;
    assert_eq!((runs.len(), runs[0].status.as_str(), json!(runs[0].id)), (1, "queued", rid));
}

#[test]
fn a_request_that_got_through_but_was_taken_back_comes_back() {
    let (w, a, id) = with_helper();
    let mut n = 0;
    // The server takes the request, but the reply is lost.
    let r = run_agent_synced(&a, &id, &mut || {
        n += 1;
        if n == 1 { w.sync(&a); return Ok(()); }
        let _ = sync_with(&a, SERVER, &mut |req| { w.hub.lock().unwrap().handle(req)?; Err("The reply was lost.".into()) });
        Err("The reply was lost.".into())
    });
    assert!(r.is_err() && a.load().unwrap().runs.is_empty());
    w.sync(&a);
    assert_eq!(a.load().unwrap().runs.len(), 1, "the server's copy is the record");
}

#[test]
fn answers_that_start_a_run_wait_too_and_others_do_not() {
    let (w, a, id) = with_helper();
    a.modify(|b| {
        for q in ["q1", "q2"] {
            b.questions.push(Question { id: q.into(), text: "It was missed.".into(), status: "open".into(), choices: vec![RUN_NOW.into(), "Skip it".into()], run_agent: id.clone(), ..Default::default() });
        }
        b.questions.push(Question { id: "q3".into(), text: "Plain".into(), status: "open".into(), ..Default::default() });
        Ok(())
    })
    .unwrap();
    let mut off = || Err("Couldn't reach the server.".to_string());
    assert!(answer_synced(&a, "q1", RUN_NOW, &mut off).unwrap_err().starts_with("Not started"));
    let b = a.load().unwrap();
    assert!(b.runs.is_empty() && b.questions.iter().find(|q| q.id == "q1").unwrap().status == "open", "still waiting, so it can be answered later");
    // These start nothing, so they're saved offline as before.
    answer_synced(&a, "q2", "Skip it", &mut off).unwrap();
    answer_synced(&a, "q3", RUN_NOW, &mut off).unwrap();
    assert!(a.load().unwrap().runs.is_empty());
    // With a working sync the answer stands and the run is asked for.
    answer_synced(&a, "q1", RUN_NOW, &mut || { w.sync(&a); Ok(()) }).unwrap();
    assert_eq!(a.load().unwrap().runs.len(), 1);
}
