//! One commit row of the history list: graph cell, ref chips, summary, an
//! `arrow-up` when the commit is not pushed, a signature mark when it says something worth
//! noticing (verified, or a bad, expired or revoked signature: [`super::signature`], its
//! verdict in the tooltip), and the relative time.
//!
//! 32 px high, filled like every list row (hover, focused and unfocused selection), inset 8 px from
//! the list's edges. A merge's summary is drawn in `text.secondary`. The time shows the
//! commit's exact moment in a tooltip.
//!
//! **The subject wins** (F4, as GitHub's commit list): the chips may take at most
//! [`CHIP_SHARE`] of the row's text width ([`ChipRoom`]), the rest is the subject's. Chips that
//! do not fit are summed up as "+N" (their names in its tooltip); the first chip always
//! shows, shortened to the room left if it must. A long ref name (build tags,
//! `origin/team/some-long-topic`) is shortened in the middle to [`CHIP_MAX_CHARS`], keeping
//! its start and its end. Chips and summary are clipped before the time, so neither ever
//! runs into it.
//!
//! A commit that came in with a pull request, or is the head of an open one, shows the badge
//! `#123` after its summary ([`CommitRow::pull`]); a click on it, or `P` on the selected row
//! ([`OpenCommitPull`]), opens the pull request in the app. The number comes from the
//! summary or from the open pull requests already listed: no request is made for a badge.
//!
//! A row of a list that can be rearranged by drag carries the dragged value
//! ([`CommitRow::draggable`]); the row a drag would squash into takes the selection fill
//! ([`CommitRow::drop_onto`]: "that row highlights with `accent.subtle`").

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, ClickEvent, ElementId, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, actions, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{RefKind, RefLabel};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{Avatar, AvatarSize, Icon, RefChip, RowSelection, StyledExt as _, Tooltip};

use super::signature::{SignatureMark, Tone};
use crate::drag::DraggedRows;

/// Ref chips shown before the summary at most; more are summed up as "+N".
const MAX_CHIPS: usize = 3;

/// The largest share of a row's text width the chips may take; the subject keeps the rest.
pub(crate) const CHIP_SHARE: f32 = 0.5;

/// The most characters of a ref name a chip shows; longer names lose their middle.
const CHIP_MAX_CHARS: usize = 30;
/// Characters kept from the end of a shortened ref name (its most specific part).
const CHIP_TAIL_CHARS: usize = 9;
/// The fewest characters the first chip is shortened to when room is short.
const CHIP_MIN_CHARS: usize = 8;
/// The most hidden ref names the "+N" tooltip lists.
const HIDDEN_LISTED: usize = 20;

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type MouseHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App)>;

/// The room a row's chips have: their width budget and what a chip's width is made of, in
/// the code font the chips are drawn in (monospaced, so a name's width is its length times
/// one advance).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChipRoom {
    /// The most the chips, their gaps and the "+N" may take.
    pub(crate) budget: Pixels,
    /// One character of a chip's name.
    pub(crate) advance: Pixels,
    /// A chip's padding, both sides.
    pub(crate) padding: Pixels,
    /// The gap between chips (and before "+N").
    pub(crate) gap: Pixels,
    /// A tag chip's icon and its gap.
    pub(crate) tag_icon: Pixels,
}

impl ChipRoom {
    /// Room for chips without a limit: every chip shows, up to [`MAX_CHIPS`].
    #[cfg(test)]
    pub(crate) fn unlimited() -> Self {
        Self {
            budget: Pixels::MAX,
            advance: Pixels::ZERO,
            padding: Pixels::ZERO,
            gap: Pixels::ZERO,
            tag_icon: Pixels::ZERO,
        }
    }

    /// How wide a chip naming `chars` characters is.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a ref name has far fewer than 2^23 characters"
    )]
    fn chip(&self, chars: usize, tag: bool) -> Pixels {
        self.advance * chars as f32 + self.padding + if tag { self.tag_icon } else { Pixels::ZERO }
    }

    /// How wide "+`hidden`" is, with its gap.
    #[expect(clippy::cast_precision_loss, reason = "a count's digits are few")]
    fn more(&self, hidden: usize) -> Pixels {
        if hidden == 0 {
            Pixels::ZERO
        } else {
            self.gap + self.advance * (hidden.to_string().len() + 1) as f32
        }
    }
}

/// The chips a row shows and the names of the refs it sums up as "+N".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Chips {
    /// Each shown chip's (possibly shortened) name and kind.
    pub(crate) shown: Vec<(SharedString, lycoris_ui::RefKind)>,
    /// How many refs "+N" sums up.
    pub(crate) hidden: usize,
    /// The first of their names, for the tooltip.
    pub(crate) hidden_names: Vec<SharedString>,
}

impl Chips {
    /// The chips for `refs` in `room`: as many whole chips as fit (at most [`MAX_CHIPS`]),
    /// leaving room for the "+N" of the rest; the first chip always shows, shortened to what
    /// is left when even it does not fit.
    pub(crate) fn fit(refs: &[RefLabel], room: ChipRoom) -> Self {
        let mut chips = Chips::default();
        let mut used = Pixels::ZERO;
        let mut first_hidden = refs.len();
        for (index, label) in refs.iter().enumerate() {
            let tag = label.kind == RefKind::Tag;
            let name = label.name.to_str_lossy();
            let shortened = shorten(&name, CHIP_MAX_CHARS);
            let after = refs.len() - index - 1;
            let gap = if chips.shown.is_empty() {
                Pixels::ZERO
            } else {
                room.gap
            };
            let width = room.chip(shortened.chars().count(), tag);
            let fits = used + gap + width + room.more(after) <= room.budget;
            if fits && chips.shown.len() < MAX_CHIPS {
                used += gap + width;
                chips.shown.push((shortened.into(), chip_kind(label.kind)));
                continue;
            }
            if chips.shown.is_empty() {
                // The first chip always shows: cut to the room left beside the "+N".
                let left = room.budget - room.chip(0, tag) - room.more(after);
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "floored and clamped to zero; a row is far narrower than usize::MAX characters"
                )]
                let chars = if room.advance > Pixels::ZERO {
                    (left / room.advance).floor().max(0.) as usize
                } else {
                    CHIP_MAX_CHARS
                };
                let cut = shorten(&name, chars.clamp(CHIP_MIN_CHARS, CHIP_MAX_CHARS));
                chips.shown.push((cut.into(), chip_kind(label.kind)));
                first_hidden = index + 1;
            } else {
                first_hidden = index;
            }
            break;
        }
        let hidden = refs.get(first_hidden..).unwrap_or_default();
        chips.hidden = hidden.len();
        chips.hidden_names = hidden
            .iter()
            .take(HIDDEN_LISTED)
            .map(|label| SharedString::from(label.name.to_str_lossy().into_owned()))
            .collect();
        chips
    }

    /// The "+N" tooltip: the hidden names, one per line, and how many more there are.
    fn hidden_text(&self) -> String {
        let mut text = self
            .hidden_names
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<&str>>()
            .join("\n");
        let unlisted = self.hidden.saturating_sub(self.hidden_names.len());
        if unlisted > 0 {
            text.push_str("\nand ");
            text.push_str(&unlisted.to_string());
            text.push_str(" more");
        }
        text
    }
}

/// What a commit row shows.
#[derive(IntoElement)]
pub(crate) struct CommitRow {
    id: ElementId,
    graph: Option<AnyElement>,
    /// The author's name (its initial, and the tooltip) and picture, when known.
    author: Option<(SharedString, Option<SharedString>)>,
    chips: Chips,
    /// The colour of the hovered lane when this row is its tip: its chips are ringed in it.
    lane_tip: Option<Hsla>,
    summary: SharedString,
    merge: bool,
    unpushed: bool,
    signature: Option<SignatureMark>,
    time: SharedString,
    /// The commit's moment as seconds and offset, written out only when the time's tooltip
    /// opens.
    stamp: (i64, i32),
    selection: RowSelection,
    on_click: Option<ClickHandler>,
    on_secondary: Option<MouseHandler>,
    /// What dragging this row carries, when the list can be rearranged.
    drag: Option<DraggedRows>,
    /// A drag over the list would squash into this row.
    drop_onto: bool,
    /// The commit's pull request and what a click on its badge does.
    pull: Option<(u64, PullHandler)>,
}

/// What a click on a row's pull request badge runs.
type PullHandler = Box<dyn Fn(&mut Window, &mut App) + 'static>;

actions!(
    history,
    [
        /// Opens the pull request the selected commit belongs to, as its row's badge names it
        /// (`P`).
        OpenCommitPull,
    ]
);

impl CommitRow {
    /// A row for a commit with `summary`, written `time` ago, at `seconds` with
    /// `offset_seconds` from UTC (its exact moment, for the time's tooltip).
    pub(crate) fn new(
        id: impl Into<ElementId>,
        summary: impl Into<SharedString>,
        time: impl Into<SharedString>,
        (seconds, offset_seconds): (i64, i32),
    ) -> Self {
        Self {
            id: id.into(),
            graph: None,
            author: None,
            chips: Chips::default(),
            lane_tip: None,
            summary: summary.into(),
            merge: false,
            unpushed: false,
            signature: None,
            time: time.into(),
            stamp: (seconds, offset_seconds),
            selection: RowSelection::None,
            on_click: None,
            on_secondary: None,
            drag: None,
            drop_onto: false,
            pull: None,
        }
    }

    /// Shows the badge `#number` after the summary: the pull request the commit came in
    /// with, or the open one it is the head of. A click on it runs `open`.
    #[must_use]
    pub(crate) fn pull(
        mut self,
        number: u64,
        open: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.pull = Some((number, Box::new(open)));
        self
    }

    /// Lets the row be dragged, carrying `dragged` (`crate::drag`).
    #[must_use]
    pub(crate) fn draggable(mut self, dragged: DraggedRows) -> Self {
        self.drag = Some(dragged);
        self
    }

    /// Marks the row as the one a drag would squash into.
    #[must_use]
    pub(crate) fn drop_onto(mut self, onto: bool) -> Self {
        self.drop_onto = onto;
        self
    }

    /// Draws `cell` in the graph gutter.
    #[must_use]
    pub(crate) fn graph(mut self, cell: impl IntoElement) -> Self {
        self.graph = Some(cell.into_any_element());
        self
    }

    /// Shows the author `name`'s picture from `picture` (initials while it loads, on failure
    /// and without one) at the start of the text, the name in its tooltip.
    #[must_use]
    pub(crate) fn author(mut self, name: SharedString, picture: Option<SharedString>) -> Self {
        self.author = Some((name, picture));
        self
    }

    /// Shows `chips` before the summary ([`Chips::fit`]).
    #[must_use]
    pub(crate) fn chips(mut self, chips: Chips) -> Self {
        self.chips = chips;
        self
    }

    /// Rings the row's chips in `color`: the row is the tip of the hovered graph lane (lane
    /// hover). The rings sit inside the chips, so nothing moves.
    #[must_use]
    pub(crate) fn lane_tip(mut self, color: Option<Hsla>) -> Self {
        self.lane_tip = color;
        self
    }

    /// Marks the commit as a merge.
    #[must_use]
    pub(crate) fn merge(mut self, merge: bool) -> Self {
        self.merge = merge;
        self
    }

    /// Shows the commit's signature (`None`: unsigned or not read yet).
    #[must_use]
    pub(crate) fn signature(mut self, signature: Option<SignatureMark>) -> Self {
        self.signature = signature;
        self
    }

    /// Marks the commit as not pushed.
    #[must_use]
    pub(crate) fn unpushed(mut self, unpushed: bool) -> Self {
        self.unpushed = unpushed;
        self
    }

    /// Sets the selection state.
    #[must_use]
    pub(crate) fn selection(mut self, selection: RowSelection) -> Self {
        self.selection = selection;
        self
    }

    /// Runs `handler` on a click.
    #[must_use]
    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// Runs `handler` when the secondary button goes down (the context menu).
    #[must_use]
    pub(crate) fn on_secondary(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_secondary = Some(Box::new(handler));
        self
    }

    /// The fill of a row in `selection`, for the graph cell's dot.
    pub(crate) fn fill(selection: RowSelection, cx: &App) -> Hsla {
        let colors = cx.theme().colors;
        match selection {
            RowSelection::None => colors.bg_panel,
            RowSelection::Focused => colors.accent_subtle,
            RowSelection::Unfocused => colors.sel_panel,
        }
    }
}

impl std::fmt::Debug for CommitRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitRow")
            .field("id", &self.id)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for CommitRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let fill = match self.selection {
            _ if self.drop_onto => Some(colors.accent_subtle),
            RowSelection::None => None,
            selection => Some(Self::fill(selection, cx)),
        };
        let hidden = self.chips.hidden;
        let hidden_text = (hidden > 0).then(|| self.chips.hidden_text());
        let lane_tip = self.lane_tip;
        let chips = self.chips.shown.into_iter().map(move |(name, kind)| {
            let chip = RefChip::new(name.clone(), kind);
            match lane_tip {
                None => chip.into_any_element(),
                Some(color) => div()
                    .debug_selector(move || format!("lane-tip-chip {name}"))
                    .relative()
                    .flex_none()
                    .child(chip)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(metrics::RADIUS_SM)
                            .border_1()
                            .border_color(color),
                    )
                    .into_any_element(),
            }
        });
        let (seconds, offset) = self.stamp;
        let badge_style = theme.typography.xs();
        // Tertiary metadata drops below 4.5:1 on selection fills, so a selected row
        // steps it up, as list rows do.
        let meta = if fill.is_some() {
            colors.text_secondary
        } else {
            colors.meta_text_on(&[colors.bg_panel, colors.hover_panel])
        };

        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(cx.theme().commit_row_height())
            .px(cx.theme().row_padding())
            .rounded(metrics::RADIUS_MD)
            .overflow_hidden()
            .type_style(theme.typography.md())
            .when_some(fill, gpui::Styled::bg)
            .when(fill.is_none(), |row| {
                row.hover(move |style| style.bg(colors.hover_panel))
            })
            .children(self.graph)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .gap_2()
                    .when_some(self.author, |row, (name, picture)| {
                        let avatar = Avatar::new(name.clone()).size(AvatarSize::Xs);
                        let shown = picture.clone();
                        row.child(
                            div()
                                .id("author")
                                .debug_selector(move || match shown {
                                    Some(url) => format!("author-picture {url}"),
                                    None => "author-initials".into(),
                                })
                                .flex_none()
                                .tooltip(Tooltip::builder(name, None))
                                .child(match picture {
                                    Some(picture) => avatar
                                        .image(picture)
                                        .image_cache(&super::avatar::images(cx)),
                                    None => avatar,
                                }),
                        )
                    })
                    .children(chips)
                    .when_some(hidden_text, |row, names| {
                        row.child(
                            div()
                                .id("more-refs")
                                .debug_selector(move || format!("more-refs +{hidden}"))
                                .flex_none()
                                .text_color(meta)
                                .tooltip(Tooltip::builder(names, None))
                                .child(format!("+{hidden}")),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if self.merge {
                                colors.text_secondary
                            } else {
                                colors.text_primary
                            })
                            .child(self.summary),
                    )
                    .when_some(self.pull, |row, (number, open)| {
                        row.child(
                            div()
                                .id("pull")
                                .debug_selector(move || format!("pull-badge #{number}"))
                                .flex()
                                .flex_none()
                                .items_center()
                                .h(metrics::REF_CHIP_HEIGHT)
                                .px_1p5()
                                .rounded(metrics::RADIUS_SM)
                                .bg(colors.chip_fill)
                                .type_style(badge_style)
                                .font_features(Typography::tabular_features())
                                .text_color(colors.text_secondary)
                                .cursor_pointer()
                                .hover(move |chip| chip.text_color(colors.text_primary))
                                .tooltip(Tooltip::builder(
                                    format!("Open pull request #{number}"),
                                    None,
                                ))
                                // The press is the badge's own: it neither selects the row
                                // nor starts a drag.
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    open(window, cx);
                                })
                                .child(format!("#{number}")),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .pl_3()
                    .text_color(meta)
                    .font_features(Typography::tabular_features())
                    .when(self.unpushed, |meta| {
                        meta.child(
                            div().debug_selector(|| "unpushed".into()).child(
                                Icon::new(IconName::ArrowUp)
                                    .size(metrics::ICON_XS)
                                    .color(colors.text_tertiary),
                            ),
                        )
                    })
                    .when_some(self.signature, |meta_column, signature| {
                        let color = match signature.tone {
                            Tone::Verified => meta,
                            Tone::Warning => colors.warning,
                        };
                        let text = signature.text;
                        let selector = text.clone();
                        meta_column.child(
                            div()
                                .id("signature")
                                .debug_selector(move || format!("signature {selector}"))
                                .tooltip(Tooltip::builder(text, None))
                                .child(
                                    // Whatever the verdict, so a test can tell no row
                                    // has a mark.
                                    div().debug_selector(|| "signature-mark".into()).child(
                                        Icon::new(IconName::Lock)
                                            .size(metrics::ICON_XS)
                                            .color(color),
                                    ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("time")
                            .tooltip(move |window, cx| {
                                Tooltip::builder(super::time::stamp(seconds, offset), None)(
                                    window, cx,
                                )
                            })
                            .child(self.time),
                    ),
            )
            .when_some(self.on_click, |row, handler| row.on_click(handler))
            .when_some(self.drag, |row, dragged| {
                row.on_drag(dragged, DraggedRows::ghost)
            })
            .when_some(self.on_secondary, |row, handler| {
                row.on_mouse_down(MouseButton::Right, handler)
            })
    }
}

/// `name` as a chip shows it: whole up to `max` characters, otherwise its start and its end
/// (the last [`CHIP_TAIL_CHARS`], or a third of `max` when that is fewer) around an
/// ellipsis, `max` characters in all.
fn shorten(name: &str, max: usize) -> String {
    let count = name.chars().count();
    if count <= max {
        return name.to_owned();
    }
    let tail_len = CHIP_TAIL_CHARS.min(max / 3);
    let head: String = name.chars().take(max - tail_len - 1).collect();
    let tail: String = name.chars().skip(count - tail_len).collect();
    format!("{head}…{tail}")
}

/// How a ref is drawn as a chip.
fn chip_kind(kind: RefKind) -> lycoris_ui::RefKind {
    match kind {
        RefKind::DetachedHead | RefKind::CurrentBranch => lycoris_ui::RefKind::Head,
        RefKind::Branch => lycoris_ui::RefKind::Branch,
        RefKind::RemoteBranch => lycoris_ui::RefKind::Remote,
        RefKind::Tag => lycoris_ui::RefKind::Tag,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_ref_names_lose_their_middle() {
        assert_eq!(shorten("origin/main", CHIP_MAX_CHARS), "origin/main");
        let exact = "a".repeat(CHIP_MAX_CHARS);
        assert_eq!(shorten(&exact, CHIP_MAX_CHARS), exact);
        let short = shorten(
            "mobile-ios-preview-build/8b7b5bbd5458533729a3e75e0454",
            CHIP_MAX_CHARS,
        );
        assert_eq!(short.chars().count(), CHIP_MAX_CHARS);
        assert_eq!(short, "mobile-ios-preview-b…3e75e0454");
        // Characters, not bytes: a name with multi-byte letters is cut between them.
        let wide = shorten(&"é".repeat(40), CHIP_MAX_CHARS);
        assert_eq!(wide.chars().count(), CHIP_MAX_CHARS);
        // A tighter cut keeps a third of its length from the end.
        assert_eq!(shorten("origin/dependabot/npm/x", 9), "origi…m/x");
    }

    fn label(kind: RefKind, name: &str) -> RefLabel {
        RefLabel {
            kind,
            name: name.into(),
        }
    }

    /// Room for `chars` characters of chip names, at one pixel per character and no chrome.
    fn room(chars: f32) -> ChipRoom {
        ChipRoom {
            budget: gpui::px(chars),
            advance: gpui::px(1.),
            padding: Pixels::ZERO,
            gap: gpui::px(1.),
            tag_icon: gpui::px(2.),
        }
    }

    fn names(chips: &Chips) -> Vec<&str> {
        chips.shown.iter().map(|(name, _)| name.as_ref()).collect()
    }

    #[test]
    fn chips_that_do_not_fit_are_summed_up_and_the_first_is_cut_to_the_room() {
        let refs = [
            label(RefKind::CurrentBranch, "main"),
            label(RefKind::RemoteBranch, "origin/main"),
            label(RefKind::Tag, "v0.1.7"),
            label(RefKind::Tag, "v0.1.7-nightly"),
        ];
        // Everything fits, up to three chips: the fourth becomes "+1".
        let wide = Chips::fit(&refs, room(200.));
        assert_eq!(names(&wide), ["main", "origin/main", "v0.1.7"]);
        assert_eq!(
            (wide.hidden, wide.hidden_text()),
            (1, "v0.1.7-nightly".to_owned())
        );
        // Room for "main" and "+3" only.
        let tight = Chips::fit(&refs, room(8.));
        assert_eq!(names(&tight), ["main"]);
        assert_eq!(tight.hidden, 3);
        // A first chip wider than the room still shows, cut to it (never below the minimum).
        let long = [label(
            RefKind::RemoteBranch,
            "origin/dependabot/npm_and_yarn/apps/web/vite-6.0.0",
        )];
        let cut = Chips::fit(&long, room(20.));
        assert_eq!(names(&cut), ["origin/depend…-6.0.0"]);
        assert_eq!(cut.shown[0].0.chars().count(), 20);
        assert_eq!(cut.hidden, 0);
        let none = Chips::fit(&long, room(0.));
        assert_eq!(none.shown[0].0.chars().count(), CHIP_MIN_CHARS);
        // Without a limit, the cap of three still applies.
        let unlimited = Chips::fit(&refs, ChipRoom::unlimited());
        assert_eq!((unlimited.shown.len(), unlimited.hidden), (3, 1));
    }

    #[test]
    fn the_more_tooltip_lists_a_bounded_number_of_names() {
        let refs: Vec<RefLabel> = (0..30)
            .map(|n| label(RefKind::Tag, &format!("t{n}")))
            .collect();
        let chips = Chips::fit(&refs, room(4.));
        assert_eq!(chips.shown.len(), 1);
        assert_eq!(chips.hidden, 29);
        let text = chips.hidden_text();
        assert_eq!(text.lines().count(), HIDDEN_LISTED + 1);
        assert!(text.ends_with("and 9 more"), "{text}");
    }
}
