//! What the font settings need from the desktop: the desktop's interface and monospace
//! fonts and which installed families are monospaced.
//!
//! The desktop fonts come from the Settings portal (`org.gnome.desktop.interface`
//! `font-name` / `monospace-font-name`, then KDE's `kdeglobals` `font` / `fixed`), falling
//! back to fontconfig (`fc-match sans-serif` / `monospace`). Monospaced families come from
//! `fc-list :spacing=100`. Both run through `ToolCommand` on the background executor, only
//! when something needs them: a font setting of "desktop", or a font picker opening.
//!
//! [`FontQueries`] is the global that runs the lookups, so tests install fixed answers and
//! never ask the real desktop. It can also fix the installed families
//! ([`installed_families`]), which the test platform's text system does not list.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::{App, AppContext as _, Global, SharedString, Task};
use lycoris_git::{Interrupt, ToolCommand};

/// Which font a setting is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontRole {
    /// The interface font.
    Interface,
    /// The code font: diffs, hashes, logs.
    Code,
}

/// The desktop's fonts, as family names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopFonts {
    /// The interface font ("Google Sans Flex").
    pub interface: Option<String>,
    /// The monospace font ("Adwaita Mono").
    pub monospace: Option<String>,
}

impl DesktopFonts {
    /// The family for `role`.
    pub fn family(&self, role: FontRole) -> Option<&str> {
        match role {
            FontRole::Interface => self.interface.as_deref(),
            FontRole::Code => self.monospace.as_deref(),
        }
    }
}

type DesktopQuery = Arc<dyn Fn() -> DesktopFonts + Send + Sync>;
type MonospaceQuery = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// How the desktop fonts and the monospaced families are looked up. A GPUI global; the
/// default asks the desktop, [`FontQueries::fixed`] answers from memory (tests).
#[derive(Clone)]
pub struct FontQueries {
    desktop: DesktopQuery,
    monospace: MonospaceQuery,
    /// The installed families, when they are fixed instead of asked of the text system.
    installed: Option<Arc<Vec<String>>>,
}

impl std::fmt::Debug for FontQueries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontQueries").finish_non_exhaustive()
    }
}

impl Default for FontQueries {
    fn default() -> Self {
        Self {
            desktop: Arc::new(read_desktop_fonts),
            monospace: Arc::new(read_monospace_families),
            installed: None,
        }
    }
}

impl FontQueries {
    /// Queries that answer `desktop` and `monospace` without asking the system.
    pub fn fixed(desktop: DesktopFonts, monospace: Vec<String>) -> FontQueries {
        FontQueries {
            desktop: Arc::new(move || desktop.clone()),
            monospace: Arc::new(move || monospace.clone()),
            installed: None,
        }
    }

    /// The same queries, answering `families` as the installed font families instead of
    /// asking the text system (the test platform's has none).
    #[must_use]
    pub fn with_installed(mut self, families: Vec<String>) -> FontQueries {
        self.installed = Some(Arc::new(families));
        self
    }
}

/// Every installed font family, once known: the fixed list of
/// [`FontQueries::with_installed`], or the text system's.
///
/// The text system's list is read once per session and kept (it cannot change while the app
/// runs). It is read on the background executor, because it waits for the scan of the system
/// fonts, which start-up leaves to a background thread: the first call starts the read and
/// returns `None`; when the list arrives the appearance is applied again, so a font setting
/// that names a family picks it up, and every window redraws.
pub fn installed_families(cx: &mut App) -> Option<Arc<Vec<String>>> {
    if let Some(fixed) = cx
        .try_global::<FontQueries>()
        .and_then(|queries| queries.installed.clone())
    {
        return Some(fixed);
    }
    match &cx.default_global::<FontFacts>().installed {
        Lookup::Done(families) => return Some(families.clone()),
        Lookup::Running { .. } => return None,
        Lookup::NotStarted => {}
    }
    let text_system = cx.text_system().clone();
    let read = cx.background_spawn(async move { text_system.all_font_names() });
    let task = cx.spawn(async move |cx| {
        let families = Arc::new(read.await);
        cx.update(|cx| {
            cx.default_global::<FontFacts>().installed = Lookup::Done(families);
            crate::settings::reapply_appearance(cx);
            cx.refresh_windows();
        });
    });
    cx.default_global::<FontFacts>().installed = Lookup::Running { _task: task };
    None
}

impl Global for FontQueries {}

/// What is known about the desktop fonts and the monospaced families. A GPUI global.
#[derive(Default)]
struct FontFacts {
    desktop: Lookup<DesktopFonts>,
    monospace: Lookup<Arc<HashSet<SharedString>>>,
    installed: Lookup<Arc<Vec<String>>>,
}

impl Global for FontFacts {}

/// One lookup: not started, running (its task kept here), or done.
#[derive(Default)]
enum Lookup<T> {
    /// Nothing asked for it yet.
    #[default]
    NotStarted,
    /// Running; the task is held so the lookup keeps going.
    Running { _task: Task<()> },
    /// The answer.
    Done(T),
}

/// The desktop fonts, once read. The first call starts reading them in the background;
/// when they arrive the appearance is applied again, so a "desktop" font setting picks them
/// up, and every window redraws.
pub fn desktop_fonts(cx: &mut App) -> Option<DesktopFonts> {
    let facts = cx.default_global::<FontFacts>();
    match &facts.desktop {
        Lookup::Done(fonts) => return Some(fonts.clone()),
        Lookup::Running { .. } => return None,
        Lookup::NotStarted => {}
    }
    let query = cx.default_global::<FontQueries>().desktop.clone();
    let read = cx.background_spawn(async move { query() });
    let task = cx.spawn(async move |cx| {
        let fonts = read.await;
        cx.update(|cx| {
            cx.default_global::<FontFacts>().desktop = Lookup::Done(fonts);
            crate::settings::reapply_appearance(cx);
            cx.refresh_windows();
        });
    });
    cx.default_global::<FontFacts>().desktop = Lookup::Running { _task: task };
    None
}

/// The monospaced families, once read; the first call starts reading them.
pub fn monospace_families(cx: &mut App) -> Option<Arc<HashSet<SharedString>>> {
    let facts = cx.default_global::<FontFacts>();
    match &facts.monospace {
        Lookup::Done(families) => return Some(families.clone()),
        Lookup::Running { .. } => return None,
        Lookup::NotStarted => {}
    }
    let query = cx.default_global::<FontQueries>().monospace.clone();
    let read = cx.background_spawn(async move { query() });
    let task = cx.spawn(async move |cx| {
        let families: HashSet<SharedString> = read.await.into_iter().map(Into::into).collect();
        cx.update(|cx| {
            cx.default_global::<FontFacts>().monospace = Lookup::Done(Arc::new(families));
            cx.refresh_windows();
        });
    });
    cx.default_global::<FontFacts>().monospace = Lookup::Running { _task: task };
    None
}

/// Asks the desktop for its fonts. Blocks; run it on the background executor.
fn read_desktop_fonts() -> DesktopFonts {
    DesktopFonts {
        interface: portal_font("org.gnome.desktop.interface", "font-name")
            .or_else(|| portal_font("org.kde.kdeglobals.General", "font"))
            .or_else(|| fontconfig_family("sans-serif")),
        monospace: portal_font("org.gnome.desktop.interface", "monospace-font-name")
            .or_else(|| portal_font("org.kde.kdeglobals.General", "fixed"))
            .or_else(|| fontconfig_family("monospace")),
    }
}

/// One font setting from the Settings portal, as a family name.
fn portal_font(namespace: &str, key: &str) -> Option<String> {
    let output = ToolCommand::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.Settings.ReadOne",
            namespace,
            key,
        ])
        .run(&Interrupt::new())
        .ok()?
        .ensure_success()
        .ok()?;
    let reply = String::from_utf8_lossy(&output.stdout);
    family_from_description(gvariant_string(&reply)?)
}

/// The family fontconfig picks for `pattern`.
fn fontconfig_family(pattern: &str) -> Option<String> {
    let output = ToolCommand::new("fc-match")
        .args([pattern, "--format=%{family}"])
        .run(&Interrupt::new())
        .ok()?
        .ensure_success()
        .ok()?;
    let family = String::from_utf8_lossy(&output.stdout);
    // fontconfig lists every name of the family, comma-separated; the first is the main one.
    let first = family.split(',').next()?.trim();
    (!first.is_empty()).then(|| first.to_owned())
}

/// Every monospaced family fontconfig knows. Blocks; run it on the background executor.
fn read_monospace_families() -> Vec<String> {
    let Some(output) = ToolCommand::new("fc-list")
        .args([":spacing=100", "family"])
        .run(&Interrupt::new())
        .ok()
        .and_then(|output| output.ensure_success().ok())
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .filter(|family| !family.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The string inside a `gdbus` reply such as `(<'Google Sans Flex 11'>,)` or, from portals
/// without `ReadOne`, `(<<'Cantarell 11'>>,)`.
fn gvariant_string(reply: &str) -> Option<&str> {
    let start = reply.find('\'')? + 1;
    let end = reply.rfind('\'')?;
    reply.get(start..end).filter(|text| !text.is_empty())
}

/// Style and weight words a Pango font description may carry after the family.
const STYLE_WORDS: &[&str] = &[
    "thin",
    "ultra-light",
    "extra-light",
    "light",
    "semi-light",
    "demi-light",
    "book",
    "regular",
    "normal",
    "medium",
    "semi-bold",
    "demi-bold",
    "bold",
    "ultra-bold",
    "extra-bold",
    "heavy",
    "black",
    "italic",
    "oblique",
    "condensed",
    "semi-condensed",
    "expanded",
    "small-caps",
];

/// The family in a font description: Pango's `"Google Sans Flex Bold 11"` (family list,
/// style words, size) or KDE's `"Noto Sans,10,-1,5,50,0,0,0,0,0"`.
fn family_from_description(description: &str) -> Option<String> {
    let family = description.split(',').next()?.trim();
    let mut words: Vec<&str> = family.split_whitespace().collect();
    // The size comes last ("11", "10.5", "11px"), then style words before it.
    if words
        .last()
        .is_some_and(|word| word.trim_end_matches("px").parse::<f32>().is_ok())
    {
        words.pop();
    }
    while words.len() > 1
        && words
            .last()
            .is_some_and(|word| STYLE_WORDS.contains(&word.to_ascii_lowercase().as_str()))
    {
        words.pop();
    }
    (!words.is_empty()).then(|| words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdbus_replies_unwrap_to_their_string() {
        assert_eq!(
            gvariant_string("(<'Google Sans Flex 11'>,)\n"),
            Some("Google Sans Flex 11")
        );
        assert_eq!(
            gvariant_string("(<<'Cantarell 11'>>,)"),
            Some("Cantarell 11")
        );
        assert_eq!(gvariant_string("(<''>,)"), None);
        assert_eq!(gvariant_string("Error: no such key"), None);
    }

    #[test]
    fn pango_descriptions_lose_size_and_style() {
        let family = |description| family_from_description(description);
        assert_eq!(
            family("Google Sans Flex 11").as_deref(),
            Some("Google Sans Flex")
        );
        assert_eq!(family("Adwaita Mono 10.5").as_deref(), Some("Adwaita Mono"));
        assert_eq!(
            family("Inter Semi-Bold Italic 12").as_deref(),
            Some("Inter")
        );
        assert_eq!(
            family("Cantarell, Noto Sans 11").as_deref(),
            Some("Cantarell")
        );
        assert_eq!(
            family("Source Code Pro").as_deref(),
            Some("Source Code Pro")
        );
        // A family named only by a style word keeps it.
        assert_eq!(family("Black 11").as_deref(), Some("Black"));
    }

    #[test]
    fn kde_descriptions_keep_the_family() {
        assert_eq!(
            family_from_description("Noto Sans,10,-1,5,50,0,0,0,0,0").as_deref(),
            Some("Noto Sans")
        );
        assert_eq!(family_from_description(" ,10"), None);
    }
}
