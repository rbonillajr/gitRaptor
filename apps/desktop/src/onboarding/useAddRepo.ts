import { skipToken, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { create } from "zustand";
import { call, CommandFailure } from "@/client/ipc";
import { engineKeys } from "@/client/queries";
import type { AddRepoEntry } from "@/state/engine-cache";
import { useEngineStore } from "@/state/engine-store";
import { useUiStore } from "@/state/ui-store";
import { useOptionalToast } from "@/ui";
import { addRepoView, failureResult, type AddRepoView } from "./add-repo-model";

interface AddUi {
  /** `picking`: `repo_pick` is out; `open`: the dialog has a target (or an error) to show. */
  phase: "idle" | "picking" | "open";
  /** Which button started the pick (its `aria-busy`): `"cta"`, `"sidebar"`, a candidate id or `"dialog"`. */
  busyKey: string | null;
  opener: HTMLElement | null;
  /** The cache entry when the pick started: a different one means the backend answered. */
  baseEntry: AddRepoEntry | undefined;
  /** The code of a command the backend rejected, shown as a result. */
  failure: string | null;
  begin: (key: string, opener: HTMLElement | null, baseEntry: AddRepoEntry | undefined) => void;
  settle: (show: boolean) => void;
  fail: (code: string) => void;
  close: () => void;
}

/**
 * The window-local state of the flow: three places start it (the empty view, the discovered list and the sidebar)
 * and one dialog, mounted once by `EngineCenter`, shows it. Server data stays in the query cache.
 */
export const useAddRepoUi = create<AddUi>()((set) => ({
  phase: "idle",
  busyKey: null,
  opener: null,
  baseEntry: undefined,
  failure: null,
  begin: (busyKey, opener, baseEntry) =>
    set((s) => ({ phase: "picking", busyKey, opener: busyKey === "dialog" ? s.opener : opener, baseEntry, failure: null })),
  settle: (show) => set({ phase: show ? "open" : "idle", busyKey: null }),
  fail: (failure) => set({ phase: "open", busyKey: null, failure }),
  close: () => set({ phase: "idle", busyKey: null, failure: null }),
}));

/** Starts the flow from a button: the backend opens its own folder picker, or resolves a discovered repo by its id. */
export function useAddRepoStart() {
  const client = useQueryClient();
  const mode = useEngineStore((s) => s.session?.mode ?? "read-only");
  const busyKey = useAddRepoUi((s) => s.busyKey);
  const start = useCallback(
    (key: string, opener: HTMLElement | null, candidateId?: string) => {
      useAddRepoUi.getState().begin(key, opener, client.getQueryData<AddRepoEntry>(engineKeys.addRepo));
      call("repo_pick", candidateId === undefined ? {} : { candidateId }).catch((e: unknown) =>
        useAddRepoUi.getState().fail(e instanceof CommandFailure ? e.code : "unknown"),
      );
    },
    [client],
  );
  return { mode, busyKey, start };
}

/**
 * The dialog's side of the flow: what to show, and the handlers. A result of `added` closes the dialog, opens the
 * repo and raises the toast. A target that turns `observed` while the dialog waits (the terminal added it) shows
 * "now watched" and does the same when the person closes it.
 */
export function useAddRepo() {
  const { t } = useTranslation();
  const { start } = useAddRepoStart();
  const toast = useOptionalToast();
  const entry = useQuery<AddRepoEntry>({ queryKey: engineKeys.addRepo, queryFn: skipToken }).data;
  const mode = useEngineStore((s) => s.session?.mode ?? "read-only");
  const ui = useAddRepoUi();
  const selectRepo = useUiStore((s) => s.selectRepo);
  const [addingTarget, setAddingTarget] = useState<string | null>(null);
  const [watched, setWatched] = useState<string | null>(null);
  const openerRef = useRef<HTMLElement | null>(null);
  const handled = useRef<string | null>(null);

  useEffect(() => {
    openerRef.current = ui.opener;
  }, [ui.opener]);

  const shown = ui.failure === null ? entry : { target: entry?.target ?? null, result: failureResult(ui.failure) };
  let view: AddRepoView = addRepoView(shown, mode);

  // The not-observed target on screen; if the same folder turns observed with no result of ours, the terminal added it.
  if ((view.state === "confirm" || view.state === "copy") && watched !== view.target.path) setWatched(view.target.path);
  const byTerminal = view.state === "observed" && watched === view.target.path && entry?.result == null;
  if (view.state === "observed" && byTerminal) view = { state: "added", target: view.target, repoId: view.repoId, toast: "onb.toast.added" };

  // The backend answered the pick (a new entry): show it, or go back to idle if the person cancelled.
  useEffect(() => {
    if (ui.phase === "picking" && entry !== ui.baseEntry) ui.settle(view.state !== "none");
  });

  const announce = useCallback(
    (v: Extract<AddRepoView, { state: "added" }>) => {
      toast?.show({ kind: "info", message: t(v.toast, { name: v.target.name }) });
      selectRepo(v.repoId);
    },
    [toast, t, selectRepo],
  );

  useEffect(() => {
    if (ui.phase !== "open" || view.state !== "added" || byTerminal || handled.current === view.target.targetId) return;
    handled.current = view.target.targetId;
    announce(view);
    ui.close();
  });

  const close = () => {
    if (view.state === "added" && byTerminal) announce(view);
    ui.close();
  };

  return {
    view,
    open: (ui.phase === "open" || (ui.phase === "picking" && ui.busyKey === "dialog")) && view.state !== "none" && !(view.state === "added" && !byTerminal),
    picking: ui.phase === "picking",
    adding: view.state === "confirm" && addingTarget === view.target.targetId && entry?.result == null,
    openerRef,
    close,
    openRepo: (repoId: string) => {
      selectRepo(repoId);
      ui.close();
    },
    pickAgain: (opener: HTMLElement | null) => start("dialog", opener),
    add: (targetId: string) => {
      setAddingTarget(targetId);
      call("repo_add", { targetId }).catch((e: unknown) => {
        setAddingTarget(null);
        useAddRepoUi.getState().fail(e instanceof CommandFailure ? e.code : "unknown");
      });
    },
  };
}
