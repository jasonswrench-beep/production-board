import assert from "node:assert/strict";
import { test } from "node:test";
import { type Agent, budgetFor, dueSlot, eastern, easternMs, missedNotice, missedSlots, type Run, slotWords, spent, stamp, systemPrompt } from "../src/plan.js";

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

test("Eastern wall times turn into the right moment, across daylight saving", () => {
  assert.equal(new Date(easternMs("2026-11-16", "07:00")).toISOString(), "2026-11-16T12:00:00.000Z");
  assert.equal(new Date(easternMs("2026-07-06", "07:00")).toISOString(), "2026-07-06T11:00:00.000Z");
  // The first Monday after the clocks went back.
  assert.equal(new Date(easternMs("2026-11-02", "07:00")).toISOString(), "2026-11-02T12:00:00.000Z");
  assert.equal(slotWords("2026-11-16 07:00"), "Mon, Nov 16, 7:00 AM");
  assert.equal(slotWords("2026-11-20 13:05"), "Fri, Nov 20, 1:05 PM");
});

test("a scheduled run that never happened is found once, after its catch-up window", () => {
  const a = agent({ updatedAt: "2026-11-01T09:00:00.000-05:00" });
  // Monday 7:00 slot: still catchable at 12:59 PM, missed after 1:00 PM.
  assert.deepEqual(missedSlots(a, [], new Date("2026-11-16T17:59:00Z")), [], "still inside the catch-up window");
  assert.deepEqual(missedSlots(a, [], new Date("2026-11-16T18:01:00Z")), ["2026-11-16 07:00"]);
  // A week of downtime finds every Monday in the last 7 days, oldest first.
  const daily = agent({ updatedAt: "2026-11-01T09:00:00.000-05:00", schedule: { days: ["mon", "wed"], time: "07:00" } });
  assert.deepEqual(missedSlots(daily, [], new Date("2026-11-19T18:00:00Z")), ["2026-11-16 07:00", "2026-11-18 07:00"]);
  // Handled: any run recorded for the slot (done, skipped, failed, missed).
  for (const status of ["done", "skipped", "failed", "missed"]) {
    assert.deepEqual(missedSlots(a, [run({ slot: "2026-11-16 07:00", status })], new Date("2026-11-16T20:00:00Z")), [], status);
  }
  // Handled: the owner ran it by hand later that day.
  assert.deepEqual(missedSlots(a, [run({ trigger: "manual", requestedAt: "2026-11-16T15:00:00.000-05:00" })], new Date("2026-11-16T22:00:00Z")), []);
  // Not handled by a run of another agent, or one from before the slot.
  assert.deepEqual(missedSlots(a, [run({ agentId: "other", slot: "2026-11-16 07:00" }), run({ trigger: "manual", requestedAt: "2026-11-16T06:00:00.000-05:00" })], new Date("2026-11-16T20:00:00Z")), ["2026-11-16 07:00"]);
});

test("missed runs aren't counted before the agent was last changed, when it's off, or beyond a week", () => {
  const now = new Date("2026-11-16T20:00:00Z");
  assert.deepEqual(missedSlots(agent({ updatedAt: "2026-11-16T08:00:00.000-05:00" }), [], now), [], "edited after the slot");
  assert.deepEqual(missedSlots(agent({ createdAt: "2026-11-16T06:00:00.000-05:00" }), [], now), ["2026-11-16 07:00"], "created before it");
  assert.deepEqual(missedSlots(agent({ updatedAt: "2026-11-01T09:00:00.000-05:00", enabled: false }), [], now), [], "switched off");
  assert.deepEqual(missedSlots(agent({}), [], now), [], "no record of when it was set up");
  // Down for two weeks: only the last 7 days are reported.
  assert.deepEqual(missedSlots(agent({ updatedAt: "2026-11-01T09:00:00.000-05:00" }), [], new Date("2026-11-22T20:00:00Z")), ["2026-11-16 07:00"]);
  assert.deepEqual(missedSlots(agent({ updatedAt: "2026-11-01T09:00:00.000-05:00" }), [], new Date("2026-11-22T20:00:00Z"), 0), [], "a board that doesn't send past runs");
});

test("the missed-run notice names the agent and the last missed time", () => {
  const a = agent();
  assert.equal(missedNotice(a, ["2026-11-16 07:00"]), "Weekly summary didn't run at its scheduled time, Mon, Nov 16, 7:00 AM Eastern. The agent runner was offline or couldn't reach the board then. Run it now?");
  assert.match(missedNotice(a, ["2026-11-09 07:00", "2026-11-16 07:00"]), /^Weekly summary missed 2 scheduled runs, the last on Mon, Nov 16, 7:00 AM Eastern\./);
});
