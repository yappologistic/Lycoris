//! The component gallery, rendered through the headless GPU renderer and written as PNGs.
//!
//! Every component appears in every state the design lists, side by side, in both
//! themes, on the surfaces it is used on. `cargo xtask screenshot` writes the pages to
//! `.qa/screens/`; otherwise they go to Cargo's per-target temporary directory. On a machine
//! without a GPU adapter the test prints `SKIPPED: no GPU adapter` and passes, unless
//! `LYCORIS_REQUIRE_GPU=1` makes that a failure (see [`can_render`]).
//!
//! The pages are for review, but each also checks, in theme colours, the states it puts the
//! components in after building them (focus, selection, an open menu's highlight), which
//! only show when the component really reacted.

use std::{
    ops::{Range, RangeInclusive},
    path::PathBuf,
    sync::Arc,
};

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, Focusable as _, HeadlessAppContext,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    size,
};
use gpui::{Hsla, Rgba};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Appearance, Assets, Colors, Theme, metrics};
use lycoris_ui::{
    Avatar, AvatarSize, BranchName, CheckState, Checkbox, Counter, EmptyState, FileChange,
    LabelChip, PopoverPlacement, ProgressBar, Radio, RefChip, RefKind, ScrollbarOverlay, Segmented,
    Select, Splitter, StateChip, StateTone, StatusDot, StatusLetter, Tabs, TextArea, Toggle,
};
use lycoris_ui::{
    Banner, Button, ButtonSize, Dialog, Icon, IconButton, IconButtonSize, Interaction, KeyHint,
    Keycaps, ListHeader, ListRow, Menu, MenuEntry, NavLabel, NavRow, PopoverAnchor, PopoverPadding,
    PopoverSurface, RowHeight, RowSelection, Spinner, StyledExt as _, Surface, TextInput, Toast,
    Tone, ToolbarButton, Tooltip,
};

// The diff and code views, on pages of their own.
mod diff;
// The diff view's annotations (blocks, markers, a picked line), on a page of its own.
mod diff_annotations;
// The GitHub chips, on a page of their own.
mod github;
// Lazy rows against ordinary ones.
mod lazy_row;
// The log viewer, on a page of its own.
mod log_view;
// C and C++ diffs, for the highlighting of languages beyond Rust.
mod syntax;

const WIDTH: u16 = 1440;
const HEIGHT: u16 = 900;

#[expect(
    clippy::disallowed_methods,
    reason = "the output directory is chosen by the caller"
)]
fn out_dir() -> PathBuf {
    std::env::var_os("LYCORIS_SCREENS_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("screens"),
        PathBuf::from,
    )
}

/// One gallery page.
#[derive(Clone, Copy, Debug)]
enum Page {
    Controls,
    Forms,
    Overlays,
    Dialog,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::Controls => "controls",
            Self::Forms => "forms",
            Self::Overlays => "overlays",
            Self::Dialog => "dialog",
        }
    }
}

/// The environment variable that turns a missing GPU adapter into a failure, so a machine
/// meant to render (CI, `cargo xtask screenshot`) cannot pass the render tests by skipping.
const REQUIRE_GPU: &str = "LYCORIS_REQUIRE_GPU";

/// Whether this machine can render. Without a GPU adapter it prints `SKIPPED: no GPU adapter`
/// and returns `false`, or fails when `LYCORIS_REQUIRE_GPU=1`.
#[track_caller]
fn can_render() -> bool {
    let Err(error) = gpui_platform::current_headless_renderer() else {
        return true;
    };
    assert!(
        !gpu_required(),
        "no GPU adapter ({error:#}), and {REQUIRE_GPU}=1 requires one"
    );
    println!("SKIPPED: no GPU adapter ({error:#})");
    false
}

/// Whether `LYCORIS_REQUIRE_GPU=1` is set.
#[expect(
    clippy::disallowed_methods,
    reason = "requiring a GPU is the caller's choice"
)]
fn gpu_required() -> bool {
    std::env::var_os(REQUIRE_GPU).is_some_and(|value| value == "1")
}

#[test]
fn gallery_in_both_themes() {
    if !can_render() {
        return;
    }
    let out_dir = out_dir();
    std::fs::create_dir_all(&out_dir).unwrap();

    for page in [Page::Controls, Page::Forms, Page::Overlays, Page::Dialog] {
        for (theme, appearance) in [("dark", Appearance::Dark), ("light", Appearance::Light)] {
            let image = render(appearance, page);
            let name = format!("gallery-{}-{theme}", page.name());
            let path = out_dir.join(format!("{name}.png"));
            image.save(&path).unwrap();
            println!("wrote {}", path.display());
            check_inked(&name, &image);
            check_page(&name, &image, page, &Theme::new(appearance).colors);
        }
    }
}

/// The states [`Gallery::settle`] and [`Gallery::after_first_frame`] put the page in.
fn check_page(name: &str, image: &image::RgbaImage, page: Page, colors: &Colors) {
    match page {
        Page::Controls => {
            // The focused text field (x 349 to 809, y 521 to 549) has the focus ring, and
            // its text is selected.
            assert_band(
                name,
                "focused field's ring",
                image,
                580,
                512..528,
                colors.accent_focus,
                1..=3,
            );
            let selected = count_matching(image, 350..808, 523..547, colors.text_selection);
            assert!(
                selected > 500,
                "{name}: only {selected} selected pixels in the focused field"
            );
        }
        Page::Overlays => {
            // The open menu (from y 255) highlights its second item, Pull (y 286 to 313),
            // sampled between the labels and the shortcuts.
            let (top, bottom) = assert_band(
                name,
                "highlighted menu item",
                image,
                340,
                255..350,
                colors.accent_subtle_raised,
                24..=32,
            );
            assert!(
                (top..=bottom).contains(&299),
                "{name}: the highlight (y {top}–{bottom}) is not on the second item"
            );
        }
        Page::Forms => {
            // The focused text area has the focus ring, and the open select's menu
            // highlights its checked item, Rebase (y 660 to 687).
            assert_band(
                name,
                "focused text area's ring",
                image,
                850,
                272..290,
                colors.accent_focus,
                1..=3,
            );
            let (top, bottom) = assert_band(
                name,
                "highlighted checked item",
                image,
                780,
                630..718,
                colors.accent_subtle_raised,
                24..=32,
            );
            assert!(
                (top..=bottom).contains(&674),
                "{name}: the highlight (y {top}–{bottom}) is not on the checked item"
            );
        }
        Page::Dialog => {
            // The dialog is raised over the scrim, and its field has the focus ring.
            assert_color(name, "dialog", image, (720, 400), colors.bg_raised);
            let corner = pixel(image, WIDTH - 60, HEIGHT - 60);
            assert!(
                !matches(corner, colors.bg_panel),
                "{name}: the scrim does not cover the sheet ({corner:?})"
            );
            assert_band(
                name,
                "dialog field's ring",
                image,
                720,
                420..440,
                colors.accent_focus,
                1..=3,
            );
        }
    }
}

/// The pixel at (`x`, `y`).
fn pixel(image: &image::RgbaImage, x: u16, y: u16) -> image::Rgba<u8> {
    *image.get_pixel(u32::from(x), u32::from(y))
}

/// Whether a rendered pixel shows `want`, within rounding of the colour conversions.
fn matches(got: image::Rgba<u8>, want: Hsla) -> bool {
    let want = Rgba::from(want);
    let close = |channel: u8, want: f32| (f32::from(channel) / 255. - want).abs() < 0.02;
    close(got[0], want.r) && close(got[1], want.g) && close(got[2], want.b)
}

/// Asserts that the pixel at (`x`, `y`) shows `want`.
#[track_caller]
fn assert_color(name: &str, what: &str, image: &image::RgbaImage, (x, y): (u16, u16), want: Hsla) {
    let got = pixel(image, x, y);
    assert!(
        matches(got, want),
        "{name}: {what} at ({x}, {y}) is {got:?}, expected {:?}",
        Rgba::from(want)
    );
}

/// How many pixels of the rectangle `xs` × `ys` show `want`.
fn count_matching(image: &image::RgbaImage, xs: Range<u16>, ys: Range<u16>, want: Hsla) -> usize {
    xs.flat_map(|x| ys.clone().map(move |y| (x, y)))
        .filter(|&(x, y)| matches(pixel(image, x, y), want))
        .count()
}

/// Asserts that column `x` crosses exactly one unbroken band of `want` within `ys`, between
/// `heights` pixels tall, and returns its first and last row. Pick a column clear of text.
#[track_caller]
fn assert_band(
    name: &str,
    what: &str,
    image: &image::RgbaImage,
    x: u16,
    ys: Range<u16>,
    want: Hsla,
    heights: RangeInclusive<u16>,
) -> (u16, u16) {
    let rows: Vec<u16> = ys
        .clone()
        .filter(|&y| matches(pixel(image, x, y), want))
        .collect();
    let (Some(&top), Some(&bottom)) = (rows.first(), rows.last()) else {
        panic!(
            "{name}: no {what} at x {x} between y {} and {} (expected {:?})",
            ys.start,
            ys.end,
            Rgba::from(want)
        );
    };
    let height = bottom - top + 1;
    assert_eq!(
        usize::from(height),
        rows.len(),
        "{name}: one {what} at x {x}, got rows {rows:?}"
    );
    assert!(
        heights.contains(&height),
        "{name}: the {what} at x {x} is {height} px tall (y {top}–{bottom}), expected {heights:?}"
    );
    (top, bottom)
}

/// Renders `page` at 1440 × 900 in `appearance`.
fn render(appearance: Appearance, page: Page) -> image::RgbaImage {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    cx.update(|cx| {
        lycoris_theme::load_bundled_fonts(cx).unwrap();
        cx.set_global(Theme::new(appearance));
        // Photograph the end state of entrance animations and still spinners.
        cx.set_reduce_motion(true);
        lycoris_ui::init(cx);
    });

    let window = cx
        .open_window(
            size(px(f32::from(WIDTH)), px(f32::from(HEIGHT))),
            |window, cx| -> Entity<Gallery> { cx.new(|cx| Gallery::new(page, window, cx)) },
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    cx.update_window(window.into(), |root, window, cx| {
        // A key press first on the pages that photograph a focused field, as tabbing would
        // make: fields ring only focus that arrives from the keyboard. Nothing has
        // focus yet, so the key goes nowhere. (The overlays page opens its menu as a click
        // would, with nothing highlighted until the keyboard moves.)
        if !matches!(page, Page::Overlays) {
            window.dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("f13").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        }
        let gallery = root.downcast::<Gallery>().unwrap();
        gallery.update(cx, |gallery, cx| gallery.settle(window, cx));
    })
    .unwrap();
    // Icons rasterize on the background executor: let those tasks finish, then draw again.
    cx.allow_parking();
    cx.run_until_parked();
    cx.update_window(window.into(), |root, window, cx| {
        let gallery = root.downcast::<Gallery>().unwrap();
        gallery.update(cx, |gallery, cx| gallery.after_first_frame(window, cx));
        window.refresh();
    })
    .unwrap();
    cx.run_until_parked();

    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    assert_eq!(
        (image.width(), image.height()),
        (u32::from(WIDTH), u32::from(HEIGHT))
    );
    image
}

/// Fails if the page is nearly one flat colour, which happens when fonts or icons did not
/// load or the gallery failed to draw.
fn check_inked(name: &str, image: &image::RgbaImage) {
    let background = *image.get_pixel(2, 2);
    let inked = image.pixels().filter(|&&pixel| pixel != background).count();
    assert!(
        inked > 100_000,
        "{name}: only {inked} pixels differ from the background"
    );
}

/// The gallery window: a desk with a sidebar column and a sheet, like the app.
struct Gallery {
    page: Page,
    fields: Fields,
    menu: Option<Entity<Menu>>,
    tooltip: Entity<Tooltip>,
    areas: Areas,
    scroll: gpui::ScrollHandle,
}

/// The text areas shown on the forms page.
struct Areas {
    empty: Entity<TextArea>,
    focused: Entity<TextArea>,
    invalid: Entity<TextArea>,
}

/// The text fields shown on the controls page, one per state.
struct Fields {
    empty: Entity<TextInput>,
    filled: Entity<TextInput>,
    focused: Entity<TextInput>,
    invalid: Entity<TextInput>,
    disabled: Entity<TextInput>,
    search: Entity<TextInput>,
    masked: Entity<TextInput>,
    dialog: Entity<TextInput>,
}

impl Gallery {
    fn new(page: Page, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let mut field =
            |build: fn(TextInput) -> TextInput| cx.new(|cx| build(TextInput::new(window, cx)));
        let fields = Fields {
            empty: field(|input| input.placeholder("Branch name")),
            filled: field(|input| input.with_text("feature/graph-lanes")),
            focused: field(|input| input.with_text("Fix lane colours")),
            invalid: field(|input| input.with_text("feature graph")),
            disabled: field(|input| input.with_text("main")),
            search: field(|input| input.search().placeholder("Filter branches")),
            masked: field(|input| input.masked().with_text("ghp_example_token")),
            dialog: field(|input| input.with_text("feature/graph-lanes")),
        };
        let areas = Areas {
            empty: cx.new(|cx| TextArea::new(cx).placeholder("Description").rows(3, 6)),
            focused: cx.new(|cx| {
                TextArea::new(cx).rows(3, 6).with_text(
                    "Lanes keep their colour when a branch is merged back, so long-running \
                     branches stay easy to follow in the graph.\n\nFixes #412",
                )
            }),
            invalid: cx.new(|cx| TextArea::new(cx).rows(2, 4).with_text("wip")),
        };
        Self {
            page,
            fields,
            areas,
            scroll: gpui::ScrollHandle::new(),
            menu: None,
            tooltip: cx.new(|_| Tooltip::new("Show graph", Some("G".into()))),
        }
    }

    /// Puts the page into the state it is photographed in: focus, selections, open menus.
    fn settle(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.fields.invalid.update(cx, |input, cx| {
            input.set_error(Some("Branch names cannot contain spaces".into()), cx);
        });
        self.fields
            .disabled
            .update(cx, |input, cx| input.set_disabled(true, window, cx));
        match self.page {
            Page::Controls => {
                let focused = self.fields.focused.clone();
                focused.update(cx, TextInput::select_all);
                window.focus(&focused.focus_handle(cx), cx);
            }
            Page::Overlays => {
                self.menu = Some(Menu::build(window, cx, |menu| {
                    menu.entry(MenuEntry::new("Fetch", |_, _| {}).shortcut("Ctrl+Shift+F"))
                        .entry(MenuEntry::new("Pull", |_, _| {}).shortcut("Ctrl+Shift+L"))
                        .entry(MenuEntry::new("Push", |_, _| {}).shortcut("Ctrl+Shift+K"))
                        .entry(MenuEntry::new("Force push with lease…", |_, _| {}).disabled(true))
                        .separator()
                        .entry(MenuEntry::new("Show graph", |_, _| {}).checked(true))
                        .entry(MenuEntry::new("Show tags", |_, _| {}).checked(false))
                        .separator()
                        .entry(MenuEntry::new("Delete branch…", |_, _| {}).destructive())
                }));
            }
            Page::Forms => {
                self.menu = Some(Menu::build(window, cx, |menu| {
                    menu.highlight_checked()
                        .entry(MenuEntry::new("Merge", |_, _| {}).checked(false))
                        .entry(MenuEntry::new("Rebase", |_, _| {}).checked(true))
                        .entry(MenuEntry::new("Fast-forward only", |_, _| {}).checked(false))
                }));
                self.areas.invalid.update(cx, |area, cx| {
                    area.set_error(Some("Describe the change in a sentence or more".into()), cx);
                });
                let focused = self.areas.focused.clone();
                window.focus(&focused.focus_handle(cx), cx);
            }
            Page::Dialog => {
                let dialog = self.fields.dialog.clone();
                window.focus(&dialog.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }
}

impl Gallery {
    /// Steps that need a painted frame: key bindings only reach the menu once it is drawn.
    fn after_first_frame(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if matches!(self.page, Page::Forms) {
            self.scroll.set_offset(gpui::point(px(0.), px(-96.)));
        }
        if matches!(self.page, Page::Overlays) {
            // Highlight the second item, the way the keyboard would.
            for _ in 0..2 {
                window.dispatch_action(Box::new(lycoris_ui::menu_actions::SelectNext), cx);
            }
        }
    }
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let sheet = match self.page {
            // The dialog page shows the controls page dimmed behind the dialog.
            Page::Controls | Page::Dialog => controls_page(&self.fields).into_any_element(),
            Page::Forms => {
                forms_page(&self.areas, self.menu.clone(), &self.scroll).into_any_element()
            }
            Page::Overlays => {
                overlays_page(self.menu.clone(), self.tooltip.clone().into()).into_any_element()
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.bg_app)
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.md())
            .text_color(colors.text_primary)
            .child(title_bar(self.page))
            .child(
                div().flex_1().min_h_0().flex().child(sidebar()).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .mr(metrics::SHEET_MARGIN)
                        .mb(metrics::SHEET_MARGIN)
                        .rounded(metrics::RADIUS_SHEET)
                        .bg(colors.bg_panel)
                        .shadow(lycoris_theme::sheet_shadow(theme.appearance))
                        .overflow_hidden()
                        .child(sheet),
                ),
            )
            .when(matches!(self.page, Page::Dialog), |root| {
                root.child(dialog(self.fields.dialog.clone()))
            })
    }
}

/// The desk's title bar: toolbar buttons in their states.
fn title_bar(page: Page) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .h(metrics::TITLEBAR_HEIGHT)
        .px_2()
        .child(
            ToolbarButton::new("repo", "lycoris")
                .icon(IconName::Folder)
                .chevron(),
        )
        .child(
            ToolbarButton::new("branch", "feature/graph-lanes")
                .icon(IconName::GitBranch)
                .chevron()
                .interaction(matches!(page, Page::Overlays).then_some(Interaction::Pressed)),
        )
        .child(
            ToolbarButton::new("sync", "Fetch")
                .icon(IconName::RefreshCw)
                .interaction(Some(Interaction::Hovered)),
        )
        .child(
            ToolbarButton::new("focus", "Push")
                .icon(IconName::ArrowUp)
                .interaction(Some(Interaction::FocusVisible)),
        )
        .child(div().flex_1())
        .child(IconButton::new("minimize", IconName::Minus))
        .child(IconButton::new("maximize", IconName::Square).icon_size(metrics::ICON_SM))
        .child(IconButton::new("close", IconName::X))
}

/// The sidebar column: navigation rows, a rail row and loading indicators.
fn sidebar() -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(metrics::SIDEBAR_WIDTH)
        .px_2()
        .child(NavLabel::new("Repository"))
        .child(NavRow::new("changes", IconName::File, "Changes").selected(true))
        .child(NavRow::new("history", IconName::GitCommit, "History"))
        .child(NavRow::new("branches", IconName::GitBranch, "Branches"))
        .child(NavLabel::new("GitHub"))
        .child(NavRow::new(
            "prs",
            IconName::GitPullRequest,
            "Pull requests",
        ))
        .child(NavRow::new("issues", IconName::CircleDot, "Issues"))
        .child(NavRow::new("inbox", IconName::Inbox, "Notifications"))
        .child(NavLabel::new("Rail"))
        .child(
            div()
                .flex()
                .gap_1()
                .child(
                    NavRow::new("rail-changes", IconName::File, "Changes")
                        .rail(true)
                        .selected(true),
                )
                .child(NavRow::new("rail-history", IconName::GitCommit, "History").rail(true))
                .child(NavRow::new("rail-branches", IconName::GitBranch, "Branches").rail(true)),
        )
        .child(NavLabel::new("Loading"))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .h(metrics::ROW_HEIGHT)
                .px_2()
                .child(Spinner::new("spin-sm").immediate())
                .child(Spinner::new("spin-md").size(metrics::ICON_MD).immediate())
                .child(KeyHint::new(["Ctrl", "K"], "Commands")),
        )
}

/// A titled group of examples.
fn section(title: &'static str, content: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap_2()
        .child(ListHeader::new(title))
        .child(content)
}

/// A row of examples with a caption on the left.
fn labelled(caption: &'static str, content: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(Caption(caption))
        .child(content)
        .into_any_element()
}

/// [`labelled`] for content taller than one control (a field with its error below): the
/// caption lines up with the first 28 px line instead of the middle.
fn labelled_top(caption: &'static str, content: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .h(metrics::CONTROL_HEIGHT)
                .child(Caption(caption)),
        )
        .child(content)
        .into_any_element()
}

/// A quiet caption naming the state shown next to it.
#[derive(IntoElement)]
struct Caption(&'static str);

impl gpui::RenderOnce for Caption {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .w(px(88.))
            .flex_none()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child(SharedString::from(self.0))
    }
}

fn controls_page(fields: &Fields) -> impl IntoElement {
    let states: [(&str, Option<Interaction>, bool, bool); 6] = [
        ("rest", None, false, false),
        ("hover", Some(Interaction::Hovered), false, false),
        ("pressed", Some(Interaction::Pressed), false, false),
        ("focus", Some(Interaction::FocusVisible), false, false),
        ("disabled", None, true, false),
        ("loading", None, false, true),
    ];
    let button_row = |caption: &'static str, build: fn(Button) -> Button| {
        labelled(
            caption,
            div().flex().gap_2().children(states.iter().map(
                |&(state, interaction, disabled, loading)| {
                    build(Button::new(
                        SharedString::from(format!("{caption}-{state}")),
                        if loading { "Fetch" } else { "Commit" },
                    ))
                    .interaction(interaction)
                    .disabled(disabled)
                    .loading(loading)
                },
            )),
        )
    };

    div()
        .size_full()
        .flex()
        .gap_8()
        .p_6()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_6()
                .child(section(
                    "Buttons: rest, hover, pressed, focus, disabled, loading",
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(button_row("Primary", Button::primary))
                        .child(button_row("Secondary", |button| button))
                        .child(button_row("Ghost", Button::ghost))
                        .child(button_row("Danger", Button::danger))
                        .child(labelled(
                            "Sizes",
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(Button::new("sm", "Small").size(ButtonSize::Sm))
                                .child(Button::new("md", "Medium").icon(IconName::Plus))
                                .child(
                                    Button::new("lg", "Commit to main")
                                        .primary()
                                        .size(ButtonSize::Lg),
                                ),
                        )),
                ))
                .child(section(
                    "Icon buttons: rest, hover, pressed, toggled, focus, disabled, small",
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            IconButton::new("ib-rest", IconName::Settings).surface(Surface::Panel),
                        )
                        .child(
                            IconButton::new("ib-hover", IconName::Settings)
                                .surface(Surface::Panel)
                                .interaction(Some(Interaction::Hovered)),
                        )
                        .child(
                            IconButton::new("ib-pressed", IconName::Settings)
                                .surface(Surface::Panel)
                                .interaction(Some(Interaction::Pressed)),
                        )
                        .child(IconButton::new("ib-toggled", IconName::GitBranch).toggled(true))
                        .child(
                            IconButton::new("ib-focus", IconName::Settings)
                                .interaction(Some(Interaction::FocusVisible)),
                        )
                        .child(IconButton::new("ib-disabled", IconName::Settings).disabled(true))
                        .child(
                            IconButton::new("ib-small", IconName::Ellipsis)
                                .size(IconButtonSize::Sm),
                        ),
                ))
                .child(section(
                    "Text fields",
                    div()
                        .w(px(560.))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(labelled(
                            "placeholder",
                            div().flex_1().child(fields.empty.clone()),
                        ))
                        .child(labelled(
                            "filled",
                            div().flex_1().child(fields.filled.clone()),
                        ))
                        .child(labelled(
                            "focused",
                            div().flex_1().child(fields.focused.clone()),
                        ))
                        .child(labelled_top(
                            "invalid",
                            div().flex_1().child(fields.invalid.clone()),
                        ))
                        .child(labelled(
                            "disabled",
                            div().flex_1().child(fields.disabled.clone()),
                        ))
                        .child(labelled(
                            "search",
                            div().flex_1().child(fields.search.clone()),
                        ))
                        .child(labelled(
                            "masked",
                            div().flex_1().child(fields.masked.clone()),
                        )),
                )),
        )
        .child(
            div()
                .w(px(420.))
                .flex()
                .flex_col()
                .gap_6()
                .child(section(
                    "List rows",
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(
                            ListRow::new("row-rest")
                                .icon(IconName::File)
                                .label("graph.rs")
                                .secondary("crates/lycoris-graph/src"),
                        )
                        .child(
                            ListRow::new("row-selected")
                                .icon(IconName::File)
                                .label("lanes.rs")
                                .secondary("crates/lycoris-graph/src")
                                .selection(RowSelection::Focused),
                        )
                        .child(
                            ListRow::new("row-unfocused")
                                .icon(IconName::File)
                                .label("layout.rs")
                                .secondary("crates/lycoris-graph/src")
                                .selection(RowSelection::Unfocused),
                        )
                        .child(
                            ListRow::new("row-cursor")
                                .icon(IconName::File)
                                .label("Cargo.toml")
                                .cursor(true),
                        )
                        .child(
                            ListRow::new("row-disabled")
                                .icon(IconName::File)
                                .label("Cargo.lock")
                                .disabled(true),
                        )
                        .child(
                            ListRow::new("row-long")
                                .icon(IconName::Folder)
                                .label("a-long-file-name-that-keeps-every-letter.rs")
                                .secondary("crates/lycoris-graph/src/layout/lanes/deep"),
                        ),
                ))
                .child(section("Palette rows (raised)", PaletteSample)),
        )
}

/// Palette rows on a raised surface, read from the active theme.
#[derive(IntoElement)]
struct PaletteSample;

impl gpui::RenderOnce for PaletteSample {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .flex()
            .flex_col()
            .p_1()
            .rounded(metrics::RADIUS_LG)
            .bg(colors.bg_raised)
            .shadow(lycoris_theme::Elevation::Level2.shadow(cx.theme().appearance))
            .child(ListHeader::new("Recent").compact())
            .child(
                ListRow::new("palette-fetch")
                    .height(RowHeight::Palette)
                    .surface(Surface::Raised)
                    .label("Fetch")
                    .secondary("origin")
                    .trailing(Keycaps::new(["Ctrl", "Shift", "F"]))
                    .selection(RowSelection::Focused),
            )
            .child(
                ListRow::new("palette-push")
                    .height(RowHeight::Palette)
                    .surface(Surface::Raised)
                    .label("Push")
                    .trailing(Keycaps::new(["Ctrl", "Shift", "K"])),
            )
            .child(
                ListRow::new("palette-branch")
                    .height(RowHeight::Palette)
                    .surface(Surface::Raised)
                    .label("Switch branch…")
                    .trailing(Keycaps::new(["Ctrl", "B"])),
            )
    }
}

fn overlays_page(menu: Option<Entity<Menu>>, tooltip: AnyView) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            Banner::new(
                "banner-danger",
                Tone::Danger,
                "Push rejected: origin has 2 commits you don't have.",
            )
            .action("Pull", |_, _, _| {})
            .on_dismiss(|_, _, _| {}),
        )
        .child(
            Banner::new(
                "banner-warning",
                Tone::Warning,
                "Merging main into fetch-scheduler: all conflicts resolved.",
            )
            .primary_action("Continue merge", |_, _, _| {})
            .action("Abort merge", |_, _, _| {})
            .on_dismiss(|_, _, _| {}),
        )
        .child(Banner::new(
            "banner-info",
            Tone::Info,
            "Offline. Showing data from 14:02.",
        ))
        .child(
            div()
                .flex_1()
                .flex()
                .gap_8()
                .p_6()
                .child(section(
                    "Menu (open, second item highlighted)",
                    div().h(px(320.)).child(
                        PopoverAnchor::new(
                            Button::new("menu-trigger", "Sync")
                                .icon(IconName::RefreshCw)
                                .interaction(Some(Interaction::Pressed)),
                        )
                        .popover(menu),
                    ),
                ))
                .child(section(
                    "Tooltip",
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .child(
                            IconButton::new("tooltip-trigger", IconName::GitBranch)
                                .surface(Surface::Panel)
                                .interaction(Some(Interaction::Hovered)),
                        )
                        .child(tooltip),
                ))
                .child(section(
                    "Popover (form)",
                    PopoverSurface::new()
                        .padding(PopoverPadding::Form)
                        .w(px(300.))
                        .gap_3()
                        .child(StashForm),
                ))
                .child(section(
                    "Toasts",
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            Toast::new("toast-undo", "Discarded changes to 3 files")
                                .action("Undo", |_, _, _| {}),
                        )
                        .child(Toast::new("toast-plain", "Pushed 2 commits to origin"))
                        .child(
                            Toast::new("toast-error", "Couldn't reach github.com")
                                .tone(Tone::Danger)
                                .action("Retry", |_, _, _| {}),
                        ),
                )),
        )
}

/// The contents of a small form popover (stash all changes).
#[derive(IntoElement)]
struct StashForm;

impl gpui::RenderOnce for StashForm {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .type_style(theme.typography.md_medium())
                    .child("Stash all changes"),
            )
            .child(
                div()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_secondary)
                    .child("12 files will be stashed. Untracked files stay."),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("stash-cancel", "Cancel").surface(Surface::Raised))
                    .child(Button::new("stash", "Stash 12 files").primary()),
            )
    }
}

fn dialog(field: Entity<TextInput>) -> impl IntoElement {
    Dialog::new("rename", "Rename branch")
        .child(DialogBody(field))
        .footer(Button::new("dialog-cancel", "Cancel").surface(Surface::Raised))
        .footer(Button::new("dialog-rename", "Rename").primary())
}

/// The body of the rename dialog: a sentence and the name field.
#[derive(IntoElement)]
struct DialogBody(Entity<TextInput>);

impl gpui::RenderOnce for DialogBody {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_color(theme.colors.text_secondary)
                    .child("The branch is renamed locally. Its upstream keeps the old name."),
            )
            .child(self.0)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_tertiary)
                    .child(Icon::new(IconName::Info).size(metrics::ICON_SM))
                    .child("Undo with Ctrl+Z for 30 seconds."),
            )
    }
}

/// The forms page: choices, select, tabs, text areas, chips and indicators, panes.
fn forms_page(
    areas: &Areas,
    menu: Option<Entity<Menu>>,
    scroll: &gpui::ScrollHandle,
) -> impl IntoElement {
    let focus = Some(Interaction::FocusVisible);
    let hover = Some(Interaction::Hovered);
    let row = || div().flex().items_center().gap_5();

    let choices = div()
        .flex()
        .flex_col()
        .gap_6()
        .child(section(
            "Checkboxes",
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(labelled(
                    "states",
                    row()
                        .child(Checkbox::new("cb-off", false).label("Sign"))
                        .child(Checkbox::new("cb-on", true).label("Sign"))
                        .child(Checkbox::new("cb-mixed", CheckState::Mixed).label("All files")),
                ))
                .child(labelled(
                    "disabled",
                    row()
                        .child(
                            Checkbox::new("cb-d-off", false)
                                .label("Sign")
                                .disabled(true),
                        )
                        .child(Checkbox::new("cb-d-on", true).label("Sign").disabled(true)),
                ))
                .child(labelled(
                    "focus",
                    row().child(
                        Checkbox::new("cb-focus", true)
                            .label("Amend")
                            .interaction(focus),
                    ),
                ))
                .child(labelled(
                    "small",
                    row()
                        .child(
                            Checkbox::new("cb-small", false)
                                .label("Amend last commit")
                                .small(),
                        )
                        .child(Checkbox::new("cb-small-on", true).label("Sign off").small()),
                )),
        ))
        .child(section(
            "Radios",
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(labelled(
                    "states",
                    row()
                        .child(Radio::new("r-merge", true).label("Merge"))
                        .child(Radio::new("r-rebase", false).label("Rebase")),
                ))
                .child(labelled(
                    "disabled",
                    row()
                        .child(Radio::new("r-d-on", true).label("Merge").disabled(true))
                        .child(Radio::new("r-d-off", false).label("Rebase").disabled(true)),
                ))
                .child(labelled(
                    "focus",
                    row().child(
                        Radio::new("r-focus", false)
                            .label("Squash")
                            .interaction(focus),
                    ),
                )),
        ))
        .child(section(
            "Toggles",
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(labelled(
                    "states",
                    row()
                        .child(Toggle::new("t-off", false).label("Auto-fetch"))
                        .child(Toggle::new("t-on", true).label("Auto-fetch")),
                ))
                .child(labelled(
                    "disabled",
                    row()
                        .child(
                            Toggle::new("t-d-off", false)
                                .label("Auto-fetch")
                                .disabled(true),
                        )
                        .child(
                            Toggle::new("t-d-on", true)
                                .label("Auto-fetch")
                                .disabled(true),
                        ),
                ))
                .child(labelled(
                    "focus",
                    row().child(
                        Toggle::new("t-focus", true)
                            .label("Prune")
                            .interaction(focus),
                    ),
                )),
        ))
        .child(section(
            "Segmented",
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(labelled(
                    "rest",
                    Segmented::new("seg")
                        .segment("Compact")
                        .segment("Default")
                        .segment("Comfortable")
                        .selected(1),
                ))
                .child(labelled(
                    "focus",
                    Segmented::new("seg-focus")
                        .segment("Private")
                        .segment("Public")
                        .selected(0)
                        .interaction(focus),
                )),
        ))
        .child(section(
            "Select",
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(labelled(
                    "rest",
                    Select::new("sel-rest")
                        .width(px(200.))
                        .option("Merge")
                        .selected(Some(0)),
                ))
                .child(labelled(
                    "empty",
                    Select::new("sel-empty")
                        .width(px(200.))
                        .placeholder("Choose a remote"),
                ))
                .child(labelled(
                    "hover",
                    Select::new("sel-hover")
                        .width(px(200.))
                        .option("upstream")
                        .selected(Some(0))
                        .interaction(hover),
                ))
                .child(labelled(
                    "focus",
                    Select::new("sel-focus")
                        .width(px(200.))
                        .option("origin")
                        .selected(Some(0))
                        .interaction(focus),
                ))
                .child(labelled(
                    "disabled",
                    Select::new("sel-disabled")
                        .width(px(200.))
                        .option("main")
                        .selected(Some(0))
                        .disabled(true),
                )),
        ));

    let text = div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_6()
        .child(section(
            "Tabs",
            div().w(px(440.)).child(
                Tabs::new("tabs")
                    .tab("Conversation", None)
                    .tab("Commits", Some(3))
                    .tab("Checks", Some(12))
                    .tab("Files", Some(8))
                    .selected(1)
                    .on_select(|_, _, _| {}),
            ),
        ))
        .child(section(
            "Text area",
            div()
                .w(px(440.))
                .flex()
                .flex_col()
                .gap_3()
                .child(areas.empty.clone())
                .child(areas.focused.clone())
                .child(areas.invalid.clone()),
        ))
        .child(section(
            "State chips",
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(StateChip::new(
                    IconName::GitPullRequest,
                    "Open",
                    StateTone::Success,
                ))
                .child(StateChip::new(
                    IconName::GitPullRequestDraft,
                    "Draft",
                    StateTone::Neutral,
                ))
                .child(StateChip::new(
                    IconName::GitMerge,
                    "Merged",
                    StateTone::Merged,
                ))
                .child(StateChip::new(
                    IconName::GitPullRequestClosed,
                    "Closed",
                    StateTone::Danger,
                ))
                .child(StateChip::new(
                    IconName::CircleDot,
                    "Pending",
                    StateTone::Warning,
                )),
        ))
        .child(section(
            "Select, open",
            PopoverAnchor::new(
                Select::new("sel-open")
                    .width(px(200.))
                    .option("Merge")
                    .option("Rebase")
                    .option("Fast-forward only")
                    .selected(Some(1))
                    .interaction(Some(Interaction::Pressed)),
            )
            .placement(PopoverPlacement::BelowStart)
            .match_trigger_width()
            .popover(menu),
        ));

    let indicators = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_6()
        .child(section("Labels, refs and counts", Indicators))
        .child(section(
            "Avatars",
            row()
                .child(Avatar::new("mkovac").size(AvatarSize::Xs))
                .child(Avatar::new("octo-cat").size(AvatarSize::Sm))
                .child(Avatar::new("lin").size(AvatarSize::Md))
                .child(Avatar::new("ada").size(AvatarSize::Lg)),
        ))
        .child(section(
            "Progress",
            div()
                .w(px(320.))
                .child(ProgressBar::new("receiving", 0.38).label("Receiving objects 38%")),
        ))
        .child(section("Panes", Panes(scroll.clone())))
        .child(section(
            "Empty state",
            div().w(px(320.)).child(
                EmptyState::new("No stashes")
                    .description("Stash changes to set them aside without committing.")
                    .action(Button::new("stash-now", "Stash changes")),
            ),
        ));

    div()
        .size_full()
        .flex()
        .gap_10()
        .p_6()
        .child(choices)
        .child(text)
        .child(indicators)
}

/// Labels, ref chips, branch names, counters, status dots and file status letters.
#[derive(IntoElement)]
struct Indicators;

impl gpui::RenderOnce for Indicators {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        let row = || div().flex().flex_wrap().items_center().gap_2();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                row()
                    .child(LabelChip::new("bug", colors.danger))
                    .child(LabelChip::new("enhancement", colors.accent_solid))
                    .child(LabelChip::new("needs review", colors.warning))
                    .child(LabelChip::new("graph", colors.state_merged)),
            )
            .child(
                row()
                    .child(RefChip::new("main", RefKind::Head))
                    .child(RefChip::new("feature/lanes", RefKind::Branch))
                    .child(RefChip::new("origin/main", RefKind::Remote))
                    .child(RefChip::new("v0.4.0", RefKind::Tag)),
            )
            .child(
                row()
                    .child(BranchName::new("feature/graph-lanes"))
                    .child(Counter::new(12))
                    .child(Counter::new(3).badge()),
            )
            .child(
                row()
                    .child(StatusDot::new(StateTone::Success))
                    .child(StatusDot::new(StateTone::Warning))
                    .child(StatusDot::new(StateTone::Danger))
                    .child(StatusDot::new(StateTone::Merged))
                    .child(StatusDot::new(StateTone::Neutral))
                    .child(div().w(px(8.)))
                    .children(
                        [
                            FileChange::Added,
                            FileChange::Modified,
                            FileChange::Deleted,
                            FileChange::Renamed,
                            FileChange::Copied,
                            FileChange::Unmerged,
                            FileChange::Untracked,
                        ]
                        .map(StatusLetter::new),
                    ),
            )
    }
}

/// Two panes with a hovered splitter between them; the right pane scrolls, with its overlay
/// scrollbar shown.
#[derive(IntoElement)]
struct Panes(gpui::ScrollHandle);

impl gpui::RenderOnce for Panes {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        let files = [
            "graph.rs",
            "lanes.rs",
            "layout.rs",
            "colours.rs",
            "commit.rs",
            "refs.rs",
            "history.rs",
            "diff.rs",
            "blame.rs",
            "status.rs",
            "stash.rs",
            "remote.rs",
        ];
        div()
            .w(px(320.))
            .h(px(168.))
            .flex()
            .rounded(metrics::RADIUS_LG)
            .bg(colors.bg_card)
            .overflow_hidden()
            .child(
                div()
                    .w(px(120.))
                    .flex_none()
                    .p_1()
                    .child(NavRow::new("pane-changes", IconName::File, "Changes").selected(true))
                    .child(NavRow::new("pane-history", IconName::GitCommit, "History")),
            )
            .child(
                Splitter::new("pane-split", gpui::Axis::Horizontal, px(120.))
                    .interaction(Some(Interaction::Hovered)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("pane-files")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.0)
                            .p_1()
                            .children(files.map(|file| {
                                ListRow::new(SharedString::from(file))
                                    .icon(IconName::File)
                                    .label(file)
                            })),
                    )
                    .child(
                        ScrollbarOverlay::new("pane-scrollbar", self.0)
                            .interaction(Some(Interaction::Hovered)),
                    ),
            )
    }
}
