//! Starts the real server and talks to it the way the desktop app, a
//! browser and an agent session do.

use board_core::store::{read_board_file, Store};
use board_core::sync::http;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::Duration;

const KEY: &str = "test-access-key-0123456789";
const RUNNER: &str = "test-runner-key-9876543210";

struct Running {
    child: Child,
    url: String,
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn temp(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = format!("{}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let d = std::env::temp_dir().join(format!("pb-http-{}-{n}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn start() -> Running {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let web = temp("web");
    std::fs::write(web.join("index.html"), "<!doctype html><title>board page</title>").unwrap();
    let hash: String = Sha256::digest(KEY.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let child = Command::new(env!("CARGO_BIN_EXE_production-board-server"))
        .args(["--data-dir", temp("data").to_str().unwrap(), "--web-dir", web.to_str().unwrap(), "--listen", &format!("127.0.0.1:{port}")])
        .env("PB_KEY_SHA256", hash)
        .env("PB_RUNNER_SHA256", Sha256::digest(RUNNER.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>())
        .spawn()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}");
    for _ in 0..100 {
        if ureq::get(&format!("{url}/health")).call().is_ok() {
            return Running { child, url };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("server didn't start");
}

fn seed_into(store: &Store) {
    let seed = read_board_file(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src-tauri/tests/fixtures/seed.json")).unwrap();
    store.modify(|b| {
        for it in seed.projects {
            b.put(it);
        }
        Ok(())
    })
    .unwrap();
}

fn status(r: Result<ureq::Response, ureq::Error>) -> u16 {
    match r {
        Ok(r) => r.status(),
        Err(ureq::Error::Status(c, _)) => c,
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn desktop_sync_agent_tools_and_web_sign_in() {
    let s = start();
    let url = s.url.clone();

    // Without the key nothing but the sign-in page is reachable.
    assert_eq!(status(ureq::post(&format!("{url}/api/sync")).send_json(json!({"since": 0, "push": []}))), 401);
    assert_eq!(status(ureq::post(&format!("{url}/mcp")).send_json(json!({}))), 401);
    assert!(http::sync(&Store { dir: temp("x") }, &url, "wrong-key").unwrap_err().contains("access key"));

    // Desktop A sends its board; desktop B pulls it.
    let a = Store { dir: temp("a") };
    let b = Store { dir: temp("b") };
    seed_into(&a);
    assert_eq!(http::sync(&a, &url, KEY).unwrap().sent, 67);
    assert_eq!(http::sync(&b, &url, KEY).unwrap().received, 67);

    // An agent session moves a card through the HTTP tools endpoint.
    let rpc = |body: Value| -> Value { ureq::post(&format!("{url}/mcp")).set("Authorization", &format!("Bearer {KEY}")).send_json(body).unwrap().into_json().unwrap() };
    let init = rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "production-board");
    let tools = rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    assert!(tools["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "move_item"));
    let moved = rpc(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "move_item", "arguments": {"id": "ichabod", "stage": "Editing"}}}));
    assert_eq!(moved["result"]["isError"], false, "{moved}");

    // Both desktops pick the move up.
    assert_eq!(http::sync(&a, &url, KEY).unwrap().received, 1);
    assert_eq!(http::sync(&b, &url, KEY).unwrap().received, 1);
    assert_eq!(b.load().unwrap().get("ichabod").unwrap().stage, "edit");

    // Web sign-in: no password yet, then one set from the desktop with the key.
    let login = |pw: &str| ureq::post(&format!("{url}/api/login")).set("Origin", &url).send_json(json!({"password": pw}));
    assert_eq!(status(login("whatever-password")), 409);
    assert!(http::post(&url, KEY, "/api/set-password", &json!({"password": "short"})).unwrap_err().contains("10 characters"));
    http::post(&url, KEY, "/api/set-password", &json!({"password": "a long web password"})).unwrap();
    assert_eq!(status(login("not the password")), 401);
    let ok = login("a long web password").unwrap();
    let cookie = ok.header("Set-Cookie").unwrap().split(';').next().unwrap().to_string();
    assert!(ok.header("Set-Cookie").unwrap().contains("HttpOnly"));

    // The page needs the session; the board commands work with it.
    let agent = ureq::AgentBuilder::new().redirects(0).build();
    assert_eq!(status(agent.get(&format!("{url}/")).call()), 302);
    let page = agent.get(&format!("{url}/")).set("Cookie", &cookie).call().unwrap().into_string().unwrap();
    assert!(page.contains("board page"));
    let board: Value = agent.post(&format!("{url}/api/call/load_board")).set("Cookie", &cookie).set("Origin", &url).send_json(json!({})).unwrap().into_json().unwrap();
    assert_eq!(board["projects"].as_array().unwrap().len(), 67);

    // A web edit syncs down to the desktop.
    agent.post(&format!("{url}/api/call/move_item")).set("Cookie", &cookie).set("Origin", &url).send_json(json!({"id": "ichabod", "track": "fiction", "stage": "prod"})).unwrap();
    assert_eq!(http::sync(&a, &url, KEY).unwrap().received, 1);
    assert_eq!(a.load().unwrap().get("ichabod").unwrap().stage, "prod");

    // Another site can't use the session to make changes.
    assert_eq!(status(agent.post(&format!("{url}/api/call/delete_item")).set("Cookie", &cookie).set("Origin", "https://evil.example").send_json(json!({"id": "ichabod"}))), 403);
    // Paths outside the web folder aren't served.
    assert_eq!(status(agent.get(&format!("{url}/../data/board.json")).set("Cookie", &cookie).call()), 404);
    assert_eq!(status(agent.get(&format!("{url}/.sync-state.json")).set("Cookie", &cookie).call()), 404);

    // Signing out ends the session.
    agent.post(&format!("{url}/api/logout")).set("Cookie", &cookie).send_json(json!({})).unwrap();
    assert_eq!(status(agent.post(&format!("{url}/api/call/load_board")).set("Cookie", &cookie).set("Origin", &url).send_json(json!({}))), 401);
}

#[test]
fn limited_access_keys() {
    let s = start();
    let url = s.url.clone();
    seed_into(&Store { dir: temp("seed") });
    let a = Store { dir: temp("a") };
    seed_into(&a);
    http::sync(&a, &url, KEY).unwrap();

    // Only the main key manages keys.
    let made = http::post(&url, KEY, "/api/keys/create", &json!({"name": "Notes tool", "write": false, "tracks": ["software", "Research"]})).unwrap();
    let ro = made["key"].as_str().unwrap().to_string();
    assert_eq!(made["tracks"], json!(["software", "research"]));
    assert!(http::post(&url, &ro, "/api/keys/list", &json!({})).is_err());
    assert!(http::post(&url, KEY, "/api/keys/create", &json!({"name": "", "tracks": []})).unwrap_err().contains("name"));
    assert!(http::post(&url, KEY, "/api/keys/create", &json!({"name": "x", "tracks": ["nope"]})).unwrap_err().contains("Unknown track"));
    let listed = http::post(&url, KEY, "/api/keys/list", &json!({})).unwrap();
    assert_eq!(listed["keys"].as_array().unwrap().len(), 1);
    assert!(listed.to_string().find("sha256").is_none(), "hashes stay on the server");

    // A limited key can't sync, set the password or use the web page's commands.
    assert!(http::sync(&Store { dir: temp("ro") }, &url, &ro).is_err());
    assert!(http::post(&url, &ro, "/api/set-password", &json!({"password": "a long web password"})).is_err());
    assert!(http::post(&url, &ro, "/api/call/delete_item", &json!({"id": "ichabod"})).is_err());

    // Ping says what the key covers.
    let ping = http::post(&url, &ro, "/api/ping", &json!({})).unwrap();
    assert_eq!(ping["items"], 17);
    assert_eq!(ping["access"]["write"], false);
    assert!(ping.get("passwordSet").is_none());

    // The tools show only its tracks and refuse changes.
    let rpc = |key: &str, id: u64, name: &str, args: Value| -> Value {
        ureq::post(&format!("{url}/mcp")).set("Authorization", &format!("Bearer {key}"))
            .send_json(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}))
            .unwrap().into_json::<Value>().unwrap()["result"].clone()
    };
    let tools: Value = ureq::post(&format!("{url}/mcp")).set("Authorization", &format!("Bearer {ro}")).send_json(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap().into_json().unwrap();
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"get_item") && !names.contains(&"move_item") && !names.contains(&"update_item"), "{names:?}");
    let list = rpc(&ro, 2, "list_items", json!({"include_finished": true}));
    let listed: Value = serde_json::from_str(list["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(listed["items"].as_array().unwrap().iter().all(|i| i["track"] == "software" || i["track"] == "research"));
    assert_eq!(rpc(&ro, 3, "get_item", json!({"id": "ichabod"}))["isError"], true, "fiction is out of scope");
    assert_eq!(rpc(&ro, 4, "get_item", json!({"id": "apa-paper-feedback"}))["isError"], false);
    let refused = rpc(&ro, 5, "log_activity", json!({"id": "apa-paper-feedback", "text": "x"}));
    assert_eq!(refused["isError"], true);
    assert!(refused["content"][0]["text"].as_str().unwrap().contains("only read"));

    // A key that may change cards still stays inside its tracks.
    let rw = http::post(&url, KEY, "/api/keys/create", &json!({"name": "Planner", "write": true, "tracks": ["software"]})).unwrap()["key"].as_str().unwrap().to_string();
    assert_eq!(rpc(&rw, 6, "log_activity", json!({"id": "apa-paper-feedback", "text": "Linked the spec", "next": "Review the spec"}))["isError"], false);
    assert_eq!(rpc(&rw, 7, "update_item", json!({"id": "apa-paper-feedback", "fields": {"add_links": ["Spec | https://example.org/spec"]}}))["isError"], false);
    assert_eq!(rpc(&rw, 8, "move_item", json!({"id": "apa-paper-feedback", "track": "fiction", "stage": "plot"}))["isError"], true);
    assert_eq!(rpc(&rw, 9, "add_item", json!({"title": "Out of scope", "track": "teaching"}))["isError"], true);
    assert_eq!(rpc(&rw, 10, "add_item", json!({"title": "Brain adapter", "track": "software"}))["isError"], false);
    assert_eq!(rpc(&rw, 11, "update_item", json!({"id": "ichabod", "fields": {"next": "x"}}))["isError"], true);

    // The change feed: from zero it lists everything in scope; later, only what changed.
    let all = http::post(&url, &ro, "/api/changes", &json!({"since": 0})).unwrap();
    assert_eq!(all["changes"].as_array().unwrap().len(), 18);
    let seq = all["seq"].as_u64().unwrap();
    rpc(&rw, 12, "update_item", json!({"id": "brain-adapter", "fields": {"next": "Draft the contract"}}));
    rpc(KEY, 13, "update_item", json!({"id": "ichabod", "fields": {"next": "Not for the notes tool"}}));
    let later = http::post(&url, &ro, "/api/changes", &json!({"since": seq})).unwrap();
    let ch = later["changes"].as_array().unwrap();
    assert_eq!(ch.len(), 1, "{later}");
    assert_eq!(ch[0]["item"]["next"], "Draft the contract");

    // Deletions in scope show up as null; the desktop gets the links too.
    let a_seq = http::sync(&a, &url, KEY).unwrap();
    assert!(a_seq.received >= 3);
    assert_eq!(a.load().unwrap().get("apa-paper-feedback").unwrap().links, vec!["Spec | https://example.org/spec".to_string()]);
    a.modify(|b| { b.remove("brain-adapter"); Ok(()) }).unwrap();
    http::sync(&a, &url, KEY).unwrap();
    let after = http::post(&url, &ro, "/api/changes", &json!({"since": later["seq"]})).unwrap();
    assert_eq!(after["changes"][0]["id"], "brain-adapter");
    assert!(after["changes"][0]["item"].is_null());

    // Revoking a key shuts it out at once.
    let id = http::post(&url, KEY, "/api/keys/list", &json!({})).unwrap()["keys"][0]["id"].as_str().unwrap().to_string();
    http::post(&url, KEY, "/api/keys/revoke", &json!({"id": id})).unwrap();
    assert!(http::post(&url, &ro, "/api/ping", &json!({})).is_err());
    assert_eq!(status(ureq::post(&format!("{url}/mcp")).set("Authorization", &format!("Bearer {ro}")).send_json(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))), 401);
}

fn post(url: &str, key: &str, body: Value) -> Result<Value, (u16, String)> {
    match ureq::post(url).set("Authorization", &format!("Bearer {key}")).send_json(body) {
        Ok(r) => Ok(r.into_json().unwrap()),
        Err(ureq::Error::Status(c, r)) => Err((c, r.into_string().unwrap_or_default())),
        Err(e) => panic!("{e}"),
    }
}

fn tool(url: &str, key: &str, name: &str, args: Value) -> (bool, String) {
    let v = post(&format!("{url}/mcp"), key, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
    (v["result"]["isError"].as_bool().unwrap_or(false), v["result"]["content"][0]["text"].as_str().unwrap_or("").to_string())
}

#[test]
fn agent_runner_reads_agents_records_runs_and_gets_its_keys() {
    let s = start();
    let url = s.url.clone();
    let pc = Store { dir: temp("pc") };
    seed_into(&pc);
    let aid = board_core::commands::agent_command(&pc, "add_summary_helper", &json!({}), "desktop").unwrap().as_str().unwrap().to_string();
    http::sync(&pc, &url, KEY).unwrap();

    // Each key reaches only its own part of the server.
    assert_eq!(post(&format!("{url}/api/runner/poll"), KEY, json!({})).unwrap_err().0, 401);
    assert_eq!(post(&format!("{url}/api/sync"), RUNNER, json!({"since": 0, "push": []})).unwrap_err().0, 403);
    assert_eq!(post(&format!("{url}/mcp"), RUNNER, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap_err().0, 401);

    // The runner sees the agent and gets a key made just for it, once.
    let p = post(&format!("{url}/api/runner/poll"), RUNNER, json!({"version": "test", "have": {}})).unwrap();
    assert_eq!(p["agents"].as_array().unwrap().len(), 1);
    assert_eq!(p["monthlyCap"], 50.0);
    let nk = &p["newKeys"][&aid];
    let (kid, akey) = (nk["keyId"].as_str().unwrap().to_string(), nk["key"].as_str().unwrap().to_string());
    let p2 = post(&format!("{url}/api/runner/poll"), RUNNER, json!({"have": {aid.clone(): kid.clone()}})).unwrap();
    assert!(p2["newKeys"].as_object().unwrap().is_empty());
    assert_eq!(p2["agents"][0]["keyId"], kid.as_str());
    // Agent keys aren't in the owner's list of keys for other tools.
    assert!(post(&format!("{url}/api/keys/list"), KEY, json!({})).unwrap()["keys"].as_array().unwrap().is_empty());

    // The agent's key offers only its tools and writes only to its card.
    let list = post(&format!("{url}/mcp"), &akey, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap();
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 5);
    assert!(!tool(&url, &akey, "log_activity", json!({"id": "board-helpers", "text": "Summary: quiet week."})).0);
    let other = pc.load().unwrap().projects.iter().find(|p| p.id != "board-helpers").unwrap().id.clone();
    assert!(tool(&url, &akey, "log_activity", json!({"id": other, "text": "x"})).0);
    assert!(tool(&url, &akey, "move_item", json!({"id": "board-helpers", "stage": "build"})).0);

    // The cold card check's key can add a log line but not set a next step.
    let cid = board_core::commands::agent_command(&pc, "add_cold_check_helper", &json!({}), "desktop").unwrap().as_str().unwrap().to_string();
    http::sync(&pc, &url, KEY).unwrap();
    let pk = post(&format!("{url}/api/runner/poll"), RUNNER, json!({"have": {aid.clone(): kid.clone()}})).unwrap();
    let ckey = pk["newKeys"][&cid]["key"].as_str().unwrap().to_string();
    let list = post(&format!("{url}/mcp"), &ckey, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap();
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"log_line") && !names.contains(&"log_activity"), "{names:?}");
    assert!(tool(&url, &ckey, "log_line", json!({"id": "board-helpers", "text": "x", "next": "Overwritten"})).0);
    assert!(tool(&url, &ckey, "log_activity", json!({"id": "board-helpers", "text": "x", "status": "Overwritten"})).0);
    assert!(!tool(&url, &ckey, "log_line", json!({"id": "board-helpers", "text": "Kept going after the cold card check."})).0);

    // The API key: checked, held until the runner confirms, never shown back.
    assert_eq!(post(&format!("{url}/api/agents/api-key"), KEY, json!({"key": "short"})).unwrap_err().0, 400);
    let st = post(&format!("{url}/api/agents/api-key"), KEY, json!({"key": "test-api-key-0000000000000000"})).unwrap();
    assert_eq!(st["keyWaiting"], true);
    assert!(!st.to_string().contains("test-api-key"));
    let p3 = post(&format!("{url}/api/runner/poll"), RUNNER, json!({"have": {aid.clone(): kid.clone()}})).unwrap();
    assert_eq!(p3["apiKey"]["set"], "test-api-key-0000000000000000");
    let stamp = p3["apiKey"]["stamp"].as_str().unwrap().to_string();
    let p4 = post(&format!("{url}/api/runner/poll"), RUNNER, json!({"have": {aid.clone(): kid.clone()}, "apiKeySet": true, "apiKeySetAt": stamp, "apiKeyStamp": stamp})).unwrap();
    assert!(p4.get("apiKey").is_none());
    let st = post(&format!("{url}/api/agents/status"), KEY, json!({})).unwrap();
    assert_eq!((st["keyWaiting"].as_bool(), st["apiKeySet"].as_bool(), st["online"].as_bool()), (Some(false), Some(true), Some(true)));

    // A run asked for at home goes to the runner, which records it.
    let rid = board_core::commands::agent_command(&pc, "run_agent", &json!({"id": aid}), "desktop").unwrap().as_str().unwrap().to_string();
    http::sync(&pc, &url, KEY).unwrap();
    let p5 = post(&format!("{url}/api/runner/poll"), RUNNER, json!({"have": {aid.clone(): kid.clone()}})).unwrap();
    assert!(p5["runs"].as_array().unwrap().iter().any(|r| r["id"] == rid.as_str() && r["status"] == "queued"));
    let at = board_core::agents::now_stamp();
    post(&format!("{url}/api/runner/run"), RUNNER, json!({"run": {"id": rid, "status": "done", "startedAt": at, "endedAt": at, "where": "cloud", "estCost": 0.04, "outcome": "Wrote the summary."}})).unwrap();
    post(&format!("{url}/api/runner/notes"), RUNNER, json!({"agentId": aid, "notes": ["Prism moved to Working build."]})).unwrap();
    post(&format!("{url}/api/runner/notice"), RUNNER, json!({"text": "The monthly cap is reached.", "cardId": "board-helpers"})).unwrap();
    // A missed run: the notice offers Run it now, tied to the agent.
    assert_eq!(p5["missedLookbackDays"], 7);
    post(&format!("{url}/api/runner/notice"), RUNNER, json!({"text": "Weekly summary didn't run. Run it now?", "cardId": "board-helpers", "runAgent": aid})).unwrap();
    assert!(post(&format!("{url}/api/runner/notice"), RUNNER, json!({"text": "x", "runAgent": "agent-nobody"})).is_err());
    http::sync(&pc, &url, KEY).unwrap();
    let missed = pc.load().unwrap().questions.into_iter().find(|q| q.text.starts_with("Weekly summary didn't run")).unwrap();
    assert_eq!((missed.run_agent.as_str(), missed.choices.len()), (aid.as_str(), 2));
    let b = pc.load().unwrap();
    let r = b.runs.iter().find(|r| r.id == rid).unwrap();
    assert_eq!((r.status.as_str(), r.est_cost), ("done", 0.04));
    assert_eq!(b.agents[0].memory[0].text, "Prism moved to Working build.");
    assert!(b.questions.iter().any(|q| q.from == "Agent runner" && q.card_id == "board-helpers"));
    assert!(b.get("board-helpers").unwrap().log.iter().any(|l| l.t.contains("quiet week")));

    // Removing the agent revokes its key at the next poll.
    board_core::commands::agent_command(&pc, "remove_agent", &json!({"id": aid}), "desktop").unwrap();
    http::sync(&pc, &url, KEY).unwrap();
    post(&format!("{url}/api/runner/poll"), RUNNER, json!({"have": {aid.clone(): kid.clone()}})).unwrap();
    assert_eq!(post(&format!("{url}/mcp"), &akey, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap_err().0, 401);
}

#[test]
fn images_scheduler_key_and_reports() {
    let s = start();
    let url = s.url.clone();
    // A tiny PNG: the signature plus a few bytes is enough for the check.
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(b"rest-of-image");
    let up = |key: &str, body: &[u8]| ureq::post(&format!("{url}/api/media/upload")).set("Authorization", &format!("Bearer {key}")).set("X-Name", "Ice%20and%20Embers%20cover").set("X-Tags", "Rowan%20Vale").send_bytes(body);
    // Not an image, no key, or the runner's key: refused.
    assert_eq!(status(up(KEY, b"<svg onload=alert(1)>")), 400);
    assert_eq!(status(up("wrong", &png)), 401);
    assert_eq!(status(up(RUNNER, &png)), 403);
    let m: Value = up(KEY, &png).unwrap().into_json().unwrap();
    assert_eq!(m["name"], "Ice and Embers cover");
    assert_eq!(m["tags"][0], "Rowan Vale");
    let id = m["id"].as_str().unwrap().to_string();
    // The same file again is the same item.
    let again: Value = up(KEY, &png).unwrap().into_json().unwrap();
    assert_eq!(again["id"], id.as_str());
    // The main key and the runner can fetch it, as the image itself.
    let r = ureq::get(&format!("{url}/api/media/{id}")).set("Authorization", &format!("Bearer {KEY}")).call().unwrap();
    assert_eq!(r.header("Content-Type"), Some("image/png"));
    let r = ureq::post(&format!("{url}/api/runner/media")).set("Authorization", &format!("Bearer {RUNNER}")).send_json(json!({"id": id})).unwrap();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut r.into_reader(), &mut bytes).unwrap();
    assert_eq!(bytes, png);
    assert_eq!(status(ureq::get(&format!("{url}/api/media/../board.json")).set("Authorization", &format!("Bearer {KEY}")).call()), 404);

    // The scheduler's key is handed over like the API key, and never shown.
    let st = post(&format!("{url}/api/agents/api-key"), KEY, json!({"kind": "scheduler", "key": "scheduler-key-0000000000000000"})).unwrap();
    assert_eq!(st["schedulerKeyWaiting"], true);
    assert!(!st.to_string().contains("scheduler-key-0"));
    let p = post(&format!("{url}/api/runner/poll"), RUNNER, json!({"have": {}})).unwrap();
    assert_eq!(p["schedulerKey"]["set"], "scheduler-key-0000000000000000");
    assert!(p.get("apiKey").is_none());
    let stamp = p["schedulerKey"]["stamp"].as_str().unwrap().to_string();
    post(&format!("{url}/api/runner/poll"), RUNNER, json!({"schedulerKeySet": true, "schedulerKeyStamp": stamp})).unwrap();
    post(&format!("{url}/api/runner/accounts"), RUNNER, json!({"accounts": [{"id": "acct-1", "platform": "TWITTER", "displayName": "Rowan", "username": "RowanVale", "status": "active", "token": "secret-not-kept"}]})).unwrap();
    let st = post(&format!("{url}/api/agents/status"), KEY, json!({})).unwrap();
    assert_eq!((st["schedulerKeySet"].as_bool(), st["schedulerKeyWaiting"].as_bool()), (Some(true), Some(false)));
    assert_eq!(st["schedulerAccounts"][0]["username"], "RowanVale");
    assert!(!st.to_string().contains("secret-not-kept"));

    // A report on an approval that isn't approved is refused.
    assert_eq!(post(&format!("{url}/api/runner/report"), RUNNER, json!({"id": "a-none", "event": "scheduled"})).unwrap_err().0, 400);
}
