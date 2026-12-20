## What this changes

Form scripts now see two globals that XFA forms check before anything else:

- `xfa_version` (3.5) in every document;
- `xfa_installed` (`true`) only in documents with an XFA form.

On `main` neither exists, so an XFA form's version check decides the viewer is too old.

DA Form 31 (*Request and Authority for Leave*, a public blank form) is a real-world case, found while filling it. One of its document-level scripts begins:

```js
if (typeof(xfa_installed) == "undefined" || typeof(xfa_version) == "undefined" || xfa_version < 2.8)
```

When that test is true, the script alerts that the form "requires a newer version" and then calls `app.findComponent`, which PaperKit doesn't define. PaperKit runs document-level scripts before every script. So on `main`, every script in this form, down to `1 + 1` in the `js_run` console, raises that alert and then fails with `TypeError: not a callable function`.

No existing issue or PR (searched for xfa_installed and xfa_version).

### Where the values come from

The values come from black-box measurement in another viewer, with two synthetic files: a plain AcroForm and a one-field XFA form. Each prints `typeof` and the value of both globals.

| | plain form | XFA form |
|---|---|---|
| `xfa_version` | number, 3.5 | number, 3.5 |
| `xfa_installed` | undefined | boolean, `true` |

This branch gives the same four answers. A document counts as an XFA form when its AcroForm has an `/XFA` entry (`paperkit_xfa::xfa_shape`), so a form whose XFA was stripped reads as a plain form again.

## How you verified it

- [x] `cargo fmt --check`
- [x] clippy with `-D warnings` on the crates I changed (`paperkit-js`, `paperkit-engine`, plus `paperkit-automation`, which runs them)
- [x] tests pass on the crates I changed: 682 across those three crates
- [ ] `cargo xtask layers` and `cargo xtask assets`: not needed; `paperkit-engine` already depends on `paperkit-xfa`, and no asset changed

New tests, each seen failing with the fix reverted:

- `crates/js/src/tests.rs::an_xfa_form_sees_the_xfa_plugin_installed`: the version check passes and gives no alert.
- `crates/js/src/tests.rs::a_plain_form_sees_the_xfa_version_but_not_installed`: the check still alerts, as it does in the other viewer.
- `crates/engine/src/tests.rs::scripts_in_an_xfa_form_see_the_xfa_plugin_installed`: an XFA fixture and a plain form, through `Session::run_javascript`.

End to end, on DA 31 through `paperkit-cli run` with `js_run`:

| Script | `main` | This branch |
|---|---|---|
| `1 + 1` | the "requires a newer version" alert, then `TypeError: not a callable function` | `2`, no alert, no error |
| `typeof xfa_installed + ' ' + xfa_installed + ' ' + xfa_version` | the same alert and error | `boolean true 3.5` |

## Never-crash

- [x] No new `unwrap`/`expect`/`panic!`/`unreachable!`/`todo!` outside tests
- [x] No indexing, slicing or arithmetic on input
- [x] No `unsafe`
- [x] Not a crash fix

## Provenance

- [x] No asset from an Adobe product
- [x] No font files committed
- [x] No GPL/AGPL code copied in
- [x] Behaviour comes from black-box observation with synthetic files, not from reading another implementation's source
- [x] No new assets

## Security

- [x] `--root` confinement unchanged
- [x] MCP and the control channel unchanged
- [x] No new outbound network access

## Parity and reach

- [x] `parity/acrobat-features.toml`: `form.js-host` cites the new tests. Its notes now name the two globals and say `app.findComponent` is still missing.
- [x] Reachable headlessly: `js_run` and every form script see the globals
- [x] No documented behaviour changes

## Anything a reviewer should look at first

- **The value 3.5:** forms test for `xfa_version >= 2.8`, so any value from 2.8 up would pass. I used what the other viewer reports rather than choosing one.
- **`app.findComponent` is still missing:** it is only reached when the check fails, which now happens only in documents without XFA, as in the other viewer. It can follow separately.


<!-- This is an auto-generated comment: release notes by coderabbit.ai -->

<!-- coderabbit-ai-generated:v1 -->

## Summary by CodeRabbit

* **New Features**
  * JavaScript in PDF documents can now read `xfa_version`, which reports `3.5`.
  * Scripts can check `xfa_installed` to determine whether the document contains an XFA form. This value is available only in XFA documents.
* **Documentation**
  * Updated the documented JavaScript support details for XFA-related properties.

<!-- end of auto-generated comment: release notes by coderabbit.ai -->