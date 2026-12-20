//! The desktop's power saver, which holds background fetching while it is on
//! (`behaviour.pause_fetch_on_power_saver`).
//!
//! The state comes from the XDG desktop portal: the `power-saver-enabled` property of
//! `org.freedesktop.portal.PowerProfileMonitor`, read once and then followed through D-Bus
//! property-change signals. Nothing polls: between signals the watcher is parked on the
//! bus. [`watch_power_saver`] keeps [`PowerSaver`] up to date and tells the sync controller,
//! which drops its periodic fetch while the saver is on and starts it again afterwards
//! ([`SyncController::auto_fetch_pause`](crate::sync::SyncController::auto_fetch_pause)).
//! Without a portal, or with one that has no power profiles, the saver counts as off.
//!
//! `main` starts the watcher; tests leave it off and call [`PowerSaver::install`]
//! themselves, which is exactly what a signal does.

use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Global};

use crate::sync::SyncController;

/// Whether the desktop's power saver is on. Absent until the portal answered: off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerSaver(pub bool);

impl Global for PowerSaver {}

impl PowerSaver {
    /// Whether the power saver is on, as far as the desktop said.
    pub fn is_on(cx: &App) -> bool {
        cx.try_global::<PowerSaver>().is_some_and(|saver| saver.0)
    }

    /// Records the power saver's state and, when it changed, lets the sync controller hold
    /// or release background fetching. The watcher calls it on every portal report; tests
    /// call it in its place.
    pub fn install(self, cx: &mut App) {
        if PowerSaver::is_on(cx) == self.0 && cx.has_global::<PowerSaver>() {
            return;
        }
        cx.set_global(self);
        if let Some(controller) = SyncController::global(cx) {
            controller.update(cx, SyncController::refresh_auto_fetch);
        }
    }
}

/// The portal property that says whether the power saver is on.
const POWER_SAVER_ENABLED: &str = "power-saver-enabled";

/// Reads the desktop's power saver and follows its changes for the rest of the session.
pub fn watch_power_saver(cx: &mut App) {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded();
    cx.background_spawn(async move {
        if let Err(error) = listen(&sender).await {
            tracing::debug!(%error, "the desktop portal gives no power profile");
        }
    })
    .detach();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(on) = receiver.next().await {
            cx.update(|cx| PowerSaver(on).install(cx));
        }
    })
    .detach();
}

/// Sends the power saver's state now and on every change, until the portal or the app goes
/// away. It waits on the bus's property-change signal; there is no timer.
async fn listen(sender: &futures::channel::mpsc::UnboundedSender<bool>) -> ashpd::Result<()> {
    let monitor = ashpd::desktop::power_profile_monitor::PowerProfileMonitor::new().await?;
    // Subscribed before the first read, so a change between the two is not lost.
    let mut changes = monitor
        .receive_property_changed::<bool>(POWER_SAVER_ENABLED)
        .await;
    // An error here is a desktop without power profiles: off until it reports one.
    let initial = monitor.is_enabled().await.unwrap_or(false);
    if sender.unbounded_send(initial).is_err() {
        return Ok(());
    }
    while let Some(change) = changes.next().await {
        let Ok(on) = change.get().await else {
            continue;
        };
        if sender.unbounded_send(on).is_err() {
            break;
        }
    }
    Ok(())
}
