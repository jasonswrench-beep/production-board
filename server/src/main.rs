//! The board on a server. One small program that:
//!
//! * keeps the server's copy of the board and acts as the sync hub for the
//!   desktop app (POST /api/sync),
//! * serves the board as a web page behind a password (the same screens as
//!   the desktop window, minus the assistant and settings),
//! * offers the board's tools to agent sessions over HTTP (POST /mcp).
//!
//! It speaks plain HTTP and expects a reverse proxy in front for HTTPS.
//!
//!   production-board-server --data-dir /data --web-dir /app/web [--listen 0.0.0.0:8080]
//!   production-board-server --data-dir /data --import seed.json
//!
//! The main access key, for sync and agent sessions, is given as its SHA-256
//! in the PB_KEY_SHA256 environment variable, so the key itself is never
//! stored on the server. The web password is set from the desktop app, which
//! can also make extra keys with limited access for other tools (see keys.rs).
//!
//! What each caller may reach:
//!
//!   main key        everything: /mcp, sync, change feed, web password, keys,
//!                   and handing the agents' API key to the runner
//!   limited key     /mcp (its tracks; read-only unless allowed to change),
//!                   POST /api/changes and POST /api/ping
//!   runner key      /api/runner/* only (PB_RUNNER_SHA256): the agent runner
//!                   reads the agents, records runs and receives its keys
//!   web sign-in     the web page and its board commands
//!
//! The agents' keys (the model API key and the social scheduler's key) never
//! touch the disk here. The desktop sends each once; it waits in memory
//! until the runner confirms it has it.
//!
//! Images for posts are stored in the data folder's media/ directory, named
//! by their SHA-256, and served only to signed-in browsers, the main key and
//! the runner.

mod keys;

use board_core::{agents, commands, inbox, media};
use board_core::store::{read_board_file, Store};
use board_core::sync::{Hub, SyncRequest};
use board_core::tools::{Ctx, Scope};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Method, Request, Response, Server};

const LOGIN_PAGE: &str = include_str!("login.html");
const MAX_BODY: usize = 8 * 1024 * 1024;
const SESSION_DAYS: u64 = 30;
/// Answering and approving from a browser needs a sign-in this recent.
const FRESH_HOURS: u64 = 12;
const COOKIE: &str = "pb_session";

struct App {
    hub: Mutex<Hub>,
    store: Store,
    web_dir: PathBuf,
    key_hash: Option<[u8; 32]>,
    keys: Mutex<keys::Keys>,
    auth: Mutex<Auth>,
    runner_hash: Option<[u8; 32]>,
    runner: Mutex<Runner>,
}

/// What the runner last reported. Kept in runner-status.json; no secrets.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
struct RunnerStatus {
    last_seen: String,
    version: String,
    api_key_set: bool,
    api_key_set_at: String,
    /// The stamp of the last key hand-off the runner took in.
    api_key_stamp: String,
    last_error: String,
    scheduler_key_set: bool,
    scheduler_key_set_at: String,
    scheduler_key_stamp: String,
    /// The scheduler's connected accounts, as the runner last saw them.
    scheduler_accounts: Vec<Value>,
    scheduler_error: String,
}

#[derive(Default)]
struct Runner {
    status: RunnerStatus,
    /// A key waiting to reach the runner: Some(key) to set, None to remove.
    pending: Option<(String, Option<String>)>,
    /// The same for the social scheduler's key.
    pending_scheduler: Option<(String, Option<String>)>,
}

#[derive(Default)]
struct Auth {
    /// SHA-256 of each session token -> expiry (unix seconds).
    sessions: HashMap<String, u64>,
    failures: VecDeque<Instant>,
}

fn arg_after(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn random_token() -> String {
    let mut b = [0u8; 32];
    getrandom::getrandom(&mut b).expect("no random source");
    hex(&b)
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---------- password and sessions ----------

impl App {
    fn password_file(&self) -> PathBuf {
        self.store.dir.join("web-password.txt")
    }
    fn sessions_file(&self) -> PathBuf {
        self.store.dir.join("web-sessions.json")
    }
    fn password_set(&self) -> bool {
        self.password_file().is_file()
    }

    fn load_sessions(&self) {
        let map: HashMap<String, u64> = std::fs::read_to_string(self.sessions_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let now = now_secs();
        self.auth.lock().unwrap().sessions = map.into_iter().filter(|(_, exp)| *exp > now).collect();
    }

    fn save_sessions(&self, a: &Auth) {
        let _ = std::fs::write(self.sessions_file(), serde_json::to_string(&a.sessions).unwrap());
    }

    fn set_password(&self, pw: &str) -> Result<(), String> {
        use argon2::password_hash::{PasswordHasher, SaltString};
        if pw.chars().count() < 10 {
            return Err("Use at least 10 characters for the web password.".into());
        }
        let mut salt = [0u8; 16];
        getrandom::getrandom(&mut salt).map_err(|e| e.to_string())?;
        let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
        let hash = argon2::Argon2::default().hash_password(pw.as_bytes(), &salt).map_err(|e| e.to_string())?.to_string();
        std::fs::write(self.password_file(), hash).map_err(|e| format!("Couldn't save the password: {e}"))?;
        // A new password signs out every browser.
        let mut a = self.auth.lock().unwrap();
        a.sessions.clear();
        self.save_sessions(&a);
        Ok(())
    }

    fn check_password(&self, pw: &str) -> bool {
        use argon2::password_hash::{PasswordHash, PasswordVerifier};
        let Ok(stored) = std::fs::read_to_string(self.password_file()) else { return false };
        let Ok(parsed) = PasswordHash::new(stored.trim()) else { return false };
        argon2::Argon2::default().verify_password(pw.as_bytes(), &parsed).is_ok()
    }

    fn new_session(&self) -> String {
        let token = random_token();
        let mut a = self.auth.lock().unwrap();
        a.sessions.insert(hex(&sha256(token.as_bytes())), now_secs() + SESSION_DAYS * 86400);
        self.save_sessions(&a);
        token
    }

    fn end_session(&self, token: &str) {
        let mut a = self.auth.lock().unwrap();
        a.sessions.remove(&hex(&sha256(token.as_bytes())));
        self.save_sessions(&a);
    }

    fn session_ok(&self, token: &str) -> bool {
        let a = self.auth.lock().unwrap();
        a.sessions.get(&hex(&sha256(token.as_bytes()))).is_some_and(|exp| *exp > now_secs())
    }

    /// Whether the browser signed in within the last few hours. Every session
    /// lasts the same number of days, so its start follows from its expiry.
    fn session_fresh(&self, token: &str) -> bool {
        let a = self.auth.lock().unwrap();
        a.sessions.get(&hex(&sha256(token.as_bytes()))).is_some_and(|exp| {
            let started = exp.saturating_sub(SESSION_DAYS * 86400);
            *exp > now_secs() && now_secs().saturating_sub(started) <= FRESH_HOURS * 3600
        })
    }

    fn runner_file(&self) -> PathBuf {
        self.store.dir.join("runner-status.json")
    }

    fn is_runner(&self, key: &str) -> bool {
        self.runner_hash.as_ref().is_some_and(|h| same(&sha256(key.trim().as_bytes()), h))
    }

    fn runner_status_json(&self) -> Value {
        let r = self.runner.lock().unwrap();
        let online = chrono::DateTime::parse_from_rfc3339(&r.status.last_seen).is_ok_and(|t| (chrono::Local::now().fixed_offset() - t).num_seconds() < 180);
        json!({
            "configured": self.runner_hash.is_some(),
            "online": online,
            "lastSeen": r.status.last_seen,
            "version": r.status.version,
            "apiKeySet": r.status.api_key_set,
            "apiKeySetAt": r.status.api_key_set_at,
            "keyWaiting": r.pending.is_some(),
            "lastError": r.status.last_error,
            "schedulerKeySet": r.status.scheduler_key_set,
            "schedulerKeySetAt": r.status.scheduler_key_set_at,
            "schedulerKeyWaiting": r.pending_scheduler.is_some(),
            "schedulerAccounts": r.status.scheduler_accounts,
            "schedulerError": r.status.scheduler_error,
        })
    }

    /// Who a bearer key belongs to: the main key, a limited key, or nobody.
    fn key_access(&self, key: &str) -> Option<Access> {
        let h = sha256(key.trim().as_bytes());
        if self.key_hash.as_ref().is_some_and(|m| same(&h, m)) {
            return Some(Access { main: true, scope: Scope::full(), name: "main key".into() });
        }
        if self.key_hash.is_none() {
            return None;
        }
        let e = self.keys.lock().unwrap().find(&hex(&h), &board_core::today())?;
        Some(Access { main: false, scope: e.scope(), name: e.name })
    }

    /// Ten wrong passwords in fifteen minutes pause sign-in for everyone.
    fn locked_out(&self) -> bool {
        let mut a = self.auth.lock().unwrap();
        let cutoff = Instant::now() - Duration::from_secs(15 * 60);
        while a.failures.front().is_some_and(|t| *t < cutoff) {
            a.failures.pop_front();
        }
        a.failures.len() >= 10
    }

    fn note_failure(&self) {
        self.auth.lock().unwrap().failures.push_back(Instant::now());
    }
}

// ---------- HTTP plumbing ----------

struct Req {
    method: Method,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    fn bearer(&self) -> Option<&str> {
        let h = self.header("Authorization")?;
        h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer "))
    }
    fn cookie(&self, name: &str) -> Option<String> {
        self.header("Cookie")?.split(';').map(str::trim).find_map(|kv| kv.strip_prefix(&format!("{name}=")).map(String::from))
    }
    fn json(&self) -> Result<Value, Reply> {
        if self.body.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_slice(&self.body).map_err(|_| Reply::error(400, "The request wasn't valid JSON."))
    }
}

struct Reply {
    status: u16,
    body: Vec<u8>,
    ctype: &'static str,
    headers: Vec<(String, String)>,
}

impl Reply {
    fn json(status: u16, v: Value) -> Reply {
        Reply { status, body: v.to_string().into_bytes(), ctype: "application/json; charset=utf-8", headers: vec![] }
    }
    fn error(status: u16, msg: &str) -> Reply {
        Reply::json(status, json!({ "error": msg }))
    }
    fn html(body: &str) -> Reply {
        Reply { status: 200, body: body.as_bytes().to_vec(), ctype: "text/html; charset=utf-8", headers: vec![("Cache-Control".into(), "no-store".into())] }
    }
    fn redirect(to: &str) -> Reply {
        Reply { status: 302, body: vec![], ctype: "text/plain", headers: vec![("Location".into(), to.into())] }
    }
    fn with(mut self, k: &str, v: String) -> Reply {
        self.headers.push((k.into(), v));
        self
    }
}

fn read_req(r: &mut Request) -> Result<Req, Reply> {
    let headers: Vec<(String, String)> = r.headers().iter().map(|h| (h.field.as_str().as_str().to_string(), h.value.as_str().to_string())).collect();
    let mut body = Vec::new();
    r.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut body).map_err(|_| Reply::error(400, "Couldn't read the request."))?;
    if body.len() > MAX_BODY {
        return Err(Reply::error(413, "That request is too large."));
    }
    let path = r.url().split('?').next().unwrap_or("/").to_string();
    Ok(Req { method: r.method().clone(), path, headers, body })
}

fn send(r: Request, reply: Reply) {
    let mut resp = Response::from_data(reply.body).with_status_code(reply.status);
    let mut add = |k: &str, v: &str| {
        if let Ok(h) = Header::from_bytes(k.as_bytes(), v.as_bytes()) {
            resp.add_header(h);
        }
    };
    add("Content-Type", reply.ctype);
    add("X-Content-Type-Options", "nosniff");
    add("Referrer-Policy", "no-referrer");
    add("X-Frame-Options", "DENY");
    add("Strict-Transport-Security", "max-age=31536000");
    add("X-Robots-Tag", "noindex");
    if reply.ctype.starts_with("text/html") {
        add("Content-Security-Policy", "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; font-src 'self' data:; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'");
    }
    for (k, v) in &reply.headers {
        add(k, v);
    }
    let _ = r.respond(resp);
}

fn content_type(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

fn session_cookie(token: &str, max_age: u64) -> String {
    format!("{COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={max_age}")
}

// ---------- routes ----------

struct Access {
    /// The server's main key, as opposed to a limited one.
    main: bool,
    scope: Scope,
    name: String,
}

enum Who {
    Nobody,
    /// The agent runner, with its own key.
    Runner,
    /// A signed-in browser, and whether it signed in recently.
    Browser(bool),
    Key(Access),
}

fn who(app: &App, req: &Req) -> Who {
    if let Some(k) = req.bearer() {
        if app.is_runner(k) {
            return Who::Runner;
        }
        return match app.key_access(k) {
            Some(a) => Who::Key(a),
            None => Who::Nobody,
        };
    }
    match req.cookie(COOKIE) {
        Some(t) if app.session_ok(&t) => Who::Browser(app.session_fresh(&t)),
        _ => Who::Nobody,
    }
}

/// Browser writes must come from this site's own page.
fn same_origin(req: &Req) -> bool {
    let Some(host) = req.header("Host") else { return false };
    match req.header("Origin") {
        Some(o) => o.strip_prefix("https://").or_else(|| o.strip_prefix("http://")) == Some(host),
        None => req.header("Sec-Fetch-Site").is_none_or(|s| s == "same-origin"),
    }
}

fn route(app: &App, req: &Req) -> Reply {
    let p = req.path.as_str();
    match (&req.method, p) {
        (Method::Get, "/health") => return Reply::json(200, json!({"ok": true})),
        (Method::Get, "/login") => return Reply::html(LOGIN_PAGE),
        (Method::Post, "/api/login") => return login(app, req),
        (Method::Post, "/api/logout") => {
            if let Some(t) = req.cookie(COOKIE) {
                app.end_session(&t);
            }
            return Reply::json(200, json!({"ok": true})).with("Set-Cookie", session_cookie("", 0));
        }
        _ => {}
    }
    let caller = who(app, req);
    if p == "/mcp" {
        return match (caller, &req.method) {
            (Who::Key(a), Method::Post) => mcp(app, req, a.scope),
            (Who::Key(_), _) => Reply::error(405, "Use POST."),
            _ => Reply::error(401, "This endpoint needs the board's access key.").with("WWW-Authenticate", "Bearer".into()),
        };
    }
    if let Some(rest) = p.strip_prefix("/api/runner/") {
        if rest == "media" && matches!(caller, Who::Runner) && req.method == Method::Post {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            return serve_media(app, v.get("id").and_then(Value::as_str).unwrap_or(""));
        }
        return match (caller, &req.method) {
            (Who::Runner, Method::Post) => runner_api(app, req, rest),
            (Who::Runner, _) => Reply::error(405, "Use POST."),
            _ => Reply::error(401, "This endpoint is for the agent runner."),
        };
    }
    if let Some(rest) = p.strip_prefix("/api/") {
        if matches!(caller, Who::Nobody) {
            return Reply::error(401, "Sign in first.");
        }
        if matches!(caller, Who::Runner) {
            return Reply::error(403, "The runner's key reaches only /api/runner/.");
        }
        if matches!(caller, Who::Browser(_)) && req.method == Method::Post && !same_origin(req) {
            return Reply::error(403, "That request didn't come from the board's own page.");
        }
        if let Who::Key(a) = &caller {
            if !a.main && !matches!(rest, "ping" | "changes") {
                return Reply::error(403, "This access key is limited to the board's tools, the change feed and ping.");
            }
        }
        return api(app, req, rest, &caller);
    }
    if req.method != Method::Get {
        return Reply::error(405, "Not allowed.");
    }
    if p == "/" || p == "/index.html" {
        if !matches!(caller, Who::Browser(_)) {
            return Reply::redirect("/login");
        }
        return static_file(app, "index.html");
    }
    static_file(app, &p[1..])
}

fn static_file(app: &App, rel: &str) -> Reply {
    if rel.split('/').any(|seg| seg == ".." || seg.starts_with('.') || seg.contains('\\')) {
        return Reply::error(404, "Not found.");
    }
    let path = app.web_dir.join(rel);
    match std::fs::read(&path) {
        Ok(data) => {
            let cache = if rel.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-store" };
            Reply { status: 200, body: data, ctype: content_type(&path), headers: vec![("Cache-Control".into(), cache.into())] }
        }
        Err(_) => Reply::error(404, "Not found."),
    }
}

fn login(app: &App, req: &Req) -> Reply {
    if !same_origin(req) {
        return Reply::error(403, "Sign in from the board's own page.");
    }
    if !app.password_set() {
        return Reply::error(409, "No web password has been set yet. Set one in the desktop app: Settings, then Sync.");
    }
    if app.locked_out() {
        return Reply::error(429, "Too many wrong passwords. Wait 15 minutes and try again.");
    }
    let body = match req.json() {
        Ok(v) => v,
        Err(r) => return r,
    };
    let pw = body.get("password").and_then(Value::as_str).unwrap_or("");
    if !app.check_password(pw) {
        app.note_failure();
        return Reply::error(401, "That password isn't right.");
    }
    let token = app.new_session();
    Reply::json(200, json!({"ok": true})).with("Set-Cookie", session_cookie(&token, SESSION_DAYS * 86400))
}

fn api(app: &App, req: &Req, rest: &str, caller: &Who) -> Reply {
    let by_key = matches!(caller, Who::Key(a) if a.main);
    let scope = match caller {
        Who::Key(a) => a.scope.clone(),
        _ => Scope::full(),
    };
    let result = (|| -> Result<Value, String> {
        match (&req.method, rest) {
            (Method::Get, "version") => {
                let mut hub = app.hub.lock().unwrap();
                hub.reconcile()?;
                Ok(json!({"seq": hub.index.seq}))
            }
            (Method::Get, "export") => Err("use-export".into()),
            (Method::Post, "ping") => match caller {
                Who::Key(a) if !a.main => {
                    let n = app.store.load()?.projects.iter().filter(|p| a.scope.allows(&p.track)).count();
                    Ok(json!({"ok": true, "items": n, "version": env!("CARGO_PKG_VERSION"),
                        "access": {"name": a.name, "write": !a.scope.read_only, "tracks": a.scope.tracks.clone().unwrap_or_default()}}))
                }
                _ => Ok(json!({"ok": true, "items": app.store.load()?.projects.len(), "passwordSet": app.password_set(), "version": env!("CARGO_PKG_VERSION")})),
            },
            (Method::Post, "changes") => {
                let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
                let since = v.get("since").and_then(Value::as_u64).unwrap_or(0);
                let mut hub = app.hub.lock().unwrap();
                let (seq, changes) = hub.changes_since(since, &scope)?;
                let (questions, approvals) = hub.records_since(since, &scope)?;
                Ok(json!({"seq": seq, "changes": changes, "questions": questions, "approvals": approvals}))
            }
            (Method::Post, "keys/list") if by_key => Ok(json!({"keys": app.keys.lock().unwrap().list.iter().filter(|k| k.agent.is_empty()).map(|k| k.public()).collect::<Vec<_>>()})),
            (Method::Post, "agents/api-key") if by_key => {
                let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
                let clear = v.get("clear").and_then(Value::as_bool).unwrap_or(false);
                let key = v.get("key").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if !clear && (key.len() < 20 || key.len() > 400 || key.chars().any(|c| c.is_whitespace() || c.is_control())) {
                    return Err("That doesn't look like an API key. Copy the whole key and try again.".into());
                }
                if app.runner_hash.is_none() {
                    return Err("The agent runner isn't set up on this server yet.".into());
                }
                let slot = (agents::now_stamp(), if clear { None } else { Some(key) });
                {
                    let mut r = app.runner.lock().unwrap();
                    match v.get("kind").and_then(Value::as_str).unwrap_or("model") {
                        "scheduler" => r.pending_scheduler = Some(slot),
                        "model" => r.pending = Some(slot),
                        _ => return Err("Unknown kind of key.".into()),
                    }
                }
                Ok(app.runner_status_json())
            }
            (Method::Post, "agents/status") => Ok(app.runner_status_json()),
            (Method::Post, "media/upload") if by_key || matches!(caller, Who::Browser(true)) => {
                let place = if by_key { "desktop" } else { "web" };
                let name = pct_decode(req.header("X-Name").unwrap_or(""));
                let tags: Vec<String> = pct_decode(req.header("X-Tags").unwrap_or("")).split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
                let m = store_media(app, &req.body, &name, &tags, place)?;
                Ok(serde_json::to_value(m).unwrap())
            }
            (Method::Post, "media/upload") => Err("reauth".into()),
            (Method::Get, m) if m.starts_with("media/") => Err(format!("media:{}", &m[6..])),
            (Method::Post, "keys/create") if by_key => {
                let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
                let (entry, key) = app.keys.lock().unwrap().create(&v, &board_core::today())?;
                let mut out = entry.public();
                out["key"] = json!(key);
                Ok(out)
            }
            (Method::Post, "keys/revoke") if by_key => {
                let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
                app.keys.lock().unwrap().revoke(v.get("id").and_then(Value::as_str).unwrap_or(""))?;
                Ok(json!({"ok": true}))
            }
            (Method::Post, "sync") if by_key => {
                let req: SyncRequest = serde_json::from_slice(&req.body).map_err(|e| format!("The sync request couldn't be read: {e}"))?;
                let resp = app.hub.lock().unwrap().handle(&req)?;
                Ok(serde_json::to_value(resp).unwrap())
            }
            (Method::Post, "set-password") if by_key => {
                let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
                app.set_password(v.get("password").and_then(Value::as_str).unwrap_or(""))?;
                Ok(json!({"ok": true}))
            }
            (Method::Post, cmd) if cmd.starts_with("call/") => {
                let fresh = matches!(caller, Who::Browser(true) | Who::Key(_));
                call(app, &cmd[5..], &serde_json::from_slice(&req.body).unwrap_or(json!({})), fresh)
            }
            _ => Err("not-found".into()),
        }
    })();
    match result {
        Ok(v) => Reply::json(200, v),
        Err(e) if e == "not-found" => Reply::error(404, "Not found."),
        Err(e) if e == "reauth" => Reply::json(401, json!({"error": "For safety, enter the web password again before answering or approving.", "reauth": true})),
        Err(e) if e.starts_with("media:") => serve_media(app, &e[6..]),
        Err(e) if e == "use-export" => match commands::export_json(&app.store) {
            Ok(text) => Reply { status: 200, body: text.into_bytes(), ctype: "application/json; charset=utf-8", headers: vec![("Content-Disposition".into(), format!("attachment; filename=\"production-board-export-{}.json\"", board_core::today()))] },
            Err(e) => Reply::error(500, &e),
        },
        Err(e) => Reply::error(400, &e),
    }
}

/// The web page's board commands. Each change is numbered for sync at once.
fn call(app: &App, cmd: &str, a: &Value, fresh: bool) -> Result<Value, String> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut hub = app.hub.lock().unwrap();
    let out = match cmd {
        "app_info" => json!({
            "dataDir": "", "dataFile": "", "backupsDir": "", "exists": true, "exe": "", "web": true,
            "version": env!("CARGO_PKG_VERSION"), "today": board_core::today(), "tracks": board_core::model::tracks_json(),
        }),
        "load_board" => {
            let mut v = commands::board_payload(&app.store)?;
            v["exists"] = json!(true);
            v
        }
        "save_item" => json!(commands::save_item(&app.store, a.get("item").unwrap_or(&Value::Null), a.get("isNew").and_then(Value::as_bool).unwrap_or(false))?),
        "move_item" => {
            commands::move_item(&app.store, &s("id"), &s("track"), &s("stage"))?;
            Value::Null
        }
        "delete_item" => {
            commands::delete_item(&app.store, &s("id"))?;
            Value::Null
        }
        "answer_question" | "decide_approval" | "dismiss_waiting" | "run_agent" | "set_approval_images" | "update_media" | "remove_media" if !fresh => return Err("reauth".into()),
        "run_agent" | "set_approval_images" | "update_media" | "remove_media" => commands::agent_command(&app.store, cmd, a, "web")?,
        c if commands::AGENT_COMMANDS.contains(&c) => return Err("Agent settings are changed in the desktop app.".into()),
        "agent_status" => app.runner_status_json(),
        "answer_question" => {
            commands::answer_question(&app.store, &s("id"), &s("answer"), "web")?;
            Value::Null
        }
        "decide_approval" => {
            commands::decide_approval(&app.store, &s("id"), &s("decision"), &s("text"), "web")?;
            Value::Null
        }
        "dismiss_waiting" => json!(commands::dismiss_waiting(&app.store, &board_core::model::str_list(a.get("ids")), "web")?),
        _ => return Err(format!("The web board doesn't offer \"{cmd}\".")),
    };
    hub.reconcile()?;
    Ok(out)
}

/// The agent runner's calls. It reads the agents and their keys, records
/// runs and memory, and posts a notice to Waiting on you when it must.
fn runner_api(app: &App, req: &Req, rest: &str) -> Reply {
    let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let result = (|| -> Result<Value, String> {
        let mut hub = app.hub.lock().unwrap();
        match rest {
            "poll" => {
                let status = RunnerStatus {
                    last_seen: agents::now_stamp(),
                    version: s("version"),
                    api_key_set: v.get("apiKeySet").and_then(Value::as_bool).unwrap_or(false),
                    api_key_set_at: s("apiKeySetAt"),
                    api_key_stamp: s("apiKeyStamp"),
                    last_error: s("lastError"),
                    scheduler_key_set: v.get("schedulerKeySet").and_then(Value::as_bool).unwrap_or(false),
                    scheduler_key_set_at: s("schedulerKeySetAt"),
                    scheduler_key_stamp: s("schedulerKeyStamp"),
                    scheduler_accounts: vec![],
                    scheduler_error: s("schedulerError"),
                };
                let (api_key, sched_key) = {
                    let mut r = app.runner.lock().unwrap();
                    if r.pending.as_ref().is_some_and(|(stamp, _)| *stamp == status.api_key_stamp) {
                        r.pending = None;
                    }
                    if r.pending_scheduler.as_ref().is_some_and(|(stamp, _)| *stamp == status.scheduler_key_stamp) {
                        r.pending_scheduler = None;
                    }
                    let accounts = std::mem::take(&mut r.status.scheduler_accounts);
                    r.status = RunnerStatus { scheduler_accounts: if status.scheduler_key_set { accounts } else { vec![] }, ..status };
                    let _ = std::fs::write(app.runner_file(), serde_json::to_string_pretty(&r.status).unwrap());
                    (r.pending.clone(), r.pending_scheduler.clone())
                };
                let have: HashMap<String, String> = v.get("have").and_then(|h| serde_json::from_value(h.clone()).ok()).unwrap_or_default();
                let board = app.store.load()?;
                let new_keys = app.keys.lock().unwrap().sync_agents(&board.agents, &have, &board_core::today())?;
                if !new_keys.is_empty() {
                    app.store.modify(|b| {
                        for (aid, kid, _) in &new_keys {
                            if let Some(a) = b.agents.iter_mut().find(|a| a.id == *aid) {
                                a.key_id = kid.clone();
                            }
                        }
                        Ok(())
                    })?;
                    hub.reconcile()?;
                }
                let board = app.store.load()?;
                let mut out = agents::runner_view(&board);
                out["sends"] = json!(inbox::runner_sends(&board));
                out["newKeys"] = Value::Object(new_keys.into_iter().map(|(aid, kid, key)| (aid, json!({"keyId": kid, "key": key}))).collect());
                let hand = |p: Option<(String, Option<String>)>| p.map(|(stamp, key)| match key {
                    Some(k) => json!({"stamp": stamp, "set": k}),
                    None => json!({"stamp": stamp, "clear": true}),
                });
                if let Some(k) = hand(api_key) {
                    out["apiKey"] = k;
                }
                if let Some(k) = hand(sched_key) {
                    out["schedulerKey"] = k;
                }
                Ok(out)
            }
            "report" => {
                app.store.modify(|b| inbox::runner_report(b, &s("id"), &s("event"), &s("result"), &s("externalId"), &s("url")))?;
                hub.reconcile()?;
                Ok(json!({"ok": true}))
            }
            "accounts" => {
                let list: Vec<Value> = v.get("accounts").and_then(Value::as_array).cloned().unwrap_or_default().into_iter().take(100).map(|a| json!({
                    "id": a.get("id").and_then(Value::as_str).unwrap_or(""),
                    "platform": a.get("platform").and_then(Value::as_str).unwrap_or(""),
                    "displayName": a.get("displayName").and_then(Value::as_str).unwrap_or(""),
                    "username": a.get("username").and_then(Value::as_str).unwrap_or(""),
                    "status": a.get("status").and_then(Value::as_str).unwrap_or(""),
                })).collect();
                let mut r = app.runner.lock().unwrap();
                r.status.scheduler_accounts = list;
                let _ = std::fs::write(app.runner_file(), serde_json::to_string_pretty(&r.status).unwrap());
                Ok(json!({"ok": true}))
            }
            "run" => {
                app.store.modify(|b| agents::runner_record(b, v.get("run").unwrap_or(&Value::Null)))?;
                hub.reconcile()?;
                Ok(json!({"ok": true}))
            }
            "notes" => {
                let notes: Vec<String> = board_core::model::str_list(v.get("notes"));
                app.store.modify(|b| agents::runner_notes(b, &s("agentId"), &notes))?;
                hub.reconcile()?;
                Ok(json!({"ok": true}))
            }
            "notice" => {
                let text = s("text");
                if text.trim().is_empty() {
                    return Err("The notice has no text.".into());
                }
                let card = s("cardId");
                let agent = s("runAgent");
                let q = app.store.modify(|b| {
                    let card = if b.get(&card).is_some() { card.clone() } else { String::new() };
                    if agent.is_empty() {
                        inbox::ask(b, &card, "Agent runner", &text, vec![])
                    } else {
                        // A missed run: the owner can answer "Run it now".
                        inbox::ask_to_run(b, &card, "Agent runner", &text, &agent)
                    }
                })?;
                hub.reconcile()?;
                Ok(json!({"id": q.id}))
            }
            _ => Err("not-found".into()),
        }
    })();
    match result {
        Ok(v) => Reply::json(200, v),
        Err(e) if e == "not-found" => Reply::error(404, "Not found."),
        Err(e) => Reply::error(400, &e),
    }
}

/// Undo %XX escapes, as the page sends names in headers.
fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Keep an uploaded image and add it to the library.
fn store_media(app: &App, bytes: &[u8], name: &str, tags: &[String], place: &str) -> Result<media::MediaItem, String> {
    if bytes.len() > media::MAX_BYTES {
        return Err(format!("That image is too large. The most is {} MB.", media::MAX_BYTES / (1024 * 1024)));
    }
    let (mime, ext) = media::sniff(bytes).ok_or("That isn't a PNG, JPEG, WebP or GIF image.")?;
    let sha = hex(&sha256(bytes));
    let dir = app.store.dir.join("media");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't store the image: {e}"))?;
    let path = dir.join(format!("{sha}.{ext}"));
    if !path.is_file() {
        let tmp = dir.join(format!("{sha}.tmp"));
        std::fs::write(&tmp, bytes).map_err(|e| format!("Couldn't store the image: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("Couldn't store the image: {e}"))?;
    }
    let mut hub = app.hub.lock().unwrap();
    let m = app.store.modify(|b| media::add(b, &sha, ext, mime, bytes.len() as u64, name, tags, place))?;
    hub.reconcile()?;
    Ok(m)
}

/// One library image, by id.
fn serve_media(app: &App, id: &str) -> Reply {
    let Ok(b) = app.store.load() else { return Reply::error(500, "Couldn't read the board.") };
    let Some(m) = b.media.iter().find(|m| m.id == id) else { return Reply::error(404, "Not found.") };
    if !media::safe_file(&m.file) {
        return Reply::error(404, "Not found.");
    }
    let ctype: &'static str = match m.file.rsplit('.').next() {
        Some("png") => "image/png",
        Some("jpg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => return Reply::error(404, "Not found."),
    };
    match std::fs::read(app.store.dir.join("media").join(&m.file)) {
        Ok(data) => Reply { status: 200, body: data, ctype, headers: vec![("Cache-Control".into(), "private, max-age=86400".into())] },
        Err(_) => Reply::error(404, "Not found."),
    }
}

/// Streamable HTTP transport for the board's tools: one JSON-RPC message (or
/// batch) per POST, answered with JSON.
fn mcp(app: &App, req: &Req, scope: Scope) -> Reply {
    let msg: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return Reply::json(400, json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("Parse error: {e}")}})),
    };
    let mut hub = app.hub.lock().unwrap();
    let mut ctx = Ctx::scoped(app.store.clone(), scope);
    let reply = match &msg {
        Value::Array(batch) => {
            let out: Vec<Value> = batch.iter().filter_map(|m| board_core::mcp::handle(&mut ctx, m, false)).collect();
            if out.is_empty() { None } else { Some(Value::Array(out)) }
        }
        m => board_core::mcp::handle(&mut ctx, m, false),
    };
    let _ = hub.reconcile();
    match reply {
        Some(v) => Reply::json(200, v),
        None => Reply { status: 202, body: vec![], ctype: "application/json", headers: vec![] },
    }
}

// ---------- start-up ----------

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(data) = arg_after(&args, "--data-dir") else {
        eprintln!("usage: production-board-server --data-dir <folder> [--web-dir <folder>] [--listen <addr:port>] | --import <file>");
        std::process::exit(2);
    };
    let store = Store { dir: PathBuf::from(data) };
    if let Some(file) = arg_after(&args, "--import") {
        let incoming = match read_board_file(Path::new(&file)) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        };
        let n = incoming.projects.len();
        let r = store.modify(|b| {
            for it in incoming.projects {
                b.put(it);
            }
            Ok(())
        });
        match r.and_then(|_| Hub::open(store.clone()).map(|_| ())) {
            Ok(()) => println!("imported {n} items"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let listen = arg_after(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8080".into());
    let web_dir = PathBuf::from(arg_after(&args, "--web-dir").unwrap_or_else(|| "web".into()));
    let key_hash = std::env::var("PB_KEY_SHA256").ok().and_then(|h| unhex(&h));
    if key_hash.is_none() {
        eprintln!("warning: PB_KEY_SHA256 is not set; sync and agent sessions are disabled");
    }
    let hub = match Hub::open(store.clone()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("couldn't open the board: {e}");
            std::process::exit(1);
        }
    };
    let keys = Mutex::new(keys::Keys::load(&store.dir));
    let runner_hash = std::env::var("PB_RUNNER_SHA256").ok().and_then(|h| unhex(&h));
    let status: RunnerStatus = std::fs::read_to_string(store.dir.join("runner-status.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let runner = Mutex::new(Runner { status, pending: None, pending_scheduler: None });
    let app = Arc::new(App { hub: Mutex::new(hub), store, web_dir, key_hash, keys, auth: Mutex::new(Auth::default()), runner_hash, runner });
    app.load_sessions();
    let server = match Server::http(&listen) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("couldn't listen on {listen}: {e}");
            std::process::exit(1);
        }
    };
    println!("production board server {} listening on {listen}", env!("CARGO_PKG_VERSION"));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let (server, app) = (server.clone(), app.clone());
            std::thread::spawn(move || loop {
                let Ok(mut r) = server.recv() else { break };
                let reply = match read_req(&mut r) {
                    Ok(req) => route(&app, &req),
                    Err(reply) => reply,
                };
                send(r, reply);
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
}
