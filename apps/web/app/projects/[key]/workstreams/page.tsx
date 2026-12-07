"use client";

// F19 — Agent workstreams: the second board in a project, mirroring an
// autonomous agent's roadmap. People read it here and comment on its tasks;
// only the agent writes it.

import { useState } from "react";
import { useParams, useRouter } from "next/navigation";
import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Bot, FileText, KeyRound } from "lucide-react";
import { AgentBoard } from "@/components/AgentBoard";
import { AgentKeyDialog } from "@/components/AgentKeyDialog";
import { AgentReportPanel } from "@/components/AgentReportPanel";
import { AgentStatusStrip } from "@/components/AgentStatusStrip";
import { AppShell } from "@/components/AppShell";
import { Breadcrumbs, projectCrumbs } from "@/components/Breadcrumbs";
import { LoadError } from "@/components/LoadError";
import { AGENT_REFETCH_MS, getAgentStatus } from "@/lib/agent";
import { getProject } from "@/lib/projects";
import { listAgentTasks } from "@/lib/tasks";
import type { ApiError } from "@/lib/api";

export default function WorkstreamsPage() {
  const params = useParams<{ key: string }>();
  const key = params?.key ?? "";
  const router = useRouter();
  const [showKey, setShowKey] = useState(false);
  const [showReport, setShowReport] = useState(false);

  const projectQ = useQuery({ queryKey: ["project", key], queryFn: () => getProject(key) });
  const statusQ = useQuery({
    queryKey: ["agent", key],
    queryFn: () => getAgentStatus(key),
    refetchInterval: AGENT_REFETCH_MS,
    retry: false,
  });
  const agent = statusQ.data?.agent ?? null;
  const projectId = projectQ.data?.id;
  // Keyed under ["tasks", projectId] so the realtime task events the agent's
  // sync publishes refresh it like any other board — and by the last sync
  // time, so a sync this page only learnt of from its periodic status refetch
  // (socket down, or not yet aware of a new project) still brings the cards in.
  const tasksQ = useQuery({
    queryKey: ["tasks", projectId, "agent", agent?.last_sync_at ?? null],
    queryFn: () => listAgentTasks(key),
    enabled: !!projectId && !!agent,
    placeholderData: keepPreviousData,
  });

  const err = (statusQ.error ?? projectQ.error) as unknown as ApiError | null;
  if (err?.status === 401) {
    router.push("/login");
    return null;
  }

  const canManage = !!statusQ.data?.can_manage && !projectQ.data?.archived_at;

  return (
    <AppShell currentProjectKey={key}>
      <header className="mb-6">
        <Breadcrumbs items={projectCrumbs(key, "agent workstreams")} />
        <div className="mt-1 flex flex-wrap items-center gap-3">
          <h1 className="flex items-center gap-2 text-3xl font-semibold">
            <Bot size={24} className="text-accent" /> Agent workstreams
          </h1>
          {agent && (
            <span className="mono rounded border border-white/10 px-2 py-0.5 text-[10px] uppercase tracking-widest text-chrome-dim">
              read-only · written by {agent.name}
            </span>
          )}
        </div>
      </header>

      {err ? (
        err.status === 403 || err.status === 404 ? (
          <div className="mono rounded border border-red-500/30 bg-red-500/10 p-4 text-sm text-red-200">
            This project doesn&apos;t exist, or you don&apos;t have access.
          </div>
        ) : (
          <LoadError what="The agent board" message={err.message} onRetry={() => void statusQ.refetch()} />
        )
      ) : !statusQ.data ? (
        <div className="mono text-sm text-chrome-dim">git fetch agent…</div>
      ) : !agent ? (
        <div
          data-testid="agent-empty"
          className="mx-auto max-w-xl rounded-lg border border-dashed border-white/10 p-10 text-center"
        >
          <Bot size={28} className="mx-auto mb-3 text-chrome-dim" />
          <h2 className="text-lg font-semibold">No agent reports here yet</h2>
          <p className="mx-auto mt-2 max-w-md text-sm text-chrome-dim">
            An autonomous agent working on this project can mirror its roadmap onto a second board:
            milestones as workstreams, tasks beneath them, and whether it is running, waiting or
            blocked. The team&apos;s own board stays as it is.
          </p>
          {canManage ? (
            <button
              type="button"
              onClick={() => setShowKey(true)}
              className="mono mt-5 inline-flex items-center gap-2 rounded bg-accent px-3 py-2 text-xs text-accent-fg"
            >
              <KeyRound size={13} /> $ create agent key
            </button>
          ) : (
            <p className="mono mt-5 text-xs text-chrome-dim">A project lead sets this up by creating the agent&apos;s key.</p>
          )}
        </div>
      ) : (
        <>
          <AgentStatusStrip
            agent={agent}
            actions={
              <>
                <button
                  type="button"
                  onClick={() => setShowReport(true)}
                  className="mono inline-flex items-center gap-1.5 rounded border border-white/10 px-2 py-1 text-[11px] text-chrome-dim hover:border-white/20 hover:text-chrome"
                >
                  <FileText size={11} /> report
                </button>
                {canManage && (
                  <button
                    type="button"
                    onClick={() => setShowKey(true)}
                    className="mono inline-flex items-center gap-1.5 rounded border border-white/10 px-2 py-1 text-[11px] text-chrome-dim hover:border-white/20 hover:text-chrome"
                  >
                    <KeyRound size={11} /> api key
                  </button>
                )}
              </>
            }
          />
          {tasksQ.error ? (
            <LoadError
              what="The agent's tasks"
              message={(tasksQ.error as unknown as ApiError).message}
              onRetry={() => void tasksQ.refetch()}
            />
          ) : (
            <AgentBoard workstreams={agent.workstreams} tasks={tasksQ.data ?? []} />
          )}
        </>
      )}

      {showKey && <AgentKeyDialog projectKey={key} onClose={() => setShowKey(false)} />}
      {showReport && agent && (
        <AgentReportPanel projectKey={key} agent={agent} onClose={() => setShowReport(false)} />
      )}
    </AppShell>
  );
}
