//! Helper agents: setting one up on the desktop, asking for a run, the
//! runner recording it, memory merging, and the limits on an agent's key.

use board_core::agents;
use board_core::commands::agent_command;
use board_core::store::Store;
use board_core::sync::{sync_with, Hub};
use board_core::tools::{Ctx, Scope};
use serde_json::{json, Value};
use std::sync::Mutex;

const SERVER: &str = "https://board.test";

fn temp(name: &str) -> Store {
    // Tests run in parallel; a counter keeps two folders made at the same instant apart.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = format!("{}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let d = std::env::temp_dir().join(format!("pb-agents-{}-{n}-{name}", std::process::id()));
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
    /// A change made on the server itself, as the runner's calls are.
    fn on_server<R>(&self, f: impl FnOnce(&mut board_core::store::Board) -> Result<R, String>) -> R {
        let srv = self.server();
        let r = srv.modify(f).unwrap();
        self.hub.lock().unwrap().reconcile().unwrap();
        r
    }
}

fn setup() -> (World, Store, String) {
    let w = World::new();
    let pc = temp("pc");
    Ctx::scoped(pc.clone(), Scope::full()).call("add_item", &json!({"title": "Prism Statistics", "track": "software"})).unwrap();
    let id = agent_command(&pc, "add_summary_helper", &json!({}), "desktop").unwrap().as_str().unwrap().to_string();
    w.sync(&pc);
    (w, pc, id)
}

#[test]
fn helper_set_up_on_the_desktop_reaches_the_server() {
    let (w, _pc, id) = setup();
    let b = w.server().load().unwrap();
    let a = b.agents.iter().find(|a| a.id == id).unwrap();
    assert_eq!(a.name, "Weekly summary");
    assert_eq!(a.write_cards, vec![agents::HELPERS_CARD]);
    assert!(a.tools.contains(&"log_activity".to_string()) && !a.tools.contains(&"move_item".to_string()));
    assert_eq!(a.schedule.days, vec!["mon"]);
    assert!(b.get(agents::HELPERS_CARD).is_some(), "the Board helpers card came along");
    // Setting it up twice doesn't make a second one.
    let again = agent_command(&w.server(), "add_summary_helper", &json!({}), "web").unwrap();
    assert_eq!(again.as_str().unwrap(), id);
}

#[test]
fn run_asked_for_at_home_is_recorded_by_the_runner() {
    let (w, pc, id) = setup();
    let rid = agent_command(&pc, "run_agent", &json!({"id": id}), "desktop").unwrap().as_str().unwrap().to_string();
    // A second request while one waits is refused.
    assert!(agent_command(&pc, "run_agent", &json!({"id": id}), "desktop").is_err());
    w.sync(&pc);
    let view = agents::runner_view(&w.server().load().unwrap());
    let queued: Vec<&Value> = view["runs"].as_array().unwrap().iter().filter(|r| r["status"] == "queued").collect();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["id"], rid.as_str());

    // The runner starts and finishes it.
    let month = agents::eastern_now().format("%Y-%m").to_string();
    let started = format!("{month}-02T07:00:01-05:00");
    w.on_server(|b| agents::runner_record(b, &json!({"id": rid, "status": "running", "startedAt": started, "where": "cloud", "model": "claude-sonnet-5-5"})));
    w.on_server(|b| agents::runner_record(b, &json!({"id": rid, "status": "done", "startedAt": started, "endedAt": started, "where": "cloud", "estCost": 0.0734, "turns": 4, "outcome": "Wrote the summary.", "toolsUsed": ["board_summary", "log_activity"], "agentId": "someone-else"})));
    w.on_server(|b| agents::runner_notes(b, &id, &["Last week's summary mentioned Prism.".into()]));
    w.sync(&pc);

    let b = pc.load().unwrap();
    let r = b.runs.iter().find(|r| r.id == rid).unwrap();
    assert_eq!(r.status, "done");
    assert_eq!(r.est_cost, 0.07);
    assert_eq!(r.agent_id, id, "the runner can't move a run to another agent");
    assert_eq!(r.requested_where, "desktop");
    let (total, by) = agents::month_spend(&b, &month);
    assert_eq!(total, 0.07);
    assert_eq!(by[&id], 0.07);
    assert_eq!(b.agents[0].memory.len(), 1);
    assert_eq!(b.agents[0].memory[0].by, "agent");
}

#[test]
fn a_client_cannot_report_a_run_itself() {
    let (w, pc, id) = setup();
    pc.modify(|b| {
        b.runs.push(agents::AgentRun { id: "run-forged".into(), agent_id: id.clone(), trigger: "manual".into(), status: "done".into(), est_cost: -40.0, ..Default::default() });
        Ok(())
    })
    .unwrap();
    w.sync(&pc);
    assert!(w.server().load().unwrap().runs.is_empty());
}

#[test]
fn memory_keeps_notes_from_both_sides() {
    let (w, pc, id) = setup();
    // The agent notes something on the server; he adds a note at home before syncing.
    w.on_server(|b| agents::runner_notes(b, &id, &["From the agent".into()]));
    agent_command(&pc, "add_agent_note", &json!({"id": id, "text": "From the owner"}), "desktop").unwrap();
    // He also edits the instructions at home.
    let mut a = serde_json::to_value(&pc.load().unwrap().agents[0]).unwrap();
    a["instructions"] = json!("Keep it under 80 words.");
    agent_command(&pc, "save_agent", &json!({"agent": a}), "desktop").unwrap();
    w.sync(&pc);
    for s in [w.server(), pc.clone()] {
        let b = s.load().unwrap();
        let texts: Vec<&str> = b.agents[0].memory.iter().map(|n| n.text.as_str()).collect();
        assert!(texts.contains(&"From the agent") && texts.contains(&"From the owner"), "{texts:?}");
        assert_eq!(b.agents[0].instructions, "Keep it under 80 words.");
    }
    // A note he removes stays removed, even though the server still had it.
    let note = pc.load().unwrap().agents[0].memory.iter().find(|n| n.text == "From the agent").unwrap().id.clone();
    agent_command(&pc, "forget_agent_note", &json!({"id": id, "note": note}), "desktop").unwrap();
    w.sync(&pc);
    assert!(w.server().load().unwrap().agents[0].memory.iter().all(|n| n.id != note));
    let mirror = std::fs::read_to_string(pc.dir.join("agents").join(&id).join("memory.md")).unwrap();
    assert!(mirror.contains("From the owner") && !mirror.contains("From the agent"));
}

#[test]
fn spending_cap_is_the_latest_edit() {
    let (w, pc, _) = setup();
    assert_eq!(agents::monthly_cap(&pc.load().unwrap()), agents::DEFAULT_MONTHLY_CAP);
    agent_command(&pc, "set_agent_cap", &json!({"monthlyCap": 35.5}), "desktop").unwrap();
    w.sync(&pc);
    assert_eq!(agents::monthly_cap(&w.server().load().unwrap()), 35.5);
    assert!(agent_command(&pc, "set_agent_cap", &json!({"monthlyCap": -1}), "desktop").is_err());
}

#[test]
fn an_agent_key_reaches_only_its_tools_and_cards() {
    let (w, _pc, id) = setup();
    let b = w.server().load().unwrap();
    let a = b.agents.iter().find(|a| a.id == id).unwrap();
    let scope = agents::key_scope(a).scope();
    let mut ctx = Ctx::scoped(w.server(), scope.clone());
    // It reads everything and logs on its own card.
    assert!(ctx.call("get_item", &json!({"id": "prism-statistics"})).is_ok());
    assert!(ctx.call("log_activity", &json!({"id": agents::HELPERS_CARD, "text": "Weekly summary: quiet week."})).is_ok());
    // But it can't log on, move or change any other card, or add one.
    assert!(ctx.call("log_activity", &json!({"id": "prism-statistics", "text": "x"})).is_err());
    assert!(ctx.call("move_item", &json!({"id": agents::HELPERS_CARD, "stage": "build"})).is_err());
    assert!(ctx.call("add_item", &json!({"title": "x", "track": "software"})).is_err());
    // And the tool list it's shown has only its tools.
    let list = board_core::mcp::handle(&mut ctx, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}), false).unwrap();
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 5, "{names:?}");
    assert!(!names.contains(&"move_item"));
}

#[test]
fn removing_an_agent_syncs() {
    let (w, pc, id) = setup();
    agent_command(&pc, "remove_agent", &json!({"id": id}), "desktop").unwrap();
    w.sync(&pc);
    let view = agents::runner_view(&w.server().load().unwrap());
    assert!(view["agents"].as_array().unwrap().is_empty());
    assert!(agent_command(&w.server(), "run_agent", &json!({"id": id}), "web").is_err());
}

#[test]
fn a_social_agent_drafts_only_on_its_track_and_for_its_own_accounts() {
    let w = World::new();
    let pc = temp("pc");
    Ctx::scoped(pc.clone(), Scope::full()).call("add_item", &json!({"title": "Pucking Power Plays", "track": "fiction", "byline": "Rowan Vale"})).unwrap();
    let agent = json!({
        "name": "Social: Rowan Vale", "tracks": ["fiction", "products", "social"], "writeTracks": ["social"],
        "accounts": ["Rowan Vale author page", "@RowanVale"],
        "tools": ["list_items", "get_item", "get_answers", "add_item", "request_approval"],
        "schedule": {"days": ["sun"], "time": "08:15"}, "enabled": true,
    });
    let id = agent_command(&pc, "save_agent", &json!({"agent": agent}), "desktop").unwrap().as_str().unwrap().to_string();
    w.sync(&pc);
    let a = w.server().load().unwrap().agents.into_iter().find(|a| a.id == id).unwrap();
    let mut ctx = Ctx::scoped(w.server(), agents::key_scope(&a).scope());

    // It can't add a card outside Social, or change a fiction card.
    assert!(ctx.call("add_item", &json!({"title": "x", "track": "fiction"})).is_err());
    assert!(ctx.call("request_approval", &json!({"id": "pucking-power-plays", "from": "Social: Rowan Vale", "tool": "post", "account": "@RowanVale", "text": "x"})).is_err());
    // It drafts on Social, for its own account (case and spacing don't matter).
    ctx.call("add_item", &json!({"title": "Post draft: Rowan Vale, Tue", "track": "social", "stage": "drafted", "byline": "Rowan Vale"})).unwrap();
    let card = w.server().load().unwrap().projects.iter().find(|p| p.title.starts_with("Post draft")).unwrap().id.clone();
    let ok = ctx.call("request_approval", &json!({"id": card, "from": "Social: Rowan Vale", "tool": "post (draft only)", "account": " @rowanvale ", "text": "Pucking Power Plays is out now.", "when": "Tue 9:00 AM"})).unwrap();
    // But never for another identity's account.
    let err = ctx.call("request_approval", &json!({"id": card, "from": "Social: Rowan Vale", "tool": "post", "account": "@AuthorHandle", "text": "x"})).unwrap_err();
    assert!(err.contains("only ask approval for these accounts"), "{err}");

    // Deciding marks the card; nothing else happens.
    let aid = ok.split(|c: char| c.is_whitespace() || c == '.').find(|w| w.starts_with("a-")).unwrap().to_string();
    w.hub.lock().unwrap().reconcile().unwrap();
    w.sync(&pc);
    board_core::commands::decide_approval(&pc, &aid, "approve", "", "desktop").unwrap();
    let c = pc.load().unwrap().get(&card).unwrap().clone();
    assert_eq!(c.status, "Approved; waiting to be carried out.");
    assert!(c.log.last().unwrap().t.starts_with("Approved on the desktop: post (draft only), @rowanvale"), "{:?}", c.log);
    w.sync(&pc);
    assert_eq!(w.server().load().unwrap().get(&card).unwrap().status, "Approved; waiting to be carried out.");
}

#[test]
fn missed_run_notice_answered_run_it_now_queues_a_run_once() {
    let (w, pc, id) = setup();
    // The runner records the missed slot and posts its notice on the server.
    w.on_server(|b| agents::runner_record(b, &json!({"id": "run-m1", "agentId": id, "trigger": "schedule", "slot": "2026-11-16 07:00", "requestedAt": agents::now_stamp(), "where": "cloud", "status": "missed", "outcome": "Didn't run."})));
    let q = w.on_server(|b| board_core::inbox::ask_to_run(b, agents::HELPERS_CARD, "Agent runner", "Weekly summary didn't run. Run it now?", &id));
    assert_eq!(q.choices, vec![board_core::inbox::RUN_NOW, board_core::inbox::RUN_SKIP]);
    // Asking twice keeps one question.
    let q2 = w.on_server(|b| board_core::inbox::ask_to_run(b, agents::HELPERS_CARD, "Agent runner", "Weekly summary didn't run. Run it now?", &id));
    assert_eq!(q.id, q2.id);
    assert!(w.on_server(|b| Ok(board_core::inbox::ask_to_run(b, "", "Agent runner", "x", "agent-gone").is_err())));

    // The missed run survives as "missed" and reaches the desktop.
    w.sync(&pc);
    let b = pc.load().unwrap();
    assert_eq!(b.runs.iter().find(|r| r.id == "run-m1").unwrap().status, "missed");
    assert_eq!(b.questions.iter().find(|x| x.id == q.id).unwrap().run_agent, id, "the desktop copy knows which agent");

    // Answered on the desktop: a run is queued there and synced to the server.
    board_core::commands::answer_question(&pc, &q.id, board_core::inbox::RUN_NOW, "desktop").unwrap();
    w.sync(&pc);
    let srv = w.server().load().unwrap();
    let queued: Vec<_> = srv.runs.iter().filter(|r| r.agent_id == id && r.status == "queued").collect();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].trigger, "manual");
    assert_eq!(srv.questions.iter().find(|x| x.id == q.id).unwrap().status, "answered");
}

#[test]
fn missed_run_notice_on_the_web_and_skip() {
    let (w, _pc, id) = setup();
    let run_q = w.on_server(|b| board_core::inbox::ask_to_run(b, "", "Agent runner", "Missed one. Run it now?", &id));
    let skip_q = w.on_server(|b| board_core::inbox::ask_to_run(b, "", "Agent runner", "Missed another. Run it now?", &id));
    // "Skip it" queues nothing.
    board_core::commands::answer_question(&w.server(), &skip_q.id, board_core::inbox::RUN_SKIP, "web").unwrap();
    assert!(!w.server().load().unwrap().runs.iter().any(|r| r.status == "queued"));
    // "Run it now" on the web queues a run on the server copy.
    board_core::commands::answer_question(&w.server(), &run_q.id, board_core::inbox::RUN_NOW, "web").unwrap();
    let b = w.server().load().unwrap();
    let r = b.runs.iter().find(|r| r.status == "queued").unwrap();
    assert_eq!((r.agent_id.as_str(), r.requested_where.as_str()), (id.as_str(), "web"));
    // An ordinary question answered with the same words runs nothing.
    let plain = w.on_server(|b| board_core::inbox::ask(b, "", "A session", "Should I?", vec![]));
    w.on_server(|b| { b.runs.clear(); Ok(()) });
    board_core::commands::answer_question(&w.server(), &plain.id, board_core::inbox::RUN_NOW, "web").unwrap();
    assert!(w.server().load().unwrap().runs.is_empty());
}

#[test]
fn runner_view_reaches_back_a_week_across_the_month() {
    let (w, _pc, id) = setup();
    let five_days_ago = (agents::eastern_now() - chrono::Duration::days(5)).to_rfc3339();
    let month_ago = (agents::eastern_now() - chrono::Duration::days(40)).to_rfc3339();
    w.on_server(|b| agents::runner_record(b, &json!({"id": "run-recent", "agentId": id, "trigger": "schedule", "slot": "x", "requestedAt": five_days_ago, "startedAt": five_days_ago, "status": "done"})));
    w.on_server(|b| agents::runner_record(b, &json!({"id": "run-old", "agentId": id, "trigger": "schedule", "slot": "y", "requestedAt": month_ago, "startedAt": month_ago, "status": "done"})));
    let view = agents::runner_view(&w.server().load().unwrap());
    let ids: Vec<&str> = view["runs"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"run-recent"), "{ids:?}");
    assert!(!ids.contains(&"run-old"), "{ids:?}");
    assert_eq!(view["missedLookbackDays"], agents::MISSED_LOOKBACK_DAYS);
    assert!(view["agents"][0]["updatedAt"].as_str().is_some_and(|s| !s.is_empty()), "the runner needs to know when the agent was last changed");
}

#[test]
fn cold_card_check_asks_and_logs_but_never_removes_or_moves() {
    let (w, pc, _) = setup();
    Ctx::scoped(pc.clone(), Scope::full()).call("add_item", &json!({"title": "Old Novel", "track": "fiction"})).unwrap();
    let id = agent_command(&pc, "add_cold_check_helper", &json!({}), "desktop").unwrap().as_str().unwrap().to_string();
    assert_eq!(agent_command(&pc, "add_cold_check_helper", &json!({}), "desktop").unwrap().as_str().unwrap(), id, "set up once");
    w.sync(&pc);
    let b = w.server().load().unwrap();
    let a = b.agents.iter().find(|a| a.id == id).unwrap();
    assert_eq!(a.name, agents::COLD_CHECK_NAME);
    assert!(a.enabled);
    assert_eq!(a.schedule.days, vec!["mon"]);
    assert_eq!(a.schedule.time, "07:30");
    assert!(a.instructions.contains("never removes anything"));
    let mut tools = a.tools.clone();
    tools.sort();
    assert_eq!(tools, vec!["ask_owner", "board_summary", "get_answers", "get_item", "log_line"]);

    let mut ctx = Ctx::scoped(w.server(), agents::key_scope(a).scope());
    // It can ask about any card and log on it.
    assert!(ctx.call("ask_owner", &json!({"id": "old-novel", "from": agents::COLD_CHECK_NAME, "question": "Keep it going?", "choices": ["Keep going", "Park it", "Drop it"]})).is_ok());
    assert!(ctx.call("get_answers", &json!({"from": agents::COLD_CHECK_NAME})).unwrap().contains("Keep it going?"));
    let before = w.server().load().unwrap().get("old-novel").unwrap().clone();
    assert!(ctx.call("log_line", &json!({"id": "old-novel", "text": "Kept going after the cold card check."})).is_ok());
    let after = w.server().load().unwrap().get("old-novel").unwrap().clone();
    assert_eq!(after.log.len(), before.log.len() + 1);
    // A log line can't carry a next step, a status or a date with it.
    for extra in ["next", "status", "date"] {
        let mut v = json!({"id": "old-novel", "text": "x"});
        v[extra] = json!("2020-01-01");
        assert!(ctx.call("log_line", &v).is_err(), "{extra}");
        assert!(ctx.call("log_activity", &v).is_err(), "{extra}");
    }
    assert!(ctx.call("log_activity", &json!({"id": "old-novel", "text": "x"})).is_err());
    let now = w.server().load().unwrap().get("old-novel").unwrap().clone();
    assert_eq!((&now.next, &now.status, &now.stage, &now.title, now.log.len()), (&before.next, &before.status, &before.stage, &before.title, after.log.len()));
    // Keys that don't list their tools aren't offered it.
    assert!(!Scope::full().offers("log_line"));
    assert!(Ctx::scoped(w.server(), Scope::full()).call("log_line", &json!({"id": "old-novel", "text": "x"})).is_err());
    // And it can't change a card any other way.
    assert!(ctx.call("update_item", &json!({"id": "old-novel", "fields": {"title": "x"}})).is_err());
    assert!(ctx.call("move_item", &json!({"id": "old-novel", "stage": "out"})).is_err());
    assert!(ctx.call("add_item", &json!({"title": "x", "track": "fiction"})).is_err());
    assert!(ctx.call("remove_item", &json!({"id": "old-novel"})).is_err());
    assert!(w.server().load().unwrap().get("old-novel").is_some());
}
