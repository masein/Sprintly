// "Is it there?" as a dot and a word. The word is always shown: colour is
// never the only cue (docs/PERSONALITY.md).

import type { Liveness } from "@/lib/agent";

const LOOK: Record<Liveness, { dot: string; text: string; label: string }> = {
  live: { dot: "bg-emerald-400", text: "text-emerald-300", label: "live" },
  stale: { dot: "bg-amber-400", text: "text-amber-300", label: "stale" },
  never: { dot: "bg-chrome-dim/60", text: "text-chrome-dim", label: "not seen yet" },
};

export function AgentLiveness({ liveness }: { liveness: Liveness }) {
  const l = LOOK[liveness];
  return (
    <span data-testid="agent-liveness" data-liveness={liveness} className={`mono inline-flex items-center gap-1.5 text-xs ${l.text}`}>
      <span aria-hidden className="relative inline-flex h-2 w-2">
        {liveness === "live" && (
          <span className={`absolute inline-flex h-full w-full animate-ping rounded-full opacity-60 motion-reduce:hidden ${l.dot}`} />
        )}
        <span className={`relative inline-flex h-2 w-2 rounded-full ${l.dot}`} />
      </span>
      {l.label}
    </span>
  );
}
