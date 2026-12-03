#!/usr/bin/env node
// Suite of the desktop story for `/implement`: one runner that leaves the JUnit report.
// A clean tree has no `apps/desktop/dist` (gitignored) and `tauri::generate_context!` needs it to
// compile, so a placeholder `index.html` is created when it is missing (never replaces a real build).
// Usage: node tools/test/desktop-suite.mjs [nextest args]   (default: -p gitraptor-desktop -p gitraptor-api)

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const dist = join(root, "apps", "desktop", "dist");
if (!existsSync(join(dist, "index.html"))) {
  mkdirSync(dist, { recursive: true });
  writeFileSync(join(dist, "index.html"), "<!doctype html><title>placeholder</title>\n");
}
const args = process.argv.slice(2);
const forwarded = args.length > 0 ? args : ["-p", "gitraptor-desktop", "-p", "gitraptor-api"];
const run = spawnSync(process.execPath, [join(root, "tools", "test", "nextest-junit.mjs"), ...forwarded], {
  cwd: root,
  stdio: "inherit",
});
process.exit(run.status ?? 1);
