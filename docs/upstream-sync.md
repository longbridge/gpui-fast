# Keeping upstream files upstream

gpui-fast is a fork of GPUI, whose upstream is GPUI's own repository,
[zed-industries/gpui](https://github.com/zed-industries/gpui). GPUI keeps
changing, and we want to take its changes with a merge that mostly resolves
itself. That only works
if our changes to upstream's files stay small: a file we rewrote conflicts on
every sync, a file with a one-line hook almost never does.

So gpui-fast's code lives in files upstream doesn't have, and upstream's files
only hold the hooks that call into it.

Code comes from zed-industries/gpui commits (`upstream_commit` and
`import_commit` in [`UPSTREAM`](../UPSTREAM)). What published gpui-fast crates depend on, and
stay compatible with, is the official GPUI release on crates.io
(`official_release` in `UPSTREAM`, `upstream_version` in `release.toml`,
currently 0.3.0): unmodified shared crates such as `gpui_util` and
`gpui_sum_tree` are taken from it. When a sync moves past a new official
release, raise both together.

## The rules

1. **gpui-fast's logic lives in `crates/<crate>/src/fast/`.** One file per
   topic: `crates/gpui/src/fast/retained.rs`, `fast/dependencies.rs`,
   `fast/layout.rs`, and so on. A new topic gets a new `fast/<topic>.rs`, or
   `fast/<topic>/` when it needs more than one file. Other upstream crates get
   their own `src/fast/` when they need one. Tests of what we add go in
   `crates/gpui/src/fast/tests/<topic>.rs` or at the bottom of the topic's file.
2. **Upstream files only hold small hooks, and every hook names `fast`:**
   - one field holding the topic's state, typed as a struct defined in `fast/`
     (`pub(crate) fast_layout: crate::fast::layout_key::WindowLayout`) and
     initialized by its path (`crate::fast::layout_key::WindowLayout::default()`);
   - a one-line call into `crate::fast::...`, or a method whose body only
     forwards to one. The call names the path even where a method would read
     shorter: `crate::fast::dependencies::note_notify(&mut self.entities, id)`,
     not `self.entities.note_notify(id)`, and
     `crate::fast::dependencies::StateVersion::bump(&state.version)`, not
     `state.version.bump()`. Whoever merges upstream can then tell every line
     of ours from upstream's at a glance;
   - a visibility bump (`fn` to `pub(crate) fn`) so a `fast/` module can reach
     upstream's items. Methods of upstream types can be defined in an
     `impl Window { ... }` block inside a `fast/` file for `fast/` code to
     call, but an upstream file calls a free function in `fast/` instead, so
     the call site shows where the code lives;
   - where no path fits — a field, parameter or local of a plain type that a
     hook threads through upstream code — an identifier named `fast_...`
     (`fast_layout_key: u64`);
   - `mod` lines;
   - a `#[path = "fast/<file>.rs"] mod <name>;` redirect when we replaced a
     whole upstream file with our own rewrite. The upstream file then stays
     exactly as upstream has it, unused.
3. **No new types, algorithms, bookkeeping or tests in upstream files.** No
   reformatting, reordering or renaming of upstream code either: code we don't
   need to change stays byte-for-byte upstream's.
4. **Name fast code by its full path.** Outside `fast/`, write
   `crate::fast::<topic>::Name` where it is used, never a
   `use crate::fast::…` line, so every hook shows where its code lives. The
   one exception is `gpui.rs` exporting a `test-support` item one at a time
   (rule 5). Inside `fast/`, listing names in a `use` line is fine. Glob
   imports or re-exports of `fast` (`pub use fast::*`,
   `use crate::fast::layout::*`) are never allowed.
5. **No new public API.** gpui-fast changes how GPUI draws, not what it offers:
   its public API is upstream's. What tests and `gpui_perf` need to measure or
   switch retained mode is compiled only under `test-support`, and exported
   from `gpui.rs` one item at a time:
   `#[cfg(any(test, feature = "test-support"))] pub use fast::stats::LayoutStats;`.

   The one deliberate exception is `fast::dynamic_textures` (longbridge/gpui-fast#86):
   content that changes every frame — video, remote desktop — needs an app-visible
   mutable texture, and upstream offers nothing of the kind; without one, each
   frame reallocates atlas tiles and invalidates the glyphs sharing them. The
   surface stays at the minimum that makes the feature usable: the opaque
   `DynamicTexture` handle and `DynamicTextureId`, the `DynamicTexturePlatform`
   trait and its installer (the seam the platform crates implement), five
   `Window` methods, and `DynamicTexture::new_gpu`, `id` and `remove` for
   renderer crates. The wgpu crate adds an
   owning GPU texture type and its context constructor under the same
   `fast::dynamic_textures` exception. Everything else is `pub(crate)`, and the
   module adds no rendering behavior an app could observe without calling the
   new methods.
   A second exception is `WebPlatform::wgpu_context()` (in
   `gpui_web::fast::wgpu_context`, longbridge/gpui-fast#102): a browser page has
   no window composition, so a wgpu-rendered element there can only reach the
   screen by drawing during `paint` into a `WgpuDynamicTexture` allocated from
   the context that draws the window. `WebPlatform` kept that context private,
   which left the feature unreachable to an application that does not replace
   the platform.
   The addition is one accessor returning a clone of the `Rc` it already
   holds, and nothing else about the web platform becomes public.
   A third exception is `gpui_wgpu::wgpu_context()` (in
   `gpui_wgpu::fast::wgpu_context`): the same reach for the platforms that draw
   their windows with wgpu (Linux: Wayland and X11), whose context lives in a
   slot the platform keeps private. An application that renders on GPUI's
   device, such as a map engine, draws during `paint` into a
   `WgpuDynamicTexture`, so its content and GPUI's overlays show in one frame;
   on a native surface (window composition) it would reach the compositor
   apart from GPUI's frame.
   The addition is one public function returning a clone of the context in
   the slot, read from a thread-local the one hook in `WgpuRenderer::new`
   (`note_gpu_context`) fills; the slot itself stays private.
   A fourth exception is `Window::surface_clip` (in `fast::layers::paint`):
   while a scroll layer's content is painted, the content mask also covers
   the overscan around the viewport, which only gpui-fast paints. An element
   placing a native or external GPU surface, such as gpui-webview's, clips it
   to what shows instead, or the surface shows outside its scroll container
   for that frame (longbridge/gpui-kit#4057). The addition is one method: the
   content mask within the viewport of the layer being painted, as hitboxes
   are clipped (`fast::layers::input::hitbox_mask`), and the content mask
   outside one. Only elements that call it are clipped.
   A fifth exception is `ShapedLine::paint_transformed` (in
   `fast::glyph_transform`): text set on a line and turned, such as a chart's
   date labels standing on end under its axis. Upstream paints every glyph
   untransformed, and an element cannot reach the sprites it paints, so
   turned text cannot be drawn at all; the renderers already apply a sprite's
   transformation, clipping included, as they do for an SVG's. The method has
   the shape proposed upstream in zed-industries/zed#59413, which was closed
   unmerged; drop ours if upstream ever adds it. It paints the line inside the
   crate-private `Window::with_glyph_transformation`, so its glyphs are
   rendered without subpixel antialiasing and are not culled by their place on
   the line. Unlike zed#59413, emoji are painted untransformed: that needs a
   transformation on every polychrome sprite (images too) and changes to the
   polychrome shaders, which differ from upstream's here.
6. **New files only inside `fast/`, or in our own crates** such as
   `crates/gpui_perf` (benchmarks, examples and the frame-measuring app).
   Documentation goes in `docs/`.

Which directories are upstream's is recorded in [`UPSTREAM`](../UPSTREAM) at
the repository root: every directory in `crates/` except `gpui_perf`, and
`tooling/perf`. Those under `tracked` follow zed-industries/gpui. Those under
`frozen` (`util`, `collections`, `zlog`, `tooling/perf` and the like) are Zed
crates that GPUI's repository dropped when it was split out of Zed's
([zed-industries/zed](https://github.com/zed-industries/zed), where our copy
was first imported from, at `344bcda06a`): they are held to the same hook
rules but no longer synced, and each goes once nothing of ours needs it.

## Checking

```sh
script/check-upstream                          # compare with upstream as imported into our history
script/check-upstream --upstream ~/github/gpui  # compare with a zed-industries/gpui checkout at the recorded commit
script/check-upstream --report          # print the table without failing
script/check-upstream --all             # also list the changed files that pass
```

The script compares every file in the upstream directories with upstream's
version of it: by default `git show <import_commit>:<path>` from our own history,
or with `--upstream` the same path in a zed-industries/gpui checkout at
`upstream_commit` (`frozen` directories always come from `import_commit`). It checks the
working tree, so run it before committing. It fails when:

- a file outside `src/fast/` is added to, or removed from, an upstream
  directory (`LICENSE*` files excepted);
- a hunk of a changed upstream file adds more than 8 lines (`--max-hunk`);
- a changed upstream file adds more than 40 lines (`--max-added`) or removes
  more than 20 (`--max-removed`);
- a hunk of a changed upstream `.rs` file adds lines none of which names
  `fast`: a path such as `crate::fast::...`, `mod fast;` or
  `#[path = "fast/..."]`, or an identifier starting with `fast_`. One mention
  covers the hunk, since rustfmt may spread one call over several lines. Hunks
  that only remove lines, or only change `use` declarations or blank lines,
  are exempt;
- a line added to an upstream `.rs` file calls a method on a value named
  `fast_...` (`self.fast_layout.end_frame()`): the name marks the hunk but
  hides which module the method is in, so the hook calls it by its path,
  `crate::fast::layout_key::WindowLayout::end_frame(&mut self.fast_layout)`;
- a binary file differs;
- any file glob-imports from `fast` (`use ...fast::*`,
  `use ...fast::<topic>::*`), or a file inside `fast/` has a glob import of
  any kind, `use super::*` in a test module included;
- a file outside `fast/` has a `use` of `fast` at all (`use crate::fast::…`,
  `pub(crate) use …`): only a public `pub use fast::…` export passes.

Apart from the glob rules, files under any `src/fast/` directory are never
checked. A line that differs from upstream's only by a visibility bump
(`pub(crate)`, `pub(super)`) is a hook by definition: it is counted in the
table's `pub(crate)` column and not against any budget.

A justified exception goes in `script/upstream-allowlist`: one line per path or
glob, optionally raising the budgets (`hunk=N`, `added=N`, `removed=N`) or
allowing any change (`any`), always with a reason. The usual reasons are a hub
file with many one-line hooks, and an upstream body replaced by a `fast/`
implementation it now forwards to:

```text
crates/gpui/src/view.rs removed=210 # ViewElement's cache-by-bounds is replaced by fast::retained's retained views
```

Removed lines deserve the most care: upstream's changes to code we deleted
conflict on every sync, and have to be ported into `fast/` by hand.

### Where our API differs from upstream's

The check cannot see a change to what upstream's public types offer, so the
few places where gpui-fast's differs from upstream's are listed here. Each is
forced by what `fast/` keeps; anything not listed here is upstream's API
unchanged, and a new entry needs as good a reason.

- `gpui` exports `app_is_borrowed` (`#[doc(hidden)]`), for `gpui_windows`:
  synchronous OS calls that pump the message queue while the app is
  borrowed (WebView2 creation, `Command::spawn`) can dispatch `WM_GPUI_*`
  messages re-entrantly, and handling them panics on a second
  `AppCell::borrow_mut`. `gpui_windows` instead queues the ones whose
  handlers call into the app and handles them, oldest first, once the
  borrow is released: from its own message loop, before the next
  `WM_GPUI_*` message, and from a timer on the platform window, which
  also fires inside OS modal loops. `app_is_borrowed` lives in `fast::app_borrow`, which also records the running app's
  `AppCell` per thread from `Application::run`/`run_embedded`.

- `ViewElement`'s `Element::RequestLayoutState` and `PrepaintState` are
  `fast::retained::ViewLayoutState` and `ViewPrepaintState`, opaque types, in
  place of `Option<AnyElement>`. `ViewElement` is `#[doc(hidden)]`, and the
  states are only ever handed back to it by GPUI.
- `Scene` has a public `layers` field (`fast::layers::scene::SceneLayers`),
  and `gpui` exports `LayerKey`, `TileCoord`, `SceneLayers`, `LayerFrame`,
  `LayerContent` (a layer's content, in parts: one per row of a virtual
  list), `LAYER_TILE_TEXTURE_BASE`, `layer_tile_texture_id`, `layer_tile_id` and
  `decode_layer_tile`, because renderers live in other crates and read scroll
  layers from the scene. Polychrome sprites whose texture index is at or
  above `LAYER_TILE_TEXTURE_BASE` are renderer layer references, not atlas
  textures. Reserved ids from `0xF100_0000` identify rounded overflow groups
  with `tile_size = 0`; their drawable scene carries padding-edge geometry
  in a non-composited frame keyed by `u32::MAX`. The private wire format lives
  in `fast::rounded_clip_scene`; Metal, WGPU and Direct3D evaluate the clip
  stack directly without intermediate render targets.
- `crates/gpui/Cargo.toml` names this repository and sets `publish = false`.
- Window composition, the API of
  [zed#62379](https://github.com/zed-industries/zed/pull/62379), which
  upstream closed without merging: native views drawn between a window's GPUI
  content and its overlays. `gpui` exports `WindowComposition`,
  `WindowCompositionSurface`, `CompositionSurfaceId`,
  `CompositionSurfaceKind`, `PlatformSurfaceAttachment`,
  `PlatformCompositionSurface`, `PlatformCompositionSurfaceContent`,
  `ComposedScene` and `ComposedSceneLayer`; `PlatformWindow` gains
  `draw_composed`, `enable_window_composition`, `create_native_surface` and
  `set_composition_order`, with defaults that keep a backend without
  composition working; `Scene` gains `is_empty` and `replay_balanced`, and
  `ComposedScene::layer_scene`, ours, cuts one layer's scene out for a
  renderer; `Window` gains `enable_window_composition` and
  `with_composition_surface`; `gpui_apple` exports `new_overlay_renderer`
for `gpui_macos`, `WgpuRenderer` gains `new_sharing_atlas` and
`replace_surface_sharing_context` for `gpui_linux`, and `Background` gains
`is_opaque` so `gpui_linux` cuts only opaque content out of native surfaces. It all lives in `fast::composition`.
  Upstream instead merged a different, macOS-only API,
  [zed#67311](https://github.com/zed-industries/zed/pull/67311) `NativeView`
  (primitives composited into the scene by the Metal renderer). The two
  coexist: syncs keep upstream's `NativeView` as it is and keep
  `fast::composition`, which covers macOS, Windows, X11 and Wayland and which
  gpui-kit's webview and NSH depend on. Neither replaces the other. Two things
  behave differently from the pull request: a retained view drawn again from
  last frame keeps the surface switches it made, and `with_composition_surface`
  inside a scroll layer paints where the layer does. A window that composes
  but holds no surface beyond the base and overlay surfaces presents with
  `PlatformWindow::draw` and gives the platform only its base surface, so the
  overlay's view, layer and textures are released until a surface is added.
  On X11, when a
  compositing manager blends ARGB windows, the GPUI content above native
  surfaces is drawn into a transparent override-redirect window over the
  window instead of being cut out of them, so shadows and translucent
  backdrops blend over native content; `X11Client::get_window` falls back to
  the window such an overlay window covers. The overlay content is drawn into
  the window too, with its opaque parts cut out, so it still shows when the
  compositor stacks the overlay window below the window (Hyprland renders
  pinned windows above all others). The `native_webview` example in
  `gpui_perf` shows composition on macOS, Windows and Linux, and
  `linux_webview` shows a WebKitGTK page under overlays on X11.

Composition input extends that existing exception: `ComposedScene::layer_hitboxes`
lets the separate platform crates use prepared GPUI hitboxes instead of inferring
input from graphics. `WindowComposition::on_input` registers a cooperating
windowless producer; the defaulted `PlatformSurfaceAttachment::input_forwarding`
reader carries that choice through the existing platform-order update. Existing
attachment implementations and platform surface struct initializers stay valid. OS-managed child views keep
their platform event loop. Capture runs first, press ownership survives through
release, and leave is sent when the pointer changes recipients. Prepaint scopes
and retained context keep input ownership with the same surface as its paint.
No application-specific timeline policy belongs here.

- Dynamic textures (longbridge/gpui-fast#86), ours to change until upstream
  takes them:
  `gpui` exports `DynamicTexture`, `DynamicTextureId`,
  `DynamicTexturePlatform`, `set_dynamic_texture_platform` and `Window`
  gains `create_dynamic_texture`, `update_dynamic_texture`,
  `paint_dynamic_texture` and `remove_dynamic_texture`. Streaming content —
  video, remote desktop — changes every frame, and upstream's only path for
  pixels is the atlas, where each frame's upload reallocates tiles and
  invalidates the glyphs sharing them. The handle keeps its fields private and
  the id only exposes the atlas-index mapping the renderer crates need to
  resolve a sprite; the trait and its installer exist so the platform crates
  can register their backends, and everything else in
  `fast::dynamic_textures` is `pub(crate)`; without calling the new methods,
  an app observes no difference in what GPUI draws.

  Content rendered on the window renderer's device can use
  `WgpuContext::create_dynamic_texture` instead of an intermediate image.
  Its `WgpuDynamicTexture` owner provides `render` and `paint`: the producer
  submits on the shared queue, then the ordinary sprite pipeline samples
  that same texture, with no upload or transfer copy. A successful write
  refreshes the window and advances the content version for retained views
  and scroll-layer tiles.

  Each context owns its texture lookup table; clones share it, while a new
  device starts with an empty table. The owning handle removes its entry
  and retires its core metadata on drop. GPU objects never enter the global
  upload platform, so this ownership works on browser WebGPU and WebGL as
  well as native wgpu. The existing Metal upload backend and its installer
  are unchanged; CPU updates refuse GPU-written metadata. A native Metal
  producer interface is outside this extension.

- Deferred layers beyond their window: `Deferred` gains `beyond_window`,
  which lets a layer (a menu, a tooltip, a popover) extend past the
  window's edges where the platform can show content there, and `Window`
  gains `beyond_window_area`, which, while such a layer is prepainted or
  painted, returns the area it may be placed in, in window coordinates:
  the visible part of the screen containing the point the layer's
  `anchored` element is attached at, or, without one, the point the layer
  sits at, and of the window's screen when no screen contains that point
  (`None` elsewhere, and where the platform cannot show content outside a
  window). `anchored` reads it to fit itself to that area instead of the
  window (one line in `Anchored::prepaint`), and a positioning element of
  an application's own reads it the same way; `Deferred::prepaint` hands
  `fast::beyond_window::opt_in` where the layer sits (one line). The layer
  stays in the window's element tree, and its layout, hit testing, focus,
  actions and accessibility stay the window's; it paints into a band of the
  window's scene, which is handed to the platform to draw above the
  window. A `deferred(..).beyond_window()`
  inside such a layer is shown above it on a surface of its own; a plain
  `deferred` inside it stays in it. For the platform side, `gpui` exports
  `PlatformPopupHost` (whose `popup_room` takes the point a popup is
  attached at) and `PopupFrame` (both `#[doc(hidden)]`;
  `PopupFrame::outside_press` is the input a platform hands the window for
  a press it cannot see, which only the popups' listeners receive), and
  `PlatformWindow` gains `popup_host`, which returns `None` by default. On
  a platform without a host, `beyond_window` changes nothing. Where the
  platform places popups itself and the application knows nothing of the
  screen (Wayland; `PlatformPopupHost::places_popups` and
  `take_popup_placement`, both `#[doc(hidden)]` with defaults),
  `beyond_window_area` is `None`, so a positioning element of the
  application's own fits to the window and its popup is shown exactly where
  it is; `anchored` alone lays out as if unconstrained and describes how it
  is attached (`PopupFrame::anchored`, a `#[doc(hidden)]`
  `AnchoredPlacement`, exported next to `PopupFrame`), and moves to where
  the platform put it; what it describes is where its content is laid out
  (a child may sit away from its origin by insets of its own), so `placed`
  takes the children's bounds along. For that, `Anchored`'s placement
  fields and its `Placement` enum are `pub(crate)`, and
  `Anchored::prepaint` calls `fast::beyond_window::fit_anchored` and
  `placed` (one line each).
  `Window::simulate_popup_room` (test-support only) gives the test
  platform's window a host. It all lives in `fast::beyond_window`;
  `gpui_macos`'s host, in `fast::popup_host`, shows each popup on a child
  panel of the window that lets the pointer through outside the popup's
  hitboxes. `gpui_windows`'s, in `fast::popup_host` too, shows it on a
  window the GPUI window owns, which never activates, is drawn through
  DirectComposition with the window's renderer and is never hit, and takes
  its input on a second window over it whose window region is the popup's
  hitboxes; `PlatformWindow::popup_host`,
  three one-line calls in `events.rs` (the window's move, activation and
  pointer leaving) and one in `fast::teardown` connect it.
  `gpui_linux`'s X11 host, in `fast::popup_host::x11`, shows it on an
  override-redirect window with the window's ARGB visual, made like window
  composition's overlay window, whose input shape is the popup's hitboxes;
  without a compositing manager there is no room and popups stay in the
  window. `X11Window::popup_host` and two one-line calls in
  `X11WindowStatePtr` (`set_bounds`, `set_active`) connect it.
  Its Wayland host, in `fast::popup_host::wayland`, shows each popup as an
  `xdg_popup` without a grab, positioned from `PopupFrame::anchored` (flip,
  slide, resize) or exactly where it is, drawn once configured; the window
  losing the keyboard, or the compositor dismissing a popup, is the press
  the popups could not see. `WaylandWindow::popup_host`, one line in
  `set_focused` and `request_redraw` made `pub(crate)` connect it.

- `ScrollDelta::Pages` carries Windows' page-wheel detents, including fractional
  detents, across the platform boundary. `ScrollDelta::pixel_delta_for_viewport`
  lets built-in and custom scroll containers resolve them in their own viewport.

- Local accessibility frame inspection (in `fast::a11y`): `Window` gains
  `set_a11y_inspection(bool)` and
  `a11y_inspection_frame() -> Option<(&accesskit::TreeUpdate, Option<accesskit::NodeId>, u64)>`
  so verification harnesses and custom hosts (such as `nsh`) can build and read
  the live AccessKit tree, focus, and synthetic children without activating OS
  assistive technologies or sending platform tree updates. `A11y::is_active()`
  remains faithful to platform activation while `Window::is_a11y_active()`
  reports `A11y::should_build()` so hosts build synthetic subtrees during local
  inspection.

When the check fails, move the change into a `fast/` module and leave a hook
behind that names it; use `git diff <import_commit> -- <file>` to see what
differs.

## Syncing with upstream

Upstream is [zed-industries/gpui](https://github.com/zed-industries/gpui),
GPUI's own repository; Zed itself depends on GPUI from there. (Until
2026-12-10 gpui-fast synced from Zed's repository, which GPUI was split out
of with its history; zed-industries/gpui@f17d76b891 holds the same crates as
zed-industries/zed@344bcda06a, our last import from Zed.) The commit our copy
was taken from is `upstream_commit` in `UPSTREAM`, and `import_commit` is our
commit holding that copy unchanged. To take a newer GPUI:

1. In a zed-industries/gpui checkout, pick the new commit and run
   `script/import-upstream --upstream <checkout> <commit>` on a case-sensitive
   file system (Linux; on macOS a case-sensitive APFS disk image for the
   `--worktree`, since upstream has renamed files by case). It starts a
   vendor branch at `import_commit` and replays each commit since
   `upstream_commit` that touches a directory listed under `tracked`, limited
   to those directories and keeping its author, dates and message, so GPUI's
   history of those crates comes along. When upstream renames a tracked
   directory, the rename is replayed and the new path followed; the script
   prints the `tracked` list to record. The branch holds nothing but
   upstream's code; its last commit is the new vendor commit.
2. Merge that branch into ours. Conflicts should only touch hooks; resolve them
   by keeping upstream's code and putting our hook back. Where upstream renamed
   a directory, merge with `git -c merge.directoryRenames=true merge
   <vendor branch>` so our `fast/` files move along, then rename
   the crate in the workspace `Cargo.toml`, in the dependents' manifests and
   `use` paths, and in `script/upstream-allowlist`, `release.toml` and
   `script/prepare-release.ts`. The pull request must
   be merged with a merge commit, not squashed: the next sync's merge needs
   the vendor commits in `main`'s history.
   Name our sync commit `chore: Sync GPUI upstream <gpui-commit>`, using the
   short target zed-industries/gpui commit, for example
   `chore: Sync GPUI upstream 4ad1a2253d`.
   Do not start its title with `Merge`; replayed vendor commits keep their
   original upstream messages.
3. For every file we redirect with `#[path = "fast/..."]`, look at what
   upstream changed in the original (`git diff <old vendor commit> <new vendor
   commit> -- <file>`) and port it into our copy by hand. The merge won't
   conflict on those files, so this step is easy to forget.
4. Update `upstream_commit` and `import_commit` in `UPSTREAM` to the new
   upstream commit and the new vendor commit, and add or remove entries under
   `tracked` if upstream added, renamed or removed crates we use. When a sync
   leaves a `frozen` crate unused, delete it and its entry.
5. Look at whether upstream changed how an index under the pointer is found:
   `TextLayout::index_for_position`'s steps from line to line (with
   `WrappedLineLayout::size` and `WrappedLine::len`),
   `WrappedLineLayout::_index_for_position` and `LineLayout::index_for_x`
   (`git diff <old vendor commit> <new vendor commit> --
   crates/gpui/src/elements/text.rs crates/gpui/src/text_system/line.rs
   crates/gpui/src/text_system/line_layout.rs`). `fast/interactive_text.rs`
   follows those steps to lay hitboxes over where an `InteractiveText` shows
   the hand, while its clicks still go through upstream's code; port the
   change into it, or the hand and the clicks part. Nothing conflicts there
   either.
6. Run `script/check-upstream`, the tests and clippy.
7. Check that `window/a11y.rs` still keeps the tree it last sent in
   `A11yDebug::last_tree_update` in every build: `fast/a11y.rs` reads the
   nodes it draws again from there
   (`a11y_frame_keeps_the_tree_it_sent` fails if it stops).
