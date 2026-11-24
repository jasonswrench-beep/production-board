// Runs one agent once with the agent kit. The agent gets the board's tools
// (through its own limited key) and a "remember" tool, and nothing else:
// no shell, no files, no web. Every tool call is checked against its list
// before it runs.

import { createSdkMcpServer, query, tool } from "@anthropic-ai/claude-agent-sdk";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { z } from "zod";
import { type Agent, systemPrompt } from "./plan.js";

export const RUN_TIMEOUT_MS = 10 * 60 * 1000;
export const MAX_NOTES = 3;

/** Built-in tools, refused by name as well as left out. */
const BUILT_INS = ["Bash", "BashOutput", "KillShell", "Read", "Write", "Edit", "MultiEdit", "NotebookEdit", "Glob", "Grep", "WebFetch", "WebSearch", "Task", "Agent", "TodoWrite", "Skill", "SlashCommand", "ExitPlanMode", "AskUserQuestion"];

export interface RunResult {
  status: "done" | "failed";
  outcome: string;
  estCost: number;
  turns: number;
  toolsUsed: string[];
  notes: string[];
}

export interface RunInput {
  agent: Agent;
  agentKey: string;
  apiKey: string;
  budget: number;
  boardUrl: string;
  prompt: string;
  now: Date;
  /** Only for tests: where the model is reached. */
  apiBaseUrl?: string;
  log?: (line: string) => void;
}

export function allowedTools(a: Agent): string[] {
  return [...a.tools.map((t) => `mcp__board__${t}`), "mcp__runner__remember"];
}

export async function runAgent(i: RunInput): Promise<RunResult> {
  const notes: string[] = [];
  const toolsUsed: string[] = [];
  const allowed = allowedTools(i.agent);
  const remember = tool(
    "remember",
    "Keep a short note for your next run: something you'll need to know then. At most 3 notes a run.",
    { note: z.string().min(1).max(1000) },
    async ({ note }) => {
      if (notes.length >= MAX_NOTES) return { content: [{ type: "text", text: "You've already kept 3 notes this run." }], isError: true };
      notes.push(note.trim());
      return { content: [{ type: "text", text: "Noted for your next run." }] };
    },
  );
  const runner = createSdkMcpServer({ name: "runner", version: "1.0.0", tools: [remember] });
  const work = mkdtempSync(join(tmpdir(), "agent-run-"));
  const ac = new AbortController();
  const timer = setTimeout(() => ac.abort(), RUN_TIMEOUT_MS);
  const env: Record<string, string | undefined> = {
    PATH: process.env.PATH,
    HOME: work,
    ANTHROPIC_API_KEY: i.apiKey,
    CLAUDE_AGENT_SDK_CLIENT_APP: "production-board-runner/1.10.0",
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
    DISABLE_AUTOUPDATER: "1",
  };
  if (i.apiBaseUrl) env.ANTHROPIC_BASE_URL = i.apiBaseUrl;
  let last = "";
  try {
    const q = query({
      prompt: i.prompt,
      options: {
        model: i.agent.model,
        systemPrompt: systemPrompt(i.agent, i.now),
        tools: [],
        allowedTools: allowed,
        disallowedTools: BUILT_INS,
        permissionMode: "dontAsk",
        permissionPrompts: "none",
        settingSources: [],
        strictMcpConfig: true,
        mcpServers: {
          board: { type: "http", url: `${i.boardUrl}/mcp`, headers: { Authorization: `Bearer ${i.agentKey}` }, alwaysLoad: true },
          runner,
        },
        maxTurns: i.agent.maxTurns,
        maxBudgetUsd: i.budget,
        persistSession: false,
        cwd: work,
        abortController: ac,
        env,
        hooks: {
          PreToolUse: [{
            hooks: [async (input) => {
              const name = (input as { tool_name?: string }).tool_name ?? "";
              if (!allowed.includes(name)) {
                i.log?.(`refused tool ${name}`);
                return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: "That isn't one of this agent's tools." } };
              }
              toolsUsed.push(name.replace(/^mcp__(board|runner)__/, ""));
              return {};
            }],
          }],
        },
        stderr: (d) => i.log?.(`engine: ${d.trim().slice(0, 500)}`),
      },
    });
    for await (const m of q) {
      if (m.type === "assistant") {
        const text = (m.message.content as { type: string; text?: string }[]).filter((b) => b.type === "text").map((b) => b.text ?? "").join("\n").trim();
        if (text) last = text;
      } else if (m.type === "result") {
        const cost = Math.round((m.total_cost_usd || 0) * 10000) / 10000;
        if (m.subtype === "success") {
          return { status: "done", outcome: (m.result || last || "Finished.").trim(), estCost: cost, turns: m.num_turns, toolsUsed, notes };
        }
        const why: Record<string, string> = {
          error_max_turns: `Stopped after ${i.agent.maxTurns} turns, the most a run may take.`,
          error_max_budget_usd: `Stopped at this run's spending limit ($${i.budget.toFixed(2)}).`,
        };
        const detail = "errors" in m && m.errors?.length ? ` ${m.errors.join(" ").slice(0, 800)}` : "";
        return { status: "failed", outcome: (why[m.subtype] ?? "The run stopped with an error.") + detail + (last ? `\n\nLast message: ${last}` : ""), estCost: cost, turns: m.num_turns, toolsUsed, notes };
      }
    }
    return { status: "failed", outcome: "The run ended without a result.", estCost: 0, turns: 0, toolsUsed, notes };
  } catch (e) {
    const msg = ac.signal.aborted ? `Stopped after ${RUN_TIMEOUT_MS / 60000} minutes.` : `The run failed: ${String((e as Error)?.message ?? e).slice(0, 800)}`;
    return { status: "failed", outcome: msg, estCost: 0, turns: 0, toolsUsed, notes };
  } finally {
    clearTimeout(timer);
    rmSync(work, { recursive: true, force: true });
  }
}
