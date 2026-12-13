"use client";

// A project's "…" menu: archive (or unarchive) and delete, for its leads.
// It sits on the project header and on each card of the projects wall.
//
// Archiving is one click and one click back, so it asks nothing. Deleting
// takes the project and its tasks away from everyone, so the dialog wants the
// project's exact name, or the word DELETE, typed out (QA report 7). The API
// checks the same thing.

import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Archive, ArchiveRestore, MoreHorizontal, Trash2, X } from "lucide-react";
import {
  archiveProject,
  confirmsProjectDelete,
  deleteProject,
  unarchiveProject,
  type Project,
} from "@/lib/projects";
import { showToast } from "@/lib/toast";
import type { ApiError } from "@/lib/api";

type MenuProject = Pick<Project, "key" | "name" | "archived_at">;

export function ProjectMenu({
  project,
  onChanged,
  onDeleted,
  className = "",
}: {
  project: MenuProject;
  /** After an archive or unarchive went through. */
  onChanged: () => void | Promise<void>;
  /** After the project was deleted. */
  onDeleted: () => void | Promise<void>;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const box = useRef<HTMLDivElement>(null);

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

  async function toggleArchive() {
    setOpen(false);
    try {
      if (project.archived_at) {
        await unarchiveProject(project.key);
        showToast(`${project.name} is back among your projects`);
      } else {
        await archiveProject(project.key);
        showToast(`${project.name} archived`, {
          actionLabel: "undo",
          onAction: async () => {
            await unarchiveProject(project.key);
            await onChanged();
          },
        });
      }
      await onChanged();
    } catch (e) {
      showToast((e as unknown as ApiError).message ?? "couldn't do that");
    }
  }

  const item =
    "mono flex w-full items-center gap-2 whitespace-nowrap rounded px-2 py-1.5 text-left text-xs hover:bg-white/5";

  return (
    <div ref={box} className={`relative ${className}`} data-project-menu={project.key}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-label={`${project.name} — project actions`}
        aria-haspopup="menu"
        aria-expanded={open}
        className="flex h-7 w-7 items-center justify-center rounded border border-white/10 bg-ink-subtle text-chrome-dim hover:border-white/20 hover:text-chrome"
      >
        <MoreHorizontal size={14} />
      </button>
      {open && (
        <div
          role="menu"
          className="absolute right-0 top-full z-30 mt-1 min-w-[11rem] rounded border border-white/10 bg-ink-subtle p-1 shadow-xl"
        >
          <button type="button" role="menuitem" onClick={() => void toggleArchive()} className={`${item} text-chrome`}>
            {project.archived_at ? (
              <>
                <ArchiveRestore size={14} /> Unarchive project
              </>
            ) : (
              <>
                <Archive size={14} /> Archive project
              </>
            )}
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setOpen(false);
              setDeleting(true);
            }}
            className={`${item} text-red-300`}
          >
            <Trash2 size={14} /> Delete project
          </button>
        </div>
      )}
      {deleting && (
        <DeleteProjectDialog
          project={project}
          onClose={() => setDeleting(false)}
          onDeleted={async () => {
            setDeleting(false);
            showToast(`${project.name} deleted — an admin can restore it`);
            await onDeleted();
          }}
        />
      )}
    </div>
  );
}

function DeleteProjectDialog({
  project,
  onClose,
  onDeleted,
}: {
  project: MenuProject;
  onClose: () => void;
  onDeleted: () => void | Promise<void>;
}) {
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const confirmed = confirmsProjectDelete(typed, project.name);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (!confirmed || busy) return;
    setBusy(true);
    setError(null);
    try {
      await deleteProject(project.key, typed.trim());
      await onDeleted();
    } catch (err) {
      setError((err as unknown as ApiError).message ?? "couldn't delete it");
      setBusy(false);
    }
  }

  // On the body, not where the menu sits: a card on the wall is a link's
  // neighbour and can carry a transform, and neither should contain a dialog.
  return createPortal(
    <div
      role="dialog"
      aria-modal="true"
      aria-label={`delete ${project.name}`}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <form
        onSubmit={submit}
        className="w-full max-w-md space-y-4 rounded-lg border border-red-500/30 bg-ink-subtle p-6"
      >
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <div className="mono flex items-center gap-2 text-xs uppercase tracking-widest text-red-300">
              <Trash2 size={12} /> {project.key} · delete project
            </div>
            <h2 className="truncate text-xl font-semibold">Delete {project.name}?</h2>
          </div>
          <button type="button" onClick={onClose} className="text-chrome-dim hover:text-chrome" aria-label="Close">
            <X size={16} />
          </button>
        </div>
        <p className="text-sm text-chrome-dim">
          The project, its board and every task in it disappear for everyone on it. Logged time
          stays on timesheets. Only an admin can bring the project back. To put it away without
          losing anything, archive it instead.
        </p>
        <label className="block space-y-1">
          <span className="mono text-xs text-chrome-dim">
            type <span className="text-chrome">{project.name}</span> or{" "}
            <span className="text-chrome">DELETE</span> to confirm
          </span>
          <input
            autoFocus
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            autoComplete="off"
            spellCheck={false}
            aria-label="type the project name or DELETE to confirm"
            className="mono block w-full rounded border border-white/10 bg-ink px-2 py-2 text-sm text-chrome focus:border-red-400 focus:outline-none"
          />
        </label>
        {error && (
          <div className="mono rounded border border-red-500/30 bg-red-500/10 p-2 text-xs text-red-200">
            {error}
          </div>
        )}
        <div className="flex justify-end gap-2">
          <button
            type="button"
            onClick={onClose}
            className="mono rounded border border-white/10 px-3 py-2 text-xs text-chrome-dim hover:border-white/20 hover:text-chrome"
          >
            cancel
          </button>
          <button
            type="submit"
            disabled={!confirmed || busy}
            className="mono flex items-center gap-2 rounded bg-red-500 px-3 py-2 text-xs font-medium text-white hover:bg-red-400 disabled:cursor-not-allowed disabled:opacity-40"
          >
            <Trash2 size={14} /> {busy ? "deleting…" : "delete project"}
          </button>
        </div>
      </form>
    </div>,
    document.body,
  );
}
