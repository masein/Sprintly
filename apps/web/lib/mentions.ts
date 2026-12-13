// Finding @mentions in plain text. Same rule as the server's notification
// parser and the Markdown renderer: 3–32 chars of [A-Za-z0-9_] after an `@`
// that is not glued to a word character, so an email address is not a mention.

export type MentionPart = { text: string; handle?: string };

/** Split text into plain runs and mentions (`handle` set, `text` = "@handle"). */
export function splitMentions(text: string): MentionPart[] {
  const re = /(^|[^A-Za-z0-9_])@([A-Za-z0-9_]{3,32})(?![A-Za-z0-9_])/g;
  const out: MentionPart[] = [];
  let last = 0;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    const at = m.index + (m[1]?.length ?? 0); // position of the "@"
    const handle = m[2] ?? "";
    if (at > last) out.push({ text: text.slice(last, at) });
    out.push({ text: `@${handle}`, handle });
    last = at + handle.length + 1;
  }
  if (last < text.length) out.push({ text: text.slice(last) });
  return out;
}
