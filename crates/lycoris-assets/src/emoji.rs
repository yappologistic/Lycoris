//! The reaction emoji as colour images (`assets/emoji/`, from Noto Emoji; see its README).

/// An emoji with a bundled colour image: the eight reactions GitHub offers. Add a variant
/// together with its 64 px PNG in `assets/emoji/`; the tests check that both exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Emoji {
    /// 👍
    ThumbsUp,
    /// 👎
    ThumbsDown,
    /// 😄
    Laugh,
    /// 🎉
    Hooray,
    /// 😕
    Confused,
    /// ❤️
    Heart,
    /// 🚀
    Rocket,
    /// 👀
    Eyes,
}

impl Emoji {
    /// Every emoji, in GitHub's order.
    pub const ALL: [Emoji; 8] = [
        Emoji::ThumbsUp,
        Emoji::ThumbsDown,
        Emoji::Laugh,
        Emoji::Hooray,
        Emoji::Confused,
        Emoji::Heart,
        Emoji::Rocket,
        Emoji::Eyes,
    ];

    /// The side of every image, in pixels.
    pub const SIDE: u32 = 64;

    /// The embedded path of its image, for [`load`](crate::load).
    pub const fn path(self) -> &'static str {
        match self {
            Emoji::ThumbsUp => "emoji/thumbs_up.png",
            Emoji::ThumbsDown => "emoji/thumbs_down.png",
            Emoji::Laugh => "emoji/laugh.png",
            Emoji::Hooray => "emoji/hooray.png",
            Emoji::Confused => "emoji/confused.png",
            Emoji::Heart => "emoji/heart.png",
            Emoji::Rocket => "emoji/rocket.png",
            Emoji::Eyes => "emoji/eyes.png",
        }
    }

    /// Its image: a PNG of [`Emoji::SIDE`] pixels a side.
    pub fn png(self) -> &'static [u8] {
        FILES
            .iter()
            .find(|(path, _)| *path == self.path())
            .map_or(&[], |(_, bytes)| *bytes)
    }
}

macro_rules! emoji_files {
    ($($name:literal),* $(,)?) => {
        &[$((
            concat!("emoji/", $name),
            include_bytes!(concat!("../../../assets/emoji/", $name)).as_slice(),
        )),*]
    };
}

/// Every embedded image by its path.
pub(crate) const FILES: &[(&str, &[u8])] = emoji_files![
    "thumbs_up.png",
    "thumbs_down.png",
    "laugh.png",
    "hooray.png",
    "confused.png",
    "heart.png",
    "rocket.png",
    "eyes.png",
];

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG's width and height, from its `IHDR`.
    fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.get(12..16) != Some(b"IHDR") {
            return None;
        }
        let side = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        Some((side(16)?, side(20)?))
    }

    #[test]
    fn every_emoji_is_an_embedded_png_of_the_stated_side() {
        assert_eq!(FILES.len(), Emoji::ALL.len());
        for emoji in Emoji::ALL {
            assert_eq!(
                png_size(emoji.png()),
                Some((Emoji::SIDE, Emoji::SIDE)),
                "{emoji:?} is not a {0} × {0} PNG",
                Emoji::SIDE
            );
            assert_eq!(crate::load(emoji.path()), Some(emoji.png()));
        }
    }

    /// The size the images were allowed when they were added.
    #[test]
    fn the_set_stays_within_its_size() {
        let total: usize = Emoji::ALL.iter().map(|emoji| emoji.png().len()).sum();
        assert!(total <= 40 * 1024, "{total} bytes of emoji");
    }

    #[test]
    fn no_two_emoji_share_an_image() {
        for (index, emoji) in Emoji::ALL.iter().enumerate() {
            for other in &Emoji::ALL[index + 1..] {
                assert_ne!(emoji.png(), other.png(), "{emoji:?} and {other:?}");
            }
        }
    }
}
