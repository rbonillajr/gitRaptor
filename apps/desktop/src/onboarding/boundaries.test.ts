// US-DSK-001 T005 (§ 9.4, gate de seguridad): the webview never sends a path, never runs the command, never reads the
// clipboard and has no drag and drop or dialog plugin in the add-repo flow.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SRC = fileURLToPath(new URL("..", import.meta.url));

function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}
const sources = walk(SRC)
  .filter((p) => /\.(ts|tsx)$/.test(p) && !/\.test\.(ts|tsx)$/.test(p))
  .map((p) => [relative(SRC, p), readFileSync(p, "utf8")] as const);
const onboarding = sources.filter(([p]) => p.startsWith("onboarding"));

describe("US-DSK-001 boundaries", () => {
  it("the scan sees the onboarding sources (positive control)", () => {
    expect(onboarding.map(([p]) => p).sort()).toEqual(["onboarding/AddRepoFlow.tsx", "onboarding/add-repo-model.ts", "onboarding/useAddRepo.ts"].sort());
  });

  it("no invoke of repo_pick or repo_add carries a path", () => {
    const calls = sources.flatMap(([p, text]) => [...text.matchAll(/call\(\s*"(repo_pick|repo_add)"\s*,\s*([^)]*)\)/g)].map((m) => [p, m[1], m[2]] as const));
    expect(calls.length, "the flow calls both commands").toBeGreaterThanOrEqual(2);
    for (const [file, command, params] of calls) {
      expect(params, `${file}: ${command} params must be {}, { candidateId } or { targetId }`).toMatch(/^(\{\}|\{ candidateId \}|\{ targetId \}|candidateId === undefined \? \{\} : \{ candidateId \})$/);
    }
    for (const [file, text] of onboarding) expect(text, `${file} never names a path param`).not.toMatch(/params:\s*\{[^}]*path|\{\s*path\b/);
  });

  it("the app never reads the clipboard and only CopyCommand writes it", () => {
    expect(sources.filter(([, t]) => /clipboard\.read|readText/.test(t)).map(([p]) => p)).toEqual([]);
    expect(sources.filter(([, t]) => /\bwriteText\b/.test(t)).map(([p]) => p)).toEqual([join("ui", "CopyCommand.tsx")]);
    expect(onboarding.find(([p]) => p.endsWith("AddRepoFlow.tsx"))?.[1], "the command is shown through CopyCommand").toContain("CopyCommand");
  });

  it("the flow neither runs the command nor opens a terminal, drags, or uses a dialog plugin", () => {
    for (const [file, text] of onboarding) {
      expect(text, `${file} runs nothing`).not.toMatch(/shell|Command\.create|child_process|\bspawn\b|\bexec\b|open\(/);
      expect(text, `${file} has no drag and drop`).not.toMatch(/onDrop|onDragOver|ondrop|dragenter|dataTransfer/i);
      expect(text, `${file} uses no dialog plugin`).not.toMatch(/plugin-dialog|dialog:|@tauri-apps\/api\/(dialog|core)/);
    }
  });

  it("the flow renders names and paths as React text, never as HTML", () => {
    for (const [file, text] of onboarding) expect(text, `${file} never sets inner HTML`).not.toMatch(/dangerouslySetInnerHTML|innerHTML/);
  });
});
