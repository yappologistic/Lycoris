# Reaction emoji

The eight reactions GitHub offers (👍 👎 😄 🎉 😕 ❤️ 🚀 👀) as colour images, drawn in a comment's reaction row and its picker.
The interface fonts carry no colour emoji, and the fonts a desktop happens to have differ or are missing; these always draw the same.

They are from Noto Emoji (github.com/googlefonts/noto-emoji, tag `v2.042`), whose images are licensed under Apache-2.0 (see `LICENSE`, the file of that tag).
That tag is the last whose licence file is the Apache text the README names for the images.

| File | Source (`png/128/` of the tag) |
| --- | --- |
| `thumbs_up.png` | `emoji_u1f44d.png` |
| `thumbs_down.png` | `emoji_u1f44e.png` |
| `laugh.png` | `emoji_u1f604.png` |
| `hooray.png` | `emoji_u1f389.png` |
| `confused.png` | `emoji_u1f615.png` |
| `heart.png` | `emoji_u2764.png` |
| `rocket.png` | `emoji_u1f680.png` |
| `eyes.png` | `emoji_u1f440.png` |

Each is the upstream 128 px PNG scaled to 64 px, enough for a 16 px emoji on a display of four times the density (ImageMagick 7.1.2):

```sh
magick emoji_u1f44d.png -filter Lanczos -resize 64x64 -strip \
  -define png:compression-level=9 -define png:compression-filter=5 thumbs_up.png
```

Together they are 38.9 KB, and the binary embeds them as they are.
`crates/lycoris-assets` names them (`Emoji`); its tests check that every one is a 64 px PNG and that the set stays under 40 KB.
