// The agent runner: a small program in its own container next to the board
// server. Every 30 seconds it asks the board what agents there are and what
// is waiting, starts at most one run at a time, and records each run back on
// the board. It holds the secrets (the API key and each agent's board key)
// in one file only it can read.
//
// It is also the one program that carries out an approved action: a post the
// owner approved goes to the social scheduler, once, exactly as approved, for
// its approved time (see sendApproved). Nothing else outside the board is
// ever done.
//
// Settings, from the environment:
//   BOARD_URL          the board server, e.g. http://production-board:8080
//   RUNNER_KEY_FILE    a file holding the runner's own key for the board
//   DATA_DIR           where secrets.json is kept (default /data)
//   SCHEDULER_API_URL  the social scheduler's API address

import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { runAgent } from "./agent.js";
import { type Agent, budgetFor, dueSlot, missedNotice, missedSlots, type Run, stamp } from "./plan.js";
import { type SchedAccount, Scheduler } from "./scheduler.js";

const VERSION = "1.10.7";
const POLL_MS = 30_000;

interface Secrets {
  apiKey?: string;
  apiKeySetAt?: string;
  apiKeyStamp?: string;
  agentKeys: Record<string, { keyId: string; key: string }>;
  /** Cap notices already posted, so each is posted once a month. */
  notices: string[];
  schedulerKey?: string;
  schedulerKeySetAt?: string;
  schedulerKeyStamp?: string;
}

/** An approved post, as the board lists it for the runner. */
interface Send {
  id: string; cardId: string; from: string; account: string; at: string; text: string; images: string[];
  status: "approved" | "sending" | "done"; externalId: string;
}

interface View {
  agents: Agent[];
  runs: Run[];
  monthlyCap: number;
  month: string;
  newKeys: Record<string, { keyId: string; key: string }>;
  apiKey?: { stamp: string; set?: string; clear?: boolean };
  schedulerKey?: { stamp: string; set?: string; clear?: boolean };
  sends?: Send[];
  /** Set by a board that sends enough past runs to look for missed ones. */
  missedLookbackDays?: number;
}

export interface Config { boardUrl: string; runnerKey: string; dataDir: string; apiBaseUrl?: string; once?: boolean; schedulerUrl?: string; fetchImpl?: typeof fetch }

const ACCOUNTS_EVERY_MS = 60 * 60 * 1000;
const STATUS_EVERY_MS = 10 * 60 * 1000;

const log = (s: string) => console.log(`${new Date().toISOString()} ${s}`);

export class Runner {
  private secrets: Secrets;
  private lastError = "";
  private busy = false;
  private started = false;
  private schedulerError = "";
  private accounts: SchedAccount[] | null = null;
  private accountsAt = 0;
  private checkedAt = new Map<string, number>();

  constructor(private c: Config) {
    mkdirSync(c.dataDir, { recursive: true });
    this.secrets = this.load();
  }

  private get file() {
    return join(this.c.dataDir, "secrets.json");
  }

  private load(): Secrets {
    try {
      const s = JSON.parse(readFileSync(this.file, "utf8"));
      return { agentKeys: {}, notices: [], ...s };
    } catch {
      return { agentKeys: {}, notices: [] };
    }
  }

  private save() {
    const tmp = this.file + ".tmp";
    writeFileSync(tmp, JSON.stringify(this.secrets, null, 2), { mode: 0o600 });
    renameSync(tmp, this.file);
    try { chmodSync(this.file, 0o600); } catch { /* not on every system */ }
  }

  private async post<T>(path: string, body: unknown): Promise<T> {
    const r = await (this.c.fetchImpl ?? fetch)(`${this.c.boardUrl}/api/runner/${path}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${this.c.runnerKey}` },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(20_000),
    });
    const j = await r.json().catch(() => null);
    if (!r.ok) throw new Error(`board answered ${r.status}: ${j?.error ?? ""}`);
    return j as T;
  }

  async record(run: Partial<Run> & { id: string }) {
    await this.post("run", { run });
  }

  /** One round: report in, take any keys, then start one run if one is due. */
  async tick(now = new Date()): Promise<void> {
    const have: Record<string, string> = {};
    for (const [aid, k] of Object.entries(this.secrets.agentKeys)) have[aid] = k.keyId;
    const v = await this.post<View>("poll", {
      version: VERSION, have, lastError: this.lastError,
      apiKeySet: !!this.secrets.apiKey, apiKeySetAt: this.secrets.apiKeySetAt ?? "", apiKeyStamp: this.secrets.apiKeyStamp ?? "",
      schedulerKeySet: !!this.secrets.schedulerKey, schedulerKeySetAt: this.secrets.schedulerKeySetAt ?? "", schedulerKeyStamp: this.secrets.schedulerKeyStamp ?? "",
      schedulerError: this.schedulerError,
    });
    let changed = false;
    if (v.apiKey && v.apiKey.stamp !== this.secrets.apiKeyStamp) {
      if (v.apiKey.set) {
        this.secrets.apiKey = v.apiKey.set;
        this.secrets.apiKeySetAt = stamp(now);
        log("received the API key");
      } else {
        delete this.secrets.apiKey;
        this.secrets.apiKeySetAt = "";
        log("removed the API key");
      }
      this.secrets.apiKeyStamp = v.apiKey.stamp;
      changed = true;
    }
    if (v.schedulerKey && v.schedulerKey.stamp !== this.secrets.schedulerKeyStamp) {
      if (v.schedulerKey.set) {
        this.secrets.schedulerKey = v.schedulerKey.set;
        this.secrets.schedulerKeySetAt = stamp(now);
        log("received the scheduler key");
      } else {
        delete this.secrets.schedulerKey;
        this.secrets.schedulerKeySetAt = "";
        log("removed the scheduler key");
      }
      this.secrets.schedulerKeyStamp = v.schedulerKey.stamp;
      this.accounts = null;
      this.accountsAt = 0;
      changed = true;
    }
    for (const [aid, k] of Object.entries(v.newKeys ?? {})) {
      this.secrets.agentKeys[aid] = k;
      log(`received a board key for agent ${aid}`);
      changed = true;
    }
    const live = new Set(v.agents.map((a) => a.id));
    for (const aid of Object.keys(this.secrets.agentKeys)) {
      if (!live.has(aid)) { delete this.secrets.agentKeys[aid]; changed = true; }
    }
    if (changed) this.save();

    if (!this.started) {
      // A run left "running" by an earlier start of the runner never finished.
      this.started = true;
      for (const r of v.runs.filter((r) => r.status === "running" && r.where === "cloud")) {
        await this.record({ ...r, status: "failed", endedAt: stamp(now), outcome: "The runner restarted while this run was under way." });
      }
    }
    if (this.busy) return;
    await this.reportMissed(v, now);
    await this.sendApproved(v, now);

    const queued = v.runs.filter((r) => r.status === "queued").sort((a, b) => a.requestedAt.localeCompare(b.requestedAt));
    let job: { run: Run; agent: Agent } | null = null;
    for (const r of queued) {
      const agent = v.agents.find((a) => a.id === r.agentId);
      if (agent) { job = { run: r, agent }; break; }
      await this.record({ ...r, status: "skipped", outcome: "That agent was removed." });
    }
    if (!job) {
      for (const a of v.agents) {
        const slot = dueSlot(a, v.runs, now);
        if (slot) {
          const run: Run = { id: `run-${now.getTime().toString(36)}-${a.id.slice(-4)}`, agentId: a.id, agentName: a.name, trigger: "schedule", slot, requestedAt: stamp(now), startedAt: "", where: "cloud", status: "queued", estCost: 0 };
          job = { run, agent: a };
          break;
        }
      }
    }
    if (job) {
      this.busy = true;
      try {
        await this.start(job.run, job.agent, v, now);
      } finally {
        this.busy = false;
      }
    }
  }

  /**
   * Scheduled runs whose time passed while the runner was offline (or the
   * board unreachable) are recorded as missed, and the owner is told once
   * per agent, with a choice to run it now.
   */
  async reportMissed(v: View, now: Date) {
    const days = Math.min(v.missedLookbackDays ?? 0, 7);
    if (days <= 0) return;
    for (const a of v.agents) {
      const slots = missedSlots(a, v.runs, now, days);
      if (!slots.length) continue;
      log(`${a.name}: missed ${slots.join(", ")}`);
      // The notice first: if recording fails, the next round asks the same
      // question again, and the board keeps only one copy of it.
      await this.post("notice", { text: missedNotice(a, slots), cardId: a.writeCards[0] ?? "", runAgent: a.id });
      for (const [i, slot] of slots.entries()) {
        const run: Run = {
          id: `run-${now.getTime().toString(36)}-${a.id.slice(-4)}-m${i}`, agentId: a.id, agentName: a.name, trigger: "schedule", slot,
          requestedAt: stamp(now), startedAt: "", endedAt: stamp(now), where: "cloud", status: "missed", estCost: 0,
          outcome: "Didn't run: the agent runner was offline or couldn't reach the board at its scheduled time.",
        };
        await this.record(run);
        v.runs.push(run);
      }
    }
  }

  private async start(run: Run, a: Agent, v: View, now: Date) {
    const base = { id: run.id, agentId: a.id, agentName: a.name, trigger: run.trigger, slot: run.slot, requestedAt: run.requestedAt, where: "cloud", model: a.model };
    const skip = (outcome: string) => this.record({ ...base, status: "skipped", startedAt: stamp(now), endedAt: stamp(now), outcome });
    if (!this.secrets.apiKey) {
      return skip("No API key yet. Add one in the desktop app: Agents, then API key.");
    }
    const key = this.secrets.agentKeys[a.id];
    if (!key || key.keyId !== a.keyId) {
      // The board makes the key at the next poll.
      if (run.trigger === "manual") return;
      return skip("The agent's board key wasn't ready yet; it runs at its next scheduled time.");
    }
    const b = budgetFor(a, v.monthlyCap, v.runs, now);
    if (!b.ok) {
      const note = `${v.month}:${b.capHit}:${b.capHit === "agent" ? a.id : ""}`;
      if (!this.secrets.notices.includes(note) && b.capHit !== "small") {
        await this.post("notice", { text: `${b.reason} No ${b.capHit === "all" ? "agent" : a.name} runs will start until next month, unless you raise the cap in the desktop app under Agents.`, cardId: a.writeCards[0] ?? "" });
        this.secrets.notices = [...this.secrets.notices.slice(-50), note];
        this.save();
      }
      return skip(b.reason);
    }
    const startedAt = stamp(new Date());
    await this.record({ ...base, status: "running", startedAt });
    log(`run ${run.id}: ${a.name} (${run.trigger}), budget $${b.budget.toFixed(2)}`);
    const prompt = run.trigger === "schedule" ? `This is your scheduled run for ${run.slot} Eastern time. Do your job now.` : "The owner asked for a run now. Do your job now.";
    const r = await runAgent({ agent: a, agentKey: key.key, apiKey: this.secrets.apiKey, budget: b.budget, boardUrl: this.c.boardUrl, prompt, now: new Date(), apiBaseUrl: this.c.apiBaseUrl, log });
    log(`run ${run.id}: ${r.status}, $${r.estCost.toFixed(4)}, ${r.turns} turns, tools ${r.toolsUsed.join(",") || "none"}`);
    if (r.notes.length) await this.post("notes", { agentId: a.id, notes: r.notes });
    await this.record({ ...base, status: r.status, startedAt, endedAt: stamp(new Date()), outcome: r.outcome, estCost: r.estCost, turns: r.turns, toolsUsed: r.toolsUsed });
  }

  private scheduler(): Scheduler | null {
    if (!this.secrets.schedulerKey) return null;
    if (!this.c.schedulerUrl) {
      this.schedulerError = "The runner has no scheduler address (SCHEDULER_API_URL).";
      return null;
    }
    return new Scheduler(this.c.schedulerUrl, this.secrets.schedulerKey, this.c.fetchImpl ?? fetch);
  }

  private async report(id: string, event: string, extra: { result?: string; externalId?: string; url?: string } = {}) {
    await this.post("report", { id, event, result: extra.result ?? "", externalId: extra.externalId ?? "", url: extra.url ?? "" });
  }

  /**
   * The approval gate. For each post the owner approved: check it against
   * the agent's own settings, mark it as being sent (so a crash can't send it
   * twice), upload its images, schedule it, and report the result. A post
   * already marked as being sent is never retried. Sent posts are checked
   * now and then until they're published.
   */
  async sendApproved(v: View, now: Date) {
    const sends = v.sends ?? [];
    const s = this.scheduler();
    if (!s) return;
    // The account list is fetched as soon as there's a key, so the owner can
    // choose where each agent's posts go before approving any.
    try {
      if (!this.accounts || now.getTime() - this.accountsAt > ACCOUNTS_EVERY_MS) {
        this.accounts = await s.accounts();
        this.accountsAt = now.getTime();
        await this.post("accounts", { accounts: this.accounts });
      }
      this.schedulerError = "";
    } catch (e) {
      this.schedulerError = String((e as Error).message ?? e).slice(0, 300);
      return;
    }
    if (!sends.length) return;
    for (const p of sends) {
      try {
        if (p.status === "sending") {
          await this.report(p.id, "failed", { result: "The runner stopped while sending this, so it may or may not be in the scheduler. Check there before approving it again." });
          continue;
        }
        if (p.status === "done") {
          const last = this.checkedAt.get(p.id) ?? 0;
          if (now.getTime() - last < STATUS_EVERY_MS || Date.parse(p.at) > now.getTime()) continue;
          this.checkedAt.set(p.id, now.getTime());
          const st = await s.status(p.externalId);
          if (st.status === "COMPLETED") await this.report(p.id, "posted", { url: st.url, result: "Published." });
          else if (st.status === "FAILED" || st.status === "PARTIAL_FAILURE") await this.report(p.id, "post_failed", { result: st.error || st.status });
          continue;
        }
        await this.sendOne(s, p, v, now);
      } catch (e) {
        log(`approval ${p.id}: ${String((e as Error).message ?? e)}`);
      }
    }
  }

  private async sendOne(s: Scheduler, p: Send, v: View, now: Date) {
    const fail = (why: string) => this.report(p.id, "failed", { result: why });
    const agent = v.agents.find((a) => a.name === p.from);
    if (!agent) return fail(`No agent named "${p.from}" is on the board, so nothing was sent.`);
    const accountId = agent.postTo?.[p.account];
    if (!accountId) return fail(`No scheduler account is chosen for "${p.account}". Choose one under Agents, then ask for a new draft.`);
    const acct = this.accounts?.find((a) => a.id === accountId);
    if (!acct) return fail(`The scheduler account chosen for "${p.account}" isn't connected any more.`);
    if (acct.status && acct.status !== "active") return fail(`The scheduler account for "${p.account}" needs reconnecting in the scheduler (${acct.status}).`);
    const at = Date.parse(p.at);
    if (isNaN(at) || at < now.getTime() + 5 * 60 * 1000) {
      return fail("Its time had already passed when it was approved, so nothing was sent. Nothing ever goes out early or immediately.");
    }
    // From here on, a crash leaves it marked as being sent, never sent twice.
    await this.report(p.id, "sending");
    log(`approval ${p.id}: scheduling for ${p.account} at ${p.at}`);
    try {
      const urls: string[] = [];
      for (const img of p.images) {
        const r = await (this.c.fetchImpl ?? fetch)(`${this.c.boardUrl}/api/runner/media`, {
          method: "POST",
          headers: { "Content-Type": "application/json", Authorization: `Bearer ${this.c.runnerKey}` },
          body: JSON.stringify({ id: img }),
          signal: AbortSignal.timeout(30_000),
        });
        if (!r.ok) throw new Error(`the board couldn't give image ${img}`);
        const mime = r.headers.get("Content-Type") ?? "image/png";
        const ext = mime.split("/")[1]?.replace("jpeg", "jpg") ?? "png";
        urls.push(await s.uploadImage(new Uint8Array(await r.arrayBuffer()), mime, `${img}.${ext}`));
      }
      const res = await s.schedule({ accountId, text: p.text, at: p.at, mediaUrls: urls, now: new Date() });
      const when = new Date(at).toLocaleString("en-US", { timeZone: "America/New_York", weekday: "short", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
      await this.report(p.id, "scheduled", { externalId: res.postId, result: `Scheduled for ${when} Eastern on ${p.account}${urls.length ? `, with ${urls.length} image${urls.length > 1 ? "s" : ""}` : ""}.` });
      log(`approval ${p.id}: scheduled as ${res.postId}`);
    } catch (e) {
      await fail(`Couldn't schedule it: ${String((e as Error).message ?? e)}`);
    }
  }

  async loop() {
    log(`agent runner ${VERSION} started; board at ${this.c.boardUrl}`);
    for (;;) {
      try {
        await this.tick();
        this.lastError = "";
      } catch (e) {
        this.lastError = String((e as Error)?.message ?? e).slice(0, 300);
        log(`poll failed: ${this.lastError}`);
      }
      if (this.c.once) return;
      await new Promise((r) => setTimeout(r, POLL_MS));
    }
  }
}

function config(): Config {
  const file = process.env.RUNNER_KEY_FILE ?? "/run/secrets/runner-key";
  if (!existsSync(file)) {
    console.error(`The runner's key file ${file} is missing.`);
    process.exit(2);
  }
  return {
    boardUrl: (process.env.BOARD_URL ?? "http://production-board:8080").replace(/\/$/, ""),
    runnerKey: readFileSync(file, "utf8").trim(),
    dataDir: process.env.DATA_DIR ?? "/data",
    apiBaseUrl: process.env.TEST_API_BASE_URL || undefined,
    schedulerUrl: process.env.SCHEDULER_API_URL || undefined,
    once: process.env.RUN_ONCE === "1",
  };
}

if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("main.js")) {
  new Runner(config()).loop();
}
