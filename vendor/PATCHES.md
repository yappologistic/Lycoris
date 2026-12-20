# Vendored crates and their patches

`vendor/` holds copies of third-party crates that Lycoris builds with local changes. Each one
replaces the crates.io release of the same version through `[patch.crates-io]` in the root
`Cargo.toml`. Only crates that are changed live here; everything else comes from crates.io.

| Crate | Upstream | Licence | Files changed |
|---|---|---|---|
| `gpui-pre-wgpu` 0.3.15 | crates.io `gpui-pre-wgpu` 0.3.15, a snapshot of Zed's `gpui_wgpu` at `zed@a36d4850` | Apache-2.0 (`gpui-pre-wgpu/LICENSE-APACHE`, unchanged) | `src/cosmic_text_system.rs`, `src/wgpu_context.rs`, `src/wgpu_renderer.rs` |

The copy is the published crate as downloaded, minus `Cargo.lock`, `.cargo-ok` and
`Cargo.toml.orig` (Cargo does not read them for a path dependency, and the repository ignores
`*.orig` files). `Cargo.toml`, `LICENSE-APACHE`, `benches/` and every other source file are
byte-for-byte upstream.
`gpui-pre-wgpu.patch` is the whole difference as one unified diff.

## `gpui-pre-wgpu`: two start-up changes and two small guards

The two start-up changes exist because start-up is where Lycoris is slow: the first frame took 686 ms warm and
4.3 to 5.4 s cold against a budget of 250 ms. Neither can be done from outside GPUI: the
Linux platform builds its text system with `CosmicTextSystem::new("IBM Plex Sans")` and its
GPU instance with `WgpuContext::instance(..)`, both hardcoded, with no option, feature or
environment variable in front of them.

### 1. System fonts are scanned on a background thread (`cosmic_text_system.rs`)

**Why.** `CosmicTextSystem::new` called cosmic-text's `FontSystem::new()`, which finds and
parses every installed font file (here 1,044 files, 1,149 to 1,255 faces) on the thread that
creates the platform: the UI thread, before the event loop exists. That is 18 ms with the
files in the page cache and 1.6 to 4.6 s without (first launch after boot, or after a long
compile pushed them out). Lycoris draws its first frame with bundled fonts and needs none of
them.

**What changed.**

- `CosmicTextSystem::new` returns at once with an empty font database and starts a thread
  named `font-scan` that runs the same `FontSystem::new()` as before and keeps the result
  ready.
- Fonts registered with `add_fonts` work immediately, before and after the scan.
- A call that needs a system font **waits for the scan, adds the scanned faces to the live
  database** (`CosmicTextSystemState::adopt_fonts`) and then proceeds, so every answer is
  what it was before the patch. Three calls can do that: `all_font_names`; `font_id` for a
  family (or a fallback family) that is not registered; `layout_line` for text with a
  character that neither its run's font nor that font's fallback chain has. No lock is held
  while waiting. Nothing is ever laid out with a glyph missing only because the scan was
  late, and GPUI's own caches never record a family as missing that the scan would have
  found.
- The scanned faces are added by the first call that needs them, not when the scan ends,
  for two reasons. What a call returns must not depend on how far the scan happens to be.
  And a database with a thousand file-backed faces is expensive even when no system font is
  drawn: for each new combination of family, weight and style, cosmic-text's
  `FontSystem::get_font_matches` builds a key for every face and opens the file of each one
  whose weight differs (`FontMatchKey::new`, to look for a `wght` axis). Measured here: 16
  to 21 ms per combination, 57 ms of a warm first frame that draws three weights of one
  bundled family. A text system that never needs a system font never pays it.
- Font ids stay valid across the hand-over: faces already in the database keep their fontdb
  ids, scanned faces get new ones, and the cosmic-text `FontSystem` is rebuilt around the
  grown database (which also recomputes its monospace list and drops its match caches).
- New public items, all on `CosmicTextSystem`: `new_with_deferred_fonts(fallback, load)` (the
  same machinery with font data from a closure instead of the system scan; the tests use it
  to hold the "scan" back for as long as they like), `deferred_font_waits()` (calls that
  needed the background fonts), `deferred_fonts_loaded()` (whether they have been added) and
  `wait_for_deferred_fonts()` (wait and add, uncounted).
- `new_without_system_fonts` behaves as before.

**Behaviour differences from upstream, all deliberate.**

- Registered fonts now come before system fonts in the database (they used to come after).
  Where the same family is both bundled and installed, the bundled faces are found first.
- A registered family that is also installed (JetBrains Mono, say) resolves to its
  registered faces alone until some call adds the system fonts; upstream also offered the
  installed faces of that name (extra weights) from the start. A `Font` resolved after that
  point can pick an installed face of the family, as upstream does.
- The locale used for fallback ordering is `en-US` until the system fonts are added, then
  the system's. Only the registered fonts exist in that window, so no ordering depends on
  it.
- When the system fonts are added, cosmic-text's match lists are dropped with the rebuilt
  `FontSystem`, so the next layout of each combination in use pays the 16 to 21 ms above
  once. Upstream paid the same, spread over the first use of each combination from the
  first frame on. The real fix is in cosmic-text (remember each face's `wght` range instead
  of opening the file per combination) and is worth sending there.
- Each call that needed the system fonts is logged at `info` with what needed them (`waited
  N ms for fonts loading in the background: …`; 0 ms when the scan was already done), and
  the scan logs `loaded N font faces in the background in N ms`. Such a line before the
  first frame means something in it asks for a system font: fix the caller.

### 2. Vulkan first, GL only as the fallback (`wgpu_context.rs`, `wgpu_renderer.rs`)

**Why.** `WgpuContext::instance` created the wgpu instance with `VULKAN | GL`, so every launch
initialised EGL and loaded the GL driver (178 ms warm, 1.4 to 1.65 s cold, measured on one desktop)
and enumerated both backends, although a Vulkan adapter is then chosen whenever one works.

**What changed.**

- `WgpuContext::preferring_vulkan(display, create)` runs `create` on a Vulkan-only instance,
  asking it to accept hardware adapters only (discrete or integrated). If that fails it runs
  `create` again on an instance with every backend and no such limit, which is exactly the
  old path.
- `WgpuRenderer::new` (a process's first window) goes through it by way of
  `WgpuContext::new_preferring_vulkan`, which creates the surface and the context from the
  same instance. The headless renderer (`create_headless`, used by the screenshot tests)
  goes through it too, so the tests exercise the same selection.
- `WgpuContext::initialized_backends()` reports which backends this process has created
  instances for, and `WgpuContext::BACKEND_ATTEMPTS` lists the two attempts. The choice is
  logged (`GPU: using Vulkan; the GL backend was not initialised`, or the reason for the
  fallback).
- `WgpuContext::instance`, device-loss recovery and every later window are unchanged.

**Behaviour differences from upstream.**

- A machine whose only Vulkan adapter is virtual or software (a VM, lavapipe) or that has no
  working Vulkan pays one extra Vulkan enumeration (about 100 ms) before the old path runs.
- Old order: adapters of both backends sorted by compositor match, device type, then
  backend. A GL adapter could only win over a working hardware Vulkan adapter if the GL
  driver reported a better device type for a GPU that Vulkan did not list at all. In that
  rare set-up Vulkan is now used.

### 3. Two failures that were panics are errors or fallbacks (`cosmic_text_system.rs`)

Small, and independent of the two changes above.

- **A default family always resolves while any font exists.** GPUI's own names
  (`.SystemUIFont`, `.ZedSans`, `.ZedMono`) map to IBM Plex Sans and Lilex. When those are
  not installed, `load_family` now gives such a name the first family in the database (a
  registered font, since registered fonts come first). GPUI's `TextSystem::resolve_font`
  falls back to exactly these names and panics when none resolves, so a family nobody has
  ("failed to resolve font … or any of the fallbacks") used to abort the app on a machine
  without the handful of fonts on GPUI's list. Named families are untouched: a missing one
  is still an error, which is how GPUI knows to fall back.
- **A font id the text system never handed out is an error.** `render_glyph_image` indexed
  `loaded_fonts` unchecked. An id kept across two apps on one thread (the screenshot tests
  render one app per theme) panicked with "index out of bounds"; it now fails that one
  glyph, which callers already handle.

## Checks that fail if a change is lost

`crates/lycoris-app/tests/it/start_guards.rs`:

- `creating_the_text_system_scans_no_system_fonts_on_the_calling_thread`: bytes read by the
  calling thread while `CosmicTextSystem::new` runs (the kernel's per-thread I/O accounting).
- `the_first_frame_waits_for_no_system_font`: Changes and History drawn with the fonts held
  back; `deferred_font_waits()` must stay 0.
- `registered_fonts_answer_while_the_other_fonts_are_still_loading`, `a_family_that_is_still_
  loading_is_waited_for_not_reported_missing`, `a_fallback_family_…`, `text_no_registered_
  font_covers_…`, `the_family_list_waits_…`: the waiting rules and stable font ids.
- `loaded_fonts_are_not_added_until_something_needs_them`: the scan ending does not put the
  system faces in the database.
- `a_family_nobody_has_is_drawn_in_a_registered_font_instead_of_panicking` and
  `a_font_id_this_text_system_never_handed_out_is_an_error_not_a_panic`: change 3.
- `screens::a_hardware_vulkan_gpu_initialises_no_other_backend`: `initialized_backends()` is
  `VULKAN` after the headless renderer was created on a machine with a hardware Vulkan GPU.

Not covered by a test, because no test may open a window: the windowed path of
`WgpuRenderer::new` on a real display, and the fallback on a machine without Vulkan. Check
both once on a display with `lycoris --exit-after-first-frame` and the log lines above
(`VK_DRIVER_FILES=/dev/null` hides the Vulkan drivers and forces the fallback).

## Dropping or updating the patch

When GPUI is upgraded (a new `gpui-pre-*` version, or a move to a Zed git revision):

1. Check whether upstream has made the changes itself: `CosmicTextSystem::new` no longer
   calling `FontSystem::new()` on the calling thread, `WgpuContext::instance` no longer
   asking for `Backends::GL` up front, and the two guards of change 3 (or the `start_guards`
   tests for them passing without the patch). If all hold, delete `vendor/gpui-pre-wgpu/`,
   `vendor/gpui-pre-wgpu.patch` and the `[patch.crates-io]` entry, and remove this crate's
   row above. The app needs nothing from the patch at run time; only the tests in
   `start_guards.rs` use the added functions, and they go with it.
2. Otherwise replace `vendor/gpui-pre-wgpu/` with the new release (unpack the `.crate`,
   remove `Cargo.lock`, `.cargo-ok` and `Cargo.toml.orig`) and re-apply the diff:
   `patch -p1 -d vendor/gpui-pre-wgpu < vendor/gpui-pre-wgpu.patch`. The version in the
   vendored `Cargo.toml` must equal the version the workspace asks for, or Cargo ignores the
   patch entry (it warns "patch was not used").
3. Regenerate the diff after any change to the vendored sources (from the directory that
   holds the pristine crate as `a/` and the vendored one as `b/`):
   `diff -ru a/src b/src > vendor/gpui-pre-wgpu.patch`.
4. Run `cargo xtask licenses --check`, `cargo xtask tidy` and the `start_guards` tests.

The changes are written to be sent upstream as they are: none adds a dependency or changes
an existing public signature, and the differences in behaviour are the ones listed above.
