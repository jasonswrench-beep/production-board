// Waiting on you: questions from work sessions and agents, and actions that
// wait for the owner's yes. Shown as a strip above the board and on each card.
// The same code runs in the desktop window and on the web board.

import { $, call, el, errText, isWeb } from "./shared";
import { pickImages, setReauth, thumb } from "./media";

export interface QuestionRec {
  id: string; card: string; cardId: string; from: string; question: string; choices: string[];
  askedAt: string; status: "open" | "stale" | "answered"; answer: string; answeredAt: string; answeredWhere: string;
}
export interface ApprovalRec {
  id: string; card: string; cardId: string; from: string;
  action: { tool: string; account: string; text: string; when: string; at?: string };
  finalText: string; edited: boolean; status: "open" | "approved" | "declined" | "expired" | "sending" | "done" | "failed";
  note: string; createdAt: string; expiresAt: string; decidedAt: string; decidedWhere: string;
  images?: string[]; imagesEdited?: boolean; result?: string; postedUrl?: string;
}

interface Hooks { openCard: (id: string) => void; refresh: () => Promise<void> }
let hooks: Hooks;
let questions: QuestionRec[] = [];
let approvals: ApprovalRec[] = [];

// What he's typing survives the board refreshing underneath him.
const drafts = new Map<string, string>();
const modes = new Map<string, "edit" | "decline">();

export function setupInbox(h: Hooks) {
  hooks = h;
  if (isWeb) { setupReauth(); setReauth(askPassword); }
}

export function setRecords(q: QuestionRec[] | undefined, a: ApprovalRec[] | undefined) {
  questions = q || []; approvals = a || [];
}

const isOpenQ = (q: QuestionRec) => q.status === "open" || q.status === "stale";
const isOpenA = (a: ApprovalRec) => a.status === "open" || a.status === "expired";
export function waitingCount(cardId?: string) {
  const mine = (x: { cardId: string }) => cardId == null || x.cardId === cardId;
  return questions.filter((q) => isOpenQ(q) && mine(q)).length + approvals.filter((a) => isOpenA(a) && mine(a)).length;
}

/* ---------- times ---------- */
function when(s: string) {
  const t = Date.parse(s); if (isNaN(t)) return "";
  const mins = Math.round((Date.now() - t) / 60000);
  if (mins < 1) return "just now";
  if (mins < 60) return mins + " min ago";
  if (mins < 24 * 60) return Math.round(mins / 60) + " h ago";
  const d = new Date(t);
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" }) + ", " + d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
}
function daysLeft(s: string) { const t = Date.parse(s); return isNaN(t) ? null : Math.ceil((t - Date.now()) / 86400000); }
const place = (w: string) => (w === "web" ? "on the web" : "on the desktop");

/* ---------- acting, with a fresh sign-in on the web ---------- */
let reauthWaiter: ((ok: boolean) => void) | null = null;
function setupReauth() {
  const dlg = $<HTMLDialogElement>("rdlg");
  $("rform").addEventListener("submit", async (e) => {
    e.preventDefault();
    const m = $("r-msg"); m.hidden = true;
    try {
      const r = await fetch("/api/login", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ password: $<HTMLInputElement>("r-pw").value }), credentials: "same-origin" });
      const j = await r.json().catch(() => null);
      if (!r.ok) throw (j && j.error) || "That didn't work.";
      $<HTMLInputElement>("r-pw").value = ""; dlg.close(); reauthWaiter?.(true); reauthWaiter = null;
    } catch (err) { m.textContent = errText(err); m.hidden = false; }
  });
  $("r-cancel").addEventListener("click", () => dlg.close());
  dlg.addEventListener("close", () => { reauthWaiter?.(false); reauthWaiter = null; });
}
function askPassword(): Promise<boolean> {
  return new Promise((res) => { reauthWaiter = res; $("r-msg").hidden = true; $<HTMLDialogElement>("rdlg").showModal(); $("r-pw").focus(); });
}
async function act(cmd: string, args: Record<string, unknown>) {
  try { await call(cmd, args); }
  catch (e) {
    if (!(e && typeof e === "object" && "reauth" in e)) throw e;
    if (!(await askPassword())) throw "Not sent. Sign in again to answer or approve.";
    await call(cmd, args);
  }
}

/** Take entries off the list without deciding them; none means all of them. */
async function dismiss(ids: string[], btn: HTMLButtonElement, msg: HTMLElement) {
  btn.disabled = true; msg.hidden = true;
  try { await act("dismiss_waiting", { ids }); ids.forEach((id) => { drafts.delete("q:" + id); drafts.delete("a:" + id); modes.delete("a:" + id); }); await hooks.refresh(); }
  catch (e) { msg.textContent = errText(e); msg.hidden = false; btn.disabled = false; }
}

/* ---------- one entry ---------- */
function meta(from: string, cardId: string, cardTitle: string, stamp: string, inCard: boolean, extra?: HTMLElement) {
  const m = el("div", "wmeta");
  m.appendChild(el("span", "wfrom", from || "Someone"));
  if (!inCard && cardId) {
    const b = el("button", "wcard", cardTitle || "a card"); b.type = "button";
    b.addEventListener("click", () => hooks.openCard(cardId));
    m.appendChild(document.createTextNode(" on ")); m.appendChild(b);
  }
  m.appendChild(el("span", "wwhen", when(stamp)));
  if (extra) m.appendChild(extra);
  return m;
}

function draftBox(key: string, placeholder: string, initial = "") {
  const t = el("textarea", "wbox"); t.rows = 2; t.placeholder = placeholder; t.dataset.key = key;
  t.setAttribute("aria-label", placeholder);
  t.value = drafts.has(key) ? drafts.get(key)! : initial;
  t.addEventListener("input", () => drafts.set(key, t.value));
  return t;
}

function questionEntry(q: QuestionRec, inCard: boolean) {
  const li = el("li", "wq" + (q.status === "stale" ? " stale" : ""));
  const tag = q.status === "stale" ? el("span", "wtag", "stale: the session may have ended") : undefined;
  li.appendChild(meta(q.from, q.cardId, q.card, q.askedAt, inCard, tag));
  li.appendChild(el("p", "wtext", q.question));
  const key = "q:" + q.id;
  const msg = el("p", "msg"); msg.hidden = true;
  // A notice that only needs acknowledging: one click and it's gone.
  if (q.choices.length === 1 && q.choices[0] === "OK") {
    const row = el("div", "actions");
    const ok = el("button", "btn primary small", "OK"); ok.type = "button";
    ok.addEventListener("click", async () => {
      ok.disabled = true; msg.hidden = true;
      try { await act("answer_question", { id: q.id, answer: "OK" }); await hooks.refresh(); }
      catch (e) { msg.textContent = errText(e); msg.hidden = false; ok.disabled = false; }
    });
    row.appendChild(ok); li.appendChild(row); li.appendChild(msg);
    return li;
  }
  const box = draftBox(key, "Your answer");
  if (q.choices.length) {
    const ch = el("div", "wchoices"); ch.setAttribute("role", "group"); ch.setAttribute("aria-label", "Choices");
    q.choices.forEach((c) => {
      const b = el("button", "chip", c); b.type = "button"; b.setAttribute("aria-pressed", String(box.value === c));
      b.addEventListener("click", () => { box.value = c; drafts.set(key, c); ch.querySelectorAll("button").forEach((x) => x.setAttribute("aria-pressed", String(x === b))); });
      ch.appendChild(b);
    });
    li.appendChild(ch);
  }
  const form = el("div", "wform"); form.appendChild(box);
  const send = el("button", "btn primary small", "Send answer"); send.type = "button";
  send.addEventListener("click", async () => {
    send.disabled = true; msg.hidden = true;
    try { await act("answer_question", { id: q.id, answer: box.value }); drafts.delete(key); await hooks.refresh(); }
    catch (e) { msg.textContent = errText(e); msg.hidden = false; send.disabled = false; }
  });
  const skip = el("button", "btn quiet small", "Dismiss"); skip.type = "button";
  skip.title = "Take this off the list without answering it";
  skip.addEventListener("click", () => void dismiss([q.id], skip, msg));
  form.appendChild(send); form.appendChild(skip); li.appendChild(form); li.appendChild(msg);
  return li;
}

function approvalEntry(a: ApprovalRec, inCard: boolean) {
  const expired = a.status === "expired";
  const li = el("li", "wa" + (expired ? " expired" : ""));
  const left = daysLeft(a.expiresAt);
  const tag = el("span", "wtag", expired ? "expired" : left != null ? (left <= 1 ? "expires within a day" : "expires in " + left + " days") : "");
  li.appendChild(meta(a.from, a.cardId, a.card, a.createdAt, inCard, tag));
  const what = [a.action.tool, a.action.account, a.action.when].filter(Boolean).join(" · ");
  const w = el("p", "wwhat"); w.appendChild(el("span", "lab", "Wants to ")); w.appendChild(document.createTextNode(what)); li.appendChild(w);
  const key = "a:" + a.id, mode = modes.get(key);
  const msg = el("p", "msg"); msg.hidden = true;
  const run = async (decision: string, text: string, btn: HTMLButtonElement) => {
    btn.disabled = true; msg.hidden = true;
    try { await act("decide_approval", { id: a.id, decision, text }); drafts.delete(key); modes.delete(key); await hooks.refresh(); }
    catch (e) { msg.textContent = errText(e); msg.hidden = false; btn.disabled = false; }
  };
  const btn = (label: string, cls: string, f: (b: HTMLButtonElement) => void) => { const b = el("button", "btn small " + cls, label); b.type = "button"; b.addEventListener("click", () => f(b)); return b; };
  const row = el("div", "actions");
  if (mode === "edit") {
    const box = draftBox(key, "The text that would go out", a.finalText); box.rows = 5;
    li.appendChild(box);
    row.appendChild(btn("Save edit", "primary", (b) => void run("edit", box.value, b)));
    row.appendChild(btn("Cancel", "quiet", () => { modes.delete(key); drafts.delete(key); void hooks.refresh(); }));
  } else {
    const t = el("p", "wtext", a.finalText); li.appendChild(t);
    if (a.edited) li.appendChild(el("p", "hint", "You edited this text; the edited version is what would go out."));
    const imgs = a.images ?? [];
    if (imgs.length) {
      const row = el("div", "wimgs"); imgs.forEach((id) => row.appendChild(thumb(id))); li.appendChild(row);
    }
    if (a.imagesEdited) li.appendChild(el("p", "hint", imgs.length ? "You chose these images." : "You removed the images."));
    if (mode === "decline") {
      const box = draftBox(key, "A note for the asker (optional)");
      li.appendChild(box);
      row.appendChild(btn("Decline", "danger", (b) => void run("decline", box.value, b)));
      row.appendChild(btn("Cancel", "quiet", () => { modes.delete(key); drafts.delete(key); void hooks.refresh(); }));
    } else if (expired) {
      row.appendChild(btn("Extend 7 days", "", (b) => void run("extend", "", b)));
      row.appendChild(btn("Dismiss", "quiet", (b) => void dismiss([a.id], b, msg)));
    } else {
      row.appendChild(btn("Approve", "primary", (b) => void run("approve", "", b)));
      row.appendChild(btn("Edit", "", () => { modes.set(key, "edit"); void hooks.refresh(); }));
      row.appendChild(btn(imgs.length ? "Images (" + imgs.length + ")" : "Add image", "", async (b) => {
        const ids = await pickImages(imgs, "Choose up to 4 images to go with this post. What you approve is the text with these images.");
        if (ids == null) return;
        b.disabled = true; msg.hidden = true;
        try {
          if (isWeb) await act("set_approval_images", { id: a.id, images: ids });
          else await call("agent_command", { cmd: "set_approval_images", args: { id: a.id, images: ids } });
          await hooks.refresh();
        } catch (e) { msg.textContent = errText(e); msg.hidden = false; b.disabled = false; }
      }));
      row.appendChild(btn("Decline", "quiet danger", () => { modes.set(key, "decline"); void hooks.refresh(); }));
    }
  }
  li.appendChild(row); li.appendChild(msg);
  return li;
}

function settledEntry(text: string, sub: string) {
  const li = el("li", "wdone"); li.appendChild(el("p", "wtext", text)); li.appendChild(el("p", "hint", sub)); return li;
}

/* ---------- rendering ---------- */
function openEntries(cardId?: string) {
  const mine = (x: { cardId: string }) => cardId == null || x.cardId === cardId;
  const rows: { at: string; li: HTMLElement }[] = [];
  questions.filter((q) => isOpenQ(q) && mine(q)).forEach((q) => rows.push({ at: q.askedAt, li: questionEntry(q, cardId != null) }));
  approvals.filter((a) => isOpenA(a) && mine(a)).forEach((a) => rows.push({ at: a.createdAt, li: approvalEntry(a, cardId != null) }));
  return rows.sort((x, y) => Date.parse(y.at) - Date.parse(x.at)).map((r) => r.li);
}

/** Re-render while keeping the cursor in whatever box he was typing in. */
function keepFocus(render: () => void) {
  const a = document.activeElement as HTMLTextAreaElement | null;
  const key = a?.dataset?.key; const pos = a?.selectionStart ?? null;
  render();
  if (key) {
    const again = document.querySelector<HTMLTextAreaElement>('textarea[data-key="' + CSS.escape(key) + '"]');
    if (again) { again.focus(); if (pos != null) again.setSelectionRange(pos, pos); }
  }
}

let confirmingClear = false;
function clearAllControl(ids: string[]) {
  const n = ids.length;
  const box = $("wait-clear"); box.textContent = "";
  if (n < 2) { confirmingClear = false; return; }
  const msg = el("p", "msg"); msg.hidden = true;
  const b = (label: string, cls: string, f: (x: HTMLButtonElement) => void) => { const x = el("button", "btn small " + cls, label); x.type = "button"; x.addEventListener("click", () => f(x)); return x; };
  if (!confirmingClear) {
    box.appendChild(b("Clear all", "quiet", () => { confirmingClear = true; clearAllControl(ids); ($("wait-clear").querySelector("button.danger") as HTMLButtonElement | null)?.focus(); }));
  } else {
    box.appendChild(el("span", "", "Clear all " + n + "? Posts waiting for approval are declined, so nothing is sent."));
    box.appendChild(b("Yes, clear all", "danger", (x) => { confirmingClear = false; void dismiss(ids, x, msg); }));
    box.appendChild(b("Cancel", "quiet", () => { confirmingClear = false; clearAllControl(ids); }));
  }
  box.appendChild(msg);
}

export function renderWaiting(show: boolean) {
  keepFocus(() => {
    const sec = $("wait"); const items = openEntries();
    sec.hidden = !show || !items.length;
    $("wait-n").textContent = String(items.length);
    clearAllControl([...questions.filter(isOpenQ).map((q) => q.id), ...approvals.filter(isOpenA).map((a) => a.id)]);
    const ol = $("wait-list"); ol.textContent = "";
    items.forEach((li) => ol.appendChild(li));
  });
}

/** The card dialog's part: what waits on this card, and the last few settled. */
export function renderCardWaiting(cardId: string | null) {
  keepFocus(() => {
    const box = $("d-wait"); const ol = $("d-wait-list"); ol.textContent = "";
    if (!cardId) { box.hidden = true; return; }
    const items = openEntries(cardId);
    items.forEach((li) => ol.appendChild(li));
    const done: { at: string; li: HTMLElement }[] = [];
    questions.filter((q) => q.cardId === cardId && q.status === "answered").forEach((q) =>
      done.push({ at: q.answeredAt, li: settledEntry(q.question, "Answered " + place(q.answeredWhere) + ", " + when(q.answeredAt) + ": " + q.answer) }));
    approvals.filter((a) => a.cardId === cardId && a.status !== "open" && a.status !== "expired").forEach((a) => {
      const decided = (a.status === "declined" ? "Declined " : "Approved ") + place(a.decidedWhere) + ", " + when(a.decidedAt) + (a.note ? ". Note: " + a.note : "");
      const after = a.status === "sending" ? " Being sent now." : a.status === "done" ? " " + (a.result || "Scheduled.") + (a.postedUrl ? " Posted: " + a.postedUrl : "") : a.status === "failed" ? " Not sent: " + (a.result || "it failed.") : "";
      done.push({ at: a.decidedAt, li: settledEntry(a.finalText, decided + "." + after) });
    });
    done.sort((x, y) => Date.parse(y.at) - Date.parse(x.at)).slice(0, 3).forEach((d) => ol.appendChild(d.li));
    $("d-wait-h").textContent = items.length ? "Waiting on you" : "Recent answers and approvals";
    box.hidden = !ol.childNodes.length;
  });
}
