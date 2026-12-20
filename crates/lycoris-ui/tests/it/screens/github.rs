//! The GitHub chips, rendered like the gallery: every pull request and issue state as a pill
//! and as a row icon, labels (ordinary, near-white, near-black, malformed, folded into "+N"),
//! avatar stacks, CI dots and review decisions, in both themes. Each band of the page is
//! checked for the colours its chips must draw.

use std::{ops::Range, sync::Arc};

use gpui::{
    AnyElement, AppContext as _, Context, Entity, HeadlessAppContext, Hsla, IntoElement,
    ParentElement as _, Render, Rgba, Styled as _, Window, div, px, size,
};
use lycoris_theme::{ActiveTheme as _, Appearance, Assets, Colors, Theme, metrics};
use lycoris_ui::github::{
    AvatarStack, CiDot, CiState, ItemState, LabelChip, LabelChips, Person, ReviewDecision,
    ReviewState, StateIcon, StatePill, label_color,
};
use lycoris_ui::{AvatarSize, ListHeader, StyledExt as _};

use super::{HEIGHT, WIDTH, can_render, check_inked, count_matching, out_dir, pixel};

/// Where each band of examples starts, from the top of the window.
const BANDS: [(Band, u16); 6] = [
    (Band::Pills, 96),
    (Band::Icons, 176),
    (Band::Labels, 256),
    (Band::Avatars, 336),
    (Band::Checks, 416),
    (Band::Reviews, 496),
];

/// The height of a band's example row, below its header.
const BAND_ROW: u16 = 32;

/// The left edge of the examples, inside the sheet.
const LEFT: u16 = 264;

/// Where the sheet starts: right of the sidebar column.
const SHEET_LEFT: u16 = 224;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Band {
    Pills,
    Icons,
    Labels,
    Avatars,
    Checks,
    Reviews,
}

impl Band {
    fn title(self) -> &'static str {
        match self {
            Self::Pills => "State pills",
            Self::Icons => "State icons",
            Self::Labels => "Labels",
            Self::Avatars => "Avatar stacks",
            Self::Checks => "CI",
            Self::Reviews => "Review decisions",
        }
    }
}

#[test]
fn github_chips_in_both_themes() {
    if !can_render() {
        return;
    }
    let out_dir = out_dir();
    std::fs::create_dir_all(&out_dir).unwrap();
    for (theme, appearance) in [("dark", Appearance::Dark), ("light", Appearance::Light)] {
        let image = render(appearance);
        let name = format!("gallery-github-{theme}");
        let path = out_dir.join(format!("{name}.png"));
        image.save(&path).unwrap();
        println!("wrote {}", path.display());
        check_inked(&name, &image);
        check_bands(&name, &image, &Theme::new(appearance).colors);
    }
}

/// The rows of `band`'s examples.
fn rows(band: Band) -> Range<u16> {
    let top = BANDS
        .iter()
        .find(|(candidate, _)| *candidate == band)
        .map(|(_, top)| *top)
        .unwrap();
    // The header is one 28 px row; the examples follow it after the gap.
    let start = top + 28;
    start..start + BAND_ROW
}

/// Asserts that `band` draws at least `least` pixels of `want`.
#[track_caller]
fn assert_drawn(
    name: &str,
    what: &str,
    image: &image::RgbaImage,
    band: Band,
    want: Hsla,
    least: usize,
) {
    let found = count_matching(image, SHEET_LEFT + LEFT..WIDTH - 16, rows(band), want);
    assert!(
        found >= least,
        "{name}: {what} drew {found} pixels in the {band:?} band, expected at least {least}"
    );
}

/// Asserts that `band` draws at least `least` pixels of thin strokes in `want` over the
/// panel: antialiased line icons rarely hit their colour exactly, so a pixel counts when it
/// lies on the blend from `panel` to `want`, at least two thirds of the way.
#[track_caller]
fn assert_stroked(
    name: &str,
    what: &str,
    image: &image::RgbaImage,
    band: Band,
    (want, panel): (Hsla, Hsla),
    least: usize,
) {
    let (want, panel) = (Rgba::from(want), Rgba::from(panel));
    let target = [want.r - panel.r, want.g - panel.g, want.b - panel.b];
    let length = target.iter().map(|c| c * c).sum::<f32>();
    let found = (SHEET_LEFT + LEFT..WIDTH - 16)
        .flat_map(|x| rows(band).map(move |y| (x, y)))
        .filter(|&(x, y)| {
            let got = pixel(image, x, y);
            let offset = [
                f32::from(got[0]) / 255. - panel.r,
                f32::from(got[1]) / 255. - panel.g,
                f32::from(got[2]) / 255. - panel.b,
            ];
            let along = offset.iter().zip(target).map(|(o, t)| o * t).sum::<f32>() / length;
            let off_line = offset
                .iter()
                .zip(target)
                .map(|(o, t)| (o - along * t).powi(2))
                .sum::<f32>();
            along >= 0.66 && off_line < 0.002
        })
        .count();
    assert!(
        found >= least,
        "{name}: {what} stroked {found} pixels in the {band:?} band, expected at least {least}"
    );
}

fn check_bands(name: &str, image: &image::RgbaImage, colors: &Colors) {
    // Each state pill fills its chip with its own subtle colour: open, merged and closed.
    for (what, fill) in [
        ("the open pill", colors.success_subtle),
        ("the merged pill", colors.merged_subtle),
        ("the closed pill", colors.danger_subtle),
    ] {
        assert_drawn(name, what, image, Band::Pills, fill, 200);
    }
    // Row icons are strokes in the state colours, with no fill behind them.
    for (what, stroke) in [
        ("open icons", colors.success),
        ("merged and completed icons", colors.state_merged),
        ("the closed icon", colors.danger),
    ] {
        assert_stroked(
            name,
            what,
            image,
            Band::Icons,
            (stroke, colors.bg_panel),
            12,
        );
    }
    // A pill fills hundreds of pixels; the antialiased edge of a green stroke on the light
    // panel may touch the subtle green in a few.
    let fill = count_matching(
        image,
        SHEET_LEFT + LEFT..WIDTH - 16,
        rows(Band::Icons),
        colors.success_subtle,
    );
    assert!(
        fill < 40,
        "{name}: row icons have no chip behind them ({fill})"
    );
    // Label dots take the label's own colour; the chip itself stays neutral.
    let red = label_color("d73a4a").unwrap();
    assert_drawn(name, "the red label's dot", image, Band::Labels, red, 30);
    // CI dots: passing, failing and pending each draw their dot.
    for (what, tone) in [
        ("the passing dot", colors.success),
        ("the failing dot", colors.danger),
        ("the pending dot", colors.warning),
    ] {
        assert_drawn(name, what, image, Band::Checks, tone, 16);
    }
    for (what, tone) in [
        ("approved", colors.success),
        ("changes requested", colors.danger),
    ] {
        assert_stroked(
            name,
            what,
            image,
            Band::Reviews,
            (tone, colors.bg_panel),
            20,
        );
    }
}

fn render(appearance: Appearance) -> image::RgbaImage {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    cx.update(|cx| {
        lycoris_theme::load_bundled_fonts(cx).unwrap();
        cx.set_global(Theme::new(appearance));
        cx.set_reduce_motion(true);
        lycoris_ui::init(cx);
    });
    let window = cx
        .open_window(
            size(px(f32::from(WIDTH)), px(f32::from(HEIGHT))),
            |_, cx| -> Entity<Chips> { cx.new(|_| Chips) },
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    // Icons rasterize on the background executor: let them land, then draw again.
    cx.allow_parking();
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _| window.refresh())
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

/// The page: a sheet like the app's with one band of examples per chip.
struct Chips;

impl Render for Chips {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let bands = BANDS.map(|(band, top)| {
            div()
                .absolute()
                .left(px(f32::from(LEFT)))
                .top(px(f32::from(top) - 41.))
                .flex()
                .flex_col()
                .gap_0()
                .child(ListHeader::new(band.title()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_4()
                        .h(px(f32::from(BAND_ROW)))
                        .children(examples(band, colors.bg_panel)),
                )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.bg_app)
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.md())
            .text_color(colors.text_primary)
            .child(div().flex_none().h(metrics::TITLEBAR_HEIGHT))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_none().w(metrics::SIDEBAR_WIDTH))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .mr(metrics::SHEET_MARGIN)
                            .mb(metrics::SHEET_MARGIN)
                            .rounded(metrics::RADIUS_SHEET)
                            .bg(colors.bg_panel)
                            .border(metrics::HAIRLINE)
                            .border_color(colors.border_subtle)
                            .children(bands),
                    ),
            )
    }
}

/// The examples of one band; `panel` is the fill behind them.
fn examples(band: Band, panel: Hsla) -> Vec<AnyElement> {
    match band {
        Band::Pills => ItemState::ALL
            .map(|state| StatePill::new(state).into_any_element())
            .into(),
        Band::Icons => ItemState::ALL
            .map(|state| StateIcon::new(state).into_any_element())
            .into(),
        Band::Labels => vec![
            LabelChip::new("bug", "d73a4a").into_any_element(),
            LabelChip::new("good first issue", "#7057ff").into_any_element(),
            LabelChip::new("needs triage", "ffffff").into_any_element(),
            LabelChip::new("blocked", "111111").into_any_element(),
            LabelChip::new("no colour", "not-a-colour").into_any_element(),
            LabelChips::new([
                LabelChip::new("sync", "0e8a16"),
                LabelChip::new("perf", "fbca04"),
                LabelChip::new("ui", "1d76db"),
                LabelChip::new("docs", "0075ca"),
                LabelChip::new("linux", "e4e669"),
            ])
            .into_any_element(),
        ],
        Band::Avatars => {
            let people = |logins: &[&str]| -> Vec<Person> {
                logins
                    .iter()
                    .map(|login| Person::new(*login, None))
                    .collect()
            };
            vec![
                AvatarStack::new(people(&["mkovac"])).into_any_element(),
                AvatarStack::new(people(&["mkovac", "elara", "ines"]))
                    .ring(panel)
                    .into_any_element(),
                AvatarStack::new(people(&["mkovac", "elara", "ines", "tomas", "ryo"]))
                    .ring(panel)
                    .into_any_element(),
                AvatarStack::new(people(&["mkovac", "elara"]))
                    .size(AvatarSize::Sm)
                    .ring(panel)
                    .into_any_element(),
            ]
        }
        Band::Checks => vec![
            CiDot::new(CiState::Passing)
                .summary("4/4")
                .into_any_element(),
            CiDot::new(CiState::Failing)
                .summary("1 failing")
                .into_any_element(),
            CiDot::new(CiState::Pending)
                .summary("2 running")
                .into_any_element(),
            CiDot::new(CiState::Passing).into_any_element(),
            CiDot::new(CiState::Failing).into_any_element(),
            CiDot::new(CiState::Pending).into_any_element(),
        ],
        Band::Reviews => [
            ReviewState::Approved,
            ReviewState::ChangesRequested,
            ReviewState::ReviewRequired,
        ]
        .map(|state| ReviewDecision::new(state).into_any_element())
        .into(),
    }
}
