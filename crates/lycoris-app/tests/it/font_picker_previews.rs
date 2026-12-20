//! Guards for the font picker and the font settings: what they ask of the text system.
//!
//! The picker draws every family's name in that family. Resolving a family the text system
//! has not loaded reads and parses its files (tens of milliseconds to over a second each),
//! and listing the families walks every installed face. A text system that records what it
//! is asked, and which font each text was shaped in, shows that the list opens and scrolls
//! without loading a font, that the rows at rest are then drawn each in its own family
//! (loaded once, kept for the session), that a family which cannot show its name stays in
//! the interface font, and that the family list is read once however often the appearance
//! is applied.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{
    Bounds, DevicePixels, Font, FontFallbacks, FontId, FontMetrics, FontRun, GlyphId, LineLayout,
    Modifiers, Pixels, PlatformTextSystem, RenderGlyphParams, ScrollDelta, ScrollEvent, Size,
    TestAppContext, TestDispatcher, TextRenderingMode, VisualTestContext, point, px,
};
use gpui_wgpu::CosmicTextSystem;
use lycoris_app::Screen;
use lycoris_app::settings_screen::{
    DesktopFonts, FontPicker, FontQueries, FontRole, Page, SettingsScreen,
};
use lycoris_assets::{CODE_FONT_FAMILY, UI_FONT_FAMILY};
use lycoris_store::{FontChoice, ThemeSetting};
use lycoris_theme::ActiveTheme as _;
use parking_lot::Mutex;

use crate::support::{ReplayCheckOnDrop, TestApp, app_state, notices};

/// The prefix of a made-up family whose files do not load.
const BROKEN: &str = "Broken";

/// A text system over the bundled fonts that records what it is asked: every family other
/// than the bundled ones, in order, every read of the family list, and the font each text
/// was shaped in.
///
/// A family it does not have resolves as the bundled code font under a font id of its own,
/// so a made-up installed family can be drawn "in its own face" and told from every other.
/// A family whose name starts with [`BROKEN`] fails to load.
struct Recording {
    inner: CosmicTextSystem,
    families: Mutex<Vec<String>>,
    ids: Mutex<HashMap<String, FontId>>,
    shaped: Mutex<Vec<(String, FontId)>>,
    list_reads: AtomicUsize,
}

impl Recording {
    fn new() -> Arc<Recording> {
        Arc::new(Recording {
            inner: CosmicTextSystem::new_without_system_fonts(UI_FONT_FAMILY),
            families: Mutex::default(),
            ids: Mutex::default(),
            shaped: Mutex::default(),
            list_reads: AtomicUsize::new(0),
        })
    }

    /// The families it was asked to resolve so far, apart from the bundled ones.
    fn asked(&self) -> Vec<String> {
        self.families.lock().clone()
    }

    /// The font id `family` first resolved to.
    fn id_of(&self, family: &str) -> Option<FontId> {
        self.ids.lock().get(family).copied()
    }

    /// The font `text` was last shaped in.
    fn face_of(&self, text: &str) -> Option<FontId> {
        self.shaped
            .lock()
            .iter()
            .rev()
            .find_map(|(shaped, id)| (shaped == text).then_some(*id))
    }

    /// How many texts starting with `prefix` were shaped since the last call, forgetting
    /// them.
    fn take_shaped(&self, prefix: &str) -> usize {
        let mut shaped = self.shaped.lock();
        let count = shaped
            .iter()
            .filter(|(text, _)| text.starts_with(prefix))
            .count();
        shaped.clear();
        count
    }

    fn list_reads(&self) -> usize {
        self.list_reads.load(Ordering::Relaxed)
    }
}

impl PlatformTextSystem for Recording {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> anyhow::Result<()> {
        self.inner.add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.list_reads.fetch_add(1, Ordering::Relaxed);
        self.inner.all_font_names()
    }

    fn font_id(&self, descriptor: &Font) -> anyhow::Result<FontId> {
        let family = descriptor.family.as_ref();
        if [UI_FONT_FAMILY, CODE_FONT_FAMILY, ".SystemUIFont"].contains(&family) {
            return self.inner.font_id(descriptor);
        }
        self.families.lock().push(family.to_owned());
        if family.starts_with(BROKEN) {
            anyhow::bail!("the files of {family} do not load");
        }
        // The fallback list is part of a font's identity, so naming the family there gives
        // each made-up family a font id of its own; the name matches no font and is dropped.
        let id = self.inner.font_id(&Font {
            family: CODE_FONT_FAMILY.into(),
            fallbacks: Some(FontFallbacks::from_fonts(vec![family.to_owned()])),
            ..descriptor.clone()
        })?;
        self.ids.lock().entry(family.to_owned()).or_insert(id);
        Ok(id)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(font_id)
    }

    fn typographic_bounds(
        &self,
        font_id: FontId,
        glyph_id: GlyphId,
    ) -> anyhow::Result<Bounds<f32>> {
        self.inner.typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
        self.inner.advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> anyhow::Result<Bounds<DevicePixels>> {
        self.inner.glyph_raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.inner.rasterize_glyph(params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        if let Some(run) = runs.first() {
            self.shaped.lock().push((text.to_owned(), run.font_id));
        }
        self.inner.layout_line(text, font_size, runs)
    }

    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }
}

/// Everything logged on this thread while the returned guard lives.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl Logged {
    fn capture() -> (Logged, tracing::subscriber::DefaultGuard) {
        let logged = Logged::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer({
                let logged = logged.clone();
                move || logged.clone()
            })
            .finish();
        (logged, tracing::subscriber::set_default(subscriber))
    }

    /// The lines logged so far that contain every one of `parts`.
    fn lines_with(&self, parts: &[&str]) -> usize {
        String::from_utf8_lossy(&self.0.lock())
            .lines()
            .filter(|line| parts.iter().all(|part| line.contains(part)))
            .count()
    }
}

impl std::io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The app drawing with `text`, and the strict replay check for its end: a plain `#[test]`
/// with its own dispatcher has no `#[gpui::test]` teardown, so hold the guard for the whole
/// test (`let (mut cx, _check) = app_with(&text);`).
fn app_with(text: &Arc<Recording>) -> (TestAppContext, ReplayCheckOnDrop) {
    let check = ReplayCheckOnDrop;
    (
        TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text.clone()),
        check,
    )
}

/// Settings → Appearance, with `families` as the installed fonts.
fn open_appearance(
    app: &TestApp,
    families: Vec<String>,
    cx: &mut VisualTestContext,
) -> gpui::Entity<SettingsScreen> {
    cx.update(|_, cx| {
        cx.set_global(
            FontQueries::fixed(DesktopFonts::default(), Vec::new()).with_installed(families),
        );
    });
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Settings)
            .and_then(|view| view.downcast::<SettingsScreen>().ok())
            .expect("the settings screen is shown")
    });
    screen.update_in(cx, |screen, window, cx| {
        screen.show_page(Page::Appearance, window, cx);
    });
    cx.run_until_parked();
    screen
}

/// The interface font picker of `screen`.
fn interface_picker(
    screen: &gpui::Entity<SettingsScreen>,
    cx: &mut VisualTestContext,
) -> gpui::Entity<FontPicker> {
    screen.read_with(cx, |screen, _| {
        screen.font_picker(FontRole::Interface).clone()
    })
}

/// `count` made-up installed families, "Family 000" onwards.
fn families(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("Family {n:03}")).collect()
}

/// Where `family`'s row is, if it is built right now.
fn row_of(family: &str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    // The selector must outlive the test: leaked, a few bytes a call.
    let selector: &'static str = format!("font-entry-{family}").leak();
    cx.debug_bounds(selector)
}

/// The made-up families whose rows are built right now.
fn rows_built(count: usize, cx: &mut VisualTestContext) -> Vec<String> {
    families(count)
        .into_iter()
        .filter(|family| row_of(family, cx).is_some())
        .collect()
}

/// Lets the rows on screen rest, so their families are loaded and drawn.
fn rest(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(FontPicker::FACE_REST);
    cx.run_until_parked();
}

#[test]
fn the_first_frame_of_the_menu_waits_for_no_font() {
    let text = Recording::new();
    let (mut cx, _check) = app_with(&text);
    let (app, cx) = TestApp::new(&mut cx);
    let screen = open_appearance(&app, families(500), cx);
    let picker = interface_picker(&screen, cx);

    // The clock stands still, so no family can have been loaded behind the frame: the list
    // is open with its rows built, every name in the interface font.
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    assert!(picker.read_with(cx, |picker, _| picker.is_open()));
    let built = rows_built(500, cx);
    assert!(built.len() >= 4, "the first rows are on screen: {built:?}");
    assert_eq!(text.asked(), Vec::<String>::new(), "drawing the open list");
    let interface = text
        .face_of("Desktop font")
        .expect("the first row is drawn");
    for family in &built {
        assert_eq!(
            text.face_of(family),
            Some(interface),
            "{family} waits in the interface font"
        );
    }

    // Still nothing just short of the rest.
    cx.executor()
        .advance_clock(FontPicker::FACE_REST.saturating_sub(std::time::Duration::from_millis(1)));
    cx.run_until_parked();
    assert_eq!(
        text.asked(),
        Vec::<String>::new(),
        "before the rest is over"
    );
}

#[test]
fn rows_at_rest_are_drawn_each_in_its_own_family() {
    let text = Recording::new();
    let (mut cx, _check) = app_with(&text);
    let (app, cx) = TestApp::new(&mut cx);
    let screen = open_appearance(&app, families(500), cx);
    let picker = interface_picker(&screen, cx);
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    let interface = text.face_of("Desktop font").expect("the list is drawn");
    let built = rows_built(500, cx);

    rest(cx);
    // Every row on screen is shaped in the font of the family it names, each family
    // resolved exactly once: the load resolved the very font the row draws with.
    let asked = text.asked();
    for family in &built {
        let own = text.id_of(family).expect("the family was loaded");
        assert_ne!(own, interface);
        assert_eq!(
            text.face_of(family),
            Some(own),
            "{family} is in its own face"
        );
        assert_eq!(
            asked.iter().filter(|name| *name == family).count(),
            1,
            "{family} is resolved once: {asked:?}"
        );
    }
    // The labels that name no family keep the interface font.
    assert_eq!(text.face_of("Desktop font"), Some(interface));
    // Families far down the list are not loaded.
    assert!(!asked.iter().any(|family| family == "Family 400"));
    assert!(
        asked.len() < 40,
        "only the rows around the screen: {asked:?}"
    );
}

#[test]
fn a_family_that_cannot_show_its_name_stays_in_the_interface_font() {
    let text = Recording::new();
    let (mut cx, _check) = app_with(&text);
    let (app, cx) = TestApp::new(&mut cx);
    // One family whose files do not load, one without the glyphs of its own name (the
    // stand-in face has no Chinese), and an ordinary one.
    let broken = format!("{BROKEN} Sans");
    let installed = vec![
        broken.clone(),
        "Family 001".to_owned(),
        "字体 Sans".to_owned(),
    ];
    let screen = open_appearance(&app, installed, cx);
    let picker = interface_picker(&screen, cx);
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    let interface = text.face_of("Desktop font").expect("the list is drawn");

    rest(cx);
    assert_eq!(
        text.face_of("Family 001"),
        text.id_of("Family 001"),
        "an ordinary family is in its own face"
    );
    assert_ne!(text.face_of("Family 001"), Some(interface));
    assert!(text.asked().contains(&broken), "the load was tried");
    assert_eq!(
        text.face_of(&broken),
        Some(interface),
        "a family that fails to load keeps the interface font, not a stand-in"
    );
    assert_eq!(
        text.face_of("字体 Sans"),
        Some(interface),
        "a family without the glyphs of its name keeps the interface font"
    );

    // Neither is tried again while the list stays open or when it opens again.
    let asked = text.asked();
    picker.update_in(cx, FontPicker::close);
    cx.run_until_parked();
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    rest(cx);
    assert_eq!(text.asked(), asked);
    // And it can still be chosen.
    let row = row_of(&broken, cx).expect("its row is listed");
    cx.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
    let saved = app_state(cx, |state, cx| {
        state
            .settings
            .read(cx)
            .settings()
            .appearance
            .ui_font
            .clone()
    });
    assert_eq!(saved, FontChoice::Family(broken));
}

#[test]
fn choosing_a_row_in_its_face_applies_the_font_and_the_face_is_kept() {
    let text = Recording::new();
    let (mut cx, _check) = app_with(&text);
    let (app, cx) = TestApp::new(&mut cx);
    let screen = open_appearance(&app, families(60), cx);
    let picker = interface_picker(&screen, cx);
    let ui_font = |cx: &mut VisualTestContext| {
        app_state(cx, |state, cx| {
            state
                .settings
                .read(cx)
                .settings()
                .appearance
                .ui_font
                .clone()
        })
    };
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    rest(cx);
    assert_eq!(text.face_of("Family 003"), text.id_of("Family 003"));

    // A click on a row drawn in its own face chooses that family, for the whole app.
    let row = cx
        .debug_bounds("font-entry-Family 003")
        .expect("the row is on screen");
    cx.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(!picker.read_with(cx, |picker, _| picker.is_open()));
    assert_eq!(ui_font(cx), FontChoice::Family("Family 003".to_owned()));
    assert_eq!(
        cx.update(|_, cx| cx.theme().typography.ui_family.clone()),
        "Family 003"
    );

    // Opened again, the list shows the loaded families in their faces from its first
    // frame: the clock stands still, and none of them is resolved again.
    let loaded = "Family 005";
    let resolved = |text: &Recording| {
        text.asked()
            .iter()
            .filter(|family| *family == loaded)
            .count()
    };
    let before = resolved(&text);
    text.take_shaped("");
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    assert_eq!(
        text.face_of(loaded),
        text.id_of(loaded),
        "kept for the session"
    );
    assert_eq!(resolved(&text), before, "and not loaded again");

    // The keyboard chooses too: the highlight starts on the current family.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(!picker.read_with(cx, |picker, _| picker.is_open()));
    assert_eq!(ui_font(cx), FontChoice::Family("Family 004".to_owned()));
}

/// The frame guard for a long list: with 500 installed families a frame builds and shapes
/// only the rows on screen, moving through the list resolves no font, and the list at rest
/// loads the families around the screen, not the list.
#[test]
fn a_list_of_500_fonts_builds_only_its_rows_on_screen_and_moving_loads_nothing() {
    /// More rows than the list ever shows at once (its height holds eight).
    const A_SCREEN: usize = 12;
    let text = Recording::new();
    let (mut cx, _check) = app_with(&text);
    let (app, cx) = TestApp::new(&mut cx);
    let screen = open_appearance(&app, families(500), cx);
    let picker = interface_picker(&screen, cx);

    // Opening builds and shapes one screen of rows.
    text.take_shaped("");
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    let built = rows_built(500, cx);
    assert!(
        (4..=A_SCREEN).contains(&built.len()),
        "rows built: {}",
        built.len()
    );
    let shaped = text.take_shaped("Family ");
    assert!(shaped <= A_SCREEN, "names shaped on opening: {shaped}");
    let row = cx
        .debug_bounds("font-entry-Family 003")
        .expect("the installed families are listed");

    // Forty wheel steps, a frame after each: every frame shapes at most the rows that
    // came into view and resolves no font.
    for step in 0..40 {
        cx.simulate_event(ScrollEvent {
            position: row.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
        let shaped = text.take_shaped("Family ");
        assert!(shaped <= A_SCREEN, "names shaped in step {step}: {shaped}");
    }
    let built = rows_built(500, cx);
    assert!(built.len() <= A_SCREEN);
    assert!(
        built.iter().any(|family| family.as_str() > "Family 300"),
        "the list scrolled far down: {built:?}"
    );
    assert_eq!(text.asked(), Vec::<String>::new(), "scrolling");

    // Arrowing through forty families, a frame after each key, loads none either.
    picker.update_in(cx, FontPicker::close);
    cx.run_until_parked();
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    for _ in 0..40 {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
    }
    assert!(cx.debug_bounds("font-entry-Family 039").is_some());
    assert_eq!(text.asked(), Vec::<String>::new(), "moving the highlight");

    // At rest the families around the screen are loaded: a few dozen, not five hundred.
    rest(cx);
    let asked = text.asked();
    assert!(asked.contains(&"Family 039".to_owned()), "{asked:?}");
    assert!(
        asked.len() <= A_SCREEN + 20,
        "families loaded: {}",
        asked.len()
    );
    for family in rows_built(500, cx) {
        assert_eq!(text.face_of(&family), text.id_of(&family), "{family}");
    }

    // Moving on leaves the loaded rows as they are and loads nothing until the next rest.
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(text.asked(), asked);

    // A closed list loads nothing more.
    for _ in 0..30 {
        cx.simulate_keystrokes("down");
    }
    cx.run_until_parked();
    picker.update_in(cx, FontPicker::close);
    rest(cx);
    assert_eq!(text.asked(), asked, "the rows drawn last were never loaded");
}

#[test]
fn the_family_list_is_read_once_and_a_missing_family_is_reported_once() {
    let (logged, _capturing) = Logged::capture();
    let text = Recording::new();
    let (mut cx, _check) = app_with(&text);
    let (_app, cx) = TestApp::new(&mut cx);
    assert_eq!(
        text.list_reads(),
        0,
        "the bundled fonts need no family list"
    );

    let settings = app_state(cx, |state, _| state.settings.clone());
    let change = |cx: &mut VisualTestContext, edit: fn(&mut lycoris_store::Settings)| {
        settings.update(cx, |model, cx| model.update(edit, cx));
        cx.run_until_parked();
    };
    change(cx, |settings| {
        settings.appearance.ui_font = FontChoice::Family("Nowhere Sans".to_owned());
    });
    assert_eq!(
        text.list_reads(),
        1,
        "the list is read when a setting names a family"
    );

    // Every appearance change applies the fonts again: trying themes, a new code font.
    for _ in 0..3 {
        change(cx, |settings| {
            settings.appearance.theme = ThemeSetting::Light;
        });
        change(cx, |settings| {
            settings.appearance.theme = ThemeSetting::Dark;
        });
    }
    change(cx, |settings| {
        settings.appearance.code_font = FontChoice::Family(UI_FONT_FAMILY.to_owned());
    });
    assert_eq!(text.list_reads(), 1, "and kept for the session");

    let typography = cx.update(|_, cx| cx.theme().typography.clone());
    assert_eq!(typography.ui_family, UI_FONT_FAMILY, "the missing family");
    assert_eq!(typography.code_family, UI_FONT_FAMILY, "the installed one");
    let reports = notices(cx).read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .filter(|notice| notice.title.contains("Nowhere Sans"))
            .count()
    });
    assert_eq!(reports, 1, "one notice for the missing family");
    assert_eq!(
        logged.lines_with(&["font family not installed", "Nowhere Sans"]),
        1,
        "one log line for the missing family, however often the appearance is applied"
    );
}
