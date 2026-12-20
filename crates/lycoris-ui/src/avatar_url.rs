//! Avatar addresses that ask for the size drawn.
//!
//! GitHub hands out avatar URLs without a size (REST: `…/u/9919?v=4`) or with whatever size a
//! query asked for (GraphQL: `…/u/9919?s=64&v=4`). Without a size the service answers with
//! the picture as uploaded, up to 460 pixels square: about 0.8 MiB once decoded, for a
//! picture drawn 20 pixels wide. [`sized`] rewrites the address so the service scales the
//! picture to the device pixels it is drawn at (`s=`), which keeps every decoded avatar a
//! few kibibytes and sharp on a high-density display.
//!
//! Only addresses known to take the parameter are changed: github.com's avatar service, an
//! Enterprise Server's `avatars.<host>` subdomain and its `/avatars/` path. Anything else (a
//! signed address, a picture from another service) is left as GitHub gave it.

/// github.com's avatar service.
const AVATAR_HOST: &str = "avatars.githubusercontent.com";
/// The subdomain a GitHub Enterprise Server with subdomain isolation serves avatars from.
const AVATAR_SUBDOMAIN: &str = "avatars.";
/// The path a GitHub Enterprise Server without subdomain isolation serves avatars under.
const AVATAR_PATH: &str = "avatars/";

/// `url` asking for a picture `px` device pixels square, or `None` when `url` is not an
/// avatar address that takes a size (see the module docs).
///
/// A size already in the address (`s` or `size`) is replaced where it stands and every other
/// parameter keeps its place, so an address that already asks for `px` comes back unchanged
/// and the avatar cache, keyed by address, is not asked twice for one picture.
pub(crate) fn sized(url: &str, px: u32) -> Option<String> {
    if url.contains('#') {
        return None;
    }
    let (location, query) = match url.split_once('?') {
        Some((location, query)) => (location, query),
        None => (url, ""),
    };
    let (host, path) = location
        .strip_prefix("https://")?
        .split_once('/')
        .unwrap_or_default();
    let serves_avatars = host.eq_ignore_ascii_case(AVATAR_HOST)
        || host.starts_with(AVATAR_SUBDOMAIN)
        || path.starts_with(AVATAR_PATH);
    if !serves_avatars || path.is_empty() {
        return None;
    }
    let size = format!("s={px}");
    let mut sized = false;
    let mut parameters: Vec<&str> = Vec::new();
    for parameter in query.split('&').filter(|parameter| !parameter.is_empty()) {
        let name = parameter.split('=').next().unwrap_or_default();
        if name == "s" || name == "size" {
            if !sized {
                parameters.push(&size);
                sized = true;
            }
        } else {
            parameters.push(parameter);
        }
    }
    if !sized {
        parameters.push(&size);
    }
    Some(format!("{location}?{}", parameters.join("&")))
}

/// The device pixels a picture `side` logical pixels square covers at `scale`, rounded up so
/// the picture is never stretched.
pub(crate) fn device_pixels(side: gpui::Pixels, scale: f32) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "an avatar is a few dozen positive pixels"
    )]
    let px = (f32::from(side) * scale).ceil().max(1.0) as u32;
    px
}

#[cfg(test)]
mod tests {
    use super::{device_pixels, sized};

    #[test]
    fn an_unsized_avatar_asks_for_the_size_drawn() {
        assert_eq!(
            sized("https://avatars.githubusercontent.com/u/9919?v=4", 40).as_deref(),
            Some("https://avatars.githubusercontent.com/u/9919?v=4&s=40")
        );
        assert_eq!(
            sized("https://avatars.githubusercontent.com/in/15368", 32).as_deref(),
            Some("https://avatars.githubusercontent.com/in/15368?s=32")
        );
    }

    #[test]
    fn a_size_in_the_address_is_replaced_where_it_stands() {
        assert_eq!(
            sized("https://avatars.githubusercontent.com/u/9919?s=64&v=4", 40).as_deref(),
            Some("https://avatars.githubusercontent.com/u/9919?s=40&v=4")
        );
        assert_eq!(
            sized(
                "https://avatars.githubusercontent.com/u/9919?size=460&v=4&s=9",
                48
            )
            .as_deref(),
            Some("https://avatars.githubusercontent.com/u/9919?s=48&v=4")
        );
        // Already the size drawn: the same address, so nothing is fetched twice.
        let asked = "https://avatars.githubusercontent.com/u/e?email=octo%40example.com&s=32";
        assert_eq!(sized(asked, 32).as_deref(), Some(asked));
    }

    #[test]
    fn an_enterprise_server_serves_sized_avatars_too() {
        assert_eq!(
            sized("https://ghe.example.com/avatars/u/7?", 40).as_deref(),
            Some("https://ghe.example.com/avatars/u/7?s=40")
        );
        assert_eq!(
            sized("https://avatars.ghe.example.com/u/7?v=4", 40).as_deref(),
            Some("https://avatars.ghe.example.com/u/7?v=4&s=40")
        );
    }

    #[test]
    fn other_addresses_are_left_alone() {
        for url in [
            "https://private-avatars.githubusercontent.com/u/1?jwt=abc",
            "https://example.com/picture.png",
            "https://avatars.githubusercontent.com",
            "http://avatars.githubusercontent.com/u/1",
            "https://avatars.githubusercontent.com/u/1?v=4#top",
            "icons/ui/user.svg",
        ] {
            assert_eq!(sized(url, 40), None, "{url}");
        }
    }

    #[test]
    fn device_pixels_round_up() {
        assert_eq!(device_pixels(gpui::px(20.), 1.0), 20);
        assert_eq!(device_pixels(gpui::px(20.), 1.25), 25);
        assert_eq!(device_pixels(gpui::px(16.), 1.3), 21);
        assert_eq!(device_pixels(gpui::px(24.), 2.0), 48);
    }
}
