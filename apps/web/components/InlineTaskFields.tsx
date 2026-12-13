"use client";

// Priority, assignee and status, editable on a list row without opening the
// task (QA report 7). One component so every list behaves the same: the
// sprint's task list, the backlog, a task's subtasks.
//
// Lists carry what they need to *show* these (priority, status, assignee id),
// not what it takes to *change* status — a task's status is the category of
// the board column it sits in, so changing it means moving the card. The
// status menu therefore loads the task and its board's columns when it is
// opened, and offers the real columns, like the task page does.

import { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, ChevronDown } from "lucide-react";
import { AssigneePicker } from "./AssigneePicker";
import { Avatar } from "./Avatar";
import { listBoards, listMembers, type Column } from "@/lib/projects";
import { PRIORITIES, columnLabel, statusWord } from "@/lib/taskFields";
import { editTask, getTask, moveTask, type Task } from "@/lib/tasks";
import { showToast } from "@/lib/toast";
import type { ApiError } from "@/lib/api";

type Priority = Task["priority"];
type Status = Task["status"];

const STATUS_CLS: Record<Status, string> = {
  todo: "border-white/10 text-chrome-dim",
  in_progress: "border-sky-500/30 text-sky-300",
  review: "border-amber-500/30 text-amber-300",
  done: "border-emerald-500/30 text-emerald-300",
};

function failed(e: unknown) {
  showToast((e as ApiError).message ?? "couldn't save that");
}

/** Refresh whatever shows this task: its own page and every list. */
function useAfterChange(taskKey: string, onChanged?: () => void) {
  const qc = useQueryClient();
  return () => {
    void qc.invalidateQueries({ queryKey: ["task", taskKey] });
    void qc.invalidateQueries({ queryKey: ["tasks"] });
    onChanged?.();
  };
}

export function InlinePriority({
  taskKey,
  value,
  canEdit,
  onChanged,
}: {
  taskKey: string;
  value: Priority;
  canEdit: boolean;
  onChanged?: () => void;
}) {
  const after = useAfterChange(taskKey, onChanged);
  const save = useMutation({
    mutationFn: (priority: Priority) => editTask(taskKey, { priority }),
    onSuccess: after,
    onError: failed,
  });
  const shown = save.isPending && save.variables ? save.variables : value;
  const cls = PRIORITIES.find((p) => p.value === shown)?.cls ?? "";
  if (!canEdit) {
    return (
      <span
        className={`mono shrink-0 whitespace-nowrap rounded border px-1 py-0.5 text-[10px] uppercase ${cls}`}
        title="priority"
      >
        {shown}
      </span>
    );
  }
  return (
    <select
      value={shown}
      onChange={(e) => save.mutate(e.target.value as Priority)}
      disabled={save.isPending}
      aria-label={`priority of ${taskKey}`}
      title="priority"
      data-inline-priority={taskKey}
      className={`mono shrink-0 cursor-pointer rounded border bg-ink px-1 py-0.5 text-[10px] uppercase hover:border-white/30 disabled:opacity-50 ${cls}`}
    >
      {PRIORITIES.map((p) => (
        <option key={p.value} value={p.value}>
          {p.label}
        </option>
      ))}
    </select>
  );
}

export function InlineAssignee({
  taskKey,
  projectKey,
  value,
  canEdit,
  onChanged,
}: {
  taskKey: string;
  projectKey: string;
  value: string | null;
  canEdit: boolean;
  onChanged?: () => void;
}) {
  const after = useAfterChange(taskKey, onChanged);
  const membersQ = useQuery({
    queryKey: ["project-members", projectKey],
    queryFn: () => listMembers(projectKey),
    enabled: !!projectKey,
    staleTime: 60_000,
    retry: false,
  });
  const save = useMutation({
    mutationFn: (assignee_id: string | null) => editTask(taskKey, { assignee_id }),
    onSuccess: after,
    onError: failed,
  });
  const members = membersQ.data ?? [];
  const shown = save.isPending && save.variables !== undefined ? save.variables : value;
  const current = members.find((m) => m.user_id === shown);
  const avatar = current ? (
    <Avatar
      size={16}
      user={{
        userId: current.user_id,
        displayName: current.display_name,
        handle: current.handle,
        avatarUrl: current.avatar_url,
        avatarStyle: current.avatar_style,
        avatarSeed: current.avatar_seed,
      }}
    />
  ) : null;

  if (!canEdit) {
    if (!shown) return null;
    return (
      <span
        className="mono flex shrink-0 items-center gap-1 whitespace-nowrap text-[10px] text-chrome-dim"
        title={current ? `@${current.handle}` : "assigned"}
      >
        {avatar}
        {current ? `@${current.handle}` : "assigned"}
      </span>
    );
  }
  return (
    <span className="flex shrink-0 items-center gap-1" data-inline-assignee={taskKey}>
      {avatar}
      <AssigneePicker
        members={members}
        value={shown}
        onChange={(id) => save.mutate(id)}
        disabled={save.isPending}
        label={`assignee of ${taskKey}`}
      />
    </span>
  );
}

export function InlineStatus({
  taskKey,
  projectKey,
  status,
  canEdit,
  onChanged,
}: {
  taskKey: string;
  projectKey: string;
  status: Status;
  canEdit: boolean;
  onChanged?: () => void;
}) {
  const after = useAfterChange(taskKey, onChanged);
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLSpanElement>(null);

  // Loaded when the menu opens, not for every row of every list.
  const taskQ = useQuery({
    queryKey: ["task", taskKey],
    queryFn: () => getTask(taskKey),
    enabled: open,
  });
  const boardsQ = useQuery({
    queryKey: ["boards", projectKey],
    queryFn: () => listBoards(projectKey),
    enabled: open && !!projectKey,
    staleTime: 60_000,
    retry: false,
  });
  const move = useMutation({
    mutationFn: (column: Column) => moveTask(taskKey, { column_id: column.id }),
    onSuccess: after,
    onError: failed,
  });

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const shown: Status = move.isPending && move.variables ? move.variables.category : status;
  const chip = `mono shrink-0 whitespace-nowrap rounded border px-1.5 py-0.5 text-[10px] uppercase tracking-wider ${STATUS_CLS[shown] ?? ""}`;
  if (!canEdit) {
    return (
      <span className={chip} title="status">
        {statusWord(shown)}
      </span>
    );
  }

  const task = taskQ.data;
  const board = (boardsQ.data ?? []).find((b) => b.id === task?.board_id);
  const columns = board?.columns ?? [];
  const loading = taskQ.isLoading || boardsQ.isLoading;
  const loadError = (taskQ.error ?? boardsQ.error) as ApiError | null;

  return (
    <span ref={box} className="relative shrink-0" data-inline-status={taskKey}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        disabled={move.isPending}
        aria-label={`status of ${taskKey}: ${statusWord(shown)}`}
        aria-haspopup="listbox"
        aria-expanded={open}
        title="status"
        className={`${chip} flex items-center gap-1 bg-ink hover:border-white/30 disabled:opacity-50`}
      >
        {statusWord(shown)}
        <ChevronDown size={10} aria-hidden />
      </button>
      {open && (
        <ul
          role="listbox"
          aria-label={`status options for ${taskKey}`}
          className="absolute right-0 z-30 mt-1 min-w-[11rem] rounded border border-white/10 bg-ink p-1 shadow-xl"
        >
          {loading && <li className="mono px-2 py-1 text-xs text-chrome-dim">loading columns…</li>}
          {!loading && loadError && (
            <li className="mono px-2 py-1 text-xs text-red-300">{loadError.message}</li>
          )}
          {!loading && !loadError && columns.length === 0 && (
            <li className="mono px-2 py-1 text-xs text-chrome-dim">no columns to move to</li>
          )}
          {columns.map((c) => {
            const here = c.id === task?.column_id;
            return (
              <li key={c.id}>
                <button
                  type="button"
                  role="option"
                  aria-selected={here}
                  onClick={() => {
                    setOpen(false);
                    if (!here) move.mutate(c);
                  }}
                  className="mono flex w-full items-center gap-2 whitespace-nowrap rounded px-2 py-1 text-left text-xs text-chrome hover:bg-white/5"
                >
                  <span className="w-3 shrink-0">
                    {here && <Check size={11} className="text-accent" />}
                  </span>
                  {columnLabel(c)}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </span>
  );
}
