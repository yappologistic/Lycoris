//! The desktop's "reduce motion" setting, which every transition of the app follows.
//!
//! It comes from the XDG desktop portal (`org.freedesktop.portal.Settings`), read once and then
//! followed through `SettingChanged`: `org.freedesktop.appearance` `reduced-motion`, and
//! GNOME's `org.gnome.desktop.interface` `enable-animations`, which desktops without the first
//! key still report. Either one asks for less motion. [`watch_reduced_motion`] hands the answer
//! to GPUI (`App::set_reduce_motion`), which draws every window again when it changes. Without
//! a portal, or with one that knows neither key, the app moves.
//!
//! `main` starts the watcher; tests leave it off and set GPUI's flag themselves.

use ashpd::desktop::settings::{ReducedMotion, Settings};
use futures::{StreamExt as _, channel::mpsc::UnboundedSender, stream};
use gpui::{App, AppContext as _, AsyncApp};

/// GNOME's settings of its interface, which its portal passes on.
const GNOME_INTERFACE: &str = "org.gnome.desktop.interface";
/// Whether GNOME animates. Off is its "Reduce Animation" switch.
const ENABLE_ANIMATIONS: &str = "enable-animations";

/// What the desktop last said, by key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reported {
    /// `reduced-motion` asks for less.
    reduced: bool,
    /// `enable-animations`; on when the desktop does not say.
    animations: bool,
}

impl Default for Reported {
    fn default() -> Self {
        Self {
            reduced: false,
            animations: true,
        }
    }
}

/// One key's new value.
#[derive(Clone, Copy, Debug)]
enum Change {
    Reduced(bool),
    Animations(bool),
}

impl Reported {
    fn apply(&mut self, change: Change) {
        match change {
            Change::Reduced(reduced) => self.reduced = reduced,
            Change::Animations(animations) => self.animations = animations,
        }
    }

    /// Whether the app keeps still.
    fn reduce(self) -> bool {
        self.reduced || !self.animations
    }
}

/// Reads the desktop's setting and follows its changes for the rest of the session.
pub fn watch_reduced_motion(cx: &mut App) {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded();
    cx.background_spawn(async move {
        if let Err(error) = listen(&sender).await {
            tracing::debug!(%error, "the desktop portal gives no motion setting");
        }
    })
    .detach();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(reduce) = receiver.next().await {
            tracing::debug!(reduce, "the desktop's motion setting");
            cx.update(|cx| cx.set_reduce_motion(reduce));
        }
    })
    .detach();
}

/// Sends whether to keep still, now and on every change, until the portal or the app goes away.
async fn listen(sender: &UnboundedSender<bool>) -> ashpd::Result<()> {
    let settings = Settings::new().await?;
    // Followed before the first read, so that a change between the two is not lost.
    let reduced = settings
        .receive_reduced_motion_changed()
        .await?
        .map(|value| Change::Reduced(value == ReducedMotion::ReducedMotion));
    let animations = settings
        .receive_setting_changed_with_args::<bool>(GNOME_INTERFACE, ENABLE_ANIMATIONS)
        .await?
        .filter_map(|value| async move { value.ok().map(Change::Animations) });
    let mut changes = stream::select(reduced.boxed(), animations.boxed());

    // An error here is a portal without the key, which then says nothing.
    let mut reported = Reported {
        reduced: settings
            .reduced_motion()
            .await
            .is_ok_and(|value| value == ReducedMotion::ReducedMotion),
        animations: settings
            .read::<bool>(GNOME_INTERFACE, ENABLE_ANIMATIONS)
            .await
            .unwrap_or(true),
    };
    let mut open = sender.unbounded_send(reported.reduce()).is_ok();
    while open && let Some(change) = changes.next().await {
        reported.apply(change);
        open = sender.unbounded_send(reported.reduce()).is_ok();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_key_asks_for_less_motion() {
        let mut reported = Reported::default();
        assert!(!reported.reduce(), "a silent desktop moves");
        reported.apply(Change::Animations(false));
        assert!(reported.reduce());
        reported.apply(Change::Reduced(true));
        reported.apply(Change::Animations(true));
        assert!(reported.reduce(), "the other key still asks");
        reported.apply(Change::Reduced(false));
        assert!(!reported.reduce());
    }
}
