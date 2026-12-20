# Fonts

The interface font is Inter 4.1 and the code font is JetBrains Mono 2.304.
Both are licensed under the SIL Open Font License 1.1 with no Reserved Font Name, so subsetting is allowed.
The license texts are `Inter-OFL.txt` and `JetBrainsMono-OFL.txt`.

| File | Source |
| --- | --- |
| `Inter-Regular.ttf`, `Inter-Medium.ttf`, `Inter-SemiBold.ttf`, `Inter-Italic.ttf`, `Inter-SemiBoldItalic.ttf` | `extras/ttf/` in `Inter-4.1.zip` from github.com/rsms/inter/releases/tag/v4.1 |
| `JetBrainsMono-Regular.ttf`, `JetBrainsMono-Medium.ttf` | `fonts/ttf/` in `JetBrainsMono-2.304.zip` from github.com/JetBrains/JetBrainsMono/releases/tag/v2.304 |

Static instances are used because the Linux text system renders only the default instance of a variable font.
The two italic faces exist for Markdown emphasis: `*emphasis*` in body text (400) and in strong text and headings (600).
Without them the text system has no italic face to pick and emphasis renders upright.

## Subsetting

The files are subset to Latin (including Extended-A/B and Vietnamese), Greek, Cyrillic, punctuation, currency, letterlike symbols, arrows, mathematical operators, technical symbols, box drawing and geometric shapes.
The layout features the design uses are kept: `kern`, `calt`, `case`, `tnum`, `zero` and `cv05`, plus the defaults.
Subsetting takes the seven files from 2.64 MB to 1.55 MB (768 KB compressed).

The binary stores them DEFLATE-compressed (0.77 MB; the two italic faces add 0.24 MB to the stripped binary): `crates/lycoris-assets/build.rs` compresses them at build time and the crate inflates each font once, at start-up.
The files here stay uncompressed so they can be inspected and subset again.

The files were produced with fontTools 4.69.1 (`pyftsubset`):

```sh
U="U+0000-024F,U+02B0-036F,U+0370-03FF,U+0400-052F,U+1E00-1EFF,U+2000-206F,U+20A0-20CF,U+2100-214F,U+2190-21FF,U+2200-22FF,U+2300-23FF,U+2500-25FF,U+FFFD"
for w in Regular Medium SemiBold Italic SemiBoldItalic; do
  pyftsubset Inter-$w.ttf --unicodes="$U" --layout-features+=kern,calt,case,tnum,zero,cv05 --output-file=Inter-$w.ttf
done
for w in Regular Medium; do
  pyftsubset JetBrainsMono-$w.ttf --unicodes="$U" --layout-features+=kern,calt,zero --output-file=JetBrainsMono-$w.ttf
done
```
