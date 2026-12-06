"use client";

// The agent board (F19): one row per workstream, in the agent's roadmap
// order; a row opens into the four columns. Nothing here can be dragged,
// edited or created — the agent's own files are the source of truth and this
// is their mirror. Cards open the ordinary task page, where people comment.

import { useState } from "react";
import Link from "next/link";
import { ChevronDown, ChevronRight, RotateCcw } from "lucide-react";
import {
  CATEGORY_STATE,
  STATES,
  STATE_LABEL,
  shortRef,
  type WorkState,
  type Workstream,
} from "@/lib/agent";
import type { Task } from "@/lib/tasks";

const STATE_PILL: Record<WorkState, string> = {
  planned: "border-white/10 text-chrome-dim",
  in_progress: "border-accent/40 text-accent",
  verification: "border-amber-500/30 text-amber-300",
  done: "border-emerald-500/30 text-emerald-300",
};

export function AgentBoard({ workstreams, tasks }: { workstreams: Workstream[]; tasks: Task[] }) {
  // Open by default: what the agent has in hand. The rest is one click away.
  const [toggled, setToggled] = useState<Record<string, boolean>>({});
  const isOpen = (w: Workstream) =>
    toggled[w.id] ?? (w.status === "in_progress" || w.status === "verification");

  const byEpic = new Map<string, Task[]>();
  for (const t of tasks) {
    if (!t.epic_id) continue;
    const list = byEpic.get(t.epic_id) ?? [];
    list.push(t);
    byEpic.set(t.epic_id, list);
  }

  if (workstreams.length === 0) {
    return (
      <div className="mono rounded border border-dashed border-white/10 p-8 text-center text-sm text-chrome-dim">
        The key is issued; nothing has arrived yet. The board fills in on the agent&apos;s first sync.
      </div>
    );
  }

  return (
    <div className="space-y-2" data-testid="agent-board">
      {workstreams.map((w) => {
        const open = isOpen(w);
        const mine = (byEpic.get(w.id) ?? []).sort((a, b) => a.order_in_column - b.order_in_column);
        return (
          <section
            key={w.id}
            data-workstream={w.ref}
            data-open={open}
            className="rounded-lg border border-white/10 bg-ink-subtle"
          >
            <button
              type="button"
              aria-expanded={open}
              onClick={() => setToggled((t) => ({ ...t, [w.id]: !open }))}
              className="flex w-full items-center gap-3 px-3 py-2.5 text-left hover:bg-white/[0.03]"
            >
              {open ? (
                <ChevronDown size={14} className="shrink-0 text-chrome-dim" />
              ) : (
                <ChevronRight size={14} className="shrink-0 text-chrome-dim" />
              )}
              <span className="mono shrink-0 text-xs text-chrome-dim">{w.ref}</span>
              <span className="min-w-0 flex-1 truncate text-sm text-chrome">{w.title}</span>
              <span
                className={`mono shrink-0 rounded border px-1.5 py-0.5 text-[10px] uppercase tracking-wider ${STATE_PILL[w.status]}`}
              >
                {STATE_LABEL[w.status]}
              </span>
              <span className="mono w-14 shrink-0 text-right text-[11px] text-chrome-dim">
                {w.tasks > 0 ? `${w.done}/${w.tasks}` : "—"}
              </span>
            </button>

            {open && (
              <div className="border-t border-white/10 p-3">
                {mine.length === 0 ? (
                  <div className="mono py-2 text-xs text-chrome-dim">
                    {w.status === "done"
                      ? "Finished before the agent started reporting here. `sprintly.py backfill`, run once by the loop's owner, brings its tasks in."
                      : "No tasks reported for this workstream yet. The agent breaks a milestone down when it reaches it."}
                  </div>
                ) : (
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4">
                    {STATES.map((state) => {
                      const cards = mine.filter((t) => CATEGORY_STATE[t.status] === state);
                      return (
                        <div key={state} data-agent-column={state} className="min-w-0">
                          <div className="mono mb-2 flex items-center justify-between text-[10px] uppercase tracking-widest text-chrome-dim">
                            <span>{STATE_LABEL[state]}</span>
                            <span>{cards.length}</span>
                          </div>
                          <div className="space-y-2">
                            {cards.map((t) => (
                              <AgentCard key={t.id} task={t} workstreamRef={w.ref} />
                            ))}
                            {cards.length === 0 && (
                              <div className="rounded border border-dashed border-white/5 py-3 text-center text-[10px] text-chrome-dim/60">
                                ·
                              </div>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            )}
          </section>
        );
      })}
    </div>
  );
}

function AgentCard({ task, workstreamRef }: { task: Task; workstreamRef: string }) {
  const ref = task.external_ref ? shortRef(task.external_ref, workstreamRef) : task.key;
  const meta = task.agent_meta ?? {};
  return (
    <Link
      href={`/tasks/${task.key}`}
      data-agent-card={task.external_ref ?? task.key}
      className="block rounded border border-white/10 bg-ink p-2.5 transition hover:border-white/20 focus-visible:outline focus-visible:outline-1 focus-visible:outline-accent"
    >
      <div className="mb-1 flex items-center gap-2">
        <span className="mono text-[11px] text-chrome">{ref}</span>
        <span className="mono truncate text-[10px] text-chrome-dim">{task.key}</span>
        {meta.reopened && (
          <span
            className="mono ml-auto inline-flex shrink-0 items-center gap-1 rounded border border-amber-500/40 px-1 py-0.5 text-[9px] uppercase tracking-wider text-amber-300"
            title="a check failed and the agent reopened this task"
          >
            <RotateCcw size={9} /> reopened
          </span>
        )}
      </div>
      <div className="line-clamp-3 text-sm leading-snug text-chrome">{task.title}</div>
      {meta.model && (
        <div className="mono mt-1.5 text-[9px] uppercase tracking-wider text-chrome-dim">{meta.model}</div>
      )}
    </Link>
  );
}
