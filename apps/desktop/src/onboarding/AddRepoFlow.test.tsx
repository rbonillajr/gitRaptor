/* eslint-disable @typescript-eslint/no-non-null-assertion -- test helpers assert the DOM they just rendered */
// US-DSK-001 T005 (§ 9.4): the add-repo flow from the empty view, the discovered list and the sidebar. The backend is a
// mocked IPC that records the commands; its answers are channel messages folded by applyEngineBatch.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import axe from "axe-core";
import i18n from "i18next";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import "@/i18n";
import type { EngineMessage, RepoAddResultDto, RepoTargetDto, WriteMode } from "@/client/engine-types";
import { EngineCenter } from "@/engine/EngineCenter";
import { RepoTreeContainer } from "@/fleet/RepoTreeContainer";
import { applyEngineBatch } from "@/state/engine-cache";
import { useEngineStore } from "@/state/engine-store";
import { useUiStore } from "@/state/ui-store";
import { ToastProvider } from "@/ui";
import { useAddRepoUi } from "./useAddRepo";

const COMMAND = "'/opt/raptor' 'repo' 'add' '--' '/w/nuevo'";
const target = (over: Partial<RepoTargetDto> = {}): RepoTargetDto => ({
  targetId: "t3",
  name: "nuevo",
  path: "/w/nuevo",
  state: { state: "not-observed" },
  mode: "os-factor",
  command: { state: "offered", command: COMMAND },
  ...over,
});
const targetMsg = (over: Partial<RepoTargetDto> = {}): EngineMessage => ({ type: "repoTarget", target: target(over) });
const resultMsg = (result: RepoAddResultDto, targetId = "t3"): EngineMessage => ({ type: "repoAddResult", targetId, result });

let client: QueryClient;
let seen: { cmd: string; args: unknown }[];
const setLang = (l: "en" | "es") => act(async () => void (await i18n.changeLanguage(l)));
const setMode = (mode: WriteMode) =>
  act(() => useEngineStore.setState({ session: { daemonVersion: "0.1.0", protocol: 9, restricted: false, activity: true, discovery: true, mode } }));
const feed = (...batch: EngineMessage[]) => act(() => applyEngineBatch(client, batch));
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"], [role="alertdialog"]');
const openDialog = () => waitFor(() => expect(dialog(), "the dialog opens").not.toBeNull());

function Page() {
  return (
    <ToastProvider>
      <QueryClientProvider client={client}>
        <RepoTreeContainer />
        <EngineCenter
          center={{ kind: "no-repos", stale: false }}
          conn={{ kind: "live" }}
          gitVersion="2.45.1"
          candidates={[{ candidateId: "c7", name: "tienda", path: "/w/tienda" }]}
          onRetry={() => {}}
        />
      </QueryClientProvider>
    </ToastProvider>
  );
}
const mount = () => render(<Page />);
const cta = () => screen.getByRole("button", { name: /^(Add my first repo|Añadir mi primer repo)/ });

beforeEach(async () => {
  client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } });
  seen = [];
  mockIPC((cmd, args) => {
    seen.push({ cmd, args });
    return {};
  });
  useAddRepoUi.getState().close();
  useUiStore.setState({ selectedRepoId: null, center: { view: "main" } });
  await setLang("en");
  await setMode("os-factor");
});
afterEach(() => {
  cleanup();
  clearMocks();
  document.documentElement.removeAttribute("data-theme");
});

/** Clicks the first-repo button and feeds the backend's answers, as the picker would. */
async function pickWith(...answer: EngineMessage[]) {
  fireEvent.click(cta());
  await feed(...answer);
  await openDialog();
}

describe("AddRepoFlow", () => {
  it("the empty view has a primary first-repo button and no typed command", () => {
    mount();
    expect(cta()).toHaveFocus();
    expect(screen.queryByText(/raptor repo add/)).toBeNull();
    expect(screen.getByRole("button", { name: "Add repo" }), "the sidebar button opens the same flow").toBeInTheDocument();
  });

  it("Watch on a discovered repo asks repo_pick with its candidateId", async () => {
    mount();
    fireEvent.click(screen.getByRole("button", { name: "Watch tienda" }));
    await waitFor(() => expect(seen).toEqual([{ cmd: "repo_pick", args: { params: { candidateId: "c7" } } }]));
    expect(dialog(), "no dialog until the backend answers with a target").toBeNull();
  });

  it("the picker asks repo_pick with no candidate and waits with aria-busy", async () => {
    mount();
    fireEvent.click(cta());
    await waitFor(() => expect(seen).toEqual([{ cmd: "repo_pick", args: { params: {} } }]));
    expect(cta()).toHaveAttribute("aria-busy", "true");
    await feed({ type: "repoTargetNone", cause: "cancelled" });
    await waitFor(() => expect(cta(), "cancelling the picker frees the button").not.toHaveAttribute("aria-busy", "true"));
    expect(dialog(), "cancelling the picker leaves nothing open").toBeNull();
  });

  it("the sidebar button opens the same flow", async () => {
    mount();
    fireEvent.click(screen.getByRole("button", { name: "Add repo" }));
    await feed(targetMsg());
    await openDialog();
    expect(screen.getByRole("alertdialog", { name: "Choose your repo" })).toBeInTheDocument();
  });

  it("with the factor, Add calls repo_add and opens the added repo", async () => {
    mount();
    await pickWith(targetMsg());
    expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Add with Touch ID" }));
    await waitFor(() => expect(seen.at(-1)).toEqual({ cmd: "repo_add", args: { params: { targetId: "t3" } } }));
    expect(screen.getByRole("button", { name: /Add with Touch ID/ }), "the pending button says it is busy").toHaveAttribute("aria-busy", "true");
    await feed(resultMsg({ status: "added", repoId: "repo-nuevo", outcome: "new" }));
    await waitFor(() => expect(dialog()).toBeNull());
    expect(useUiStore.getState().selectedRepoId).toBe("repo-nuevo");
    expect(screen.getByText("nuevo added: GitRaptor is now keeping its history.")).toBeInTheDocument();
  });

  it("a reactivated repo says its earlier history is back", async () => {
    mount();
    await pickWith(targetMsg());
    await feed(resultMsg({ status: "added", repoId: "r", outcome: "reactivated" }));
    expect(await screen.findByText("nuevo is watched again, with its earlier history.")).toBeInTheDocument();
  });

  it("not a repo says to choose the top folder and focuses Choose another folder", async () => {
    mount();
    await pickWith(targetMsg());
    await feed(resultMsg({ status: "rejected", reason: "not-a-repo" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("This folder isn't a Git repo. Choose your project's top folder.");
    await waitFor(() => expect(screen.getByRole("button", { name: "Choose another folder" })).toHaveFocus());
  });

  it("Choose another folder asks repo_pick again from inside the dialog", async () => {
    mount();
    await pickWith(targetMsg());
    fireEvent.click(screen.getByRole("button", { name: "Choose another folder" }));
    await waitFor(() => expect(seen.at(-1)).toEqual({ cmd: "repo_pick", args: { params: {} } }));
    expect(dialog(), "the dialog stays while the picker is open").not.toBeNull();
    await feed(targetMsg({ targetId: "t4", name: "otro", path: "/w/otro" }));
    expect(await screen.findByText("/w/otro")).toBeInTheDocument();
  });

  it("without the factor shows the command to copy and waits", async () => {
    await setMode("copy-only");
    mount();
    await pickWith(targetMsg({ mode: "copy-only" }));
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(screen.getByText(COMMAND).tagName).toBe("CODE");
    expect(screen.getByRole("button", { name: "Copy" })).toBeInTheDocument();
    expect(screen.getByText('Where\'s the terminal? Press Cmd+Space and type "Terminal".')).toBeInTheDocument();
    expect(screen.getByText(/Waiting for you to run it/)).toHaveAttribute("role", "status");
    expect(screen.queryByRole("button", { name: /Touch ID/ })).toBeNull();
  });

  it("presence-unavailable at add time falls to the terminal command", async () => {
    mount();
    await pickWith(targetMsg());
    await feed(resultMsg({ status: "presence-unavailable" }));
    expect(await screen.findByText(COMMAND)).toBeInTheDocument();
    expect(screen.getByText(/We can't ask for Touch ID right now/)).toBeInTheDocument();
  });

  it("a command that is not offered says why and shows no copy button", async () => {
    await setMode("copy-only");
    mount();
    await pickWith(targetMsg({ mode: "copy-only", command: { state: "not-offered", reason: "unsafe-text" } }));
    expect(screen.getByText(/can't give you a safe command for this folder/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Copy" })).toBeNull();
  });

  it("moves on by itself when the terminal adds the repo", async () => {
    await setMode("copy-only");
    mount();
    await pickWith(targetMsg({ mode: "copy-only" }));
    await feed(targetMsg({ mode: "copy-only", state: { state: "observed", repoId: "repo-nuevo" } }));
    expect(await screen.findByText("nuevo is now being watched.")).toBeInTheDocument();
    expect(screen.queryByText(/is already in GitRaptor/), "added just now, not already there").toBeNull();
    fireEvent.click(screen.getAllByRole("button", { name: "Close" }).at(-1)!);
    await waitFor(() => expect(dialog()).toBeNull());
    expect(useUiStore.getState().selectedRepoId).toBe("repo-nuevo");
    expect(screen.getByText("nuevo added: GitRaptor is now keeping its history.")).toBeInTheDocument();
  });

  it("an observed target offers Go to and never Add", async () => {
    mount();
    await pickWith(targetMsg({ state: { state: "observed", repoId: "tienda" }, name: "tienda", path: "/w/tienda" }));
    expect(screen.getByText("tienda is already in GitRaptor.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Touch ID/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Go to tienda" }));
    expect(useUiStore.getState().selectedRepoId).toBe("tienda");
    await waitFor(() => expect(dialog()).toBeNull());
    expect(seen.filter((s) => s.cmd === "repo_add"), "an observed repo is never added again").toEqual([]);
  });

  it("read-only shows no add buttons at all", async () => {
    await setMode("read-only");
    mount();
    expect(screen.queryByRole("button", { name: "Add my first repo" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Watch tienda" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add repo" })).toBeNull();
  });

  it("a command the backend rejects as read-only is an alert", async () => {
    mockIPC((cmd) => {
      if (cmd === "repo_pick") throw { code: "read-only" };
      return {};
    });
    mount();
    fireEvent.click(cta());
    expect(await screen.findByRole("alert")).toHaveTextContent("This window is read-only");
    expect(screen.queryByRole("button", { name: "Choose another folder" }), "nothing to retry in a read-only window").toBeNull();
  });

  it("untrusted names render as text", async () => {
    mount();
    const evil = '<img src=x onerror="alert(1)">‮\u001b]52;c;AAAA';
    await pickWith(targetMsg({ name: evil, path: `/w/${evil}` }));
    expect(document.body.querySelector("img"), "a folder name never becomes HTML").toBeNull();
    expect(dialog()?.textContent).toContain("<img src=x");
  });

  it("focus returns to the opener on close", async () => {
    await setMode("copy-only");
    mount();
    cta().focus();
    await pickWith(targetMsg({ mode: "copy-only" }));
    expect(dialog()).toContainElement(document.activeElement as HTMLElement);
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(dialog()).toBeNull());
    expect(cta()).toHaveFocus();
  });

  it("errors are alerts and the wait is a status", async () => {
    await setMode("copy-only");
    mount();
    await pickWith(targetMsg({ mode: "copy-only" }));
    expect(screen.getByText(/Waiting for you to run it/)).toHaveAttribute("role", "status");
    expect(screen.queryByRole("alert")).toBeNull();
    await feed(resultMsg({ status: "failed" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("It couldn't be added. Nothing changed; choose the folder again.");
    expect(screen.queryByText(/Waiting for you to run it/)).toBeNull();
  });
});

describe("AddRepoFlow accessibility", () => {
  type Step = { name: string; mode: WriteMode; open: EngineMessage[] | null };
  const added: RepoAddResultDto = { status: "added", repoId: "r", outcome: "new" };
  const steps: Step[] = [
    { name: "empty", mode: "os-factor", open: null },
    { name: "read-only", mode: "read-only", open: null },
    { name: "target with the factor", mode: "os-factor", open: [targetMsg()] },
    { name: "target without the factor", mode: "copy-only", open: [targetMsg({ mode: "copy-only" })] },
    { name: "command not offered", mode: "copy-only", open: [targetMsg({ command: { state: "not-offered", reason: "raptor-unknown" } })] },
    { name: "already observed", mode: "os-factor", open: [targetMsg({ state: { state: "observed", repoId: "t" } })] },
    { name: "invalid target", mode: "os-factor", open: [targetMsg({ state: { state: "invalid" } })] },
    { name: "success", mode: "os-factor", open: [targetMsg(), resultMsg(added)] },
    ...(["not-a-repo", "untrusted", "unreadable"] as const).map((reason): Step => ({ name: `rejected ${reason}`, mode: "os-factor", open: [targetMsg(), resultMsg({ status: "rejected", reason })] })),
    ...(["read-only", "refused", "failed", "expired"] as const).map((status): Step => ({ name: `result ${status}`, mode: "os-factor", open: [targetMsg(), resultMsg({ status })] })),
  ];

  for (const lang of ["en", "es"] as const) {
    for (const theme of ["light", "dark"] as const) {
      it(`axe finds no violations in every state (${lang}, ${theme})`, async () => {
        await setLang(lang);
        document.documentElement.setAttribute("data-theme", theme);
        for (const step of steps) {
          useAddRepoUi.getState().close();
          client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } });
          await setMode(step.mode);
          const { unmount } = mount();
          if (step.name === "success") {
            fireEvent.click(cta());
            await feed(...(step.open ?? []));
            await screen.findByText(/nuevo (added|añadido)/);
          } else if (step.open !== null) {
            await pickWith(...step.open);
          }
          const results = await axe.run(document.body, { rules: { "color-contrast": { enabled: false }, region: { enabled: false } } });
          expect(results.violations.map((v) => `${step.name}: ${v.id}: ${v.help}`)).toEqual([]);
          unmount();
        }
      });
    }
  }
});
