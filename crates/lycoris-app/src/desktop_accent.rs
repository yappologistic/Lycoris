//! The desktop's accent colour, for the "Follow desktop" accent setting.
//!
//! It comes from the XDG desktop portal: `org.freedesktop.appearance` `accent-color` on
//! `org.freedesktop.portal.Settings`, read once with `ReadOne` and then followed through
//! `SettingChanged`. The value is an sRGB triple in `0..=1`, and a channel out of that range
//! means the desktop has no accent. [`watch_desktop_accent`] keeps [`DesktopAccent`] up to
//! date and applies the appearance again when it changes. Without a portal, or with a portal
//! too old for the key, the desktop has no accent and "Follow desktop" shows azure.
//!
//! `main` starts the watcher; tests leave it off and call [`DesktopAccent::install`] themselves.

use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Global};
use lycoris_theme::AccentColor;

/// The desktop's accent colour, `None` while it has none (or none is known). Read by the
/// settings when the accent follows the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DesktopAccent(pub Option<AccentColor>);

impl Global for DesktopAccent {}

impl DesktopAccent {
    /// Installs this as the desktop's accent and applies the appearance again when it
    /// changed. The watcher calls it on every portal report; tests call it in its place.
    pub fn install(self, cx: &mut App) {
        if cx.try_global::<DesktopAccent>() != Some(&self) {
            cx.set_global(self);
            crate::settings::reapply_appearance(cx);
        }
    }
}

/// Reads the desktop's accent colour and follows its changes for the rest of the session.
pub fn watch_desktop_accent(cx: &mut App) {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded();
    cx.background_spawn(async move {
        if let Err(error) = listen(&sender).await {
            tracing::debug!(%error, "the desktop portal gives no accent colour");
        }
    })
    .detach();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(accent) = receiver.next().await {
            cx.update(|cx| DesktopAccent(accent).install(cx));
        }
    })
    .detach();
}

/// Sends the portal's accent now and on every change, until the portal or the app goes away.
async fn listen(
    sender: &futures::channel::mpsc::UnboundedSender<Option<AccentColor>>,
) -> ashpd::Result<()> {
    let settings = ashpd::desktop::settings::Settings::new().await?;
    let accent = |color: ashpd::desktop::Color| {
        AccentColor::from_srgb(color.red(), color.green(), color.blue())
    };
    // An error here is a portal without the key: no accent until it reports one.
    let initial = settings.accent_color().await.ok().and_then(accent);
    if sender.unbounded_send(initial).is_err() {
        return Ok(());
    }
    let mut changes = settings.receive_accent_color_changed().await?;
    while let Some(color) = changes.next().await {
        if sender.unbounded_send(accent(color)).is_err() {
            break;
        }
    }
    Ok(())
}
