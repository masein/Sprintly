"use client";

// The agent, as seen from the team's board (F19): one chip saying whether it
// is there and what it last said. Click for the report. Absent when the
// project has no agent key — most projects — so the board is unchanged there.

import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Bot } from "lucide-react";
import { AGENT_REFETCH_MS, agentHeadline, getAgentStatus } from "@/lib/agent";
import { AgentLiveness } from "./AgentLiveness";
import { AgentReportPanel } from "./AgentReportPanel";

export function AgentChip({ projectKey, className = "" }: { projectKey: string; className?: string }) {
  const [open, setOpen] = useState(false);
  const q = useQuery({
    queryKey: ["agent", projectKey],
    queryFn: () => getAgentStatus(projectKey),
    refetchInterval: AGENT_REFETCH_MS,
    retry: false,
  });
  const agent = q.data?.agent;
  if (!agent || !agent.has_key) return null;

  const blocked = agent.loop.status === "blocked";
  return (
    <>
      <button
        type="button"
        data-testid="agent-chip"
        onClick={() => setOpen(true)}
        title="agent status and report"
        className={`mono inline-flex max-w-full items-center gap-2 rounded border px-2 py-1 text-[11px] hover:border-white/30 ${
          blocked ? "border-amber-500/40 bg-amber-500/10" : "border-white/10"
        } ${className}`}
      >
        <Bot size={12} className="shrink-0 text-chrome-dim" />
        <span className="shrink-0 text-chrome-dim">{agent.name}</span>
        <AgentLiveness liveness={agent.liveness} />
        <span className="truncate text-chrome">{agentHeadline(agent)}</span>
      </button>
      {open && <AgentReportPanel projectKey={projectKey} agent={agent} onClose={() => setOpen(false)} />}
    </>
  );
}
