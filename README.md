# OneIDE

OneIDE is a code and writing editor tailored to my needs.

**OneIDE is still in development. Releases are on hold for now.**

## Diff

- 🟢 The Tools panel can hold terminal tabs and the Git Graph. You can also open the graph in an editor tab.
- 🟢 The Terminal and Git Graph buttons switch to their respective tabs. Clicking the active button hides the dock and returns focus to the editor. Reopening it brings back the same tab.
- 🟢 The Terminal button reuses an existing shell across split panes and starts one when needed. You can open the Git Graph without starting a shell.
- 🟢 Title bar labels and dock buttons are larger. On Linux, the title bar also has a minimum height of 45 pixels.
- 🔴 Removed the Collab panel and OneIDE’s built-in calls, project and screen sharing, channel notes, contacts, and collaboration notifications.
- 🔴 Removed the top-right Sign In button from the title bar (along with its Settings UI toggle).

## ~~Releasing OneIDE~~

1. ~~Bump `ONEIDE_VERSION` in `crates/oneide_update/src/oneide_update.rs` and commit
   the change. Leave the upstream Zed crate version unchanged.~~
2. ~~Tag that commit `oneide-v<version>` using the same version and push the tag.~~

~~The [OneIDE Release workflow](.github/workflows/oneide-release.yml) verifies
that the tag matches `ONEIDE_VERSION`, then builds and publishes the desktop and
remote server binaries from the tagged commit.~~

~~Bundled builds download the remote server from their matching GitHub release.
Use a local debug build (`cargo run`) to test remote development before publishing.~~

## Crash recovery

If OneIDE panics within 30 seconds of activating a file, it restores that file with
live preview disabled on the next launch. A second consecutive crash attributed to
the same file skips it during session restore. A clean exit clears the crash history.

Check `OneIDE.log` for the panic and backtrace (`~/Library/Logs/OneIDE/OneIDE.log`
on macOS). Recovery state lives in `oneide-recovery.json` in the OneIDE data directory.

## Credits

Thank you everyone!

Contributors to the original writing environment include:

- [Harry Wang](https://github.com/harrywang)
- [Silouan Wright](https://github.com/silouanwright) — live-preview concealment fixes
- [David Turnbull](https://github.com/dsturnbull) — the PDF viewer ([zed#51040](https://github.com/zed-industries/zed/pull/51040)) and the hayro text-extraction work it builds on
- [Junsen Wang](https://github.com/phyjswang) — live-preview display math fixes

GitHub's contributors sidebar may also include contributors to [Zed](https://github.com/zed-industries/zed), the upstream project.

And it stands on generous shoulders:

- [Zed](https://zed.dev) — the editor underneath everything
- [hayro](https://github.com/LaurenzV/hayro) by Laurenz Stampfl — pure-Rust PDF rendering
- [markdown-oxide](https://github.com/Feel-ix-343/markdown-oxide) by Felix Zeller — the PKM language server behind wikilinks, backlinks, and link diagnostics
- [Typst](https://github.com/typst/typst) — the compiler behind Typst live preview
- [TinyTeX](https://github.com/rstudio/tinytex) by Yihui Xie — the relocatable TeX Live behind LaTeX live preview

## Relationship to Zed

**OneIDE is a fork of [Suzuri](https://github.com/harrywang/suzuri), which is itself based on [Zed](https://github.com/zed-industries/zed), the editor by Zed Industries, Inc.**

OneIDE is not affiliated with, endorsed by, or sponsored by Zed Industries, Inc. "Zed" is a trademark of Zed Industries, Inc.; it is used here to identify the upstream project in OneIDE's lineage.

## Licensing

OneIDE, like Zed, is licensed primarily under GPL-3.0-or-later, with Apache-2.0 components where marked. See [LICENSE-GPL](./LICENSE-GPL) and [LICENSE-APACHE](./LICENSE-APACHE).

Copyright for the upstream code remains with Zed Industries, Inc. and Zed's contributors; per-file copyright notices are preserved.

License information for third party dependencies must be correctly provided for CI to pass. OneIDE uses [`cargo-about`](https://github.com/EmbarkStudios/cargo-about) to automatically comply with open source licenses, as Zed does. If CI is failing, check the following:

- Is it showing a `no license specified` error for a crate you've created? If so, add `publish = false` under `[package]` in your crate's Cargo.toml.
- Is the error `failed to satisfy license requirements` for a dependency? If so, first determine what license the project has and whether this system is sufficient to comply with this license's requirements. If you're unsure, ask a lawyer. Once you've verified that this system is acceptable add the license's SPDX identifier to the `accepted` array in `script/licenses/zed-licenses.toml`.
- Is `cargo-about` unable to find the license for a dependency? If so, add a clarification field at the end of `script/licenses/zed-licenses.toml`, as specified in the [cargo-about book](https://embarkstudios.github.io/cargo-about/cli/generate/config.html#crate-configuration).
