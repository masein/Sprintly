"use client";

// The agent's key (F19): a lead issues it, sees it once, rotates or revokes
// it. Issuing the first key is what sets the agent up.

import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Copy, KeyRound, X } from "lucide-react";
import { ago, envLines, getAgentKey, issueAgentKey, revokeAgentKey } from "@/lib/agent";
import { copyText } from "@/lib/clipboard";
import type { ApiError } from "@/lib/api";

export function AgentKeyDialog({
  projectKey,
  onClose,
}: {
  projectKey: string;
  onClose: () => void;
}) {
  const qc = useQueryClient();
  // The plaintext lives here, in this dialog, until it closes. Nowhere else.
  const [secret, setSecret] = useState<string | null>(null);
  const [copied, setCopied] = useState<"key" | "env" | null>(null);
  const [name, setName] = useState("");

  const q = useQuery({
    queryKey: ["agent-key", projectKey],
    queryFn: () => getAgentKey(projectKey),
    retry: false,
  });
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: ["agent-key", projectKey] });
    void qc.invalidateQueries({ queryKey: ["agent", projectKey] });
  };
  const issue = useMutation({
    mutationFn: () => issueAgentKey(projectKey, name.trim() || undefined),
    onSuccess: (r) => {
      setSecret(r.key);
      setCopied(null);
      refresh();
    },
  });
  const revoke = useMutation({
    mutationFn: () => revokeAgentKey(projectKey),
    onSuccess: () => {
      setSecret(null);
      refresh();
    },
  });

  const info = q.data;
  const hasKey = !!info?.has_key;
  const error = (q.error ?? issue.error ?? revoke.error) as unknown as ApiError | undefined;
  const origin = typeof window === "undefined" ? "" : window.location.origin;

  async function copy(what: "key" | "env") {
    if (!secret) return;
    const ok = await copyText(what === "key" ? secret : envLines(origin, secret));
    setCopied(ok ? what : null);
  }

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="agent key"
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="max-h-[90vh] w-full max-w-lg space-y-4 overflow-y-auto rounded-lg border border-white/10 bg-ink-subtle p-6">
        <div className="flex items-start justify-between">
          <div>
            <div className="mono flex items-center gap-2 text-xs uppercase tracking-widest text-chrome-dim">
              <KeyRound size={12} /> {projectKey} · agent key
            </div>
            <h2 className="text-xl font-semibold">Let the agent report here</h2>
          </div>
          <button type="button" onClick={onClose} className="text-chrome-dim hover:text-chrome" aria-label="Close">
            <X size={18} />
          </button>
        </div>

        <p className="text-xs text-chrome-dim">
          One key, for this project&apos;s agent. It can write the agent board and
          nothing else — it cannot read the team&apos;s tasks, the vault, or anything
          in another project. Shown once; rotate it whenever you like.
        </p>

        {secret ? (
          <div className="space-y-3">
            <div className="mono text-[11px] uppercase tracking-widest text-amber-300">
              copy it now — it won&apos;t be shown again
            </div>
            <div className="flex items-center gap-2 rounded border border-accent/40 bg-accent/10 p-2">
              <code data-testid="agent-key" className="mono flex-1 break-all text-xs text-chrome">
                {secret}
              </code>
              <button
                type="button"
                aria-label="copy key"
                onClick={() => void copy("key")}
                className="text-chrome-dim hover:text-chrome"
              >
                {copied === "key" ? <Check size={14} /> : <Copy size={14} />}
              </button>
            </div>
            <div>
              <div className="mono mb-1 flex items-center justify-between text-[11px] text-chrome-dim">
                <span>
                  in the loop&apos;s <span className="text-chrome">autoloop.env</span>
                </span>
                <button
                  type="button"
                  onClick={() => void copy("env")}
                  className="inline-flex items-center gap-1 hover:text-chrome"
                >
                  {copied === "env" ? <Check size={11} /> : <Copy size={11} />} copy both lines
                </button>
              </div>
              <pre data-testid="agent-env" className="mono overflow-x-auto rounded border border-white/10 bg-ink p-2 text-[11px] text-chrome">
                {envLines(origin, secret)}
              </pre>
            </div>
            <p className="mono text-[11px] text-chrome-dim">
              then, once, from the project the loop works on:{" "}
              <span className="text-chrome">python3 -I tools/autoloop/core/sprintly.py backfill</span>{" "}
              brings in the milestones it already finished.
            </p>
          </div>
        ) : (
          <div className="space-y-3">
            {info && (
              <div className="mono space-y-1 rounded border border-white/10 p-3 text-[11px] text-chrome-dim">
                <div>
                  agent <span className="text-chrome">{info.name}</span> · @{info.handle}
                </div>
                {hasKey ? (
                  <div>
                    key issued {ago(info.key_created_at)}
                    {info.key_created_by ? <> by @{info.key_created_by}</> : null} · last used{" "}
                    {ago(info.key_last_used_at)}
                  </div>
                ) : (
                  <div>no active key — the agent cannot report until one is issued</div>
                )}
              </div>
            )}
            {!info && !q.isLoading && (
              <label className="block">
                <span className="mono mb-1 block text-[11px] text-chrome-dim">agent name (optional)</span>
                <input
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  maxLength={40}
                  placeholder="autoloop"
                  className="mono w-full rounded border border-white/10 bg-ink px-2 py-1.5 text-xs text-chrome placeholder:text-chrome-dim/60 focus:border-accent focus:outline-none"
                />
              </label>
            )}
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                onClick={() => {
                  if (
                    hasKey &&
                    !confirm("Rotate the key? The current one stops working immediately; the loop reports nothing until it has the new one.")
                  ) {
                    return;
                  }
                  issue.mutate();
                }}
                disabled={issue.isPending || q.isLoading}
                className="mono rounded bg-accent px-3 py-1.5 text-xs text-accent-fg disabled:opacity-50"
              >
                {issue.isPending ? "issuing…" : hasKey ? "$ rotate key" : "$ create key"}
              </button>
              {hasKey && (
                <button
                  type="button"
                  onClick={() => {
                    if (confirm("Revoke the key? The agent stops reporting. Its board and history stay.")) {
                      revoke.mutate();
                    }
                  }}
                  disabled={revoke.isPending}
                  className="mono rounded border border-white/10 px-3 py-1.5 text-xs text-chrome-dim hover:border-red-400/40 hover:text-red-300 disabled:opacity-50"
                >
                  revoke
                </button>
              )}
            </div>
          </div>
        )}

        {error && (
          <div className="mono text-[11px] text-red-300">
            {error.status === 403 ? "Only the project lead can do this." : error.message}
          </div>
        )}
      </div>
    </div>
  );
}
