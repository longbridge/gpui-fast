import { expect, test } from "bun:test";
import { writeReadme } from "./prepare-release";
import { lstatSync, mkdtempSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { adaptToReleasedWgpu, dependency } from "./prepare-release";
import { validate } from "./publish-release";
import { fastName, readConfig, readToml } from "./release-common";

const config = readConfig();

test("publication validates caret sibling requirements and rejects exact pins", () => {
  const root = mkdtempSync(resolve(tmpdir(), "gpui-fast-validate-"));
  const release = { ...config, crates: ["gpui_macros", "gpui_platform"] };
  const manifests: Record<string, any> = {};
  try {
    for (const crate of release.crates) {
      const dir = resolve(root, crate);
      mkdirSync(resolve(dir, "src"), { recursive: true });
      writeFileSync(resolve(dir, "src/lib.rs"), "");
      writeFileSync(resolve(dir, "README.md"), "Release fixture");
      writeFileSync(resolve(dir, "LICENSE"), "Apache-2.0");
      manifests[crate] = {
        package: { name: fastName(crate), license: "Apache-2.0", description: "Release fixture",
          version: "0.1.6", edition: "2021", publish: ["crates-io"],
          repository: config.repository },
      };
    }
    manifests.gpui_platform.dependencies = {
      gpui_macros: dependency("gpui_macros", { path: "unused" }, {}, config, "0.1.6"),
    };
    for (const crate of release.crates) {
      writeFileSync(resolve(root, crate, "Cargo.toml"), Bun.TOML.stringify(manifests[crate]));
    }
    expect(validate(release, root)).toBe("0.1.6");
    manifests.gpui_platform.dependencies.gpui_macros.version = "=0.1.6";
    writeFileSync(resolve(root, "gpui_platform/Cargo.toml"), Bun.TOML.stringify(manifests.gpui_platform));
    expect(() => validate(release, root)).toThrow("gpui_platform: inconsistent sibling version");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("release dependencies retain inherited features and pin official GPUI crates", () => {
  const workspace = { dependencies: {
    gpui: { path: "crates/gpui", features: ["test-support"] },
    util: { path: "crates/util" },
  } };
  const input = { workspace: true, optional: true, features: ["test-support", "screen-capture"] };
  expect(dependency("gpui", input, workspace, config, "0.1.5")).toEqual({
    package: "gpui-fast", version: "^0.1.5", path: "../gpui", optional: true,
    features: ["test-support", "screen-capture"],
  });
  expect(input.workspace).toBe(true);
  const requirement = dependency("gpui", { path: "unused" }, {}, config, "0.1.5").version;
  expect(Bun.semver.satisfies("0.1.6", requirement)).toBe(true);
  expect(Bun.semver.satisfies("0.2.0", requirement)).toBe(false);
  expect(Bun.semver.satisfies("0.1.4", requirement)).toBe(false);
  expect(dependency("util", { workspace: true }, workspace, config, "0.1.5")).toEqual({
    package: "gpui_util", version: "=" + config.upstream_version,
  });
  expect(dependency("sum_tree", { path: "unused" }, {}, config, "0.1.5")).toEqual({
    package: "gpui_sum_tree", version: "=" + config.upstream_version,
  });
});

test("release dependencies relax upstream's exact registry pins", () => {
  const workspace = { dependencies: { taffy: { version: "=0.15.0", "default-features": false }, cocoa: "=0.26.0" } };
  expect(dependency("taffy", { workspace: true }, workspace, config, "0.1.5")).toEqual({
    version: "0.15.0", "default-features": false,
  });
  expect(dependency("cocoa", { workspace: true }, workspace, config, "0.1.5")).toEqual({ version: "0.26.0" });
  expect(dependency("unicode-properties", "=0.1.3", {}, config, "0.1.5")).toBe("0.1.3");
  expect(dependency("subsecond", { version: "=0.7.10", optional: true }, {}, config, "0.1.5")).toEqual({
    version: "0.7.10", optional: true,
  });
});

test("release dependencies replace wgpu's Git revision with its registry release", () => {
  const workspace = { dependencies: { wgpu: {
    git: "https://github.com/gfx-rs/wgpu", rev: "3b3506ea31154edc04de64debda0e780cba2639c",
    "default-features": false,
  } } };
  expect(dependency("wgpu", { workspace: true, features: ["wgsl"] }, workspace, config, "0.1.5")).toEqual({
    version: config.wgpu_version, "default-features": false, features: ["wgsl"],
  });
});

test("release dependencies require wgpu as a caret requirement, like official GPUI", () => {
  // An exact pin conflicts with official GPUI's `^30.0.1` once a lockfile holds a newer patch.
  expect(config.wgpu_version).not.toStartWith("=");
  const workspace = { dependencies: { wgpu: { git: "https://github.com/gfx-rs/wgpu", rev: "cddb2f5" } } };
  expect(dependency("wgpu", { workspace: true }, workspace, { ...config, wgpu_version: "=30.0.1" }, "0.1.5"))
    .toEqual({ version: "30.0.1" });
});

test("release dependencies replace zed-xim's Git revision with official GPUI's registry release", () => {
  // The registry's zed-xim 0.4.0-zed is not the pinned revision: it duplicates IME text.
  const xim = {
    git: "https://github.com/zed-industries/xim-rs.git", rev: "16f35a2c881b815a2b6cdfd6687988e84f8447d8",
    features: ["x11rb-xcb", "x11rb-client"], package: "zed-xim", version: "0.4.0-zed", optional: true,
  };
  expect(dependency("xim", xim, {}, config, "0.1.5")).toEqual({
    features: ["x11rb-xcb", "x11rb-client"], package: "zed-xim", version: config.xim_version, optional: true,
  });
  expect(config.xim_version).not.toStartWith("=");
});

test("gpui_wgpu is adapted to the registry wgpu, and unknown queue setup is refused", () => {
  const descriptor = "wgpu::DeviceDescriptor {\n    label: None,\n    default_queue: wgpu::QueueDescriptor::default(),\n}\n";
  expect(adaptToReleasedWgpu(descriptor)).toBe("wgpu::DeviceDescriptor {\n    label: None,\n}\n");
  expect(adaptToReleasedWgpu("!format.has_srgb_suffix()")).toBe("!format.is_srgb()");
  expect(() => adaptToReleasedWgpu(descriptor.replace("::default()", " { label: None }")))
    .toThrow("queue configuration changed");
});

test("Cargo can update only gpui-fast while its platform remains locked", () => {
  const root = mkdtempSync(resolve(tmpdir(), "gpui-fast-update-"));
  const patches: Record<string, unknown> = {};
  // Model published manifests: Cargo strips sibling paths from registry packages.
  const publishedDependency = (key: string, version: string) => {
    const value = dependency(key, { path: "unused" }, {}, config, version);
    delete value.path;
    return value;
  };
  const writePackage = (name: string, version: string, dependencies = {}, source = "") => {
    const dir = resolve(root, name + "-" + version);
    mkdirSync(resolve(dir, "src"), { recursive: true });
    writeFileSync(resolve(dir, "Cargo.toml"), Bun.TOML.stringify({
      package: { name, version, edition: "2021" }, dependencies,
    }));
    writeFileSync(resolve(dir, "src/lib.rs"), source);
    patches[name + "-" + version.replaceAll(".", "-")] = { package: name, path: dir };
  };
  const writeConsumer = () => {
    writeFileSync(resolve(root, "Cargo.toml"), Bun.TOML.stringify({
      package: { name: "consumer", version: "0.0.0", edition: "2021" },
      dependencies: { gpui: { package: "gpui-fast", version: "0.1.5" },
        platform: { package: "gpui-fast-platform", version: "0.1.5" } },
      patch: { "crates-io": patches },
    }));
  };
  const cargo = (...args: string[]) => {
    const result = Bun.spawnSync(["cargo", ...args, "--offline"], {
      cwd: root, stdout: "pipe", stderr: "pipe",
    });
    expect(result.exitCode, result.stdout.toString() + result.stderr.toString()).toBe(0);
  };
  const versions = (name: string) => readToml(resolve(root, "Cargo.lock")).package
    .filter((pkg: any) => pkg.name === name).map((pkg: any) => pkg.version);
  try {
    mkdirSync(resolve(root, "src"));
    writeFileSync(resolve(root, "src/lib.rs"), "pub fn value() -> gpui::Value { platform::value() }");
    writePackage("gpui-fast-macros", "0.1.5");
    writePackage("gpui-fast", "0.1.5", { macros: publishedDependency("gpui_macros", "0.1.5") }, "pub struct Value;");
    writePackage("gpui-fast-platform", "0.1.5", { gpui: publishedDependency("gpui", "0.1.5") },
      "pub fn value() -> gpui::Value { gpui::Value }");
    writeConsumer();
    cargo("generate-lockfile");
    expect(versions("gpui-fast")).toEqual(["0.1.5"]);

    writePackage("gpui-fast-macros", "0.1.6");
    writePackage("gpui-fast", "0.1.6", { macros: publishedDependency("gpui_macros", "0.1.6") }, "pub struct Value;");
    writeConsumer();
    cargo("update", "-p", "gpui-fast");
    expect(versions("gpui-fast")).toEqual(["0.1.6"]);
    expect(versions("gpui-fast-macros")).toEqual(["0.1.6"]);
    expect(versions("gpui-fast-platform")).toEqual(["0.1.5"]);
    cargo("check", "--locked");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

// The self-hosted Windows runner may not create symbolic links.
test.skipIf(process.platform === "win32")("each prepared crate gets its own README and the linked one stays unchanged", () => {
  const root = mkdtempSync(resolve(tmpdir(), "gpui-fast-readme-"));
  const shared = resolve(root, "README.md");
  try {
    writeFileSync(shared, "# GPUI Fast\n");
    for (const crate of ["gpui", "gpui_platform"]) {
      mkdirSync(resolve(root, crate));
      symlinkSync(shared, resolve(root, crate, "README.md"));
      writeReadme(resolve(root, crate), fastName(crate), "0.1.6", config.repository);
    }
    for (const crate of ["gpui", "gpui_platform"]) {
      const readme = resolve(root, crate, "README.md");
      expect(lstatSync(readme).isSymbolicLink()).toBe(false);
      expect(readFileSync(readme, "utf8")).toStartWith(`# ${fastName(crate)}\n`);
    }
    expect(readFileSync(shared, "utf8")).toBe("# GPUI Fast\n");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
