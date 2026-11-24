// The Agents screen: the helper agents, what they've spent this month, their
// runs and memory. Editing happens on the desktop; the web page shows the
// same screen read-only, with Run now.

import { $, call, el, errText, isWeb } from "./shared";
import { renderLibrary } from "./media";

interface Note { id: string; at: string; text: string; by: string }
interface Agent {
  id: string; name: string; tracks: string[]; writeCards: string[]; writeTracks: string[]; accounts: string[]; tools: string[]; instructions: string;
  schedule: { days: string[]; time: string }; model: string; perRunCap: number; monthlyCap: number; maxTurns: number;
  enabled: boolean; memory: Note[]; keyId: string; spentThisMonth: number;
  postTo?: Record<string, string>; mediaTags?: string[];
}
interface SchedAccount { id: string; platform: string; displayName: string; username: string; status: string }
interface Run {
  id: string; agentId: string; agentName: string; trigger: string; slot: string; requestedAt: string; requestedWhere: string;
  startedAt: string; endedAt: string; status: string; outcome: string; toolsUsed: string[]; estCost: number; turns: number; model: string;
}
export interface AgentsPayload {
  agents: Agent[]; runs: Run[]; monthlyCap: number; spentThisMonth: number; month: string;
  models: { id: string; label: string }[]; tools: string[];
}
interface Status {
  syncOff?: boolean; configured?: boolean; online?: boolean; lastSeen?: string; apiKeySet?: boolean; apiKeySetAt?: string;
  keyWaiting?: boolean; keyHere?: boolean; lastError?: string;
  schedulerKeySet?: boolean; schedulerKeySetAt?: string; schedulerKeyWaiting?: boolean; schedulerAccounts?: SchedAccount[]; schedulerError?: string;
}

const acctLabel = (a: SchedAccount) => `${a.platform.charAt(0) + a.platform.slice(1).toLowerCase()}: ${a.displayName || a.username}${a.username && a.displayName ? " (@" + a.username + ")" : ""}${a.status && a.status !== "active" ? " [" + a.status + "]" : ""}`;

const DAYS: [string, string][] = [["sun", "Sun"], ["mon", "Mon"], ["tue", "Tue"], ["wed", "Wed"], ["thu", "Thu"], ["fri", "Fri"], ["sat", "Sat"]];
const DAY_NAMES: Record<string, string> = { sun: "Sundays", mon: "Mondays", tue: "Tuesdays", wed: "Wednesdays", thu: "Thursdays", fri: "Fridays", sat: "Saturdays" };
const TOOL_LABELS: Record<string, string> = {
  board_summary: "Read the board summary", list_items: "List cards", get_item: "Read a card", list_tracks: "List tracks",
  get_answers: "Read answers to its questions", list_media: "Look through the image library", log_line: "Add a line to a card's log, nothing else", log_activity: "Log activity on a card, and its next step and status", update_item: "Change a card's fields",
  move_item: "Move a card", add_item: "Add a card", ask_owner: "Ask you a question", request_approval: "Ask your approval for an outside action",
};
const STATUS: Record<string, string> = { queued: "Waiting to start", running: "Running", done: "Done", failed: "Failed", skipped: "Skipped", missed: "Missed" };
/** The name the board gives the cold card check helper (agents.rs). */
const COLD_CHECK = "Cold card check";

let data: AgentsPayload | null = null;
let status: Status | null = null;
let editing: string | null = null; // agent id, or "new"
let openRuns = new Set<string>();
let hooks: { refresh: () => Promise<void>; tracks: () => { key: string; label: string }[] };

const money = (n: number) => "$" + (n || 0).toFixed(2);

function when(s: string): string {
  if (!s) return "";
  const d = new Date(s);
  if (isNaN(+d)) return s;
  return d.toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

function scheduleText(a: Agent): string {
  if (!a.schedule.days.length || !a.schedule.time) return "No schedule; runs when you ask";
  const [h, m] = a.schedule.time.split(":").map(Number);
  const t = new Date(2000, 0, 1, h, m).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  const days = a.schedule.days.length === 7 ? "Every day" : a.schedule.days.map((d) => DAY_NAMES[d]).join(", ");
  return `${days} at ${t} Eastern`;
}

function modelLabel(id: string): string {
  return data?.models.find((m) => m.id === id)?.label ?? id;
}

function msg(id: string, text: string, bad = false) {
  const m = $(id);
  m.textContent = text; m.hidden = !text; m.classList.toggle("ok", !bad);
  if (bad && text) m.scrollIntoView({ block: "nearest" });
}

/** What act() returns when the command failed (its message is already shown). */
const FAIL = Symbol("failed");

async function act(cmd: string, args: Record<string, unknown>, msgId = "g-msg"): Promise<unknown> {
  try {
    const r = isWeb ? await call(cmd, args) : await call("agent_command", { cmd, args });
    await hooks.refresh();
    return r;
  } catch (e) {
    if (e && typeof e === "object" && "reauth" in e) {
      msg(msgId, "For safety, sign in again before starting a run: reload the page and enter the web password.", true);
    } else msg(msgId, errText(e), true);
    return FAIL;
  }
}

export function setAgents(p: AgentsPayload | undefined) {
  if (!p) return;
  data = p;
  const d = $<HTMLDialogElement>("gdlg");
  if (d.open && !editing) render();
  else if (d.open) renderSpend();
}

async function loadStatus() {
  try { status = await call<Status>(isWeb ? "agent_status" : "runner_status"); }
  catch (e) { status = { lastError: errText(e) }; }
  renderKey();
}

function renderSpend() {
  if (!data) return;
  $("g-spent").textContent = `${money(data.spentThisMonth)} of ${money(data.monthlyCap)} this month`;
  const pct = data.monthlyCap > 0 ? Math.min(100, (data.spentThisMonth / data.monthlyCap) * 100) : 100;
  const bar = $("g-bar");
  bar.style.width = pct + "%";
  bar.classList.toggle("warn", pct >= 80);
  const cap = $<HTMLInputElement>("g-cap");
  if (document.activeElement !== cap) cap.value = String(data.monthlyCap);
}

function renderKey() {
  const s = status;
  const line = $("g-key-state");
  if (!s) { line.textContent = "Checking the runner…"; return; }
  if (s.syncOff) { line.textContent = "Sync is off. Agents run on the server, so turn on sync in Settings first."; return; }
  if (s.configured === false) { line.textContent = "The server doesn't have the agent runner set up yet."; return; }
  const parts: string[] = [];
  parts.push(s.online ? "The runner is online." : s.lastSeen ? `The runner was last seen ${when(s.lastSeen)}.` : "The runner hasn't reported in yet.");
  if (s.keyWaiting) parts.push("A key is waiting for the runner to pick it up (within a minute).");
  else if (s.apiKeySet) parts.push(`It has an API key${s.apiKeySetAt ? `, set ${when(s.apiKeySetAt)}` : ""}.`);
  else parts.push("It has no API key yet, so no agent can run.");
  if (s.lastError) parts.push(`Last problem: ${s.lastError}`);
  line.textContent = parts.join(" ");
  const sl = $("g-sched-state");
  const sp: string[] = [];
  if (s.schedulerKeyWaiting) sp.push("A key is waiting for the runner to pick it up (within a minute).");
  else if (s.schedulerKeySet) sp.push(`The runner has the scheduler key${s.schedulerKeySetAt ? `, set ${when(s.schedulerKeySetAt)}` : ""}.`);
  else sp.push("No scheduler key yet, so approved posts aren't sent anywhere.");
  const accts = s.schedulerAccounts ?? [];
  if (s.schedulerKeySet) sp.push(accts.length ? `${accts.length} connected account${accts.length > 1 ? "s" : ""}:` : "Its accounts show here within a minute or two of the key arriving.");
  if (s.schedulerError) sp.push(`Last problem: ${s.schedulerError}`);
  sl.textContent = sp.join(" ");
  const ul = $("g-sched-accts"); ul.textContent = "";
  accts.forEach((a) => ul.appendChild(el("li", null, acctLabel(a))));
}

function render() {
  if (!data) return;
  renderSpend();
  renderKey();
  const list = $("g-list");
  list.textContent = "";
  $("g-setup").hidden = isWeb || data.agents.length > 0;
  $("g-new").hidden = isWeb || data.agents.length === 0;
  $("g-cold").hidden = isWeb || data.agents.some((a) => a.name === COLD_CHECK);
  if (!data.agents.length) {
    list.appendChild(el("p", "none", isWeb ? "No agents yet. Set them up in the desktop app." : "No agents yet."));
  }
  for (const a of data.agents) list.appendChild(editing === a.id ? editor(a) : agentCard(a));
  if (editing === "new") list.appendChild(editor(null));
  renderLibrary($("g-lib"), hooks.refresh);
}

function agentCard(a: Agent): HTMLElement {
  const li = el("li", "gagent");
  const head = el("div", "ghead");
  head.appendChild(el("h4", null, a.name));
  head.appendChild(el("span", a.enabled ? "gon" : "goff", a.enabled ? "On" : "Off"));
  li.appendChild(head);
  const meta = el("p", "gmeta");
  meta.textContent = `${scheduleText(a)} · ${modelLabel(a.model)} · ${money(a.spentThisMonth)}${a.monthlyCap > 0 ? ` of ${money(a.monthlyCap)}` : ""} this month · up to ${money(a.perRunCap)} a run`;
  li.appendChild(meta);
  const reach = el("p", "gmeta");
  const label = (t: string) => hooks.tracks().find((x) => x.key === t)?.label ?? t;
  const tracks = a.tracks.length ? a.tracks.map(label).join(", ") : "every track";
  const writes = a.tools.some((t) => !["board_summary", "list_items", "get_item", "list_tracks", "get_answers"].includes(t));
  let changes = "Read-only.";
  if (writes) {
    if (a.writeCards.length) changes = `Changes only ${a.writeCards.join(", ")}.`;
    else if (a.writeTracks?.length) changes = `Changes and adds cards only on ${a.writeTracks.map(label).join(", ")}.`;
    else changes = "Can change cards on those tracks.";
  }
  if (a.tools.includes("log_line") && !a.tools.some((t) => ["log_activity", "update_item", "move_item", "add_item"].includes(t))) {
    const where = a.writeCards.length ? `, only to ${a.writeCards.join(", ")}` : a.writeTracks?.length ? `, only on ${a.writeTracks.map(label).join(", ")}` : "";
    changes = `Adds log lines to cards${where}; can't change anything else on them.`;
  }
  if (a.accounts?.length) changes += ` Proposes posts only for ${a.accounts.join(", ")}.`;
  reach.textContent = `Reads ${tracks}. ${changes}`;
  li.appendChild(reach);
  if (a.accounts?.length) {
    const accts = status?.schedulerAccounts ?? [];
    const lines = a.accounts.map((acc) => {
      const id = a.postTo?.[acc];
      const target = id ? accts.find((x) => x.id === id) : undefined;
      return `${acc} → ${id ? (target ? acctLabel(target) : "chosen scheduler account") : "not connected to the scheduler"}`;
    });
    li.appendChild(el("p", "gmeta", "Approved posts go to: " + lines.join("; ") + "."));
  }
  if (a.mediaTags?.length) li.appendChild(el("p", "gmeta", "Can use images tagged " + a.mediaTags.join(", ") + "."));

  const acts = el("div", "inline");
  const busy = data!.runs.some((r) => r.agentId === a.id && (r.status === "queued" || r.status === "running"));
  const run = el("button", "btn small", busy ? "Run waiting or under way" : "Run now");
  run.type = "button"; run.disabled = busy;
  run.addEventListener("click", async () => {
    run.disabled = true;
    msg("g-msg", isWeb ? "" : "Checking that this computer can reach the server…");
    if (await act("run_agent", { id: a.id }) !== FAIL) msg("g-msg", `${a.name} will start within a minute.`);
    else run.disabled = false;
  });
  acts.appendChild(run);
  if (!isWeb) {
    const ed = el("button", "btn small quiet", "Edit"); ed.type = "button";
    ed.addEventListener("click", () => { editing = a.id; render(); });
    acts.appendChild(ed);
  }
  li.appendChild(acts);

  // Memory
  const mem = el("details", "gsub");
  mem.appendChild(el("summary", null, `Memory (${a.memory.length} ${a.memory.length === 1 ? "note" : "notes"})`));
  const ul = el("ul", "gnotes");
  for (const n of a.memory.slice().reverse()) {
    const row = el("li");
    row.appendChild(el("span", "gwhen", `${n.at.slice(0, 10)} · ${n.by === "owner" ? "you" : "agent"}`));
    row.appendChild(el("span", "gtext", n.text));
    if (!isWeb) {
      const x = el("button", "btn small quiet", "Remove"); x.type = "button";
      x.addEventListener("click", () => void act("forget_agent_note", { id: a.id, note: n.id }));
      row.appendChild(x);
    }
    ul.appendChild(row);
  }
  if (!a.memory.length) ul.appendChild(el("li", "none", "Nothing yet. The agent adds notes for its next run; you can add your own."));
  mem.appendChild(ul);
  if (!isWeb) {
    const f = el("div", "inline");
    const inp = el("input"); inp.placeholder = "Add a note for its next run"; inp.maxLength = 1000; inp.setAttribute("aria-label", `Add a note to ${a.name}'s memory`);
    const add = el("button", "btn small", "Add note"); add.type = "button";
    add.addEventListener("click", async () => { if (inp.value.trim() && await act("add_agent_note", { id: a.id, text: inp.value }) !== FAIL) inp.value = ""; });
    f.append(inp, add);
    mem.appendChild(f);
  }
  li.appendChild(mem);

  // Runs
  const runs = data!.runs.filter((r) => r.agentId === a.id).slice(0, 10);
  const rd = el("details", "gsub");
  if (openRuns.has(a.id)) rd.open = true;
  rd.addEventListener("toggle", () => { if (rd.open) openRuns.add(a.id); else openRuns.delete(a.id); });
  const last = runs[0];
  rd.appendChild(el("summary", null, last ? `Runs · last: ${STATUS[last.status] ?? last.status}, ${when(last.endedAt || last.startedAt || last.requestedAt)}` : "Runs · none yet"));
  const rl = el("ol", "gruns");
  for (const r of runs) {
    const row = el("li", "grun s-" + r.status);
    const top = el("div", "grtop");
    top.appendChild(el("b", null, STATUS[r.status] ?? r.status));
    top.appendChild(el("span", null, `${when(r.startedAt || r.requestedAt)} · ${r.trigger === "schedule" ? "scheduled" : `asked from the ${r.requestedWhere === "web" ? "web" : "desktop"}`}${r.estCost ? ` · about ${money(r.estCost)}` : ""}${r.turns ? ` · ${r.turns} turns` : ""}`));
    row.appendChild(top);
    if (r.outcome) row.appendChild(el("p", "gtext", r.outcome));
    if (r.toolsUsed?.length) row.appendChild(el("p", "gmeta", "Tools used: " + [...new Set(r.toolsUsed)].join(", ")));
    rl.appendChild(row);
  }
  rd.appendChild(rl);
  li.appendChild(rd);
  return li;
}

function editor(a: Agent | null): HTMLElement {
  const li = el("li", "gagent gedit");
  const v: Agent = a ?? {
    id: "", name: "", tracks: [], writeCards: [], writeTracks: [], accounts: [], tools: ["board_summary", "list_items", "get_item", "list_tracks"], instructions: "",
    schedule: { days: [], time: "08:00" }, model: data!.models[1]?.id ?? "", perRunCap: 0.5, monthlyCap: 5, maxTurns: 12, enabled: true,
    memory: [], keyId: "", spentThisMonth: 0,
  };
  const f = (label: string, input: HTMLElement, hint?: string) => {
    const d = el("div", "f");
    const id = "ge-" + Math.random().toString(36).slice(2, 8);
    input.id = id;
    const l = el("label", null, label); l.htmlFor = id;
    d.appendChild(l);
    if (hint) d.appendChild(el("p", "hint", hint));
    d.appendChild(input);
    return d;
  };
  li.appendChild(el("h4", null, a ? `Edit ${a.name}` : "New agent"));
  const name = el("input"); name.value = v.name; name.maxLength = 60;
  li.appendChild(f("Name", name));
  const on = el("label", "check"); const onBox = el("input"); onBox.type = "checkbox"; onBox.checked = v.enabled;
  on.append(onBox, document.createTextNode(" On (runs on its schedule and when asked)"));
  li.appendChild(on);
  const ins = el("textarea"); ins.rows = 7; ins.value = v.instructions;
  li.appendChild(f("Instructions", ins, "What it should do each run, in plain words."));

  const days = el("fieldset", "gdays");
  days.appendChild(el("legend", null, "Runs on"));
  const dayBoxes: Record<string, HTMLInputElement> = {};
  for (const [k, lab] of DAYS) {
    const l = el("label", "check"); const b = el("input"); b.type = "checkbox"; b.checked = v.schedule.days.includes(k);
    dayBoxes[k] = b; l.append(b, document.createTextNode(" " + lab)); days.appendChild(l);
  }
  const time = el("input"); time.type = "time"; time.value = v.schedule.time || "08:00";
  const tl = el("label", "check"); tl.append(document.createTextNode("at "), time, document.createTextNode(" Eastern"));
  days.appendChild(tl);
  li.appendChild(days);

  const grid = el("div", "grid2");
  const model = el("select");
  for (const m of data!.models) { const o = el("option", null, m.label); o.value = m.id; o.selected = m.id === v.model; model.appendChild(o); }
  grid.appendChild(f("Model", model));
  const turns = el("input"); turns.type = "number"; turns.min = "1"; turns.max = "50"; turns.value = String(v.maxTurns);
  grid.appendChild(f("Most turns a run", turns));
  const per = el("input"); per.type = "number"; per.min = "0.05"; per.max = "10"; per.step = "0.05"; per.value = String(v.perRunCap);
  grid.appendChild(f("Most a run may spend ($)", per));
  const mcap = el("input"); mcap.type = "number"; mcap.min = "0"; mcap.step = "1"; mcap.value = String(v.monthlyCap);
  grid.appendChild(f("Its monthly cap ($, 0 = none)", mcap));
  li.appendChild(grid);

  const tr = el("fieldset", "gdays");
  tr.appendChild(el("legend", null, "Tracks it can see (none ticked = every track)"));
  const trackBoxes: Record<string, HTMLInputElement> = {};
  for (const t of hooks.tracks()) {
    const l = el("label", "check"); const b = el("input"); b.type = "checkbox"; b.checked = v.tracks.includes(t.key);
    trackBoxes[t.key] = b; l.append(b, document.createTextNode(" " + t.label)); tr.appendChild(l);
  }
  li.appendChild(tr);

  const wt = el("fieldset", "gdays");
  wt.appendChild(el("legend", null, "Tracks it may change or add cards on (none ticked = the tracks it can see)"));
  const writeBoxes: Record<string, HTMLInputElement> = {};
  for (const t of hooks.tracks()) {
    const l = el("label", "check"); const b = el("input"); b.type = "checkbox"; b.checked = (v.writeTracks ?? []).includes(t.key);
    writeBoxes[t.key] = b; l.append(b, document.createTextNode(" " + t.label)); wt.appendChild(l);
  }
  li.appendChild(wt);

  const tl2 = el("fieldset", "gtools");
  tl2.appendChild(el("legend", null, "Board tools it may use"));
  const toolBoxes: Record<string, HTMLInputElement> = {};
  for (const t of data!.tools) {
    const l = el("label", "check"); const b = el("input"); b.type = "checkbox"; b.checked = v.tools.includes(t);
    toolBoxes[t] = b; l.append(b, document.createTextNode(" " + (TOOL_LABELS[t] ?? t))); tl2.appendChild(l);
  }
  li.appendChild(tl2);
  const cards = el("input"); cards.value = v.writeCards.join(", "); cards.spellcheck = false;
  li.appendChild(f("Cards it may change", cards, "Card ids, separated by commas. Leave empty to let it change any card on its tracks."));
  const accts = el("textarea"); accts.rows = 2; accts.value = (v.accounts ?? []).join("\n"); accts.spellcheck = false;
  li.appendChild(f("Accounts it may propose actions for", accts, "One per line, exactly as it should name them. Leave empty for any. Its approval requests for any other account are refused."));
  const sched = status?.schedulerAccounts ?? [];
  const mapSel: Record<string, HTMLSelectElement> = {};
  if ((v.accounts ?? []).length) {
    const fs = el("fieldset", "gtools");
    fs.appendChild(el("legend", null, "Where its approved posts go"));
    if (!sched.length) fs.appendChild(el("p", "hint", "The scheduler's accounts show here once the runner has the scheduler key and has looked."));
    for (const acc of v.accounts) {
      const sel = el("select");
      const none = el("option", null, "Not connected (approved posts aren't sent)"); none.value = ""; sel.appendChild(none);
      for (const s of sched) { const o = el("option", null, acctLabel(s)); o.value = s.id; o.selected = v.postTo?.[acc] === s.id; sel.appendChild(o); }
      if (v.postTo?.[acc] && !sched.some((s) => s.id === v.postTo![acc])) { const o = el("option", null, "The account chosen before"); o.value = v.postTo[acc]; o.selected = true; sel.appendChild(o); }
      mapSel[acc] = sel;
      const row = el("label", "gmap"); row.append(el("span", null, acc), sel); fs.appendChild(row);
    }
    li.appendChild(fs);
  }
  const mtags = el("input"); mtags.value = (v.mediaTags ?? []).join(", ");
  li.appendChild(f("Image tags it may use", mtags, "Comma-separated, e.g. its pen name. It sees and attaches only library images with one of these tags."));
  li.appendChild(el("p", "hint", "It can't do anything outside the board itself. A post it drafts goes to the scheduler only after you approve that exact post, and only to the account chosen above."));

  const m = el("p", "msg"); m.id = "ge-msg"; m.hidden = true;
  li.appendChild(m);
  const acts = el("div", "actions");
  const save = el("button", "btn primary small", "Save"); save.type = "button";
  save.addEventListener("click", async () => {
    const agent = {
      ...v, name: name.value.trim(), enabled: onBox.checked, instructions: ins.value,
      schedule: { days: DAYS.map(([k]) => k).filter((k) => dayBoxes[k].checked), time: time.value },
      model: model.value, maxTurns: +turns.value || 12, perRunCap: +per.value || 0.5, monthlyCap: +mcap.value || 0,
      tracks: Object.keys(trackBoxes).filter((k) => trackBoxes[k].checked),
      tools: Object.keys(toolBoxes).filter((k) => toolBoxes[k].checked),
      writeCards: cards.value.split(",").map((s) => s.trim()).filter(Boolean),
      writeTracks: Object.keys(writeBoxes).filter((k) => writeBoxes[k].checked),
      accounts: accts.value.split("\n").map((s) => s.trim()).filter(Boolean),
      postTo: Object.fromEntries(Object.entries(mapSel).map(([k, s]) => [k, s.value]).filter(([, val]) => val)),
      mediaTags: mtags.value.split(",").map((s) => s.trim()).filter(Boolean),
    };
    if (!agent.name) { msg("ge-msg", "Give the agent a name.", true); return; }
    if (await act("save_agent", { agent }, "ge-msg") !== FAIL) { editing = null; render(); }
  });
  const cancel = el("button", "btn small quiet", "Cancel"); cancel.type = "button";
  cancel.addEventListener("click", () => { editing = null; render(); });
  acts.append(save, cancel);
  if (a) {
    const rm = el("button", "btn small quiet danger", "Remove agent"); rm.type = "button";
    rm.addEventListener("click", async () => {
      if (rm.dataset.sure !== "1") { rm.dataset.sure = "1"; rm.textContent = "Remove it? Click again"; return; }
      if (await act("remove_agent", { id: a.id }, "ge-msg") !== FAIL) { editing = null; render(); }
    });
    acts.appendChild(rm);
  }
  li.appendChild(acts);
  return li;
}

export function setupAgents(h: typeof hooks) {
  hooks = h;
  const d = $<HTMLDialogElement>("gdlg");
  $("open-agents").addEventListener("click", () => { editing = null; msg("g-msg", ""); render(); d.showModal(); void loadStatus(); });
  $("g-close").addEventListener("click", () => d.close());
  if (isWeb) {
    $("g-key").hidden = true;
    $("g-sched").hidden = true;
    $<HTMLInputElement>("g-cap").disabled = true;
    $("g-cap-save").hidden = true;
    $("g-web-note").hidden = false;
  }
  $("g-cap-save").addEventListener("click", async () => {
    const v = parseFloat($<HTMLInputElement>("g-cap").value);
    if (!(v >= 0)) { msg("g-msg", "The monthly cap has to be zero or more.", true); return; }
    if (await act("set_agent_cap", { monthlyCap: v }) !== FAIL) msg("g-msg", `The monthly cap for all agents is now ${money(v)}.`);
  });
  $("g-setup").addEventListener("click", async () => {
    if (await act("add_summary_helper", {}) !== FAIL) msg("g-msg", "Added the weekly summary helper and its Board helpers card. It runs Mondays at 7:00 AM; use Run now to try it.");
  });
  $("g-cold").addEventListener("click", async () => {
    if (await act("add_cold_check_helper", {}) !== FAIL) msg("g-msg", "Added the cold card check. Mondays at 7:30 AM it asks you, in Waiting on you, whether to keep, park or drop each card that has gone cold. It never removes a card; use Run now to try it.");
  });
  $("g-new").addEventListener("click", () => { editing = "new"; render(); });
  $("g-key-send").addEventListener("click", async () => {
    const inp = $<HTMLInputElement>("g-key-in");
    if (!inp.value.trim()) { msg("g-key-msg", "Paste the key first.", true); return; }
    try {
      status = await call<Status>("agents_set_key", { key: inp.value });
      inp.value = "";
      msg("g-key-msg", "Sent. The runner picks it up within a minute; the key isn't shown again.");
      renderKey();
      window.setTimeout(() => void loadStatus(), 35_000);
    } catch (e) { msg("g-key-msg", errText(e), true); }
  });
  $("g-sched-send").addEventListener("click", async () => {
    const inp = $<HTMLInputElement>("g-sched-in");
    if (!inp.value.trim()) { msg("g-sched-msg", "Paste the key first.", true); return; }
    try {
      status = await call<Status>("agents_set_key", { key: inp.value, kind: "scheduler" });
      inp.value = "";
      msg("g-sched-msg", "Sent. The runner picks it up within a minute; the key isn't shown again.");
      renderKey();
      window.setTimeout(() => void loadStatus(), 35_000);
    } catch (e) { msg("g-sched-msg", errText(e), true); }
  });
  $("g-sched-clear").addEventListener("click", async () => {
    try { status = await call<Status>("agents_clear_key", { kind: "scheduler" }); msg("g-sched-msg", "The key will be removed from the runner within a minute."); renderKey(); }
    catch (e) { msg("g-sched-msg", errText(e), true); }
  });
  $("g-key-clear").addEventListener("click", async () => {
    try { status = await call<Status>("agents_clear_key"); msg("g-key-msg", "The key will be removed from the runner within a minute."); renderKey(); }
    catch (e) { msg("g-key-msg", errText(e), true); }
  });
}
