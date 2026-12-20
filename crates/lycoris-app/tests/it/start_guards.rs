//! Guards for start-up: what the first frame may cost.
//!
//! - **System fonts** (the vendored text system, `vendor/PATCHES.md`): creating it does not
//!   scan the installed fonts on the calling thread, the bundled fonts answer while the scan
//!   runs, anything that really needs a system font waits for the scan, adds the system
//!   fonts and then gets the answer it always got, and the app's first frame needs none of
//!   them.
//! - **GPU backends**: a machine with a hardware Vulkan adapter never initialises GL.
//! - **Display**: a display that cannot be reached is one line on stderr and exit status 1,
//!   not a panic.
//!
//! The font tests hold the background fonts back with a channel, so "still loading" lasts
//! exactly as long as the test wants: nothing here depends on how fast a scan is or on which
//! fonts the machine has.

use std::borrow::Cow;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use gpui::{Font, FontRun, PlatformTextSystem, TestAppContext, TestDispatcher, font, px};
use gpui_wgpu::CosmicTextSystem;
use lycoris_assets::{CODE_FONT_FAMILY, UI_FONT_FAMILY};
use lycoris_theme::ActiveTheme as _;

use crate::support::{Dirs, ReplayCheckOnDrop, TestApp, init_app};

/// The family GPUI's Linux platform names as the system font when it builds the text system.
const PLATFORM_SYSTEM_FONT: &str = "IBM Plex Sans";

/// How long held-back fonts stay held if a test forgets them or fails first: long enough to
/// tell "waited" from "answered", short enough that a failing test ends.
const HOLD_LIMIT: Duration = Duration::from_secs(20);

/// The bundled font files of `family`.
pub(crate) fn bundled(family: &str) -> Vec<Cow<'static, [u8]>> {
    lycoris_assets::fonts()
        .filter(|file| {
            let probe = CosmicTextSystem::new_without_system_fonts(UI_FONT_FAMILY);
            probe.add_fonts(vec![Cow::Borrowed(*file)]).unwrap();
            probe.all_font_names() == [family]
        })
        .map(Cow::Borrowed)
        .collect()
}

/// A text system built the way the platform builds it, whose background fonts are `fonts`
/// instead of the system's and stay "still loading" until the returned sender is dropped.
pub(crate) fn holding(fonts: Vec<Cow<'static, [u8]>>) -> (Arc<CosmicTextSystem>, mpsc::Sender<()>) {
    let (release, held) = mpsc::channel::<()>();
    let text = CosmicTextSystem::new_with_deferred_fonts(PLATFORM_SYSTEM_FONT, move || {
        // Returns when the sender is dropped.
        let _ = held.recv_timeout(HOLD_LIMIT);
        fonts
    });
    (Arc::new(text), release)
}

/// Runs `call` on another thread and returns its answer, after checking that it did not
/// answer while the background fonts were held back: it must be counted as waiting first.
fn answer_after_waiting<T: Send + 'static>(
    text: &Arc<CosmicTextSystem>,
    release: mpsc::Sender<()>,
    call: impl FnOnce(&CosmicTextSystem) -> T + Send + 'static,
) -> T {
    let waits = text.deferred_font_waits();
    let caller = std::thread::spawn({
        let text = Arc::clone(text);
        move || call(&text)
    });
    while text.deferred_font_waits() == waits {
        assert!(
            !caller.is_finished(),
            "it answered from the fonts registered so far instead of waiting"
        );
        std::thread::yield_now();
    }
    assert!(!text.deferred_fonts_loaded());
    drop(release);
    let answer = caller.join().unwrap();
    assert!(text.deferred_fonts_loaded());
    assert_eq!(text.deferred_font_waits(), waits + 1);
    answer
}

/// One run of `text` in `font_id`.
fn run(text: &str, font_id: gpui::FontId) -> [FontRun; 1] {
    [FontRun {
        len: text.len(),
        font_id,
    }]
}

/// A character the code font has and the interface font lacks.
fn code_only_character() -> char {
    let all = CosmicTextSystem::new_without_system_fonts(UI_FONT_FAMILY);
    all.add_fonts(lycoris_assets::fonts().map(Cow::Borrowed).collect())
        .unwrap();
    let ui = all.font_id(&font(UI_FONT_FAMILY)).unwrap();
    let code = all.font_id(&font(CODE_FONT_FAMILY)).unwrap();
    ['\u{2500}', '\u{2588}', '\u{e0b0}', '\u{25b6}', '\u{2713}']
        .into_iter()
        .find(|&character| {
            all.glyph_for_char(ui, character).is_none()
                && all.glyph_for_char(code, character).is_some()
        })
        .expect("the code font draws a symbol the interface font lacks")
}

#[test]
fn registered_fonts_answer_while_the_other_fonts_are_still_loading() {
    let (text, release) = holding(bundled(CODE_FONT_FAMILY));
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();

    let ui = text.font_id(&font(UI_FONT_FAMILY)).unwrap();
    let bold = text.font_id(&font(UI_FONT_FAMILY).bold()).unwrap();
    assert_ne!(ui, bold, "weights resolve to their own faces");
    let line = "Fetch origin · 3 files changed → main…";
    let before = text.layout_line(line, px(13.), &run(line, ui));
    assert!(before.width > px(100.));
    assert!(text.font_metrics(ui).units_per_em > 0);
    // Whitespace, controls and joiners take no glyph, so they never count as missing.
    let spaced = "a\tb\u{00a0}c\u{200d}d\u{fe0f}";
    text.layout_line(spaced, px(13.), &run(spaced, ui));

    assert_eq!(
        text.deferred_font_waits(),
        0,
        "nothing above needs a font beyond the registered ones"
    );
    assert!(!text.deferred_fonts_loaded());

    // When the other fonts arrive, every id handed out earlier still names the same face.
    drop(release);
    text.wait_for_deferred_fonts();
    assert_eq!(text.font_id(&font(UI_FONT_FAMILY)).unwrap(), ui);
    assert_eq!(text.font_id(&font(UI_FONT_FAMILY).bold()).unwrap(), bold);
    let after = text.layout_line(line, px(13.), &run(line, ui));
    assert_eq!(after.width, before.width);
    assert_eq!(after.runs.len(), before.runs.len());
    assert_eq!(text.deferred_font_waits(), 0);
}

#[test]
fn a_family_that_is_still_loading_is_waited_for_not_reported_missing() {
    let (text, release) = holding(bundled(CODE_FONT_FAMILY));
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();
    let resolved =
        answer_after_waiting(&text, release, |text| text.font_id(&font(CODE_FONT_FAMILY)));
    let code = resolved.expect("the family resolves once it is loaded");
    assert_ne!(code, text.font_id(&font(UI_FONT_FAMILY)).unwrap());
    assert!(text.glyph_for_char(code, 'm').is_some());
}

#[test]
fn a_fallback_family_that_is_still_loading_is_waited_for() {
    let (text, release) = holding(bundled(CODE_FONT_FAMILY));
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();
    let character = code_only_character();
    let with_fallback = Font {
        fallbacks: Some(gpui::FontFallbacks::from_fonts(vec![
            CODE_FONT_FAMILY.to_owned(),
        ])),
        ..font(UI_FONT_FAMILY)
    };
    let id =
        answer_after_waiting(&text, release, move |text| text.font_id(&with_fallback)).unwrap();
    // The fallback was not dropped as missing: text the interface font lacks is covered.
    let line = character.to_string();
    let layout = text.layout_line(&line, px(13.), &run(&line, id));
    let code = text.font_id(&font(CODE_FONT_FAMILY)).unwrap();
    assert!(layout.runs.iter().any(|run| run.font_id == code));
}

#[test]
fn text_no_registered_font_covers_waits_for_the_fonts_still_loading() {
    let (text, release) = holding(bundled(CODE_FONT_FAMILY));
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();
    let ui = text.font_id(&font(UI_FONT_FAMILY)).unwrap();
    let line = format!("done {}", code_only_character());
    let layout = answer_after_waiting(&text, release, move |text| {
        text.layout_line(&line, px(13.), &run(&line, ui))
    });
    // It was drawn with the font that arrived, not with the interface font's missing-glyph
    // box.
    assert!(
        layout.runs.iter().any(|run| run.font_id != ui),
        "the character falls back to a font loaded in the background"
    );
}

#[test]
fn the_family_list_waits_for_the_fonts_still_loading() {
    let (text, release) = holding(bundled(CODE_FONT_FAMILY));
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();
    let names = answer_after_waiting(&text, release, PlatformTextSystem::all_font_names);
    assert_eq!(names, [UI_FONT_FAMILY, CODE_FONT_FAMILY]);
}

#[test]
fn a_family_nobody_has_is_drawn_in_a_registered_font_instead_of_panicking() {
    // GPUI panics when neither a family nor any family of its own fallback stack resolves.
    // That stack starts with GPUI's default families, which stand in for a registered font
    // when the fonts they name are not installed: here nothing but the interface font
    // exists, before the scan or after it.
    let (text, release) = holding(Vec::new());
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();
    let ui = text.font_id(&font(UI_FONT_FAMILY)).unwrap();
    let fonts = Arc::new(gpui::TextSystem::new(text.clone()));
    // Asked while the scan is running, it waits for the scan (the family could be in it)
    // and then resolves to the registered font.
    let resolved = answer_after_waiting(&text, release, {
        let fonts = fonts.clone();
        move |_| fonts.resolve_font(&font("Nowhere Sans"))
    });
    let advance = |id| {
        let glyph = text
            .glyph_for_char(id, 'm')
            .expect("the font draws Latin text");
        text.advance(id, glyph).unwrap()
    };
    assert_eq!(
        advance(resolved),
        advance(ui),
        "drawn in the interface font"
    );
    assert_eq!(fonts.resolve_font(&font("Nowhere Sans")), resolved);
    let line = "Nowhere";
    assert!(text.layout_line(line, px(13.), &run(line, resolved)).width > px(10.));
}

#[test]
fn a_font_id_this_text_system_never_handed_out_is_an_error_not_a_panic() {
    // A cache that outlives its app (two apps on one thread, as in the screenshot tests)
    // can hand a text system an id from another one.
    let text = CosmicTextSystem::new_without_system_fonts(UI_FONT_FAMILY);
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();
    let ui = text.font_id(&font(UI_FONT_FAMILY)).unwrap();
    let glyph_id = text.glyph_for_char(ui, 'm').unwrap();
    let glyph = |font_id| gpui::RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(13.),
        subpixel_variant: gpui::Point::default(),
        scale_factor: 1.,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    };
    assert!(text.glyph_raster_bounds(&glyph(ui)).is_ok());
    assert!(
        text.glyph_raster_bounds(&glyph(gpui::FontId(ui.0 + 1000)))
            .is_err()
    );
}

#[test]
fn loaded_fonts_are_not_added_until_something_needs_them() {
    // With a thousand system faces in its database, the text system pays a pass over all of
    // them (their files opened one by one) for every new weight or style it draws. A frame
    // drawn with the bundled fonts must not pay that because the scan happened to end first.
    let (loading, loaded) = mpsc::channel::<()>();
    let text = CosmicTextSystem::new_with_deferred_fonts(PLATFORM_SYSTEM_FONT, move || {
        let _loading = loading;
        bundled(CODE_FONT_FAMILY)
    });
    text.add_fonts(bundled(UI_FONT_FAMILY)).unwrap();
    // The fonts are loaded once the sender is gone; handing them over follows at once. The
    // pause can only hide a failure, never cause one: nothing below adds them when it is
    // too short.
    assert!(loaded.recv().is_err());
    hand_over_pause();

    let ui = text.font_id(&font(UI_FONT_FAMILY)).unwrap();
    let line = "Changes";
    text.layout_line(line, px(13.), &run(line, ui));
    assert!(
        !text.deferred_fonts_loaded(),
        "the loaded fonts were added although nothing needed them"
    );
    assert_eq!(text.deferred_font_waits(), 0);

    // The first call that needs one adds them all.
    let code = text.font_id(&font(CODE_FONT_FAMILY)).unwrap();
    assert_ne!(code, ui);
    assert!(text.deferred_fonts_loaded());
    assert_eq!(text.deferred_font_waits(), 1);
    assert_eq!(text.font_id(&font(UI_FONT_FAMILY)).unwrap(), ui);
}

/// Gives a thread that has just loaded its fonts time to hand them over.
#[expect(
    clippy::disallowed_methods,
    reason = "a plain thread hands the fonts over; there is no executor whose clock could be advanced"
)]
fn hand_over_pause() {
    std::thread::sleep(Duration::from_millis(50));
}

/// Bytes this thread has read through `read`-like system calls, from the kernel's per-thread
/// I/O accounting; `None` where the kernel does not keep it.
fn bytes_read_by_this_thread() -> Option<u64> {
    let io = std::fs::read_to_string("/proc/thread-self/io").ok()?;
    io.lines()
        .find_map(|line| line.strip_prefix("rchar:"))
        .and_then(|value| value.trim().parse().ok())
}

#[test]
fn creating_the_text_system_scans_no_system_fonts_on_the_calling_thread() {
    // The scan reads fontconfig's configuration files and walks every font directory. On
    // the thread that creates the text system (the UI thread, before the event loop) that
    // was 18 ms warm and 1.6 to 4.6 s cold. The kernel counts what each thread reads.
    let Some(before) = bytes_read_by_this_thread() else {
        println!("SKIPPED: no per-thread I/O accounting in /proc");
        return;
    };
    let text = CosmicTextSystem::new(PLATFORM_SYSTEM_FONT);
    let read = bytes_read_by_this_thread().unwrap() - before;
    // Reading the counter itself costs a few hundred bytes; the scan reads tens of kilobytes
    // of configuration before it opens the first font.
    assert!(
        read < 4096,
        "creating the text system read {read} bytes on the calling thread"
    );
    // The scan still happens, and its fonts are there for whatever asks.
    text.wait_for_deferred_fonts();
    assert!(text.deferred_fonts_loaded());
    assert_eq!(text.deferred_font_waits(), 0);
}

#[test]
fn the_first_frame_waits_for_no_system_font() {
    // Production's text system, with the "system" fonts held back for the whole test: any
    // font the first frame asks for beyond the bundled ones would wait here and be counted.
    let (text, _release) = holding(Vec::new());
    // A plain `#[test]` with its own dispatcher: the strict replay check is this guard.
    let _check = ReplayCheckOnDrop;
    let mut cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text.clone());
    let (_app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", &mut cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();

    assert!(!text.deferred_fonts_loaded(), "the fonts were held back");
    assert_eq!(
        text.deferred_font_waits(),
        0,
        "drawing Changes and History with the default settings waited for a system font"
    );
}

#[test]
fn a_font_setting_that_names_a_family_does_not_hold_up_start() {
    // The setting names a family only the fonts still loading have.
    let (text, release) = holding(bundled(CODE_FONT_FAMILY));
    // A plain `#[test]` with its own dispatcher: the strict replay check is this guard.
    let _check = ReplayCheckOnDrop;
    let mut cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text.clone());
    let dirs = Dirs::new();
    dirs.write_settings(&format!(
        "version = 1\n[appearance]\nui_font = \"{CODE_FONT_FAMILY}\"\n"
    ));
    cx.update(|cx| init_app(Some(dirs.paths.clone()), cx));
    let ui_family =
        |cx: &mut TestAppContext| cx.update(|cx| cx.theme().typography.ui_family.clone());

    // Start-up applied the appearance without waiting for the family list.
    assert_eq!(ui_family(&mut cx), UI_FONT_FAMILY);
    assert_eq!(text.deferred_font_waits(), 0);
    assert!(!text.deferred_fonts_loaded());

    // Once the fonts are in, the list is read in the background and the setting takes hold.
    drop(release);
    text.wait_for_deferred_fonts();
    cx.run_until_parked();
    assert_eq!(ui_family(&mut cx), CODE_FONT_FAMILY);
}

/// A launch of the real executable with only `env` set, away from the user's directories.
#[expect(
    clippy::disallowed_methods,
    reason = "runs the real executable as a launch"
)]
fn launch(root: &std::path::Path, env: &[(&str, &std::ffi::OsStr)]) -> std::process::Output {
    for dir in ["home", "config", "data", "state", "cache", "runtime"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_lycoris"));
    command
        .env_clear()
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"));
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

#[test]
fn a_display_that_cannot_be_reached_is_one_line_and_a_failure_status() {
    let root = tempfile::tempdir().unwrap();
    // A stale name (nothing there) and a stale socket (its compositor is gone).
    let stale = root.path().join("runtime").join("wayland-7");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
    for display in ["wayland-99", "wayland-7"] {
        let output = launch(root.path(), &[("WAYLAND_DISPLAY", display.as_ref())]);
        // Exit status 1, not a signal: a panic in a release build aborts and dumps core.
        assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
        let stderr = String::from_utf8(output.stderr).unwrap();
        let socket = root.path().join("runtime").join(display);
        assert!(
            stderr.starts_with(&format!(
                "lycoris: cannot reach the display: no Wayland compositor answers at {}",
                socket.display()
            )),
            "{stderr}"
        );
        assert_eq!(stderr.lines().count(), 1, "one line: {stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        assert!(
            !root.path().join("state/lycoris/logs").exists(),
            "it stopped before a log file was rotated"
        );
    }
    // An X display nobody serves fails the same way.
    let output = launch(root.path(), &[("DISPLAY", ":4000".as_ref())]);
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("lycoris: cannot reach the display: no X server answers at"),
        "{stderr}"
    );
    assert_eq!(stderr.lines().count(), 1, "one line: {stderr}");
}

/// The GPU tests run one at a time: the nextest group `gpu` takes every test under a
/// `screens` module.
mod screens {
    use gpui_wgpu::{WgpuContext, wgpu};

    /// Whether this machine has a physical GPU with a Vulkan driver.
    fn has_hardware_vulkan() -> bool {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        gpui::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
            .iter()
            .any(|adapter| {
                matches!(
                    adapter.get_info().device_type,
                    wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
                )
            })
    }

    #[test]
    fn a_hardware_vulkan_gpu_initialises_no_other_backend() {
        // One test, in this order: the count of initialised backends is per process.
        assert_eq!(
            WgpuContext::BACKEND_ATTEMPTS,
            [
                wgpu::Backends::VULKAN,
                wgpu::Backends::VULKAN | wgpu::Backends::GL
            ],
            "Vulkan alone is tried before anything that includes GL"
        );
        assert_eq!(WgpuContext::initialized_backends(), wgpu::Backends::empty());

        // What `create` is asked: a Vulkan-only instance limited to hardware adapters, and
        // nothing more when that works.
        let mut asked = Vec::new();
        let created = WgpuContext::preferring_vulkan(
            || None,
            |_instance, hardware_only| {
                asked.push(hardware_only);
                Ok(WgpuContext::initialized_backends())
            },
        )
        .unwrap();
        assert_eq!(asked, [true]);
        assert_eq!(created, wgpu::Backends::VULKAN);

        // The renderer every screenshot test draws with is created through the same call.
        if !crate::screens::can_render() {
            return;
        }
        if has_hardware_vulkan() {
            assert_eq!(
                WgpuContext::initialized_backends(),
                wgpu::Backends::VULKAN,
                "a Vulkan GPU is present, yet another backend was initialised"
            );
        } else {
            println!("SKIPPED: no hardware Vulkan adapter, so every backend is tried");
            assert!(WgpuContext::initialized_backends().contains(wgpu::Backends::GL));
        }

        // When Vulkan alone yields nothing: every backend, with no limit on the adapter.
        let mut asked = Vec::new();
        let created = WgpuContext::preferring_vulkan(
            || None,
            |_instance, hardware_only| {
                asked.push(hardware_only);
                if hardware_only {
                    anyhow::bail!("no hardware Vulkan adapter")
                }
                Ok(WgpuContext::initialized_backends())
            },
        )
        .unwrap();
        assert_eq!(asked, [true, false]);
        assert_eq!(created, wgpu::Backends::VULKAN | wgpu::Backends::GL);
    }
}
