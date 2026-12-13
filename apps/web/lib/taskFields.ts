// Words and labels for the task fields lists edit in place: priority, status.

import type { Column } from "./projects";
import type { Task } from "./tasks";

export const PRIORITIES: { value: Task["priority"]; label: string; cls: string }[] = [
  { value: "p0", label: "p0 · urgent", cls: "border-red-500/30 text-red-300" },
  { value: "p1", label: "p1 · high", cls: "border-amber-500/30 text-amber-300" },
  { value: "p2", label: "p2 · medium", cls: "border-white/10 text-chrome-dim" },
  { value: "p3", label: "p3 · low", cls: "border-white/10 text-chrome-dim/70" },
];

/** `in_progress` → `in progress`. */
export const statusWord = (s: string) => s.replace(/_/g, " ");

const squash = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, "");

/**
 * A column's name, with its category when the name doesn't already say it —
 * a "Verified" column that counts as done should say so where you pick it.
 * "To do" already says `todo`; spacing and case don't count.
 */
export function columnLabel(c: Pick<Column, "name" | "category">): string {
  return squash(c.name).includes(squash(c.category))
    ? c.name
    : `${c.name} · ${statusWord(c.category)}`;
}
