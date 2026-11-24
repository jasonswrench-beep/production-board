// The approval gate against a stand-in board and scheduler: what is sent,
// what is refused, and that nothing goes out twice or early.
import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { mock, test } from "node:test";
import { Runner } from "../src/main.js";
import { Scheduler } from "../src/scheduler.js";

const NOW = new Date("2026-11-22T14:00:00Z"); // Sun Nov 22, 9:00 AM Eastern
// The runner checks the real clock again just before it sends, so the clock is
// pinned too; otherwise these tests fail once their dates have passed.
mock.timers.enable({ apis: ["Date"], now: NOW });
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);

interface Call { url: string; method: string; body: unknown }

function world(sends: unknown[], opts: { postTo?: Record<string, string>; accountStatus?: string; postStatus?: string } = {}) {
  const calls: Call[] = [];
  const reports: Record<string, unknown>[] = [];
  const agent = {
    id: "agent-social-rowan-vale", name: "Social: Rowan Vale", tracks: [], writeCards: [], tools: [], instructions: "",
    schedule: { days: [], time: "" }, model: "m", perRunCap: 1, monthlyCap: 6, maxTurns: 10, enabled: true, memory: [], keyId: "k1",
    postTo: opts.postTo ?? { "@RowanVale": "acct-x" },
  };
  const json = (v: unknown, status = 200, headers: Record<string, string> = {}) => new Response(JSON.stringify(v), { status, headers: { "Content-Type": "application/json", ...headers } });
  const f = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    let body: unknown = init?.body;
    if (typeof body === "string") body = JSON.parse(body);
    calls.push({ url, method, body });
    if (url.endsWith("/api/runner/poll")) {
      return json({ agents: [agent], runs: [], monthlyCap: 50, month: "2026-11", newKeys: {}, sends, schedulerKey: { stamp: "s1", set: "sched-key" } });
    }
    if (url.endsWith("/api/runner/report")) { reports.push(body as Record<string, unknown>); return json({ ok: true }); }
    if (url.endsWith("/api/runner/accounts")) return json({ ok: true });
    if (url.endsWith("/api/runner/media")) return new Response(PNG, { status: 200, headers: { "Content-Type": "image/png" } });
    if (url.endsWith("/social-accounts")) return json([{ id: "acct-x", platform: "TWITTER", displayName: "Rowan Vale", username: "RowanVale", status: opts.accountStatus ?? "active" }]);
    if (url.endsWith("/upload-urls")) return json({ urls: [{ uploadUrl: "https://upload.test/put/1", publicUrl: "https://cdn.test/1.png" }] }, 201);
    if (url === "https://upload.test/put/1") return new Response(null, { status: 200 });
    if (url.endsWith("/social-posts") && method === "POST") return json({ postId: "post_1", isScheduled: true, scheduledAt: (body as { scheduledAt: string }).scheduledAt, skippedPlatforms: [] }, 201);
    if (url.includes("/social-posts/post_1")) return json({ status: opts.postStatus ?? "SCHEDULED", platforms: [{ status: "PUBLISHED", postUrl: "https://x.test/p/1" }] });
    return json({ error: "unexpected " + url }, 404);
  }) as typeof fetch;
  const runner = new Runner({ boardUrl: "http://board.test", runnerKey: "rk", dataDir: mkdtempSync(join(tmpdir(), "gate-")), schedulerUrl: "https://sched.test/api/v1", fetchImpl: f });
  return { runner, calls, reports, posted: () => calls.filter((c) => c.url.endsWith("/social-posts") && c.method === "POST") };
}

const send = (o: Record<string, unknown> = {}) => ({
  id: "a-1", cardId: "post-draft-1", from: "Social: Rowan Vale", account: "@RowanVale", at: "2026-11-24T09:00:00-05:00",
  text: "Ice and Embers is out now.", images: ["img-aaaaaaaaaaaa"], status: "approved", externalId: "", ...o,
});

test("an approved post is marked, its image uploaded, and scheduled once for its time", async () => {
  const w = world([send()]);
  await w.runner.tick(NOW);
  assert.deepEqual(w.reports.map((r) => r.event), ["sending", "scheduled"]);
  assert.equal(w.reports[1].externalId, "post_1");
  assert.match(String(w.reports[1].result), /Tue, Nov 24, 9:00 AM Eastern on @RowanVale, with 1 image/);
  const p = w.posted();
  assert.equal(p.length, 1);
  const body = p[0].body as Record<string, unknown>;
  assert.deepEqual(body.accountIds, ["acct-x"]);
  assert.equal(body.text, "Ice and Embers is out now.");
  assert.equal(body.contentType, "IMAGE");
  assert.deepEqual(body.mediaUrls, ["https://cdn.test/1.png"]);
  assert.equal(body.scheduledAt, "2026-11-24T14:00:00.000Z", "always a future time, never 'now'");
  // The "sending" mark goes to the board before anything reaches the scheduler.
  const markAt = w.calls.findIndex((c) => c.url.endsWith("/report"));
  const firstSchedulerWrite = w.calls.findIndex((c) => c.url.includes("/upload-urls") || c.url.endsWith("/social-posts"));
  assert.ok(markAt < firstSchedulerWrite);
});

test("a post whose time has passed is refused, not published now", async () => {
  const w = world([send({ at: "2026-11-22T09:02:00-05:00" })]);
  await w.runner.tick(NOW);
  assert.equal(w.posted().length, 0);
  assert.deepEqual(w.reports.map((r) => r.event), ["failed"]);
  assert.match(String(w.reports[0].result), /time had already passed/);
});

test("a send that never reported back is marked failed, never retried", async () => {
  const w = world([send({ status: "sending" })]);
  await w.runner.tick(NOW);
  assert.equal(w.posted().length, 0);
  assert.deepEqual(w.reports.map((r) => r.event), ["failed"]);
  assert.match(String(w.reports[0].result), /may or may not be in the scheduler/);
});

test("without the owner's account choice, or with a disconnected account, nothing is sent", async () => {
  const a = world([send()], { postTo: {} });
  await a.runner.tick(NOW);
  assert.equal(a.posted().length, 0);
  assert.match(String(a.reports[0].result), /No scheduler account is chosen/);
  const b = world([send()], { accountStatus: "unauthorized" });
  await b.runner.tick(NOW);
  assert.equal(b.posted().length, 0);
  assert.match(String(b.reports[0].result), /needs reconnecting/);
  const c = world([send({ from: "Some other session" })]);
  await c.runner.tick(NOW);
  assert.equal(c.posted().length, 0);
});

test("a scheduled post is checked after its time and its card moves to Posted", async () => {
  const w = world([send({ status: "done", externalId: "post_1", at: "2026-11-22T08:00:00-05:00" })], { postStatus: "COMPLETED" });
  await w.runner.tick(NOW);
  assert.equal(w.posted().length, 0);
  assert.deepEqual(w.reports.map((r) => [r.event, r.url]), [["posted", "https://x.test/p/1"]]);
});

test("the scheduler client itself refuses a past time and never omits the time", async () => {
  let sent: Record<string, unknown> | null = null;
  const f = (async (_u: string | URL | Request, init?: RequestInit) => { sent = JSON.parse(String(init?.body)); return new Response(JSON.stringify({ postId: "p", isScheduled: true }), { status: 201 }); }) as typeof fetch;
  const s = new Scheduler("https://sched.test", "k", f);
  await assert.rejects(s.schedule({ accountId: "a", text: "t", at: "2026-11-22T09:03:00-05:00", mediaUrls: [], now: NOW }), /time has passed/);
  assert.equal(sent, null);
  await s.schedule({ accountId: "a", text: "t", at: "2026-11-22T10:00:00-05:00", mediaUrls: [], now: NOW });
  assert.equal(sent!.scheduledAt, "2026-11-22T15:00:00.000Z");
  assert.equal(sent!.contentType, "TEXT");
});

test("a missed scheduled run is recorded and the owner told once, with Run it now", async () => {
  const runs: Record<string, unknown>[] = [];
  const notices: Record<string, unknown>[] = [];
  const agent = {
    id: "agent-weekly", name: "Weekly summary", tracks: [], writeCards: ["board-helpers"], tools: [], instructions: "",
    schedule: { days: ["mon"], time: "07:00" }, model: "m", perRunCap: 1, monthlyCap: 6, maxTurns: 10, enabled: true, memory: [], keyId: "k1",
    createdAt: "2026-11-01T09:00:00.000-05:00", updatedAt: "2026-11-01T09:00:00.000-05:00",
  };
  let lookback: number | undefined = 7;
  const json = (v: unknown) => new Response(JSON.stringify(v), { status: 200, headers: { "Content-Type": "application/json" } });
  const f = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input);
    const body = typeof init?.body === "string" ? JSON.parse(init.body) : {};
    if (url.endsWith("/api/runner/poll")) return json({ agents: [agent], runs: [...runs], monthlyCap: 50, month: "2026-11", newKeys: {}, missedLookbackDays: lookback });
    if (url.endsWith("/api/runner/notice")) { notices.push(body); return json({ id: "q-1" }); }
    if (url.endsWith("/api/runner/run")) { runs.push(body.run); return json({ ok: true }); }
    return json({ ok: true });
  }) as typeof fetch;
  const runner = new Runner({ boardUrl: "http://board.test", runnerKey: "rk", dataDir: mkdtempSync(join(tmpdir(), "missed-")), fetchImpl: f });
  const later = new Date("2026-11-16T20:00:00Z"); // Mon 3:00 PM Eastern, past the catch-up window
  await runner.tick(later);
  assert.equal(notices.length, 1);
  assert.equal(notices[0].runAgent, "agent-weekly");
  assert.equal(notices[0].cardId, "board-helpers");
  assert.match(String(notices[0].text), /^Weekly summary didn't run at its scheduled time, Mon, Nov 16, 7:00 AM Eastern\./);
  assert.equal(runs.length, 1);
  assert.equal(runs[0].status, "missed");
  assert.equal(runs[0].slot, "2026-11-16 07:00");
  assert.equal(runs[0].estCost, 0);
  // The next round sees the recorded run and says nothing more.
  await runner.tick(new Date("2026-11-16T20:01:00Z"));
  assert.equal(notices.length, 1);
  assert.equal(runs.length, 1);
  // A board that doesn't send past runs (older version) gets no notices.
  runs.length = 0; lookback = undefined;
  await runner.tick(new Date("2026-11-16T20:02:00Z"));
  assert.equal(notices.length, 1);
});
