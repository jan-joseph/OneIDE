---
name: sync-upstream
description: Check how far OneIDE is behind harrywang/suzuri, or merge Suzuri changes into OneIDE and prepare a sync PR.
---

# Sync OneIDE with Suzuri

OneIDE's immediate upstream is `harrywang/suzuri`. Zed changes enter this workflow through Suzuri. Run a sync when requested.

## 1. Compare the two projects

Confirm that `origin` points to `jan-joseph/OneIDE`. Fetch Suzuri by URL so a clone that already uses the remote name `upstream` for Zed can keep that configuration.

```sh
git fetch origin main:refs/remotes/origin/main
git fetch https://github.com/harrywang/suzuri.git main:refs/remotes/suzuri/main
git rev-list --count origin/main..suzuri/main
git log --oneline origin/main..suzuri/main
```

If the count is zero, report that OneIDE already contains Suzuri's main branch. Otherwise, preview the merge without touching the working tree:

```sh
git merge-tree --write-tree --name-only origin/main suzuri/main
```

Exit status 1 reports conflicts. Report the incoming commits and affected areas. For a drift report, finish here.

## 2. Merge on a branch

Start from the fetched OneIDE main in a clean worktree. If the current checkout contains local work, use a separate worktree for the sync.

```sh
git switch -c "merge-suzuri-$(date +%Y-%m-%d)" origin/main
```

Record the pre-merge visual baselines from step 5 in that worktree, then merge:

```sh
git merge --no-ff suzuri/main
```

## 3. Resolve conflicts against the common ancestor

Use `git diff origin/main...suzuri/main -- <path>` to see what Suzuri changed and
`git diff suzuri/main...origin/main -- <path>` to see OneIDE's changes. The writing
features are shared with Suzuri. Apply incoming fixes to the corresponding
`crates/oneide_*` implementation when Suzuri edits a crate that OneIDE renamed.

Review the app icons, default themes, CLI and URL scheme, updater repository,
release asset names, and sync workflow when those files change. Keep OneIDE's
identifiers consistent across code and packaging. Merge README changes normally,
preserving contributor credits and the fork lineage.

## 4. Verify, in this order

```sh
# 1. Fork-owned crates first — API drift surfaces here and nowhere earlier.
cargo check -p markdown_live_preview -p pdf_viewer -p typeset_preview -p languages

# 2. The app and the shared crates the fork patches.
#    DEVELOPER_DIR is required: CommandLineTools lacks the Metal shader compiler.
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo check -p zed -p editor -p project_panel

# 3. Contract tests catch semantic drift a clean compile hides.
cargo nextest run -p markdown_live_preview -p pdf_viewer -p typeset_preview

# 4. Shared crates.
cargo nextest run -p project_panel -p languages
```

Include affected `oneide_*` crates in the checks. Compare unexpected failures with
the pre-merge OneIDE commit before classifying them as existing failures.

## 5. Smoke-test the real app

Claude runs this, every sync; do not hand it to the user. The nextest gates are
text-only: they never paint, so a rendering regression passes them. A concealment
placeholder that painted a visible blank at every hidden marker got past them exactly
that way. Two automated layers cover what the tests cannot.

**Visual test runner.** It renders offscreen with real Metal, needs no human and no
Screen Recording permission, so it runs in a background job too. It covers live preview
rendering, link clicks and source reveal, the citation pipeline, and math.

Its baselines are gitignored (`crates/zed/test_fixtures/visual_tests/`, upstream's
choice), so a fresh worktree has none and every test "fails" with `Baseline not found`,
which proves nothing. Record them from the pre-merge commit, **before step 2's
`git merge`**, in the branch's own worktree, then compare after verifying:

```sh
# Before merging: record what main looks like.
UPDATE_BASELINE=1 DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer \
  cargo run -p zed --bin zed-visual-test-runner --features visual-tests

# After step 4: compare the merge against it.
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer \
  cargo run -p zed --bin zed-visual-test-runner --features visual-tests \
  && echo OK || echo FAILED
```

A mismatch is a finding, not something to re-record: open the `_diff.png` and the new
screenshot in `target/visual_tests/`. The fork-relevant tests are `math_rendering`,
`link_click`, `citation_pipeline`, `project_panel` and `workspace_with_editor`. The agent
sidebar and settings tests drift with upstream's own UI and with machine state (an
"Import Threads" banner appears once another release channel has thread data), so judge
those from the diff image rather than the percentage. Do not borrow baselines from
another checkout; they are as old as whoever last recorded them.

**GUI smoke script.** The runner never opens a PDF, compiles Typst or touches the
project panel. [`smoke.sh`](smoke.sh) launches the real app as an isolated
nightly-channel instance (its own data dir, auto-update off, so it runs safely beside
the user's open OneIDE), drives it with keymap chords, and checks window titles, the
compiled PDF on disk and `OneIDE.log`. It prints PASS/FAIL per check and exits non-zero on
any failure, leaving screenshots for review:

```sh
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build -p zed \
  && .claude/skills/sync-upstream/smoke.sh "$PWD/target/debug/zed" "$CLAUDE_JOB_DIR/tmp/smoke"
```

It takes keyboard focus for about a minute; do not run it while another job is driving
the GUI. Look at `shots/01-note.png` yourself: titles prove the tab opened, not that live
preview concealed its markers. The ERROR/WARN lines it lists come from every running
instance and include network flakes (`tls handshake eof` on a GitHub download); a failure
is a regression only if it repeats on a rerun.

**Bundle** only when the merge touched `script/bundle-*`, a release tag follows, or the
user asks for the build installed, then point `smoke.sh` at the installed app (its
default) instead of the debug binary. Installing replaces the copy the user is running:
quit it first with `osascript -e 'tell application id "app.oneide.OneIDE" to quit'`
(autosave is on) and relaunch it afterwards.

```sh
LK_CUSTOM_WEBRTC=$HOME/.cache/oneide-webrtc/mac-arm64-release \
MACOS_SIGNING_KEY=17F4C95D6660786229871DFD1B491A1AC2A326DB \
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer ./script/bundle-mac \
  && rm -rf /Applications/OneIDE.app \
  && cp -R target/aarch64-apple-darwin/release/dmg/OneIDE.app /Applications/
```

`MACOS_SIGNING_KEY` must be the certificate's SHA-1 hash, not its name: `bundle-mac`
expands it unquoted, so a name with spaces word-splits and codesign dies mid-script.
`LK_CUSTOM_WEBRTC` skips the flaky ~1 GB WebRTC download; it must match the `WEBRTC_TAG`
of the pinned livekit revision. Wrap long builds with `&& echo OK || echo FAILED` — a
trailing `; echo $?` hides failure.

## 6. Open a pull request

Push the sync branch to OneIDE and open the PR against OneIDE's main branch:

```sh
sync_branch=$(git branch --show-current)
git push -u origin "$sync_branch"
gh pr create --repo jan-joseph/OneIDE --base main --head "$sync_branch" \
  --title "Merge Suzuri main into OneIDE" --body-file <body.md>
```

Include the Suzuri commit, incoming commit count, conflict resolutions, and verification results. Request **Create a merge commit** so OneIDE's main retains the Suzuri commit as an ancestor for the next sync. Follow the release notes format in `AGENTS.md`. If OneIDE's main advances during review, fetch and merge `origin/main` into the sync branch to preserve that history.

Offer a release tag (`oneide-vX.Y.Z`) only if the user wants the merge shipped — tagging
triggers the full signed-and-notarized build, which takes hours on hosted runners.

## 7. Sweep stale build artifacts

A merge bumps dependency versions, and Cargo never deletes the artifacts of the old
ones — `target/debug` once reached 272G this way, and grew 65G → 175G in the
2026-11-14 sync alone. Sweep every target dir that still exists, keeping anything
touched in the last 30 days so the hot cache survives:

```sh
setopt nullglob 2>/dev/null  # zsh errors on an unmatched glob and aborts the loop
for d in . .claude/worktrees/* ../oneide-upstream; do
  [ -d "$d/target" ] && cargo sweep --time 30 "$d"
done
df -h / | tail -1
```

Right after a sync this usually cleans nothing: step 5's baseline build touched every
pre-merge artifact, so none is 30 days old yet. If free space is low, run
`/freeup-local-space`, which deletes `target/debug` outright when sweeping falls short.

`cargo-sweep` is installed via `cargo install cargo-sweep`. Dependencies rebuild from
the shared `sccache` cache (`rustc-wrapper` in `~/.cargo/config.toml`), so a sweep
that removes too much costs minutes, not the near-full rebuild a `rm -rf` does.
