# Publishing gpui-fast

The release workflow publishes twelve crates to crates.io: `gpui-fast-scheduler`, `gpui-fast`,
`gpui-fast-macros`, `gpui-fast-apple`, `gpui-fast-wgpu`, `gpui-fast-d3d11`,
`gpui-fast-macos`, `gpui-fast-linux`, `gpui-fast-windows`, `gpui-fast-web`,
`gpui-fast-ios` and `gpui-fast-platform`.
The macro crate preserves upstream's generated `gpui::` paths, including when
an application also depends on GPUI Kit. Unmodified support crates use the
official GPUI crates (`gpui_util`, `gpui_sum_tree`, `gpui_refineable`, ...)
at the `upstream_version` pinned in `release.toml`. `gpui_ios` has no
official crate, so it ships as `gpui-fast-ios`.

## Versions and triggers

The first release is `v0.1.0`. Every release version comes from its Git tag;
neither upstream Cargo manifests nor `release.toml` store the release version.
Tags must point to commits already merged into `main`.

1. Configure the native-shell/publisher Actions secret `CARGO_REGISTRY_TOKEN` with a
   crates.io token permitted to publish all ten package names. The first
   publication also needs permission to create those packages.
2. Merge the release workflow and subsequent release changes through a PR.
3. Create and push a tag on the desired commit:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

Pushing `v*` runs validation on Linux, macOS and Windows, checks the Web
backend on nightly (matching upstream's Web example), and then publishes in
dependency order, waiting until each version is available in the registry
index. The publication passes `--no-verify`: the validation jobs of the same
run already built every prepared package with `cargo publish --workspace
--dry-run`, so Cargo does not build them a second time before uploading.
Without `--no-verify` (the default, for publishing from a machine that did not
rehearse first), Cargo builds each unpacked package before uploading it.

Tagged releases run on GitHub-hosted runners in native-shell/publisher. The source
workflow dispatches the release using `NATIVE_SHELL_DISPATCH_TOKEN`. Linux and Windows
validation gate publication, and macOS validates alongside them. To retry, run
`gh workflow run gpui-fast.yml -R native-shell/publisher -f tag=vX.Y.Z -f dry_run=false`.

Changes to release configuration also run the validation jobs on pull requests,
using version `0.999.0` for rehearsal, above any published release so that
sibling requirements resolve to the packages being rehearsed rather than to
releases on crates.io; the publish job is disabled for PRs.
Validation includes `cargo publish --workspace --dry-run`, which packages and
builds all ten archives against Cargo's temporary registry without uploading
anything. Packaging the entire workspace supports unpublished sibling packages.
The `release-crates` Actions artifact contains the ten rehearsed `.crate`
archives for inspection.

After the workflow is merged into `main`, it can also be run manually against
an existing tag. `dry_run` defaults to true and runs the same rehearsal. Pushing
a release tag starts a real release automatically, so use PR validation or
local rehearsal to test before creating that tag.

## Release-only changes

`bun script/prepare-release.ts --tag v0.1.0` generates `target/release-workspace`.
Only these generated copies receive package names, compatible sibling versions,
registry dependency substitutions, repository URLs, descriptions,
READMEs and license files. Original manifests and Rust source stay unchanged.
Published metadata retains upstream authors and adds Longbridge;
the bundled license retains Zed's copyright and credits Longbridge's contributions.
Generated copies of changed source files carry modification notices, and any
root or crate NOTICE files are included in the corresponding package.
Release manifests do not inherit workspace Git patches. The Apple package
bundles the GPUI source inputs used by cbindgen so its shader build does not
depend on a sibling checkout directory.
Upstream pins wgpu to a Git revision for its unreleased Vulkan surface-drop
fix (gfx-rs/wgpu#10230). Release manifests use the registry version in
`release.toml` (`wgpu_version`) instead, and the generated `gpui_wgpu` sources
are adapted to it; preparation fails if upstream's wgpu usage changes in a way
the adaptation does not cover. Published crates lack that fix until a wgpu
release ships it.
Upstream also pins `zed-xim` to a Git revision. The registry has a
`zed-xim 0.4.0-zed` with the same version but older code, whose `xim-ctext`
duplicates IME text such as Japanese preedit. Release manifests use
`xim_version` from `release.toml`, the `zed-xim` release that official GPUI
publishes with.
The core's Windows screen-capture feature constrains `windows-capture` to
the registry version in `release.toml`; version 1.5 changed the constructor
used by `zed-scap` and cannot compile that backend.

Sibling dependencies use Cargo caret requirements such as `^0.1.6`. This allows
`cargo update -p gpui-fast` to update the core and its required dependencies
while compatible platform packages remain locked. For `0.1.x`, the requirement
allows newer patch releases but excludes `0.2.0`; breaking changes must use a
new compatibility series. Official GPUI support crates remain exactly pinned.
Versions already published with exact sibling requirements cannot be changed.
Consumers must first update the full `gpui-fast-*` set to a release using caret
requirements before subsequent core-only updates can work.

`gpui-fast` and the crates built on it declare `rust_version` from
`release.toml` as their `rust-version`. Raise it when they start to need a newer
Rust, for example after an upstream sync.

Applications should alias the released libraries to their original names:

```toml
[dependencies]
gpui = { package = "gpui-fast", version = "0.1.0" }
gpui_platform = { package = "gpui-fast-platform", version = "0.1.0", features = ["wayland", "x11"] }
```

Published crates cannot themselves change which GPUI version an existing
GPUI Kit dependency uses. GPUI Kit also needs to select the same fast core
before their GPUI types can be mixed.

## Local validation

Run from the repository root:

```sh
bun test script/release.test.ts
bun script/prepare-release.ts --tag v0.1.0
bun script/publish-release.ts
cargo check --manifest-path target/release-workspace/Cargo.toml --workspace --lib --all-features
bun script/publish-release.ts --dry-run
```

Preparation replaces the previous generated directory, including its build
outputs. Inspect `release.toml` when syncing upstream: new path dependencies
need either a compatible published snapshot or a new entry in the release
set; Git dependencies need compatible registry releases.

If publication stops midway, rerun the workflow with the same tag and
`dry_run` disabled. Already published packages are skipped only when their
archive checksum matches; yanked versions and differing contents fail and
require a new version tag. Registry or authentication errors stop the run.

CI pins Bun 1.4.2. The release scripts use Bun's built-in TOML parser and
serializer and require no npm packages.
