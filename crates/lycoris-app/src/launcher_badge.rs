//! App-icon unread badge: emits `com.canonical.Unity.LauncherEntry`
//! `Update` signals over the D-Bus session bus whenever the Inbox's unread count changes.
//!
//! KDE Plasma, Plank and GNOME dock extensions show the count on the launcher icon; desktops
//! without a listener ignore the signal.
//!
//! # When a signal is sent
//!
//! - **The count changed**: nothing is sent while the unread count is unchanged.
//! - **A dock started** ([`LauncherBus::dock_started`]): a dock that starts after Lycoris
//!   (a shell restart, a panel added) knows no count, so a non-zero count is sent again. Docks
//!   that implement the launcher API take the bus name [`DOCK_NAME`] so that applications can
//!   tell; the session bus reports its new owner (`NameOwnerChanged`), which costs no
//!   wake-up while nothing changes. Which docks take the name was not verified against their
//!   sources here; one that does not simply shows the count at the next change.
//! - **Lycoris quits** with a count showing: a zero is sent, so the icon of an app that is
//!   not running carries no badge. GPUI gives quit handlers 200 ms; the signal is one write
//!   on a connection that is already open.
//!
//! # Threading and failure
//!
//! D-Bus I/O runs on the background executor; the UI thread only queues a count. A bus that
//! is missing or refuses is logged once at debug level and never shown: the badge is an
//! extra. The connection is made at the first signal and made again after a failed one.
//!
//! A launch starts it over [`session_bus`] ([`crate::launch::start`]); tests pass a mock
//! [`LauncherBus`] to [`watch_launcher_badge_with`] instead of touching the real session bus.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AppContext as _, Global, Subscription, Task};

use crate::screens::inbox;

/// The D-Bus interface of the launcher-entry specification.
pub const INTERFACE: &str = "com.canonical.Unity.LauncherEntry";
/// The D-Bus signal name.
pub const SIGNAL: &str = "Update";
/// The D-Bus object path emitted from.
pub const OBJECT_PATH: &str = "/dev/lycoris/Lycoris";
/// The desktop-entry URI matching [`crate::APP_ID`].
pub const APP_URI: &str = "application://dev.lycoris.Lycoris.desktop";
/// The bus name a dock that shows launcher entries owns (module docs).
pub const DOCK_NAME: &str = "com.canonical.Unity";

/// One `com.canonical.Unity.LauncherEntry.Update` signal payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadgeUpdate {
    /// `application://<desktop-id>.desktop`.
    pub app_uri: &'static str,
    /// Unread count as a signed 64-bit integer (`x` in D-Bus signature `a{sv}`).
    pub count: i64,
    /// Whether the badge is shown (`count > 0`).
    pub count_visible: bool,
}

impl BadgeUpdate {
    /// Builds the payload for `unread` Inbox threads.
    pub fn from_unread(unread: usize) -> BadgeUpdate {
        BadgeUpdate {
            app_uri: APP_URI,
            count: i64::try_from(unread).unwrap_or(i64::MAX),
            count_visible: unread > 0,
        }
    }

    /// The signal's body as the specification has it: the application URI, then the
    /// properties `count` (`x`) and `count-visible` (`b`) in an `a{sv}` (signature `sa{sv}`).
    pub fn signal_body(
        &self,
    ) -> (
        &'static str,
        HashMap<&'static str, zbus::zvariant::Value<'static>>,
    ) {
        let mut properties = HashMap::with_capacity(2);
        properties.insert("count", zbus::zvariant::Value::I64(self.count));
        properties.insert(
            "count-visible",
            zbus::zvariant::Value::Bool(self.count_visible),
        );
        (self.app_uri, properties)
    }
}

/// Sink for launcher-entry signals: the session D-Bus connection in production, a mock in tests.
pub trait LauncherBus: Send + Sync + 'static {
    /// Emits `update` on the bus.
    fn emit(&self, update: BadgeUpdate) -> BoxFuture<'static, Result<(), String>>;

    /// Yields once each time a dock that shows launcher entries starts (module docs). The
    /// default never yields.
    fn dock_started(&self) -> BoxStream<'static, ()> {
        futures::stream::pending().boxed()
    }
}

/// Sends `Update` signals over the desktop's D-Bus session bus (`zbus`).
#[derive(Clone, Debug, Default)]
struct SessionBus {
    /// The connection once made; emptied by a failed send so the next one connects again.
    connection: Arc<futures::lock::Mutex<Option<zbus::Connection>>>,
}

impl SessionBus {
    /// The session bus connection, made at first use.
    async fn connection(&self) -> Result<zbus::Connection, String> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref() {
            return Ok(connection.clone());
        }
        let connection = zbus::Connection::session()
            .await
            .map_err(|error| error.to_string())?;
        *slot = Some(connection.clone());
        Ok(connection)
    }

    async fn send(&self, update: BadgeUpdate) -> Result<(), String> {
        let connection = self.connection().await?;
        let sent = connection
            .emit_signal(
                None::<zbus::names::BusName<'_>>,
                OBJECT_PATH,
                INTERFACE,
                SIGNAL,
                &update.signal_body(),
            )
            .await;
        if sent.is_err() {
            // The bus went away (a session restart): connect again at the next signal.
            *self.connection.lock().await = None;
        }
        sent.map_err(|error| error.to_string())
    }

    /// The bus's reports that [`DOCK_NAME`] got an owner; ends at once when the bus cannot
    /// be asked.
    async fn dock_owners(self) -> Option<BoxStream<'static, ()>> {
        let connection = self.connection().await.ok()?;
        let bus = zbus::fdo::DBusProxy::new(&connection).await.ok()?;
        let changes = bus
            .receive_name_owner_changed_with_args(&[(0, DOCK_NAME)])
            .await
            .ok()?;
        Some(
            changes
                .filter_map(|change| async move {
                    let owned = change.args().ok()?.new_owner().is_some();
                    owned.then_some(())
                })
                .boxed(),
        )
    }
}

impl LauncherBus for SessionBus {
    fn emit(&self, update: BadgeUpdate) -> BoxFuture<'static, Result<(), String>> {
        let bus = self.clone();
        async move { bus.send(update).await }.boxed()
    }

    fn dock_started(&self) -> BoxStream<'static, ()> {
        futures::stream::once(self.clone().dock_owners())
            .filter_map(|owners| async move { owners })
            .flatten()
            .boxed()
    }
}

/// Orders the signals of the sender task and of the quit handler: held across each send,
/// and `true` once the quit handler has sent its zero, after which nothing more is sent.
type Gate = Arc<futures::lock::Mutex<bool>>;

/// Holds the active Inbox observer and background sender task.
struct LauncherBadgeState {
    last_sent: Option<usize>,
    sender: futures::channel::mpsc::UnboundedSender<BadgeUpdate>,
    _inbox: Option<Subscription>,
    _quit: Subscription,
    _task: Task<()>,
}

impl Global for LauncherBadgeState {}

/// The desktop's D-Bus session bus as a [`LauncherBus`]; it connects at the first signal.
pub fn session_bus() -> Arc<dyn LauncherBus> {
    Arc::new(SessionBus::default())
}

/// Starts observing the Inbox unread count and emitting `com.canonical.Unity.LauncherEntry`
/// `Update` signals on the session bus (module docs).
pub fn watch_launcher_badge(cx: &mut App) {
    watch_launcher_badge_with(session_bus(), cx);
}

/// Like [`watch_launcher_badge`], sending signals through `bus` (tests).
pub fn watch_launcher_badge_with(bus: Arc<dyn LauncherBus>, cx: &mut App) {
    let (sender, receiver) = futures::channel::mpsc::unbounded::<BadgeUpdate>();
    let gate = Gate::default();
    let task = cx.background_spawn(send_updates(bus.clone(), receiver, gate.clone()));
    let quit = cx.on_app_quit(move |cx| {
        let showing = cx
            .try_global::<LauncherBadgeState>()
            .and_then(|state| state.last_sent)
            .is_some_and(|unread| unread > 0);
        let (bus, gate) = (bus.clone(), gate.clone());
        async move {
            let mut closed = gate.lock().await;
            *closed = true;
            if showing && let Err(error) = bus.emit(BadgeUpdate::from_unread(0)).await {
                tracing::debug!(%error, "couldn't clear the launcher badge at quit");
            }
        }
    });

    let initial = inbox::unread_count(cx);
    if initial > 0 {
        let _ = sender.unbounded_send(BadgeUpdate::from_unread(initial));
    }
    let subscription = inbox::model(cx).map(|inbox| {
        cx.observe(&inbox, |inbox, cx| {
            let unread = inbox.read(cx).unread_count();
            report_unread(unread, cx);
        })
    });
    cx.set_global(LauncherBadgeState {
        last_sent: Some(initial),
        sender,
        _inbox: subscription,
        _quit: quit,
        _task: task,
    });
}

/// The sender task: emits each queued update, and the last one again when a dock starts
/// while a count shows. A failing bus is logged once.
async fn send_updates(
    bus: Arc<dyn LauncherBus>,
    mut updates: futures::channel::mpsc::UnboundedReceiver<BadgeUpdate>,
    gate: Gate,
) {
    let mut docks = bus.dock_started().fuse();
    let mut last: Option<BadgeUpdate> = None;
    let mut logged_error = false;
    loop {
        let update = futures::select_biased! {
            update = updates.next() => match update {
                Some(update) => {
                    last = Some(update.clone());
                    update
                }
                None => break,
            },
            started = docks.next() => match (started, &last) {
                (Some(()), Some(last)) if last.count_visible => last.clone(),
                _ => continue,
            },
            complete => break,
        };
        let closed = gate.lock().await;
        if *closed {
            break;
        }
        if let Err(error) = bus.emit(update).await
            && !logged_error
        {
            tracing::debug!(%error, "launcher badge unavailable on the session bus");
            logged_error = true;
        }
    }
}

/// Emits a signal only when `unread` differs from the last count sent.
pub fn report_unread(unread: usize, cx: &mut App) {
    if !cx.has_global::<LauncherBadgeState>() {
        return;
    }
    let state = cx.global_mut::<LauncherBadgeState>();
    if state.last_sent == Some(unread) {
        return;
    }
    state.last_sent = Some(unread);
    let _ = state
        .sender
        .unbounded_send(BadgeUpdate::from_unread(unread));
}

#[cfg(test)]
mod tests {
    use zbus::zvariant::{DynamicType as _, Value};

    use super::*;

    #[test]
    fn badge_update_maps_zero_and_positive_counts() {
        assert_eq!(
            BadgeUpdate::from_unread(0),
            BadgeUpdate {
                app_uri: APP_URI,
                count: 0,
                count_visible: false,
            }
        );
        assert_eq!(
            BadgeUpdate::from_unread(7),
            BadgeUpdate {
                app_uri: APP_URI,
                count: 7,
                count_visible: true,
            }
        );
    }

    /// The signal's body is what docks read: `(s, a{sv})` with `count` as a 64-bit integer
    /// and `count-visible` as a boolean, under exactly those keys.
    #[test]
    fn the_signal_body_is_the_uri_and_the_two_properties_docks_read() {
        let body = BadgeUpdate::from_unread(7).signal_body();
        assert_eq!(body.signature().to_string(), "(sa{sv})");
        let (uri, properties) = body;
        assert_eq!(uri, "application://dev.lycoris.Lycoris.desktop");
        assert_eq!(properties.len(), 2);
        assert_eq!(properties.get("count"), Some(&Value::I64(7)));
        assert_eq!(properties.get("count-visible"), Some(&Value::Bool(true)));

        let (_, cleared) = BadgeUpdate::from_unread(0).signal_body();
        assert_eq!(cleared.get("count"), Some(&Value::I64(0)));
        assert_eq!(cleared.get("count-visible"), Some(&Value::Bool(false)));
    }
}
