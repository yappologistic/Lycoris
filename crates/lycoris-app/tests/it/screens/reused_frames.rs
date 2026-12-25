//! Some panes draw their last frame again until they notify (the diff, the commit list). What
//! is on screen must still be what drawing everything anew would show: after every step of a
//! walk through both screens, the frame as it stands is compared, pixel for pixel, with one
//! where every view rendered.

use gpui::{
    HeadlessAppContext, Keystroke, MouseMoveEvent, PlatformInput, ScrollDelta, ScrollEvent,
    WindowHandle, point, px,
};
use lycoris_app::history::HistoryScreen;
use lycoris_app::{AppState, Screen, Shell};
use lycoris_state::RefreshScope;
use lycoris_store::{DensitySetting, Settings, ThemeSetting};
use lycoris_testkit::TestRepo;

use super::history::fixture_at;
use super::{HEIGHT, WIDTH, can_render, open_app_sized};

/// The part of the window above the status bar, in thirtieths of its height. The status bar is
/// left out: it is drawn in every frame, but its key hints read the focus of the frame before,
/// so they are one frame late.
const ABOVE_STATUS_BAR: u32 = 29;

struct Walk<'a> {
    cx: HeadlessAppContext,
    window: WindowHandle<Shell>,
    repo: &'a TestRepo,
    /// How many steps changed the picture.
    changed: usize,
    last: image::RgbaImage,
}

impl Walk<'_> {
    fn capture(&mut self) -> image::RgbaImage {
        self.cx
            .capture_screenshot(self.window.into())
            .expect("headless render")
    }

    /// Compares the frame on screen after `step` with one drawn from scratch.
    fn check(&mut self, step: &str) {
        self.cx.run_until_parked();
        let shown = self.capture();
        self.cx
            .update_window(self.window.into(), |_, window, _| window.refresh())
            .unwrap();
        self.cx.run_until_parked();
        let fresh = self.capture();
        assert_eq!(shown.dimensions(), fresh.dimensions(), "after {step}");
        let end = shown.height() / 30 * ABOVE_STATUS_BAR;
        let differing = shown
            .enumerate_pixels()
            .filter(|&(x, y, pixel)| y < end && fresh.get_pixel(x, y) != pixel)
            .map(|(x, y, _)| (x, y))
            .collect::<Vec<_>>();
        if !differing.is_empty() {
            let (left, right) = (
                differing.iter().map(|at| at.0).min(),
                differing.iter().map(|at| at.0).max(),
            );
            let (top, bottom) = (differing.first(), differing.last());
            panic!(
                "after {step}, {} pixels are out of date: x {left:?} to {right:?}, \
                 from {top:?} to {bottom:?}",
                differing.len()
            );
        }
        self.changed += usize::from(fresh != self.last);
        self.last = fresh;
    }

    fn keys(&mut self, keys: &'static str) {
        for key in keys.split(' ') {
            let keystroke = Keystroke::parse(key).unwrap();
            self.cx
                .update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(keystroke, cx);
                })
                .unwrap();
            self.check(key);
        }
    }

    fn input(&mut self, input: PlatformInput) {
        let step = format!("{input:?}");
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.dispatch_event(input, cx);
            })
            .unwrap();
        self.check(&step);
    }

    fn hover(&mut self, x: f32, y: f32) {
        self.input(PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(x), px(y)),
            ..Default::default()
        }));
    }

    fn wheel(&mut self, x: f32, y: f32, down: f32) {
        self.input(PlatformInput::Scroll(ScrollEvent {
            position: point(px(x), px(y)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-down))),
            ..Default::default()
        }));
    }

    fn settings(&mut self, step: &str, change: impl FnOnce(&mut Settings)) {
        self.cx.update(|cx| {
            let settings = AppState::global(cx).settings.clone();
            settings.update(cx, |settings, cx| settings.update(change, cx));
        });
        self.check(step);
    }

    /// Runs `script` in the repository and reads it again.
    fn outside(&mut self, step: &str, script: &str) {
        self.repo.run(script);
        self.cx.update(|cx| {
            let workspace = AppState::global(cx).workspace.clone();
            let model = workspace.read(cx).active(cx).unwrap().clone();
            model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
        });
        self.check(step);
    }
}

#[test]
fn a_frame_that_reuses_a_pane_shows_what_drawing_it_anew_would() {
    if !can_render() {
        return;
    }
    let repo = fixture_at(chrono::Utc::now().timestamp());
    let (cx, window, _root) = open_app_sized(
        ThemeSetting::Dark,
        Some(&repo),
        &[],
        (WIDTH, HEIGHT),
        |shell, window, cx| shell.navigate(Screen::History, window, cx),
    );
    let mut walk = Walk {
        cx,
        window,
        repo: &repo,
        changed: 0,
        last: image::RgbaImage::default(),
    };
    walk.check("opening History");
    // The commit list beside a commit's message, files and diff.
    walk.keys("down down shift-down down");
    for y in [120., 150., 400.] {
        walk.hover(400., y);
        walk.hover(1000., y);
    }
    walk.wheel(400., 300., 120.);
    walk.keys("up enter down enter down down tab tab");
    walk.settings("the light theme", |settings| {
        settings.appearance.theme = ThemeSetting::Light;
    });
    walk.settings("the compact density", |settings| {
        settings.appearance.density = DensitySetting::Compact;
    });
    walk.settings("a larger interface and code size", |settings| {
        settings.appearance.ui_size += 1.;
        settings.appearance.code_size += 1.;
    });
    walk.settings("absolute dates", |settings| {
        settings.appearance.dates = lycoris_store::DateSetting::Absolute;
    });
    for scale in [1.5, 1.] {
        walk.cx
            .simulate_window_scale_factor_change(window.into(), scale);
        walk.check(&format!("a display scale of {scale}"));
    }
    walk.cx
        .update_window(window.into(), |root, _, cx| {
            let shell = root.downcast::<Shell>().unwrap();
            let history = shell.read(cx).screen_view(Screen::History).unwrap();
            let history = history.downcast::<HistoryScreen>().unwrap();
            history.update(cx, |history, cx| history.set_list_width(px(520.), cx));
        })
        .unwrap();
    walk.check("a wider commit list");
    walk.outside(
        "a commit made elsewhere",
        "write new.txt new\ncommit Elsewhere",
    );
    walk.outside("a branch made elsewhere", "branch elsewhere");
    walk.outside(
        "a changed file",
        "write src/fetch.rs changed\\nlines\\nhere",
    );

    // The working tree's list beside its diff.
    walk.cx
        .update_window(window.into(), |root, window, cx| {
            let shell = root.downcast::<Shell>().unwrap();
            shell.update(cx, |shell, cx| shell.navigate(Screen::Changes, window, cx));
        })
        .unwrap();
    walk.check("opening Changes");
    walk.keys("down space space enter down down space");
    walk.hover(400., 200.);
    walk.hover(1000., 200.);
    walk.hover(1000., 240.);
    walk.keys("ctrl-f f e t c h f3 escape alt-z ctrl-alt-v");
    walk.outside(
        "the shown file changed elsewhere",
        "write src/fetch.rs changed\\nagain",
    );
    walk.keys("ctrl-g a b");
    assert!(
        walk.changed > 30,
        "most steps show something new: {}",
        walk.changed
    );
}
