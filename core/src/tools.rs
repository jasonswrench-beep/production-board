//! Board tools shared by the MCP server and the built-in assistant.
//!
//! In direct mode a write goes straight to the board file. In staged mode
//! (used by the assistant panel) writes are applied to an in-memory copy so
//! later reads see them, and recorded as pending changes for the app to apply
//! or put in front of the user for confirmation.

use crate::inbox::{self, Action};
use crate::lists;
use crate::model::{self, Item, TRACKS};
use crate::ops::{self, Op, Pending};
use crate::store::{Board, Store};
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::PathBuf;

/// What a caller may see and do. The owner's own sessions have full access;
/// an access key made for another tool can be limited to reading and to
/// some tracks. A helper agent's key can also be limited to some tools and
/// to changing only some cards.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scope {
    pub read_only: bool,
    /// None means every track.
    pub tracks: Option<Vec<String>>,
    /// Cards it may change; None means any card it can see.
    pub write_cards: Option<Vec<String>>,
    /// Tools it may call; None means every tool.
    pub tools: Option<Vec<String>>,
    /// Tracks it may change or add cards on; None means every track it can see.
    pub write_tracks: Option<Vec<String>>,
    /// Accounts it may ask approval to act on; None means any.
    pub accounts: Option<Vec<String>>,
    /// Image tags it may use; None means every image.
    pub media_tags: Option<Vec<String>>,
}

impl Scope {
    pub fn full() -> Scope {
        Scope::default()
    }
    pub fn is_full(&self) -> bool {
        !self.read_only && self.tracks.is_none() && self.write_cards.is_none() && self.tools.is_none() && self.write_tracks.is_none() && self.accounts.is_none() && self.media_tags.is_none()
    }
    pub fn offers(&self, tool: &str) -> bool {
        if tool == LOG_LINE && self.tools.is_none() {
            return false;
        }
        (!self.read_only || READ_TOOLS.contains(&tool)) && self.tools.as_ref().is_none_or(|t| t.iter().any(|x| x == tool))
    }
    fn check_card(&self, id: &str) -> Result<(), String> {
        match &self.write_cards {
            Some(c) if !c.iter().any(|x| x == id) => Err("This access key can't change that card.".into()),
            _ => Ok(()),
        }
    }
    fn check_write_track(&self, track: &str) -> Result<(), String> {
        match &self.write_tracks {
            Some(t) if !t.iter().any(|x| x == track) => Err(format!("This access key can't change cards on the {} track.", model::track(track).map(|t| t.label).unwrap_or(track))),
            _ => Ok(()),
        }
    }
    fn check_account(&self, account: &str) -> Result<(), String> {
        let norm = |s: &str| s.trim().to_lowercase();
        match &self.accounts {
            Some(a) if !a.iter().any(|x| norm(x) == norm(account)) => Err(format!("This access key can only ask approval for these accounts: {}.", a.join(", "))),
            _ => Ok(()),
        }
    }
    pub fn allows(&self, track: &str) -> bool {
        self.tracks.as_ref().is_none_or(|t| t.iter().any(|x| x == track))
    }
    fn check_track(&self, track: &str) -> Result<(), String> {
        if self.allows(track) {
            Ok(())
        } else {
            Err(format!("This access key doesn't cover the {} track.", model::track(track).map(|t| t.label).unwrap_or(track)))
        }
    }
}

/// Tools that only read the board.
pub const READ_TOOLS: &[&str] = &["board_summary", "list_items", "get_item", "list_tracks", "get_answers", "list_media"];

/// A narrower log_activity, for keys that may add log lines and change
/// nothing else on a card. Offered only to keys that list their tools.
pub const LOG_LINE: &str = "log_line";

pub struct ToolDef {
    pub name: &'static str,
    pub description: String,
    pub schema: Value,
}

fn track_keys() -> Vec<&'static str> {
    TRACKS.iter().map(|t| t.key).collect()
}

fn field_props() -> Value {
    json!({
        "title": {"type": "string"},
        "kind": {"type": "string", "description": "What it is, e.g. \"M/M hockey romance\" or \"desktop tool\""},
        "byline": {"type": "string", "description": "Pen name or author name it is published under"},
        "words": {"type": "string", "description": "Length in words, free text, e.g. \"68k words, 27 chapters\""},
        "status": {"type": "string", "description": "Where it stands, one or two sentences"},
        "next": {"type": "string", "description": "The next concrete step"},
        "open": {"type": "array", "items": {"type": "string"}, "description": "Decisions waiting on the owner. Replaces the whole list."},
        "decisions": {"type": "array", "items": {"type": "string"}, "description": "Standing decisions a new work session must not reopen. Replaces the whole list."},
        "files": {"type": "string", "description": "Where the files live: folder path and which computer"},
        "links": {"type": "array", "items": {"type": "string"}, "description": "Pointers to related records elsewhere (notes, decisions, sources, repositories), one per entry: a web address or \"label | address\". Replaces the whole list."},
        "dueLabel": {"type": "string", "description": "What the due date is for, e.g. \"Release day\""},
        "dueDate": {"type": "string", "description": "Due date as YYYY-MM-DD, or \"\" to clear"},
        "touched": {"type": "string", "description": "Date last worked on, YYYY-MM-DD"}
    })
}

pub fn tool_defs(staged: bool) -> Vec<ToolDef> {
    let tracks = TRACKS.iter().map(|t| format!("{} ({}): {}", t.key, t.label, t.stages.iter().map(|s| s.0).collect::<Vec<_>>().join(" > "))).collect::<Vec<_>>().join("; ");
    let mut update_props = field_props();
    let up = update_props.as_object_mut().unwrap();
    up.insert("add_open".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Append decisions waiting on the owner"}));
    up.insert("resolve_open".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Remove open decisions that have been settled (exact or unique partial text). Usually also add_decisions with the outcome."}));
    up.insert("add_decisions".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Append standing decisions"}));
    up.insert("add_links".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Append links (duplicates are skipped)"}));
    up.insert("remove_links".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Remove links (exact or unique partial text)"}));

    let mut add_props = field_props();
    let ap = add_props.as_object_mut().unwrap();
    ap.insert("track".into(), json!({"type": "string", "enum": track_keys()}));
    ap.insert("stage".into(), json!({"type": "string", "description": "Stage key or label within the track; defaults to the first stage"}));

    let mut v = vec![
        ToolDef {
            name: "board_summary",
            description: "Overview of the board: how many items are in flight, how many decisions wait on the owner, and the three watch lists (closest to finished, due dates, gone cold). Start here for questions like what to pick up next.".into(),
            schema: json!({"type": "object", "properties": {}}),
        },
        ToolDef {
            name: "list_items",
            description: "List items on the board in compact form, optionally filtered by track, stage or a search term. Finished items are left out unless include_finished is true.".into(),
            schema: json!({"type": "object", "properties": {
                "track": {"type": "string", "enum": track_keys()},
                "stage": {"type": "string", "description": "Stage key or label within the track"},
                "query": {"type": "string", "description": "Case-insensitive text matched against title, kind, byline, status and next step"},
                "include_finished": {"type": "boolean"}
            }}),
        },
        ToolDef {
            name: "get_item",
            description: "Full record for one item, including open decisions, standing decisions, file location and recent activity.".into(),
            schema: json!({"type": "object", "properties": {"id": {"type": "string", "description": "Item id, or its exact title"}}, "required": ["id"]}),
        },
        ToolDef {
            name: "update_item",
            description: "Change fields on one item. Only the fields given change. To change stage use move_item. To record that work happened use log_activity.".into(),
            schema: json!({"type": "object", "properties": {"id": {"type": "string"}, "fields": {"type": "object", "properties": update_props, "additionalProperties": false}}, "required": ["id", "fields"]}),
        },
        ToolDef {
            name: "move_item",
            description: format!("Move an item to another stage, and optionally to another track. Stamps the item as worked on today and logs the move. Tracks and stages: {tracks}"),
            schema: json!({"type": "object", "properties": {
                "id": {"type": "string"},
                "stage": {"type": "string", "description": "Stage key or label"},
                "track": {"type": "string", "enum": track_keys(), "description": "Only when moving to another track"}
            }, "required": ["id", "stage"]}),
        },
        ToolDef {
            name: "add_item",
            description: "Put a new item on the board. Social media chores go in the social track, one item per post or chore.".into(),
            schema: json!({"type": "object", "properties": add_props, "required": ["title", "track"]}),
        },
        ToolDef {
            name: "log_activity",
            description: "Record work done on an item: adds a line to its activity log, stamps the date it was last worked on, and can update its next step and where it stands. Call this at the end of a work session on a project.".into(),
            schema: json!({"type": "object", "properties": {
                "id": {"type": "string"},
                "text": {"type": "string", "description": "What was done, one short line"},
                "date": {"type": "string", "description": "YYYY-MM-DD; defaults to today"},
                "next": {"type": "string", "description": "New next step"},
                "status": {"type": "string", "description": "New \"where it stands\""}
            }, "required": ["id", "text"]}),
        },
        ToolDef {
            name: "list_tracks",
            description: "The tracks and their stages, in order.".into(),
            schema: json!({"type": "object", "properties": {}}),
        },
    ];
    if !staged {
        v.push(ToolDef {
            name: "ask_owner",
            description: "Ask the owner a question and wait for the answer elsewhere. The question shows, word for word, in the \"Waiting on you\" list on his board, on his desktop and on the web board, so he can answer it away from this computer. Use it for every question that needs his decision, as well as asking in your own session. Returns the question's id: check for the answer later with get_answers.".into(),
            schema: json!({"type": "object", "properties": {
                "question": {"type": "string", "description": "The question in full. It is shown exactly as written, so make it stand on its own: say what you need decided and why."},
                "from": {"type": "string", "description": "Who is asking: the project or session name, e.g. \"Prism Statistics build session\""},
                "id": {"type": "string", "description": "The card it belongs to (id or exact title). Optional for a general question."},
                "choices": {"type": "array", "items": {"type": "string"}, "description": "Up to 8 short answers to offer as buttons. He can always write his own answer instead."}
            }, "required": ["question", "from"]}),
        });
        v.push(ToolDef {
            name: "get_answers",
            description: "Check questions asked with ask_owner, and approvals asked for with request_approval. Give their ids, or \"from\" to see everything one asker has open or recently settled. A question's status is open, stale (open for over 48 hours) or answered; an approval's is open, approved, declined or expired.".into(),
            schema: json!({"type": "object", "properties": {
                "ids": {"type": "array", "items": {"type": "string"}, "description": "Question ids (q-...) and approval ids (a-...)"},
                "from": {"type": "string", "description": "The asker name used when asking"}
            }}),
        });
        v.push(ToolDef {
            name: "request_approval",
            description: "Ask the owner to approve one exact action before it happens outside the board, such as a post or a message. It waits on the card with Approve, Edit and Decline buttons, and expires after 7 days. The board only records his decision: check it with get_answers, and act only on an approval that is approved, using its finalText (he may have edited it). Never act on an action he declined or that expired.".into(),
            schema: json!({"type": "object", "properties": {
                "id": {"type": "string", "description": "The card it belongs to (id or exact title)"},
                "from": {"type": "string", "description": "Who is asking: the session or agent name"},
                "tool": {"type": "string", "description": "What would be done, in plain words, e.g. \"schedule a post\""},
                "account": {"type": "string", "description": "Where it would happen, e.g. which account or address"},
                "text": {"type": "string", "description": "The full text exactly as it would go out"},
                "when": {"type": "string", "description": "When it would happen, in words for the owner, e.g. \"Tue Nov 17, 9:00 AM\""},
                "at": {"type": "string", "description": "The exact date and time with offset, e.g. 2026-11-17T09:00:00-05:00. Required for tool \"schedule post\""},
                "images": {"type": "array", "items": {"type": "string"}, "description": "Up to 4 image ids from list_media to go with it"}
            }, "required": ["id", "from", "tool", "text"]}),
        });
        v.push(ToolDef {
            name: "list_media",
            description: "List the images in the board's library that you may use with a post: id, name and tags (such as the pen name). Optionally only those with one tag.".into(),
            schema: json!({"type": "object", "properties": {
                "tag": {"type": "string", "description": "Only images with this tag"}
            }}),
        });
    }
    if !staged {
        v.push(ToolDef {
            name: LOG_LINE,
            description: "Add one line to a card's activity log, dated today, which also marks the card as worked on today. It can't change anything else on the card.".into(),
            schema: json!({"type": "object", "properties": {
                "id": {"type": "string"},
                "text": {"type": "string", "description": "What to log, one short line"}
            }, "required": ["id", "text"], "additionalProperties": false}),
        });
    }
    if staged {
        v.push(ToolDef {
            name: "list_waiting",
            description: "List what is in \"Waiting on you\" on the owner's board: open questions and notices, and posts or other actions waiting for his approval (expired ones included). Each has an id for clear_waiting.".into(),
            schema: json!({"type": "object", "properties": {}}),
        });
        v.push(ToolDef {
            name: "clear_waiting",
            description: "Clear things off \"Waiting on you\" when the owner asks, without answering or approving them: questions are marked dismissed, and approvals are declined so nothing is sent. Give the ids from list_waiting, or all: true for everything listed now. Never approves anything. The owner confirms before it happens.".into(),
            schema: json!({"type": "object", "properties": {
                "ids": {"type": "array", "items": {"type": "string"}, "description": "Question ids (q-...) and approval ids (a-...)"},
                "all": {"type": "boolean", "description": "Everything waiting now"}
            }}),
        });
        v.push(ToolDef {
            name: "remove_item",
            description: "Take an item off the board. The user always confirms removals before they happen.".into(),
            schema: json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
        });
    }
    v
}

pub struct StagedState {
    pub board: Board,
    pub pending: Vec<Pending>,
    sink: Option<PathBuf>,
}

pub struct Ctx {
    pub store: Store,
    pub staged: Option<StagedState>,
    pub scope: Scope,
}

impl Ctx {
    pub fn direct(store: Store) -> Ctx {
        Ctx { store, staged: None, scope: Scope::full() }
    }
    pub fn scoped(store: Store, scope: Scope) -> Ctx {
        Ctx { store, staged: None, scope }
    }
    pub fn staged(store: Store, sink: Option<PathBuf>) -> Result<Ctx, String> {
        let board = store.load()?;
        Ok(Ctx { store, staged: Some(StagedState { board, pending: vec![], sink }), scope: Scope::full() })
    }

    /// The board as this caller may see it.
    fn board(&self) -> Result<Board, String> {
        let mut b = match &self.staged {
            Some(s) => s.board.clone(),
            None => self.store.load()?,
        };
        b.projects.retain(|p| self.scope.allows(&p.track));
        Ok(b)
    }

    /// Resolve an id or title among the items this caller may see.
    /// Whether this caller may change the card: its own cards and tracks.
    fn check_writable(&self, id: &str) -> Result<(), String> {
        self.scope.check_card(id)?;
        if self.scope.write_tracks.is_some() {
            let b = self.board()?;
            let track = b.get(id).map(|c| c.track.clone()).unwrap_or_default();
            self.scope.check_write_track(&track)?;
        }
        Ok(())
    }

    fn resolve(&self, key: &str) -> Result<String, String> {
        ops::resolve(&self.board()?, key)
    }

    fn write(&mut self, make: impl Fn(&Board) -> Result<Op, String>) -> Result<String, String> {
        let today = crate::today();
        match &mut self.staged {
            None => self.store.modify(|b| {
                let op = make(b)?;
                op.apply(b, &today)
            }),
            Some(st) => {
                let op = make(&st.board)?;
                let summary = op.apply(&mut st.board, &today)?;
                let p = Pending { op, summary: summary.clone() };
                if let Some(path) = &st.sink {
                    let line = serde_json::to_string(&p).map_err(|e| e.to_string())?;
                    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| format!("Couldn't record the change: {e}"))?;
                    writeln!(f, "{line}").map_err(|e| e.to_string())?;
                }
                st.pending.push(p);
                Ok(format!("{summary}\n(Staged: the board app applies this when your turn ends; removals and changes to more than three items wait for the user's confirmation.)"))
            }
        }
    }

    /// Run one tool. Ok is the text result; Err is an error message for the caller.
    pub fn call(&mut self, name: &str, args: &Value) -> Result<String, String> {
        let a = args.as_object().cloned().unwrap_or_default();
        let s = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
        if self.scope.read_only && !READ_TOOLS.contains(&name) {
            return Err("This access key can only read the board.".into());
        }
        if !self.scope.offers(name) {
            return Err(format!("This access key can't use {name}."));
        }
        match name {
            "board_summary" => Ok(summary_text(&self.board()?)),
            "list_tracks" => {
                let mut v = model::tracks_json();
                if let Some(a) = v.as_array_mut() {
                    a.retain(|t| self.scope.allows(t["key"].as_str().unwrap_or("")));
                }
                Ok(serde_json::to_string_pretty(&v).unwrap())
            }
            "list_items" => {
                let b = self.board()?;
                let track = s("track").map(|t| model::find_track(&t).map(|t| t.key.to_string()).ok_or(format!("Unknown track \"{t}\"."))).transpose()?;
                let stage = s("stage");
                let q = s("query").map(|q| q.to_lowercase()).filter(|q| !q.is_empty());
                let fin = a.get("include_finished").and_then(Value::as_bool).unwrap_or(false);
                let rows: Vec<Value> = b
                    .projects
                    .iter()
                    .filter(|p| track.as_ref().is_none_or(|t| &p.track == t))
                    .filter(|p| stage.as_ref().is_none_or(|st| p.track_def().find_stage(st) == Some(p.stage.as_str())))
                    .filter(|p| fin || !p.is_final())
                    .filter(|p| q.as_ref().is_none_or(|q| [&p.title, &p.kind, &p.byline, &p.status, &p.next].iter().any(|f| f.to_lowercase().contains(q.as_str()))))
                    .map(compact)
                    .collect();
                Ok(serde_json::to_string(&json!({"count": rows.len(), "items": rows})).unwrap())
            }
            "get_item" => {
                let b = self.board()?;
                let id = ops::resolve(&b, &s("id").unwrap_or_default())?;
                Ok(serde_json::to_string_pretty(&full(b.get(&id).unwrap())).unwrap())
            }
            "update_item" => {
                let id = self.resolve(&s("id").unwrap_or_default())?;
                self.check_writable(&id)?;
                let fields = a.get("fields").and_then(Value::as_object).cloned().ok_or("update_item needs a fields object.")?;
                if let Some(t) = fields.get("track").and_then(Value::as_str) {
                    let k = model::find_track(t).map(|t| t.key).unwrap_or(t);
                    self.scope.check_track(k)?;
                    self.scope.check_write_track(k)?;
                }
                self.write(|_| Ok(Op::Update { id: id.clone(), fields: fields.clone() }))
            }
            "move_item" => {
                let id = self.resolve(&s("id").unwrap_or_default())?;
                self.check_writable(&id)?;
                let stage = s("stage").ok_or("move_item needs a stage.")?;
                let track = s("track");
                if let Some(t) = track.as_deref().filter(|t| !t.trim().is_empty()) {
                    let k = model::find_track(t).map(|t| t.key).unwrap_or(t);
                    self.scope.check_track(k)?;
                    self.scope.check_write_track(k)?;
                }
                self.write(|_| Ok(Op::Move { id: id.clone(), track: track.clone(), stage: stage.clone() }))
            }
            "add_item" => {
                if self.scope.write_cards.is_some() {
                    return Err("This access key can't add cards.".into());
                }
                let today = crate::today();
                let track = match s("track") {
                    Some(t) => model::find_track(&t).map(|t| t.key).unwrap_or(""),
                    None => TRACKS[0].key,
                };
                if !track.is_empty() {
                    self.scope.check_track(track)?;
                    self.scope.check_write_track(track)?;
                }
                self.write(|b| Ok(Op::Add { item: ops::new_item(b, &a, &today)? }))
            }
            "log_activity" => {
                let id = self.resolve(&s("id").unwrap_or_default())?;
                self.check_writable(&id)?;
                let text = s("text").ok_or("log_activity needs text.")?;
                let (date, next, status) = (s("date"), s("next"), s("status"));
                self.write(|_| Ok(Op::Log { id: id.clone(), text: text.clone(), date: date.clone(), next: next.clone(), status: status.clone() }))
            }
            LOG_LINE => {
                if let Some(k) = a.keys().find(|k| !["id", "text"].contains(&k.as_str())) {
                    return Err(format!("log_line takes only id and text, not {k}."));
                }
                let id = self.resolve(&s("id").unwrap_or_default())?;
                self.check_writable(&id)?;
                let text = s("text").ok_or("log_line needs text.")?;
                self.write(|_| Ok(Op::Log { id: id.clone(), text: text.clone(), date: None, next: None, status: None }))
            }
            "ask_owner" | "request_approval" | "get_answers" if self.staged.is_some() => Err("That tool isn't offered in the assistant panel.".into()),
            "ask_owner" => {
                let text = s("question").unwrap_or_default();
                let from = s("from").unwrap_or_default();
                let card = match s("id").filter(|x| !x.trim().is_empty()) {
                    Some(k) => self.resolve(&k)?,
                    None if self.scope.tracks.is_some() => return Err("This access key is limited to some tracks, so give the card the question belongs to.".into()),
                    None => String::new(),
                };
                let choices = model::str_list(a.get("choices"));
                let q = self.store.modify(|b| inbox::ask(b, &card, &from, &text, choices.clone()))?;
                Ok(format!("Asked. Question id: {}. It shows in Waiting on you on the owner's board. Check for the answer with get_answers.", q.id))
            }
            "request_approval" => {
                let card = self.resolve(&s("id").unwrap_or_default())?;
                self.check_writable(&card)?;
                let action = Action { tool: s("tool").unwrap_or_default(), account: s("account").unwrap_or_default(), text: s("text").unwrap_or_default(), when: s("when").unwrap_or_default(), at: s("at").unwrap_or_default(), images: model::str_list(a.get("images")) };
                self.scope.check_account(&action.account)?;
                if !action.images.is_empty() {
                    let b = self.store.load()?;
                    for i in &action.images {
                        if !crate::media::visible(&b, self.scope.media_tags.as_ref()).any(|m| m.id == *i) {
                            return Err(format!("You can't use image \"{i}\". Use list_media to see the ones you can."));
                        }
                    }
                }
                let from = s("from").unwrap_or_default();
                let ap = self.store.modify(|b| inbox::request(b, &card, &from, action.clone()))?;
                Ok(format!("Waiting for approval. Approval id: {}. It expires {} unless he extends it. Check his decision with get_answers.", ap.id, ap.expires_at))
            }
            "get_answers" => {
                let full = self.store.load()?;
                let seen = self.board()?;
                let visible = |card: &str| if card.is_empty() { self.scope.tracks.is_none() } else { seen.get(card).is_some() };
                let ids = model::str_list(a.get("ids"));
                let from = s("from").map(|f| f.trim().to_lowercase()).filter(|f| !f.is_empty());
                if ids.is_empty() && from.is_none() {
                    return Err("Give the ids to check, or \"from\" (the asker name).".into());
                }
                let wanted = |id: &str, who: &str| ids.iter().any(|x| x == id) || from.as_ref().is_some_and(|f| who.trim().to_lowercase() == *f);
                let qs: Vec<Value> = full.questions.iter().filter(|q| visible(&q.card_id) && wanted(&q.id, &q.from)).map(|q| inbox::question_json(q, &full)).collect();
                let aps: Vec<Value> = full.approvals.iter().filter(|x| visible(&x.card_id) && wanted(&x.id, &x.from)).map(|x| inbox::approval_json(x, &full)).collect();
                Ok(serde_json::to_string_pretty(&json!({"questions": qs, "approvals": aps})).unwrap())
            }
            "list_media" => {
                let b = self.store.load()?;
                let tag = s("tag").map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty());
                let rows: Vec<Value> = crate::media::visible(&b, self.scope.media_tags.as_ref())
                    .filter(|m| tag.as_ref().is_none_or(|t| m.tags.iter().any(|x| x.to_lowercase() == *t)))
                    .map(|m| json!({"id": m.id, "name": m.name, "tags": m.tags}))
                    .collect();
                Ok(serde_json::to_string_pretty(&json!({"count": rows.len(), "images": rows})).unwrap())
            }
            "list_waiting" if self.staged.is_some() => {
                let b = self.board()?;
                let qs: Vec<Value> = b.questions.iter().filter(|q| q.is_open()).map(|q| inbox::question_json(q, &b)).collect();
                let aps: Vec<Value> = b.approvals.iter().filter(|x| x.status == "open").map(|x| inbox::approval_json(x, &b)).collect();
                Ok(serde_json::to_string_pretty(&json!({"count": qs.len() + aps.len(), "questions": qs, "approvals": aps})).unwrap())
            }
            "clear_waiting" if self.staged.is_some() => {
                let all = a.get("all").and_then(Value::as_bool).unwrap_or(false);
                let mut ids = model::str_list(a.get("ids"));
                let waiting = inbox::waiting_ids(&self.board()?);
                if all {
                    ids = waiting;
                } else if let Some(x) = ids.iter().find(|x| !waiting.contains(x)) {
                    return Err(format!("\"{x}\" isn't waiting on the owner. Use list_waiting to see what is."));
                }
                if ids.is_empty() {
                    return Err(if all { "Nothing is waiting on the owner.".into() } else { "Give the ids to clear, or all: true.".into() });
                }
                self.write(|_| Ok(Op::Dismiss { ids: ids.clone() }))
            }
            "remove_item" if self.staged.is_some() => {
                let id = self.resolve(&s("id").unwrap_or_default())?;
                self.write(|_| Ok(Op::Remove { id: id.clone() }))
            }
            other => Err(format!("Unknown tool \"{other}\".")),
        }
    }
}

fn compact(p: &Item) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(p.id));
    m.insert("title".into(), json!(p.title));
    m.insert("track".into(), json!(p.track));
    m.insert("stage".into(), json!(p.stage_label()));
    for (k, v) in [("byline", &p.byline), ("next", &p.next), ("touched", &p.touched), ("dueDate", &p.due_date), ("dueLabel", &p.due_label)] {
        if !v.is_empty() {
            m.insert(k.into(), json!(v));
        }
    }
    if !p.open.is_empty() {
        m.insert("openDecisions".into(), json!(p.open.len()));
    }
    Value::Object(m)
}

fn full(p: &Item) -> Value {
    let mut v = serde_json::to_value(p).unwrap();
    let o = v.as_object_mut().unwrap();
    o.insert("trackLabel".into(), json!(p.track_def().label));
    o.insert("stageLabel".into(), json!(p.stage_label()));
    o.insert("finished".into(), json!(p.is_final()));
    if let Some(d) = lists::days_since(&p.touched, crate::today_date()) {
        o.insert("daysSinceWorkedOn".into(), json!(d));
    }
    v
}

pub fn summary_text(b: &Board) -> String {
    let s = lists::summary(b, crate::today_date());
    let title = |id: &str| b.get(id).map(|p| format!("{} [{}; {} / {}]", p.title, p.id, p.track_def().short, p.stage_label())).unwrap_or_else(|| id.to_string());
    let mut out = format!("Today is {}. {} items in flight; {} decisions waiting on the owner.\n", crate::today(), s.in_flight, s.decisions_waiting);
    out.push_str("\nClosest to finished (books one or two stages from published):\n");
    for r in &s.closest {
        let p = b.get(&r.id).unwrap();
        out.push_str(&format!("- {}{}\n", title(&r.id), if p.open.is_empty() { String::new() } else { format!(", {} to decide", p.open.len()) }));
    }
    out.push_str("\nDue dates:\n");
    for r in &s.due {
        let p = b.get(&r.id).unwrap();
        let when = match r.days {
            None => "no date".to_string(),
            Some(d) if d > 0 => format!("{d} days past"),
            Some(0) => "today".to_string(),
            Some(d) => format!("in {} days", -d),
        };
        out.push_str(&format!("- {}: {} ({when})\n", title(&r.id), if p.due_label.is_empty() { &p.due_date } else { &p.due_label }));
    }
    out.push_str("\nGone cold (not logged in 45 days or more):\n");
    for r in &s.cold {
        out.push_str(&format!("- {}: {} days\n", title(&r.id), r.days.unwrap_or(0)));
    }
    if s.closest.is_empty() && s.due.is_empty() && s.cold.is_empty() {
        out.push_str("(all three lists are empty)\n");
    }
    out
}
