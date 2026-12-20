//! The hover card: what the pointer rests on, the wait before it shows, and its drawing.
//!
//! A text (`super::anchor`) tells [`point_at`] which reference the pointer is on. After [`HOVER_DELAY`] of
//! rest the card's content is looked up (`super::load_item`, `super::load_user`: memory
//! first, else one read) and the card shows under the reference. It goes when the pointer
//! leaves the reference, on a click, a scroll or a key.
//!
//! The shell draws the one [`Hover`] view above its regions, so no row is drawn again
//! because a card shows or goes.
//!
//! # Threading
//!
//! Everything here runs on the UI thread; the wait is a timer and the read runs on the
//! background executor inside the model.

use std::ops::Range;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, DispatchPhase, Entity, Global,
    InteractiveElement as _, IntoElement, MouseDownEvent, MouseMoveEvent, ParentElement as _,
    Pixels, Point, Render, ScrollEvent, SharedString, Styled as _, Task, TextLayout, Window,
    anchored, canvas, deferred, div, point, size,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{CloseReason, IssueState, ItemCard, ItemKind, PullState, UserCard};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::github::{ItemState, StateIcon};
use lycoris_ui::{Avatar, AvatarSize, PopoverSurface, StyledExt as _};

use crate::AppState;
use crate::navigation::links::{self, Target};

/// How long the pointer rests on a reference before its card shows.
pub const HOVER_DELAY: Duration = Duration::from_millis(300);

/// What a card is about.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Subject {
    /// An issue or a pull request.
    Item {
        /// The hosted repository.
        repo: RemoteRepo,
        /// Its number.
        number: u64,
    },
    /// A person or an organisation.
    User {
        /// The host.
        host: String,
        /// The login.
        login: String,
    },
}

impl Subject {
    /// What the address `url` is a card for: an item or a person on a host with an account.
    /// Commits and workflow runs have no card.
    fn of(url: &str, cx: &App) -> Option<Self> {
        let subject = match links::parse(url)? {
            Target::PullRequest { repo, number, .. } | Target::Item { repo, number } => {
                Subject::Item { repo, number }
            }
            Target::User { host, login } => Subject::User { host, login },
            Target::Run { .. } | Target::Commit { .. } => return None,
        };
        let host = match &subject {
            Subject::Item { repo, .. } => &repo.host,
            Subject::User { host, .. } => host,
        };
        let session = AppState::global(cx).session.read(cx);
        session.account_for_host(host).is_some().then_some(subject)
    }
}

/// What a shown card says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverCard {
    /// An issue or a pull request: its title, state, author and repository.
    Item(ItemCard),
    /// A person: their name, login and company.
    User(UserCard),
}

/// The reference the pointer is on.
struct Pointed {
    subject: Subject,
    /// The reference's place in the window; the card goes when the pointer leaves it.
    within: Bounds<Pixels>,
    /// Where the card's top left corner goes.
    at: Point<Pixels>,
}

/// The reference under the pointer and its card, once that shows.
pub(crate) struct Hover {
    pointed: Option<Pointed>,
    shown: Option<HoverCard>,
    /// The wait and the lookup of `pointed`; dropped with it.
    task: Option<Task<()>>,
}

/// The app's one [`Hover`].
struct Model(Entity<Hover>);

impl Global for Model {}

/// Creates the view the shell draws.
pub(super) fn init(cx: &mut App) {
    let hover = cx.new(|_| Hover {
        pointed: None,
        shown: None,
        task: None,
    });
    cx.set_global(Model(hover));
    // A key press ends the hover wherever the focus is: what the card is about may be
    // gone with it.
    cx.observe_keystrokes(|_, _, cx| leave(cx)).detach();
}

/// The view that draws the card, for the shell to place above its regions.
pub(crate) fn overlay(cx: &App) -> Option<Entity<Hover>> {
    cx.try_global::<Model>().map(|model| model.0.clone())
}

/// The card on screen, if any.
pub fn shown(cx: &App) -> Option<HoverCard> {
    overlay(cx)?.read(cx).shown.clone()
}

/// Whether the address `url` shows a hover card (then it needs no tooltip naming it).
pub(crate) fn has_card(url: &str, cx: &App) -> bool {
    Subject::of(url, cx).is_some()
}

/// The pointer is on the link to `url` that covers `range` of the text laid out as
/// `layout`. An address without a card ends the hover instead.
pub(super) fn point_at(url: &str, range: &Range<usize>, layout: &TextLayout, cx: &mut App) {
    let Some(hover) = overlay(cx) else { return };
    let place = Subject::of(url, cx).zip(place(range, layout));
    match place {
        Some((subject, (within, at))) => hover.update(cx, |hover, cx| {
            hover.point_at(
                Pointed {
                    subject,
                    within,
                    at,
                },
                cx,
            );
        }),
        None => leave(cx),
    }
}

/// The pointer is on no reference.
pub(super) fn leave(cx: &mut App) {
    let Some(hover) = overlay(cx) else { return };
    // Called for every character the pointer crosses: nothing to do is the usual case.
    if hover.read(cx).pointed.is_some() {
        hover.update(cx, Hover::leave);
    }
}

/// Where the link over `range` is in the window, and where its card goes: under the line
/// the link starts on. A link that wraps takes the full width of its lines.
fn place(range: &Range<usize>, layout: &TextLayout) -> Option<(Bounds<Pixels>, Point<Pixels>)> {
    let start = layout.position_for_index(range.start)?;
    let end = layout.position_for_index(range.end)?;
    let line = layout.line_height();
    let text = layout.bounds();
    let within = if start.y == end.y {
        Bounds::new(start, size(end.x - start.x, line))
    } else {
        Bounds::new(
            point(text.left(), start.y),
            size(text.size.width, end.y + line - start.y),
        )
    };
    let at = point(start.x, within.bottom() + metrics::TOOLTIP_OFFSET);
    Some((within, at))
}

impl Hover {
    fn point_at(&mut self, pointed: Pointed, cx: &mut Context<'_, Self>) {
        let same = self
            .pointed
            .as_ref()
            .is_some_and(|now| now.subject == pointed.subject && now.within == pointed.within);
        if same {
            return;
        }
        let subject = pointed.subject.clone();
        self.pointed = Some(pointed);
        self.shown = None;
        // Replacing the task drops the wait for the reference the pointer left.
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            let card = match &subject {
                Subject::Item { repo, number } => {
                    let read = cx.update(|cx| super::load_item(repo, *number, cx));
                    read.await.map(HoverCard::Item)
                }
                Subject::User { host, login } => {
                    let read = cx.update(|cx| super::load_user(host, login, cx));
                    read.await.map(HoverCard::User)
                }
            };
            this.update(cx, |this, cx| {
                this.shown = card;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn leave(&mut self, cx: &mut Context<'_, Self>) {
        self.pointed = None;
        self.shown = None;
        self.task = None;
        cx.notify();
    }
}

impl Render for Hover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Out of the layout's way: the card is placed in window coordinates.
        let layer = div().absolute().size_0();
        let Some(pointed) = &self.pointed else {
            return layer;
        };
        let within = pointed.within;
        let at = pointed.at;
        let this = cx.weak_entity();
        // The text reports only what the pointer is on while it is over the text, so the
        // hover ends here: when the pointer leaves the reference, or anything else happens.
        let watch = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let hover = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && !within.contains(&event.position) {
                        hover.update(cx, Hover::leave).ok();
                    }
                });
                let hover = this.clone();
                window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        hover.update(cx, Hover::leave).ok();
                    }
                });
                let hover = this;
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        hover.update(cx, Hover::leave).ok();
                    }
                });
            },
        )
        .absolute()
        .size_0();
        let card = self.shown.as_ref().map(|shown| {
            deferred(
                anchored()
                    .position(at)
                    .snap_to_window_with_margin(metrics::POPOVER_WINDOW_MARGIN)
                    .child(card(shown, cx)),
            )
            .with_priority(2)
        });
        layer.child(watch).children(card)
    }
}

/// The state icon of an issue or a pull request.
pub(crate) fn item_state(kind: ItemKind) -> ItemState {
    match kind {
        ItemKind::Issue(IssueState::Open) => ItemState::IssueOpen,
        ItemKind::Issue(IssueState::Closed(Some(CloseReason::NotPlanned))) => {
            ItemState::IssueNotPlanned
        }
        ItemKind::Issue(IssueState::Closed(Some(CloseReason::Duplicate))) => {
            ItemState::IssueDuplicate
        }
        ItemKind::Issue(IssueState::Closed(_)) => ItemState::IssueCompleted,
        ItemKind::PullRequest {
            state: PullState::Open,
            draft: true,
        } => ItemState::PullDraft,
        ItemKind::PullRequest { state, .. } => match state {
            PullState::Open => ItemState::PullOpen,
            PullState::Merged => ItemState::PullMerged,
            PullState::Closed => ItemState::PullClosed,
        },
    }
}

/// The card: an item's state and title over where it is and who opened it, or a person's
/// picture beside their name, login and company.
fn card(shown: &HoverCard, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = &theme.typography;
    let body = div()
        .max_w(metrics::TOOLTIP_MAX_WIDTH)
        .p_2()
        .flex()
        .gap_2()
        .font_family(typography.ui_family.clone())
        .type_style(typography.sm())
        .text_color(colors.text_secondary);
    let lines = div().flex().flex_col().min_w_0().gap_0p5();
    let headline = |text: SharedString| {
        div()
            .type_style(typography.sm_medium())
            .text_color(colors.text_primary)
            .child(text)
    };
    let body = match shown {
        HoverCard::Item(item) => {
            let number = item.number;
            let place = format!("{} #{number}", item.repo);
            let place = match &item.author {
                Some(author) => format!("{place} · {}", author.login),
                None => place,
            };
            body.debug_selector(move || format!("hovercard-item-{number}"))
                .child(
                    div()
                        .flex_none()
                        .child(StateIcon::new(item_state(item.kind))),
                )
                .child(
                    lines
                        .child(headline(item.title.clone().into()))
                        .child(SharedString::from(place)),
                )
        }
        HoverCard::User(user) => {
            let login = user.login.clone();
            let mut avatar = Avatar::new(user.login.clone()).size(AvatarSize::Lg);
            if !user.avatar_url.is_empty() {
                avatar = avatar.image(SharedString::from(user.avatar_url.clone()));
            }
            let name = user.name.clone().filter(|name| !name.is_empty());
            let company = user.company.clone().filter(|company| !company.is_empty());
            // Without a display name the login is the headline.
            let login_line = name
                .is_some()
                .then(|| SharedString::from(user.login.clone()));
            let title = name.unwrap_or_else(|| user.login.clone());
            body.debug_selector(move || format!("hovercard-user-{login}"))
                .child(div().flex_none().child(avatar))
                .child(
                    lines
                        .child(headline(title.into()))
                        .children(login_line)
                        .children(company.map(SharedString::from)),
                )
        }
    };
    PopoverSurface::new().child(body).into_any_element()
}
