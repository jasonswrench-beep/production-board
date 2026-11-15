// The agent runner: a small program in its own container next to the board
// server. Every 30 seconds it asks the board what agents there are and what
// is waiting, starts at most one run at a time, and records each run back on
// the board. It holds the secrets (the API key and each agent's board key)
// in one file only it can read.
//
// Settings, from the environment:
//   BOARD_URL         the board server, e.g. http://production-board:8080
//   RUNNER_KEY_FILE   a file holding the runner's own key for the board
//   DATA_DIR          where secrets.json is kept (default /data)

import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { runAgent } from "./agent.js";
import { type Agent, budgetFor, dueSlot, type Run, stamp } from "./plan.js";

const VERSION = "1.7.0";
const POLL_MS = 30_000;

interface Secrets {
  apiKey?: string;
  apiKeySetAt?: string;
  apiKeyStamp?: string;
  agentKeys: Record<string, { keyId: string; key: string }>;
  /** Cap notices already posted, so each is posted once a month. */
  notices: string[];
}

interface View {
  agents: Agent[];
  runs: Run[];
  monthlyCap: number;
  month: string;
  newKeys: Record<string, { keyId: string; key: string }>;
  apiKey?: { stamp: string; set?: string; clear?: boolean };
}

export interface Config { boardUrl: string; runnerKey: string; dataDir: string; apiBaseUrl?: string; once?: boolean }

const log = (s: string) => console.log(`${new Date().toISOString()} ${s}`);

export class Runner {
  private secrets: Secrets;
  private lastError = "";
  private busy = false;
  private started = false;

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
    const r = await fetch(`${this.c.boardUrl}/api/runner/${path}`, {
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
    once: process.env.RUN_ONCE === "1",
  };
}

if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("main.js")) {
  new Runner(config()).loop();
}
