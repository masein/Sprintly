"use client";

// The strip above the agent board: is the agent there, what did it last say,
// how far along is it, and — when it is blocked — what it is waiting on.

import { useEffect, useState } from "react";
import { GitBranch, GitPullRequest, MessageCircleQuestion } from "lucide-react";
import { ago, agentHeadline, type Agent } from "@/lib/agent";
import { pluralize } from "@/lib/format";
import { AgentLiveness } from "./AgentLiveness";

/** Re-render on a timer so "12s ago" keeps counting between refetches. */
export function useNow(everyMs = 10_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), everyMs);
    return () => clearInterval(t);
  }, [everyMs]);
  return now;
}

/** Only http(s) links from the agent become links. */
function safeUrl(url: string | null): string | null {
  return url && /^https?:\/\//i.test(url) ? url : null;
}

export function AgentStatusStrip({ agent, actions }: { agent: Agent; actions?: React.ReactNode }) {
  const now = useNow();
  const { counts, loop, workstreams } = agent;
  const wsDone = workstreams.filter((w) => w.status === "done").length;
  const pct = counts.tasks > 0 ? Math.round((counts.done / counts.tasks) * 100) : 0;
  const pr = safeUrl(loop.pr_url);

  return (
    <section
      data-testid="agent-strip"
      aria-label="agent status"
      className="mb-6 space-y-3 rounded-lg border border-white/10 bg-ink-subtle p-4"
    >
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <AgentLiveness liveness={agent.liveness} />
        <div className="mono min-w-0 text-xs text-chrome">
          <span className="text-chrome-dim">{agent.name} · </span>
          <span data-testid="agent-headline">{agentHeadline(agent)}</span>
        </div>
        <div className="mono ml-auto flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-chrome-dim">
          <span title={agent.last_seen ?? undefined}>last seen {ago(agent.last_seen, now)}</span>
          <span title={agent.last_sync_at ?? undefined}>synced {ago(agent.last_sync_at, now)}</span>
          {actions}
        </div>
      </div>

      {agent.liveness === "stale" && (
        <div className="mono text-[11px] text-amber-300">
          No heartbeat for over {Math.round(agent.stale_after_s / 60)} minutes. What follows is the
          last thing it reported, not necessarily what is happening.
        </div>
      )}
      {!agent.has_key && (
        <div className="mono text-[11px] text-amber-300">
          The key is revoked: the agent cannot report. This is the board as it last left it.
        </div>
      )}

      {loop.detail && <div className="text-sm text-chrome">{loop.detail}</div>}

      <div>
        <div
          role="progressbar"
          aria-label="tasks done"
          aria-valuemin={0}
          aria-valuemax={counts.tasks}
          aria-valuenow={counts.done}
          className="h-1.5 overflow-hidden rounded-full bg-white/10"
        >
          <div className="h-full rounded-full bg-accent" style={{ width: `${pct}%` }} />
        </div>
        <div className="mono mt-1.5 flex flex-wrap gap-x-3 gap-y-1 text-[11px] text-chrome-dim">
          <span>
            {counts.done} of {pluralize(counts.tasks, "task")} done
          </span>
          <span>
            {wsDone} of {pluralize(workstreams.length, "workstream")}
          </span>
          {counts.in_progress > 0 && <span>{counts.in_progress} in progress</span>}
          {counts.verification > 0 && <span>{counts.verification} in verification</span>}
          {loop.branch && (
            <span className="inline-flex items-center gap-1">
              <GitBranch size={11} /> {loop.branch}
            </span>
          )}
          {pr && (
            <a
              href={pr}
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-1 text-accent hover:underline"
            >
              <GitPullRequest size={11} /> pull request ↗
            </a>
          )}
        </div>
      </div>

      {loop.questions.length > 0 && (
        <div data-testid="agent-questions" className="rounded border border-amber-500/30 bg-amber-500/10 p-3">
          <div className="mono mb-1.5 flex items-center gap-1.5 text-[11px] uppercase tracking-widest text-amber-200">
            <MessageCircleQuestion size={12} /> waiting on{" "}
            {pluralize(loop.questions.length, "answer")}
          </div>
          <ul className="space-y-1.5">
            {loop.questions.map((q) => (
              <li key={q.id} className="flex gap-2 text-sm text-chrome">
                <span className="mono shrink-0 text-xs text-amber-200">{q.id}</span>
                <span className="whitespace-pre-wrap break-words">{q.text}</span>
              </li>
            ))}
          </ul>
          <div className="mono mt-2 text-[11px] text-chrome-dim">
            Answer where the loop reads them — its QUESTIONS.md. Sprintly only mirrors.
          </div>
        </div>
      )}
    </section>
  );
}
