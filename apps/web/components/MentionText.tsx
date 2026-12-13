// Plain text with its @mentions highlighted, the way <Markdown> shows them —
// for text that is not markdown (retro notes).

import { splitMentions } from "@/lib/mentions";

export function MentionText({ children }: { children: string }) {
  return (
    <>
      {splitMentions(children).map((part, i) =>
        part.handle ? (
          <span
            key={i}
            data-mention={part.handle}
            className="mono rounded bg-accent/15 px-1 py-0.5 text-[12px] text-accent"
          >
            {part.text}
          </span>
        ) : (
          part.text
        ),
      )}
    </>
  );
}
