import type { RepoAddResultDto, RepoTargetDto, WriteMode } from "@/client/engine-types";
import type { AddRepoEntry } from "@/state/engine-cache";

/** Text keys the flow can show, so a typo is a type error and never a missing string. */
export type AddRepoTextKey =
  | "onb.error.notARepo"
  | "onb.error.untrusted"
  | "onb.error.unreadable"
  | "onb.error.readOnly"
  | "onb.error.refused"
  | "onb.error.failed"
  | "onb.error.invalid"
  | "onb.cmd.notOffered"
  | "onb.cmd.raptorUnknown";

export type AddRepoView =
  /** Nothing to show: no target yet, or the person cancelled the picker. */
  | { state: "none" }
  /** `os-factor`: one button asks for the OS check. */
  | { state: "confirm"; target: RepoTargetDto }
  /** No factor: the command to run in the person's own terminal, or why there is none. */
  | { state: "copy"; target: RepoTargetDto; command: { state: "offered"; command: string } | { state: "not-offered"; text: AddRepoTextKey } }
  | { state: "observed"; target: RepoTargetDto; repoId: string }
  | { state: "added"; target: RepoTargetDto; repoId: string; toast: "onb.toast.added" | "onb.toast.reactivated" }
  | { state: "error"; text: AddRepoTextKey; target: RepoTargetDto | null; pickAgain: boolean };

/** The window may offer an add action only when the backend decided it is not read-only. */
export function canAdd(mode: WriteMode): boolean {
  return mode !== "read-only";
}

const REJECTED: Record<Extract<RepoAddResultDto, { status: "rejected" }>["reason"], AddRepoTextKey> = {
  "not-a-repo": "onb.error.notARepo",
  untrusted: "onb.error.untrusted",
  unreadable: "onb.error.unreadable",
};

function copyView(target: RepoTargetDto): AddRepoView {
  const { command } = target;
  return {
    state: "copy",
    target,
    command:
      command.state === "offered"
        ? command
        : { state: "not-offered", text: command.reason === "raptor-unknown" ? "onb.cmd.raptorUnknown" : "onb.cmd.notOffered" },
  };
}

function resultView(target: RepoTargetDto | null, result: RepoAddResultDto): AddRepoView {
  switch (result.status) {
    case "added":
      if (target === null) return { state: "error", text: "onb.error.failed", target, pickAgain: true };
      if (result.outcome === "already-observed") return { state: "observed", target, repoId: result.repoId };
      return { state: "added", target, repoId: result.repoId, toast: result.outcome === "reactivated" ? "onb.toast.reactivated" : "onb.toast.added" };
    case "rejected":
      return { state: "error", text: REJECTED[result.reason], target, pickAgain: true };
    case "read-only":
      return { state: "error", text: "onb.error.readOnly", target, pickAgain: false };
    case "presence-unavailable":
      return target === null ? { state: "error", text: "onb.error.failed", target, pickAgain: true } : copyView(target);
    case "refused":
      return { state: "error", text: "onb.error.refused", target, pickAgain: false };
    case "expired":
    case "failed":
      return { state: "error", text: "onb.error.failed", target, pickAgain: true };
  }
}

function noTargetView(none: AddRepoEntry["none"]): AddRepoView {
  switch (none) {
    case undefined:
    case "cancelled":
      return { state: "none" };
    case "unsupported-path":
      return { state: "error", text: "onb.error.invalid", target: null, pickAgain: true };
    case "unknown-candidate":
    case "no-session":
      return { state: "error", text: "onb.error.failed", target: null, pickAgain: true };
  }
}

/**
 * What the add-repo dialog shows for the cache entry and the window's current mode. Pure: the component only paints
 * it. `mode` is the session's live one, so a window that lost its factor between choosing and adding falls to the
 * terminal command, and a read-only window never shows an add action.
 */
export function addRepoView(entry: AddRepoEntry | undefined, mode: WriteMode): AddRepoView {
  if (entry === undefined) return { state: "none" };
  if (entry.result !== null) return resultView(entry.target, entry.result);
  const { target } = entry;
  if (target === null) return noTargetView(entry.none);
  switch (target.state.state) {
    case "invalid":
      return { state: "error", text: "onb.error.invalid", target, pickAgain: true };
    case "observed":
      return { state: "observed", target, repoId: target.state.repoId };
    case "not-observed":
      if (!canAdd(mode)) return { state: "error", text: "onb.error.readOnly", target, pickAgain: false };
      return mode === "os-factor" ? { state: "confirm", target } : copyView(target);
  }
}

/** A command the backend rejected, as the result the person would see for it. Unknown codes are a plain failure. */
export function failureResult(code: string): RepoAddResultDto {
  return code === "read-only" || code === "presence-unavailable" ? { status: code } : { status: "failed" };
}
