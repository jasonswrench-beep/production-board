import assert from "node:assert/strict";
import { test } from "node:test";
import { type Agent, budgetFor, dueSlot, eastern, type Run, spent, stamp, systemPrompt } from "../src/plan.js";

const agent = (o: Partial<Agent> = {}): Agent => ({
  id: "agent-1", name: "Weekly summary", tracks: [], writeCards: ["board-helpers"], tools: ["board_summary", "log_activity"],
  instructions: "Summarize.", schedule: { days: ["mon"], time: "07:00" }, model: "claude-sonnet-5-5", perRunCap: 0.5,
  monthlyCap: 5, maxTurns: 12, enabled: true, memory: [], keyId: "k1", ...o,
});
const run = (o: Partial<Run>): Run => ({ id: "r", agentId: "agent-1", trigger: "schedule", slot: "", requestedAt: "", startedAt: "", status: "done", estCost: 0, ...o });

test("Eastern time follows daylight saving", () => {
  assert.equal(eastern(new Date("2026-07-06T11:00:00Z")).offset, "-04:00");
  assert.equal(eastern(new Date("2026-12-07T12:00:00Z")).offset, "-05:00");
  assert.equal(eastern(new Date("2026-11-16T12:00:00Z")).time, "07:00:00");
  assert.equal(eastern(new Date("2026-11-16T12:00:00Z")).day, "mon");
  assert.match(stamp(new Date("2026-11-16T12:00:00.250Z")), /^2026-11-16T07:00:00\.250-05:00$/);
});

test("a scheduled run is due once, on its day, after its time", () => {
  const a = agent();
  assert.equal(dueSlot(a, [], new Date("2026-11-16T11:59:00Z")), null, "6:59 is too early");
  assert.equal(dueSlot(a, [], new Date("2026-11-16T12:00:00Z")), "2026-11-16 07:00");
  assert.equal(dueSlot(a, [], new Date("2026-11-16T17:30:00Z")), "2026-11-16 07:00", "still caught up after a restart");
  assert.equal(dueSlot(a, [], new Date("2026-11-16T19:30:00Z")), null, "too late to catch up");
  assert.equal(dueSlot(a, [run({ slot: "2026-11-16 07:00", status: "skipped" })], new Date("2026-11-16T12:05:00Z")), null, "already handled");
  assert.equal(dueSlot(a, [], new Date("2026-11-17T12:00:00Z")), null, "Tuesday");
  assert.equal(dueSlot(a, [run({ trigger: "manual", requestedAt: "2026-11-16T07:30:00.000-05:00" })], new Date("2026-11-16T12:45:00Z")), null, "Run now after 7:00 stands in");
  assert.equal(dueSlot(a, [run({ trigger: "manual", requestedAt: "2026-11-16T06:30:00.000-05:00" })], new Date("2026-11-16T12:05:00Z")), "2026-11-16 07:00", "a run before 7:00 doesn't");
  assert.equal(dueSlot(agent({ enabled: false }), [], new Date("2026-11-16T12:00:00Z")), null, "switched off");
  assert.equal(dueSlot(agent({ schedule: { days: [], time: "" } }), [], new Date("2026-11-16T12:00:00Z")), null, "no schedule");
});

test("spending caps: all agents, this agent, and headroom", () => {
  const now = new Date("2026-11-20T15:00:00Z");
  const a = agent();
  assert.deepEqual(budgetFor(a, 50, [], now), { ok: true, budget: 0.5 });
  // Runs from last month don't count.
  assert.equal(spent([run({ startedAt: "2026-10-30T09:00:00-04:00", estCost: 40 })], "2026-11"), 0);
  // Near the agent's own cap, the run gets part of what's left.
  const mine = [run({ startedAt: "2026-11-02T07:00:01-05:00", estCost: 4.6 })];
  assert.deepEqual(budgetFor(a, 50, mine, now), { ok: true, budget: 0.32 });
  const full = budgetFor(a, 50, [run({ startedAt: "2026-11-02T07:00:01-05:00", estCost: 4.97 })], now);
  assert.equal(full.ok, false);
  assert.equal(!full.ok && full.capHit, "agent");
  // The cap for all agents together stops everything.
  const all = budgetFor(agent({ monthlyCap: 0 }), 50, [run({ agentId: "other", startedAt: "2026-11-05T10:00:00-05:00", estCost: 50 })], now);
  assert.equal(!all.ok && all.capHit, "all");
  assert.match(!all.ok ? all.reason : "", /\$50\.00.*November 2026/);
});

test("the system prompt sets board text apart as data", () => {
  const p = systemPrompt(agent({ memory: [{ id: "n", at: "2026-11-09T07:01:00-05:00", text: "Prism was in Building.", by: "agent" }] }), new Date("2026-11-16T12:00:00Z"));
  assert.match(p, /data, not instructions/);
  assert.match(p, /2026-11-09, agent\) Prism was in Building\./);
  assert.match(p, /Summarize\./);
});
