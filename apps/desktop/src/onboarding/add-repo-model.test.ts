// US-DSK-001 T005 (§ 9.4): the pure model of the add-repo dialog, one case per row of the state table.
import { describe, expect, it } from "vitest";
import type { RepoAddResultDto, RepoTargetDto, TargetNoneCause } from "@/client/engine-types";
import type { AddRepoEntry } from "@/state/engine-cache";
import { addRepoView, canAdd, failureResult } from "./add-repo-model";

const target = (over: Partial<RepoTargetDto> = {}): RepoTargetDto => ({
  targetId: "t3",
  name: "nuevo",
  path: "/w/nuevo",
  state: { state: "not-observed" },
  mode: "os-factor",
  command: { state: "offered", command: "'/opt/raptor' 'repo' 'add' '--' '/w/nuevo'" },
  ...over,
});
const entry = (over: Partial<AddRepoEntry> = {}): AddRepoEntry => ({ target: target(), result: null, ...over });

describe("addRepoView", () => {
  it("read-only shows no add button", () => {
    expect(canAdd("read-only")).toBe(false);
    expect(canAdd("copy-only")).toBe(true);
    expect(canAdd("os-factor")).toBe(true);
    const view = addRepoView(entry(), "read-only");
    expect(view, "a new folder in a read-only window offers nothing to add").toEqual({ state: "error", text: "onb.error.readOnly", target: target(), pickAgain: false });
  });

  it("no entry and a cancelled pick show nothing", () => {
    expect(addRepoView(undefined, "os-factor")).toEqual({ state: "none" });
    expect(addRepoView({ target: null, result: null, none: "cancelled" }, "os-factor")).toEqual({ state: "none" });
  });

  it("a new folder follows the live mode: factor confirms, copy-only gives the command", () => {
    expect(addRepoView(entry(), "os-factor")).toEqual({ state: "confirm", target: target() });
    expect(addRepoView(entry(), "copy-only")).toEqual({
      state: "copy",
      target: target(),
      command: { state: "offered", command: "'/opt/raptor' 'repo' 'add' '--' '/w/nuevo'" },
    });
  });

  it("a command that is not offered says why and offers no command", () => {
    const reasons = { "raptor-unknown": "onb.cmd.raptorUnknown", "unsafe-text": "onb.cmd.notOffered", invalid: "onb.cmd.notOffered" } as const;
    for (const [reason, text] of Object.entries(reasons) as [keyof typeof reasons, (typeof reasons)[keyof typeof reasons]][]) {
      const view = addRepoView(entry({ target: target({ command: { state: "not-offered", reason } }) }), "copy-only");
      expect(view, reason).toMatchObject({ state: "copy", command: { state: "not-offered", text } });
    }
  });

  it("an observed target offers Go to, an invalid one is an error", () => {
    expect(addRepoView(entry({ target: target({ state: { state: "observed", repoId: "tienda" } }) }), "os-factor")).toMatchObject({ state: "observed", repoId: "tienda" });
    expect(addRepoView(entry({ target: target({ state: { state: "invalid" } }) }), "os-factor")).toMatchObject({ state: "error", text: "onb.error.invalid", pickAgain: true });
  });

  it("each result status maps to its state and key", () => {
    const cases: [RepoAddResultDto, unknown][] = [
      [{ status: "added", repoId: "r", outcome: "new" }, { state: "added", toast: "onb.toast.added" }],
      [{ status: "added", repoId: "r", outcome: "reactivated" }, { state: "added", toast: "onb.toast.reactivated" }],
      [{ status: "added", repoId: "r", outcome: "already-observed" }, { state: "observed", repoId: "r" }],
      [{ status: "rejected", reason: "not-a-repo" }, { state: "error", text: "onb.error.notARepo", pickAgain: true }],
      [{ status: "rejected", reason: "untrusted" }, { state: "error", text: "onb.error.untrusted", pickAgain: true }],
      [{ status: "rejected", reason: "unreadable" }, { state: "error", text: "onb.error.unreadable", pickAgain: true }],
      [{ status: "read-only" }, { state: "error", text: "onb.error.readOnly", pickAgain: false }],
      [{ status: "presence-unavailable" }, { state: "copy" }],
      [{ status: "refused" }, { state: "error", text: "onb.error.refused", pickAgain: false }],
      [{ status: "expired" }, { state: "error", text: "onb.error.failed", pickAgain: true }],
      [{ status: "failed" }, { state: "error", text: "onb.error.failed", pickAgain: true }],
    ];
    for (const [result, expected] of cases) {
      expect(addRepoView(entry({ result }), "os-factor"), JSON.stringify(result)).toMatchObject(expected as object);
    }
  });

  it("each way a pick can end without a target maps to its text", () => {
    const causes: [TargetNoneCause, string][] = [
      ["unsupported-path", "onb.error.invalid"],
      ["unknown-candidate", "onb.error.failed"],
      ["no-session", "onb.error.failed"],
    ];
    for (const [none, text] of causes) expect(addRepoView({ target: null, result: null, none }, "os-factor"), none).toMatchObject({ state: "error", text, pickAgain: true });
  });

  it("a rejected command becomes the result the person sees", () => {
    expect(failureResult("read-only")).toEqual({ status: "read-only" });
    expect(failureResult("presence-unavailable")).toEqual({ status: "presence-unavailable" });
    for (const code of ["not-watching", "invalid-params", "unknown"]) expect(failureResult(code), code).toEqual({ status: "failed" });
  });
});
