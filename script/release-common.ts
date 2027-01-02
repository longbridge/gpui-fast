import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const DEST = resolve(ROOT, "target/release-workspace");

export interface ReleaseConfig {
  upstream_version: string;
  repository: string;
  rust_version: string;
  windows_capture_version: string;
  wgpu_version: string;
  xim_version: string;
  crates: string[];
}

// Cargo manifests contain arbitrary metadata and platform-specific tables.
export type Manifest = Record<string, any>;

export function readToml(path: string): Manifest {
  return Bun.TOML.parse(readFileSync(path, "utf8"));
}

export function readConfig(): ReleaseConfig {
  return readToml(resolve(ROOT, "release.toml")) as ReleaseConfig;
}

export function run(args: string[], capture = false): string {
  const result = Bun.spawnSync(args, {
    cwd: ROOT,
    stdin: "inherit",
    stdout: capture ? "pipe" : "inherit",
    stderr: "inherit",
  });
  if (result.error) throw result.error;
  if (result.exitCode !== 0) {
    throw new Error(`${args[0]} ${args[1]} exited with status ${result.exitCode}`);
  }
  return capture ? result.stdout.toString("utf8") : "";
}

export function fastName(name: string): string {
  if (name === "gpui") return "gpui-fast";
  // Upstream renamed its platform and renderer crates (gpui_macos to
  // gpui_platform_macos, gpui_wgpu to gpui_renderer_wgpu, ...); keep the names
  // gpui-fast already publishes them under, so dependents need no change.
  name = name.replace(/^gpui_(platform|renderer)_(?=.)/, "gpui_");
  // Non-gpui crates we patch (scheduler) get the prefix too, never their bare name.
  return (name.startsWith("gpui_") ? name.replace(/^gpui_/, "gpui-fast-") : "gpui-fast-" + name).replaceAll("_", "-");
}
