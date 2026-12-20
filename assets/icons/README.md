# App icon

The Lycoris app icon is a red spider lily (*Lycoris radiata*) seen from the side. A
leafless stem carries a ring of recurved, rolled-back tepals, and long stamens arch up
and out of the ring. The flower sits on a near-black tile with continuous-curvature
corners. The icon is for the operating system only: launcher, taskbar and window icon.
The application UI never shows it.

| File | Use |
| --- | --- |
| `lycoris.svg` | Main artwork, 48 px and up. Installed as `hicolor/scalable/apps/dev.lycoris.Lycoris.svg`. |
| `lycoris-small.svg` | 24 and 32 px: larger tile, seven heavier stamens, no depth layer. |
| `lycoris-16.svg` | 16 px: five stamens with large anthers. |
| `lycoris-symbolic.svg` | Single-colour 16×16 icon for panels and trays (recolourable). Installed as `hicolor/symbolic/apps/dev.lycoris.Lycoris-symbolic.svg`. |

`hicolor/` mirrors the layout of `$prefix/share/icons/hicolor` (freedesktop Icon Theme
Specification). Its PNGs are rendered from the SVGs above:

```sh
for s in 16 24 32 48 64 128 256 512; do
  src=lycoris.svg; [ $s -le 32 ] && src=lycoris-small.svg; [ $s -le 16 ] && src=lycoris-16.svg
  rsvg-convert -w $s -h $s $src -o hicolor/${s}x${s}/apps/dev.lycoris.Lycoris.png
done
```

The SVGs use only paths, circles and linear/radial gradients. They contain no filters,
masks, clip paths or embedded images, so librsvg and QtSvg render them the same way.

The desktop entry is `../linux/dev.lycoris.Lycoris.desktop`. Its `Icon=` and
`StartupWMClass=` match the app ID `dev.lycoris.Lycoris`, which the application must
also set as its window app ID (Wayland `app_id`, X11 `WM_CLASS`).
