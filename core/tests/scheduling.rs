//! Approved posts: images from the library, the exact time, and the runner
//! reporting what happened. Nothing here sends anything; it checks the
//! records the runner relies on.

use board_core::agents;
use board_core::commands::{agent_command, answer_question, decide_approval};
use board_core::inbox::{self, SCHEDULE_TOOL};
use board_core::media;
use board_core::store::Store;
use board_core::sync::{sync_with, Hub};
use board_core::tools::{Ctx, Scope};
use serde_json::json;
use std::sync::Mutex;

const SERVER: &str = "https://board.test";

fn temp(name: &str) -> Store {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = format!("{}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let d = std::env::temp_dir().join(format!("pb-sched-{}-{n}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    Store { dir: d }
}

struct World {
    hub: Mutex<Hub>,
}

impl World {
    fn sync(&self, client: &Store) {
        sync_with(client, SERVER, &mut |req| self.hub.lock().unwrap().handle(req)).unwrap();
    }
    fn server(&self) -> Store {
        self.hub.lock().unwrap().store.clone()
    }
    fn on_server<R>(&self, f: impl FnOnce(&mut board_core::store::Board) -> Result<R, String>) -> Result<R, String> {
        let r = self.server().modify(f);
        self.hub.lock().unwrap().reconcile().unwrap();
        r
    }
}

/// A server with two covers, one per pen name, and a Rowan Vale agent.
fn setup() -> (World, Store, Ctx, String) {
    let w = World { hub: Mutex::new(Hub::open(temp("server")).unwrap()) };
    let pc = temp("pc");
    let rowan = "a".repeat(64);
    let jason = "b".repeat(64);
    w.on_server(|b| {
        media::add(b, &rowan, "png", "image/png", 10, "Ice and Embers cover", &["Rowan Vale".into()], "desktop")?;
        media::add(b, &jason, "jpg", "image/jpeg", 10, "Second Season cover", &["Jason Wrench".into()], "desktop")?;
        Ok(())
    })
    .unwrap();
    Ctx::scoped(pc.clone(), Scope::full()).call("add_item", &json!({"title": "Post draft: Rowan Vale", "track": "social", "stage": "drafted", "byline": "Rowan Vale"})).unwrap();
    let agent = json!({
        "name": "Social: Rowan Vale", "tracks": ["social"], "writeTracks": ["social"], "accounts": ["@RowanVale"],
        "postTo": {"@RowanVale": "acct-123"}, "mediaTags": ["Rowan Vale"],
        "tools": ["list_media", "request_approval"], "enabled": true,
    });
    let id = agent_command(&pc, "save_agent", &json!({"agent": agent}), "desktop").unwrap().as_str().unwrap().to_string();
    w.sync(&pc);
    let a = w.server().load().unwrap().agents.into_iter().find(|a| a.id == id).unwrap();
    assert_eq!(a.post_to["@RowanVale"], "acct-123");
    let ctx = Ctx::scoped(w.server(), agents::key_scope(&a).scope());
    (w, pc, ctx, "post-draft-rowan-vale".to_string())
}

fn ask(ctx: &mut Ctx, card: &str, extra: serde_json::Value) -> Result<String, String> {
    let mut args = json!({"id": card, "from": "Social: Rowan Vale", "tool": SCHEDULE_TOOL, "account": "@RowanVale", "text": "Ice and Embers is out now.", "when": "Tue Nov 17, 9:00 AM", "at": "2026-11-17T09:00:00-05:00"});
    for (k, v) in extra.as_object().unwrap() {
        args[k] = v.clone();
    }
    ctx.call("request_approval", &args).map(|t| t.split(|c: char| c.is_whitespace() || c == '.').find(|w| w.starts_with("a-")).unwrap().to_string())
}

#[test]
fn an_agent_sees_and_attaches_only_its_own_images() {
    let (_w, _pc, mut ctx, card) = setup();
    let list = ctx.call("list_media", &json!({})).unwrap();
    assert!(list.contains("Ice and Embers cover") && !list.contains("Second Season"), "{list}");
    let theirs = format!("img-{}", &"b".repeat(12));
    let mine = format!("img-{}", &"a".repeat(12));
    assert!(ask(&mut ctx, &card, json!({"images": [theirs]})).unwrap_err().contains("can't use image"));
    assert!(ask(&mut ctx, &card, json!({"images": [mine]})).is_ok());
    // A post to schedule needs its exact time, and a real one.
    assert!(ask(&mut ctx, &card, json!({"at": ""})).unwrap_err().contains("needs \"at\""));
    assert!(ask(&mut ctx, &card, json!({"at": "Tuesday morning"})).unwrap_err().contains("exact date and time"));
}

#[test]
fn approved_post_goes_through_sending_scheduled_and_posted() {
    let (w, pc, mut ctx, card) = setup();
    let aid = ask(&mut ctx, &card, json!({"images": [format!("img-{}", &"a".repeat(12))]})).unwrap();
    w.hub.lock().unwrap().reconcile().unwrap();
    w.sync(&pc);

    // Nothing to send until he approves.
    assert!(inbox::runner_sends(&w.server().load().unwrap()).is_empty());
    assert!(w.on_server(|b| inbox::runner_report(b, &aid, "sending", "", "", "")).is_err());

    // He swaps the image off, edits the text, then approves at home.
    agent_command(&pc, "set_approval_images", &json!({"id": aid, "images": []}), "desktop").unwrap();
    decide_approval(&pc, &aid, "edit", "Ice and Embers is out now. Go get it!", "desktop").unwrap();
    decide_approval(&pc, &aid, "approve", "", "desktop").unwrap();
    w.sync(&pc);
    let sends = inbox::runner_sends(&w.server().load().unwrap());
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0]["text"], "Ice and Embers is out now. Go get it!");
    assert_eq!(sends[0]["images"], json!([]));
    assert_eq!(sends[0]["at"], "2026-11-17T09:00:00-05:00");

    // The runner marks it before sending, then reports it scheduled.
    w.on_server(|b| inbox::runner_report(b, &aid, "sending", "", "", "")).unwrap();
    w.on_server(|b| inbox::runner_report(b, &aid, "scheduled", "Scheduled for Tue Nov 17, 9:00 AM.", "post_xyz", "")).unwrap();
    assert!(w.on_server(|b| inbox::runner_report(b, &aid, "scheduled", "again", "post_2", "")).is_err(), "only once");
    w.sync(&pc);
    // The home copy took the server's: still done after a sync that sends nothing new.
    w.sync(&pc);
    for s in [w.server(), pc.clone()] {
        let b = s.load().unwrap();
        let a = b.approvals.iter().find(|a| a.id == aid).unwrap();
        assert_eq!((a.status.as_str(), a.external_id.as_str()), ("done", "post_xyz"), "a sent post never goes back to open");
        assert_eq!(b.get(&card).unwrap().stage, "scheduled");
    }
    // Still listed so the runner can watch for it going live; then Posted.
    assert_eq!(inbox::runner_sends(&w.server().load().unwrap())[0]["status"], "done");
    w.on_server(|b| inbox::runner_report(b, &aid, "posted", "", "", "https://example.org/p/1")).unwrap();
    let b = w.server().load().unwrap();
    assert_eq!(b.get(&card).unwrap().stage, "posted");
    assert!(b.get(&card).unwrap().log.iter().any(|l| l.t.contains("https://example.org/p/1")));
    assert!(inbox::runner_sends(&b).is_empty());
}

#[test]
fn a_declined_post_is_never_sent_and_a_client_cannot_fake_a_send() {
    let (w, pc, mut ctx, card) = setup();
    let aid = ask(&mut ctx, &card, json!({})).unwrap();
    w.hub.lock().unwrap().reconcile().unwrap();
    w.sync(&pc);
    decide_approval(&pc, &aid, "decline", "Not this week.", "desktop").unwrap();
    w.sync(&pc);
    assert!(inbox::runner_sends(&w.server().load().unwrap()).is_empty());
    assert!(w.on_server(|b| inbox::runner_report(b, &aid, "scheduled", "", "x", "")).is_err());

    // A new approval arriving already marked sent becomes a failure, not a send.
    pc.modify(|b| {
        let mut a = b.approvals[0].clone();
        a.id = "a-forged".into();
        a.status = "done".into();
        b.approvals.push(a);
        Ok(())
    })
    .unwrap();
    w.sync(&pc);
    let b = w.server().load().unwrap();
    let f = b.approvals.iter().find(|a| a.id == "a-forged").unwrap();
    assert_eq!(f.status, "failed");
}

#[test]
fn library_items_are_made_only_by_the_server_and_edits_sync() {
    let (w, pc, _ctx, _card) = setup();
    let id = format!("img-{}", &"a".repeat(12));
    agent_command(&pc, "update_media", &json!({"id": id, "name": "Ice and Embers, front cover", "tags": ["Rowan Vale", "covers"]}), "desktop").unwrap();
    pc.modify(|b| {
        b.media.push(media::MediaItem { id: "img-made-at-home".into(), file: "x".into(), ..Default::default() });
        Ok(())
    })
    .unwrap();
    w.sync(&pc);
    let b = w.server().load().unwrap();
    let m = b.media.iter().find(|m| m.id == id).unwrap();
    assert_eq!(m.name, "Ice and Embers, front cover");
    assert_eq!(m.tags, vec!["Rowan Vale", "covers"]);
    assert!(b.media.iter().all(|m| m.id != "img-made-at-home"));
}

#[test]
fn failed_posts_share_one_notice() {
    let (w, pc, mut ctx, card) = setup();
    let ids: Vec<String> = (0..3).map(|i| ask(&mut ctx, &card, json!({"text": format!("Post {i}")})).unwrap()).collect();
    w.hub.lock().unwrap().reconcile().unwrap();
    w.sync(&pc);
    for id in &ids {
        decide_approval(&pc, id, "approve", "", "desktop").unwrap();
    }
    w.sync(&pc);
    for id in &ids {
        w.on_server(|b| inbox::runner_report(b, id, "failed", "The account needs reconnecting.", "", "")).unwrap();
    }
    let open = |b: &board_core::store::Board| b.questions.iter().filter(|q| q.is_open()).cloned().collect::<Vec<_>>();
    let b = w.server().load().unwrap();
    let qs = open(&b);
    assert_eq!(qs.len(), 1, "one notice, not one per post");
    assert_eq!(qs[0].text.lines().filter(|l| l.starts_with("- ")).count(), 3);
    assert_eq!(qs[0].choices, vec!["OK".to_string()]);

    // The desktop sees the grown notice, and once it's acknowledged the next
    // failure starts a fresh one.
    w.sync(&pc);
    assert_eq!(open(&pc.load().unwrap())[0].text, qs[0].text);
    answer_question(&pc, &qs[0].id, "OK", "desktop").unwrap();
    w.sync(&pc);
    let more = ask(&mut ctx, &card, json!({"text": "Post 9"})).unwrap();
    w.hub.lock().unwrap().reconcile().unwrap();
    w.sync(&pc);
    decide_approval(&pc, &more, "approve", "", "desktop").unwrap();
    w.sync(&pc);
    w.on_server(|b| inbox::runner_report(b, &more, "failed", "Rate limited.", "", "")).unwrap();
    let qs = open(&w.server().load().unwrap());
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].text.lines().filter(|l| l.starts_with("- ")).count(), 1);
}
