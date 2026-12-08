# Releasing to crates.io

This repo is a Cargo workspace with two published crates:

- `mtp-rs` (library, `crates/mtp-rs/`)
- `mtp-rs-cli` (CLI binary, `crates/mtp-rs-cli/`)

Publishing is manual. There's no CI automation for it.

## Versioning

- The library version drives breaking changes for downstream lib consumers and the CLI's `mtp-rs = "X.Y.Z"` dep. Bump it with normal SemVer rules.
- A fix that changes no API ships as a patch (0.37.1), so `^0.37` users get it through `cargo update`. Minors are for features and, before 1.0, breaking changes.
- The CLI version can move independently. When the CLI ships a new feature or fix without a lib bump, only bump the CLI.
- When you bump the lib, also bump the CLI's `mtp-rs = "X.Y.Z"` dep to the new lib version (in `crates/mtp-rs-cli/Cargo.toml`). Usually you'll release both together.

## Steps

1. **Bump versions** in the relevant `Cargo.toml` files:
   - Library: `crates/mtp-rs/Cargo.toml` → `version = "X.Y.Z"`
   - CLI: `crates/mtp-rs-cli/Cargo.toml` → `version = "A.B.C"` and `mtp-rs = { version = "X.Y.Z", ... }` if the lib also moved
2. **Update `CHANGELOG.md`** at the repo root with one entry covering both crates. Tag each bullet with `[lib]`, `[cli]`, or `[workspace]` so readers can skim.
3. **Run `just check-all`** (format, clippy, test, doc, MSRV, audit, deny, semver). `just semver` reads the bumped version, so a deliberate break passes only once step 1 says so, and it needs network access to fetch the baseline from crates.io. The release commit must produce zero warnings, zero formatting diffs, zero doc-link issues. Re-run until clean.

   This also refreshes `Cargo.lock` to the new versions, since the workspace members resolve by path: editing their `Cargo.toml` and building is all it takes. Check that `Cargo.lock` shows the new versions and goes into the release commit. (No `cargo update --precise` needed; against path deps it reports only "unchanged dependencies" and does nothing.) The fuzz crate is its own workspace with its own `crates/mtp-rs/fuzz/Cargo.lock`, which `just check-all` doesn't touch: refresh it with `cargo metadata --format-version 1 --manifest-path crates/mtp-rs/fuzz/Cargo.toml > /dev/null` and commit it too, or the fuzz workflow's `--locked` build fails.
4. **Commit and tag**. Tag the workspace release with the lib version (since that's the API contract downstream consumers track):
   ```bash
   git commit -m "Prepare vX.Y.Z for release"
   git tag vX.Y.Z
   ```
   When the CLI version moved too (the usual case), also tag it, since that tag is what builds the binaries (see "Prebuilt CLI binaries" below):
   ```bash
   git tag mtp-rs-cli-vA.B.C
   ```
   If you're shipping a CLI-only patch with no lib change, use only `mtp-rs-cli-vA.B.C`.
5. **Dry run** to catch packaging issues:
   ```bash
   just release-dry
   ```
   Commit *before* this, not after: `cargo publish --dry-run` refuses to run
   against a dirty working tree ("N files in the working directory contain
   changes"), and the point of the dry run is to verify exactly the tree you're
   about to publish. If it turns up a problem, amend the release commit and
   re-run.

   This fully dry-runs the lib and prints the CLI's would-be file list.
   It does NOT dry-run the CLI publish because the CLI depends on the
   lib via `version = "X.Y.Z", path = "../mtp-rs"`. `cargo publish
   --dry-run -p mtp-rs-cli` resolves that version requirement against
   crates.io and rejects it while the new lib version is still local.
   The CLI gets its full dry-run in step 6 below, after the lib is on
   crates.io.
6. **Publish in order**. Library first, CLI second (CLI depends on the published lib version):
   ```bash
   cargo publish -p mtp-rs
   # Wait ~30 seconds for crates.io index to update.
   # Now run the CLI dry-run (it can finally resolve the lib version):
   just release-dry-cli
   # Then publish:
   cargo publish -p mtp-rs-cli
   ```
7. **Push** the commit and tag:
   ```bash
   git push && git push --tags
   ```
8. **Watch the binaries ship** (when the CLI tag moved): `just release-watch`. It waits for the tag's `Release` run (and the retry workflow's reruns if that failed), then checks that the Homebrew tap's formula names the new version. The release isn't done until it prints `[+] … shipped`: crates.io succeeding says nothing about the binaries.

## Prerequisites

- A crates.io API token configured via `cargo login`
- Both crates exclude non-shipping files via their own `exclude` lists in `Cargo.toml`. The lib also excludes `proptest-regressions/` to keep the package small.

## CLI-only patch flow

If only the CLI changes (no lib changes), you can release `mtp-rs-cli` without bumping the lib:

1. Bump `crates/mtp-rs-cli/Cargo.toml` version only.
2. `just check-all` (this refreshes `Cargo.lock`).
3. Commit and tag as `mtp-rs-cli-vA.B.C`. Commit before the dry run, which refuses a dirty tree.
4. `cargo publish --dry-run -p mtp-rs-cli`. The lib version it depends on is already published, so the full dry run works here.
5. Publish: `cargo publish -p mtp-rs-cli`.

## Prebuilt CLI binaries (dist)

Pushing an `mtp-rs-cli-vA.B.C` tag runs `.github/workflows/mtp-rs-cli-release.yml`, generated by [dist](https://github.com/axodotdev/cargo-dist) (cargo-dist) from `dist-workspace.toml`. It builds `mtp-rs` for macOS (arm64, x86_64), Linux (arm64, x86_64), and Windows (x86_64), creates the GitHub Release with the archives and the shell/PowerShell installers, then pushes `Formula/mtp-rs.rb` to [vdavid/homebrew-tap](https://github.com/vdavid/homebrew-tap), so `brew install vdavid/tap/mtp-rs` picks it up. Nothing to do per release beyond pushing the tag.

- **A failed release reruns itself, then opens an issue.** `.github/workflows/mtp-rs-cli-release-retry.yml` (hand-written, so `dist generate` leaves it alone) fires when a tag-pushed `Release` run fails, reruns its failed jobs up to twice inside one job, and if it still fails opens a `bug` issue titled "CLI mtp-rs-cli-vX.Y.Z binaries didn't ship" with the run link (a comment, if that issue is already open). Why: GitHub sometimes never finds a runner ("The job was not acquired by Runner of type hosted even after multiple attempts"), which left 0.13.2 without a GitHub Release or formula update (macOS arm64, 2026-12-08). A rerun is safe because a failed run never reached `host`, so nothing was uploaded. When the issue opens: read the failed job's log; for a runner shortage, `gh run rerun <id> --failed` later; for a real build failure, fix it and ship a patch with a new CLI tag. The issue isn't on the backlog board (`GITHUB_TOKEN` can't reach a user project), so add it there when triaging.
- **The binaries build on GitHub's hosted runners, not the M1, on purpose.** What we ship should come from a clean, throwaway machine: the M1's runner slots keep state between jobs (a shared `~/.cargo`), and this repo is public. Retries cover the runner shortages seen so far (2026-12-09 decision).
- **Release notes** carry install instructions only, no changelog section. That's on purpose: dist matches the release version against changelog headings, the root changelog heads joint releases with the lib version, and CLI versions collide with old lib ones (CLI 0.9.1 matched lib 0.9.1 from 2026-04). `crates/mtp-rs-cli/CHANGELOG.md` is a stub with no version headings, which dist prefers over the root file, so it adds nothing. To put real notes on a release, edit it afterwards with `gh release edit`.
- **Lib-only `vX.Y.Z` tags don't trigger it** (`tag-namespace = "mtp-rs-cli"`): the lib has no binary.
- **The tap push uses an SSH deploy key**, not a token: the `HOMEBREW_TAP_DEPLOY_KEY` repo secret holds the private half, and the public half is a write-enabled deploy key on the tap repo. That's why the publish job is the custom `.github/workflows/publish-homebrew-formula.yml` (dist's built-in one wants a `HOMEBREW_TAP_TOKEN` PAT). To rotate, generate a new ed25519 key, replace the deploy key on the tap, and `gh secret set HOMEBREW_TAP_DEPLOY_KEY`.
- **Changing the config**: edit `dist-workspace.toml`, then run `dist generate` (same dist version as `cargo-dist-version`) and commit the regenerated workflow. Don't hand-edit `mtp-rs-cli-release.yml`: its `plan` job fails when the workflow doesn't match what dist would generate. The workflow also runs `dist plan` on every PR, which catches a broken config early.
- **Bumping dist** itself: change `cargo-dist-version`, re-run `dist generate` with that version.
- **Tag the tip of `main`, and don't change `.github/workflows/` until the release job is done.** If the tag's workflow files differ from those on every branch holding its commit, `gh release create` fails with `HTTP 403: Resource not accessible by integration`: GitHub then treats the release like a workflow change and wants `workflows=write`, which `GITHUB_TOKEN` can't have (the response header `X-Accepted-Github-Permissions: contents=write; contents=write,workflows=write` hints at it). Found by probing draft releases, not from GitHub's docs (#55). To rescue such a release, point a temporary branch at the tag's commit (`gh api -X POST repos/vdavid/mtp-rs/git/refs -f ref=refs/heads/tmp-release -f sha=<sha>`), rerun the failed jobs, then delete the branch.

## Previous releases

See [CHANGELOG.md](../CHANGELOG.md) for the full history. Git tags (`v0.1.0`, `v0.2.0`, etc.) mark each library release commit. CLI-only releases use the `mtp-rs-cli-v*` prefix.
