// FE1 (TS-DSK-001 T006): COMMANDS equals src-tauri/commands.json and call("app_info", {}) sends { params: {} }.
import { Channel } from "@tauri-apps/api/core";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { COMMANDS } from "./commands";
import type { EngineMessage } from "./engine-types";
import { call } from "./ipc";

afterEach(() => {
  clearMocks();
});

describe("FE1 client commands", () => {
  it("FE1: COMMANDS equals src-tauri/commands.json", () => {
    const file = fileURLToPath(new URL("../../src-tauri/commands.json", import.meta.url));
    const listed = JSON.parse(readFileSync(file, "utf8")) as string[];
    expect([...COMMANDS], "frontend list must equal commands.json, in order").toEqual(listed);
  });

  it('FE1: call("app_info", {}) invokes app_info with { params: {} }', async () => {
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return { version: "0.0.0", protocol: 1 };
    });
    const info = await call("app_info", {});
    expect(seen, "one invoke expected").toHaveLength(1);
    expect(seen[0]).toEqual({ cmd: "app_info", args: { params: {} } });
    expect(info).toEqual({ version: "0.0.0", protocol: 1 });
  });
});

describe("D3-CMDS-TS engine commands", () => {
  it("D3-CMDS-TS: COMMANDS declares engine_watch and engine_retry", () => {
    expect([...COMMANDS], "the closed list keeps the engine commands").toEqual(expect.arrayContaining(["app_info", "engine_retry", "engine_watch"]));
  });

  it('D3-CMDS-TS: call("engine_retry", { start }) invokes engine_retry with { params: { start } }', async () => {
    expect(COMMANDS, "engine_retry must be a declared command").toContain("engine_retry");
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return {};
    });
    await (call as (c: string, p: unknown) => Promise<unknown>)("engine_retry", { start: true });
    expect(seen).toEqual([{ cmd: "engine_retry", args: { params: { start: true } } }]);
  });

  it('D3-CMDS-TS: call("engine_watch", { channel }) invokes engine_watch with { params: { channel } }', async () => {
    expect(COMMANDS, "engine_watch must be a declared command").toContain("engine_watch");
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return {};
    });
    const channel = new Channel<EngineMessage>();
    await (call as (c: string, p: unknown) => Promise<unknown>)("engine_watch", { channel });
    expect(seen).toEqual([{ cmd: "engine_watch", args: { params: { channel } } }]);
  });
});

describe("D4-CMD-TS fleet_open", () => {
  it("D4-CMD-TS: COMMANDS declares fleet_open", () => {
    expect([...COMMANDS], "fleet_open must be a declared command").toContain("fleet_open");
  });

  it('D4-CMD-TS: call("fleet_open", { repoId }) invokes fleet_open with { params: { repoId } }', async () => {
    expect(COMMANDS, "fleet_open must be a declared command").toContain("fleet_open");
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return {};
    });
    const result = await (call as (c: string, p: unknown) => Promise<unknown>)("fleet_open", { repoId: "tienda" });
    expect(seen).toEqual([{ cmd: "fleet_open", args: { params: { repoId: "tienda" } } }]);
    expect(result).toEqual({});
  });
});

describe("D8-CMD (DS-US-DSK-008 D1)", () => {
  it("no command of the command map is about prediction", () => {
    const about = [...COMMANDS].filter((name) => /prediction|pair|conflict/.test(name));
    expect(about, "the predicted-conflict detail travels by the channel, not by a command").toEqual([]);
  });
});

describe("D5-CMD (DS-US-DSK-005 D2)", () => {
  it("no command of the command map is about the graph", () => {
    const about = [...COMMANDS].filter((name) => /graph|lane/.test(name));
    expect(about, "the graph travels by the channel (`graph` messages), not by a command").toEqual([]);
  });
});

describe("D7-WIRE guard_blocks (DS-US-DSK-007 T003)", () => {
  it("D7-WIRE: guard_blocks is in the closed list", () => {
    expect([...COMMANDS], "guard_blocks is declared").toContain("guard_blocks");
  });

  it('D7-WIRE: call("guard_blocks", { repoId }) invokes guard_blocks with { params: { repoId } }', async () => {
    expect(COMMANDS, "guard_blocks must be a declared command").toContain("guard_blocks");
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return {};
    });
    const result = await (call as (c: string, p: unknown) => Promise<unknown>)("guard_blocks", { repoId: "tienda" });
    expect(seen).toEqual([{ cmd: "guard_blocks", args: { params: { repoId: "tienda" } } }]);
    expect(result).toEqual({});
  });
});

describe("US-DSK-001 repo commands", () => {
  it("COMMANDS is the closed list of nine", () => {
    expect([...COMMANDS]).toEqual(["app_info", "engine_watch", "engine_retry", "fleet_open", "guard_blocks", "repo_pick", "repo_add", "engine_autostart_offer", "engine_autostart"]);
  });

  it('call("repo_pick", {}) sends no path and no candidate', async () => {
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return {};
    });
    await call("repo_pick", {});
    expect(seen).toEqual([{ cmd: "repo_pick", args: { params: {} } }]);
  });

  it('call("repo_pick", { candidateId }) and call("repo_add", { targetId }) carry only opaque ids', async () => {
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return {};
    });
    await call("repo_pick", { candidateId: "c7" });
    await call("repo_add", { targetId: "t3" });
    expect(seen).toEqual([
      { cmd: "repo_pick", args: { params: { candidateId: "c7" } } },
      { cmd: "repo_add", args: { params: { targetId: "t3" } } },
    ]);
  });
});

describe("DSK002-CMDS autostart commands (TS-DSK-002 T007)", () => {
  it('DSK002-CMDS: call("engine_autostart_offer", {}) invokes it with { params: {} }', async () => {
    expect(COMMANDS, "engine_autostart_offer must be a declared command").toContain("engine_autostart_offer");
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return { offer: "offered", reason: null };
    });
    const result = await (call as (c: string, p: unknown) => Promise<unknown>)("engine_autostart_offer", {});
    expect(seen).toEqual([{ cmd: "engine_autostart_offer", args: { params: {} } }]);
    expect(result).toEqual({ offer: "offered", reason: null });
  });

  it('DSK002-CMDS: call("engine_autostart", { enable }) invokes it with { params: { enable } }', async () => {
    expect(COMMANDS, "engine_autostart must be a declared command").toContain("engine_autostart");
    const seen: { cmd: string; args: unknown }[] = [];
    mockIPC((cmd, args) => {
      seen.push({ cmd, args });
      return { registered: true };
    });
    const result = await (call as (c: string, p: unknown) => Promise<unknown>)("engine_autostart", { enable: true });
    expect(seen).toEqual([{ cmd: "engine_autostart", args: { params: { enable: true } } }]);
    expect(result).toEqual({ registered: true });
  });
});
