// The project's agent (F19): its status, its key, its report.
//
// Two facts are kept apart everywhere this is shown:
//   • liveness — is it there? Judged by the server from the last heartbeat.
//   • the loop's status — what it last said it was doing.
// A loop that said "running" and then lost power is stale + running.

import { api } from "./api";

export type Liveness = "live" | "stale" | "never";
export type LoopStatus =
  | "running"
  | "blocked"
  | "waiting_merge"
  | "sleeping"
  | "stopped"
  | "finished";
export type WorkState = "planned" | "in_progress" | "verification" | "done";

export type AgentQuestion = { id: string; text: string };

export type Workstream = {
  id: string;
  ref: string;
  title: string;
  status: WorkState;
  planned: number;
  in_progress: number;
  verification: number;
  done: number;
  tasks: number;
};

export type Agent = {
  name: string;
  handle: string;
  has_key: boolean;
  board_id: string | null;
  liveness: Liveness;
  last_seen: string | null;
  stale_after_s: number;
  last_sync_at: string | null;
  loop: {
    status: LoopStatus | null;
    milestone: string | null;
    stage: string | null;
    detail: string | null;
    branch: string | null;
    pr_url: string | null;
    questions: AgentQuestion[];
  };
  counts: { planned: number; in_progress: number; verification: number; done: number; tasks: number };
  workstreams: Workstream[];
};

export type AgentStatus = {
  configured: boolean;
  can_manage: boolean;
  agent: Agent | null;
};

export type AgentKeyInfo = {
  name: string;
  handle: string;
  has_key: boolean;
  key_created_at: string | null;
  key_created_by: string | null;
  key_last_used_at: string | null;
};

export type AgentReport = {
  generated_at: string;
  workstream: { ref: string; title: string } | null;
  completed: string;
  in_progress: string;
  remaining: string;
  markdown: string;
};

const base = (key: string) => `/projects/${encodeURIComponent(key)}/agent`;

export const getAgentStatus = (key: string) => api<AgentStatus>(base(key));
export const getAgentReport = (key: string) => api<AgentReport>(`${base(key)}/report`);
export const getAgentKey = (key: string) =>
  api<{ agent: AgentKeyInfo | null }>(`${base(key)}/key`).then((r) => r.agent);
/** Issue or rotate. The key is in this response and nowhere else, ever. */
export const issueAgentKey = (key: string, name?: string) =>
  api<{ agent: AgentKeyInfo; key: string }>(`${base(key)}/key`, {
    method: "POST",
    body: name ? { name } : {},
  });
export const revokeAgentKey = (key: string) =>
  api<void>(`${base(key)}/key`, { method: "DELETE" });

/** How often a mounted view re-asks: liveness changes with time, not events. */
export const AGENT_REFETCH_MS = 30_000;

// ── words ────────────────────────────────────────────────────────────────────

export const LOOP_LABEL: Record<LoopStatus, string> = {
  running: "running",
  blocked: "blocked",
  waiting_merge: "waiting for merge",
  sleeping: "sleeping",
  stopped: "stopped",
  finished: "finished",
};

export const STATE_LABEL: Record<WorkState, string> = {
  planned: "planned",
  in_progress: "in progress",
  verification: "verification",
  done: "done",
};

/** A task's column category → the agent board's word for it. */
export const CATEGORY_STATE: Record<string, WorkState> = {
  todo: "planned",
  in_progress: "in_progress",
  review: "verification",
  done: "done",
};

export const STATES: WorkState[] = ["planned", "in_progress", "verification", "done"];

/** "12s ago", "4m ago", "3h ago", "2d ago"; "never" for nothing. */
export function ago(iso: string | null | undefined, now: number = Date.now()): string {
  if (!iso) return "never";
  const s = Math.max(0, Math.floor((now - new Date(iso).getTime()) / 1000));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

/**
 * The one-line summary the chip and the strip share: what the loop says,
 * qualified by whether it is still there to say it.
 */
export function agentHeadline(a: Pick<Agent, "liveness" | "loop">): string {
  if (a.liveness === "never" || !a.loop.status) return "waiting for the first report";
  const said = LOOP_LABEL[a.loop.status] ?? a.loop.status;
  const where = [a.loop.milestone, a.loop.stage].filter(Boolean).join(" · ");
  const q = a.loop.questions.length;
  const blocked =
    a.loop.status === "blocked" && q > 0 ? ` on ${q} ${q === 1 ? "question" : "questions"}` : "";
  return `${said}${blocked}${where ? ` · ${where}` : ""}`;
}

/** `M14.T3` under workstream `M14` → `T3`. */
export function shortRef(taskRef: string, workstreamRef: string): string {
  const prefix = `${workstreamRef}.`;
  return taskRef.startsWith(prefix) && taskRef.length > prefix.length
    ? taskRef.slice(prefix.length)
    : taskRef;
}

/** The lines a lead pastes into the loop's `autoloop.env`. */
export function envLines(origin: string, key: string): string {
  return `SPRINTLY_URL=${origin}\nSPRINTLY_TOKEN=${key}\n`;
}
