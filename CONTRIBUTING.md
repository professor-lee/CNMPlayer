<p align="center">
	<a href="CONTRIBUTING.md">English</a>
	&nbsp;&nbsp;&nbsp;|&nbsp;&nbsp;&nbsp;
	<a href="CONTRIBUTING_zh.md">简体中文</a>
</p>

# Contributing to CNMPlayer

CNMPlayer is a Rust TUI client for NetEase Cloud Music. This document covers the
branch and pull-request rules, the development environment, the repository
layout, the formatting and CI conventions, and the extra requirements that apply
to a terminal UI.

## Branch and pull request rules

- **Open pull requests against `develop`.** `develop` is the integration branch.
  Never open a pull request directly against `main`.
- **`main` is the release branch and is maintained by the repository owner
  only.** The maintainer opens pull requests from `develop` into `main`; do not
  propose changes to `main` yourself.
- **One PR, one topic.** Each pull request against `develop` must deal with a
  single subject. If you have several unrelated changes, open several pull
  requests — a PR that mixes topics will be rejected. Major contributions are
  the exception, at the maintainer's discretion.

## Development environment

Rust 1.95 or newer. `rust-toolchain.toml` requests the current stable toolchain, so with rustup `cargo` uses the latest installed stable. The crate uses edition 2024.

The locked dependencies require Rust 1.95: `compio-driver 0.12.4` uses [`std::cfg_select!`](https://doc.rust-lang.org/stable/std/macro.cfg_select.html), stabilized in 1.95. Dependency manifest declarations suggested 1.90, but an actual 1.90 build failed at `compio-buf 0.8.3`'s `MaybeUninit` slice API and a 1.93 build failed at `cfg_select!`. Edition 2024 alone would only require 1.85; neither edition nor incomplete manifest declarations establish the real dependency MSRV.

The NetEase API client is the separate [CRIA](https://github.com/alpaca-herd/cria) crate (`cria-api` on crates.io, imported as `cria`). Endpoint additions and request-layer changes belong in the CRIA repository; once a CRIA release contains them, bump the `cria-api` version here in a separate pull request. To try an unreleased CRIA change locally, add `[patch.crates-io] cria-api = { path = "../cria" }` pointing at your checkout and do not commit it.

System build dependencies — the same list CI installs on `ubuntu-24.04`:

```bash
# Debian / Ubuntu
sudo apt update
sudo apt install -y build-essential cmake pkg-config \
  libasound2-dev libchafa-dev libpipewire-0.3-dev libssl-dev libglib2.0-dev libclang-dev
```

```bash
# Arch Linux
sudo pacman -S --needed base-devel cmake pkg-config alsa-lib chafa pipewire openssl glib2 clang
```

- `libchafa-dev` must be chafa ≥ 1.8.0 — the image renderer probes it through
  `pkg-config`;
- `libclang-dev` and `libpipewire-0.3-dev` are needed because the PipeWire
  audio backend generates bindings at build time;
- `libasound2-dev` / `alsa-lib` is needed at **build time** only: `cpal`
  compiles its ALSA backend unconditionally on Linux, so the develop package
  must be installed to build, but playback goes through PipeWire and the ALSA
  path is not a supported runtime configuration.

Runtime: PipeWire for audio — the ALSA backend is deprecated, do not test or document it — plus the chafa shared library. The spectrum visualizers are internal (`bars` is a Rust port of Cava's algorithm), so no external `cava` binary is involved. A Nerd Font is required for playback and navigation icons; the application uses Nerd glyphs directly.

Commands:

```bash
cargo run                              # development build
cargo build --release                  # release build
cargo test --workspace --all-targets   # all crate tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Useful environment variables while developing: `CNMPLAYER_ASSET_DIR` (asset root,
`~/.config/cnmplayer` by default).

Cargo features: `default = ["easter-egg"]` — the mascot in the About modal. Build
with `--no-default-features` to drop it.

## Repository layout

| Path | Contents |
| --- | --- |
| `src/main.rs` | Entry point: terminal setup, asset root, logging, the panic hook and the end-of-run error report, and hand-off to the application. |
| `src/status.rs` | The single outlet for runtime status and error messages (see "Status and error reporting"). |
| `src/app/` | Application core. `mod.rs` is the assembly point and top-level coordinator: the `App` struct with its shared state, sub-controllers and hit regions, plus the event handling that drives them. Domain types, requests and behaviour live in the module that owns the responsibility — `ApiState` and cover fetching in `api.rs`, response-shape helpers in `response.rs`, search in `search_controller.rs`, the focused browse/download/input/playback/settings/startup `*_controller.rs` modules, and the player, streaming, download and MPRIS modules. |
| `src/ui/` | Host UI panels: login, home, playlist, author, search, settings, player bar, lyrics, loading, small-window and theme modules. |
| `src/data/` | Shared `Config` plus assets, atomic persistence, sessions, playback/private-roam state, and theme loading. |
| `src/render/` | Cover and graphics rendering, plus the easter-egg mascot frames. |
| `src/tmplayer/` | Embedded fullscreen playback UI, its renderers and audio visualization helpers; playback is owned by the host and configuration uses the shared `Config`. |
| (dependency) `cria-api` | The NetEase API client, maintained in [alpaca-herd/cria](https://github.com/alpaca-herd/cria); its endpoint reference is that repository's `docs/API.md` and [docs.rs/cria-api](https://docs.rs/cria-api). |
| `config/default.toml` | The default configuration template. At startup the app writes and repairs `config/default.toml` under the asset root from it. |
| `themes/` | 20 built-in TOML color themes (Catppuccin variants, ayu, everforest, monokai, nord, rose pine, solarized, tomorrow, zenburn, zinc and `system`; default `frappe`). |
| `about/` | Content of the About modal — links, QQ group, braille art. |
| `assets/`, `tools/` | Mascot source image and the script that regenerates its braille frames. |
| `packaging/aur/` | Stable AUR recipe templates and the complete `cnmplayer-git` recipe. |
| `.github/` | Rust and packaging CI, release publishing, and AUR synchronization scripts. |
| Root documents | `README.md` / `README_zh.md` (two language variants kept in parallel), `DISCLAIMER.md` / `DISCLAIMER_zh.md`, `CHANGELOG`-free release notes on the Releases page, `CITATION.cff`, `THIRD_PARTY_NOTICES.md`, `LICENSE` (AGPL-3.0-only). |

## Module conventions

`src/app/` is split by responsibility, and `mod.rs` holds the assembly and the top-level coordination — not the domain pieces. Keep new code in the same shape:

- **Import explicitly.** Name the items you use; do not add glob imports, and do not re-export items through a parent module for convenience. A caller reaches an item by importing the module that defines it.
- **Reference the owning module.** Write `crate::app::search_controller::SearchController`, not `crate::app::SearchController`: `mod.rs` is not a facade. Domain types, requests and behaviour belong to the module that owns that responsibility, so add them there rather than to `mod.rs`.
- **Keep visibility minimal.** Use `pub(crate)` only for interfaces genuinely shared with another top-level module (`src/ui/`, `src/render/`, `src/data/`, `src/tmplayer/`, `src/main.rs`); use `pub(super)` for items shared between siblings inside `src/app/`; everything else stays private to its module and is reached through the owning type's methods.
- **Leave no compatibility shims when you move code.** Update every caller in the same change and delete the old path; a re-export that keeps a stale path compiling is not accepted.
- **Keep tests in sibling files.** Production Rust modules must not embed test modules, test-only helpers, constants, or impls. Put tests for `foo.rs` in `foo/tests.rs` (and tests for `mod.rs` in the sibling `tests.rs`); keep production modules free of `cfg(test)` implementations. Preserve private access through the narrowest module visibility; do not add production APIs only for tests.

## Status and error reporting

The app never shows status or error text inside its UI — neither the host nor the fullscreen page has a status line or toast. Every such message goes through `src/status.rs`:

- **`status::info(text)`** — status: what happened or why an action was ignored (opened a page, now playing, liked, download started/finished, keybind rebound, a required field is empty, a key cannot be bound, a relative download path was rejected). It is written to `Player.log` at info level only.
- **`status::error(text)`** — errors: something the app tried to do failed or cannot be done (network or API failure, playback/decoding failure, failed save, unwritable download directory, timeouts). It is written to `Player.log` at error level and also collected for this run; after the terminal is restored on exit, the collected errors are printed to the main terminal (stdout; fd 2 is redirected to `Player.stderr.log`). Identical messages are listed once with a count; the list is capped and the rest is only counted.
- **Fatal errors and panics** go through the same report. `main` reports the error returned by the app; `panic = "abort"` stays, and the panic hook restores the terminal, records the panic and prints the report before the process aborts.
- **Do not add** in-app status lines, toasts or `status_line` fields, and do not write status/error text with `eprintln!` (stderr is a log file) or straight to stdout while the TUI runs. Plain `log::*` calls remain for internal diagnostics that are not user-facing messages.
- **Exception: page content.** A page that failed to load keeps its error in the page itself (the placeholder description of a playlist/album/artist page) — that is page content, not a status line — and the error is still reported with `status::error`. The home sidebar header keeps its own sync summary line.
- **Both languages.** Every error message must have Chinese and English text: use `lang_text` where `App` or a `Language` is available, otherwise `status::localized(zh, en)`, which follows the current UI language (kept in sync with `config.language`).

## Formatting and CI

Formatting is `rustfmt`; the repository pins its own configuration in the root
`.rustfmt.toml`: `max_width = 100`, `edition = "2024"`.

Linting is `cargo clippy --all-targets` — a quick local check. The gates below
run it with `-D warnings`.

CI (`.github/workflows/ci.yml`) runs on pull requests targeting `main` / `develop` and on pushes to `develop`:

- `build-and-test` runs `cargo check` and `cargo test`
  (`--workspace --locked --all-targets`) on stable, with default features and
  with `--no-default-features`.
- `quality` runs on stable with the `rustfmt` and `clippy` components:
  `cargo fmt --all -- --check`, then two clippy runs with `-D warnings` — with
  `--all-features` and with `--no-default-features`.
- macOS (Apple silicon and Intel) and Windows (native MSVC on x64 and ARM64) run Clippy and the full Rust tests with and without default features. All three systems run offline installer tests.
- `aur-packaging` exercises the AUR recipes with isolated local Git remotes (see
  *AUR packaging* below).

The equivalent local commands, job by job:

```bash
# build-and-test: default features and --no-default-features on the stable
# toolchain selected by rust-toolchain.toml.
cargo check --workspace --locked --all-targets
cargo test --workspace --locked --all-targets
cargo check --workspace --locked --all-targets --no-default-features
cargo test --workspace --locked --all-targets --no-default-features

# quality (stable only)
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings
```

A bare `cargo clippy` is not the gate: the `quality` job adds `-D warnings` and covers both feature sets, so passing it locally does not mean that job will pass.

Release version bumps are separate from normal pull requests. Changes to the release workflow or installers on `develop` rehearse the build without publishing. A `v*` tag matching `Cargo.toml` publishes Linux (`.tar.xz`), macOS (`.tar.gz`, ad-hoc signed) and Windows (`.zip`) archives for amd64/aarch64, the two installers, and `SHA256SUMS`. The gate checks all six archives and their flat contents before publication. AUR sync and backmerge follow the tag release; manual `sync_aur` reuses an existing release instead of rebuilding its binaries. To rehearse an older tag, run the workflow from that tag. Rerunning publication skips identical files and uploads only missing assets. A digest mismatch or an unpublished release requires manual review; reruns never replace existing assets.

### Release backmerge

After a `v*` tag push completes builds, release tests, GitHub publication and AUR synchronization, `release.yml` creates a PR from `release-backmerge/<tag>` into `develop`. The branch is pinned to the released commit, not the moving `main` branch. If `develop` already contains that commit, the job does nothing. Dispatch dry runs and manual AUR synchronization never backmerge.

The dedicated private GitHub App is installed only on this repository. Configure repository variable `RELEASE_BACKMERGE_APP_ID` and secret `RELEASE_BACKMERGE_APP_PRIVATE_KEY`; grant the App Contents, Pull requests and Workflows read/write permissions (Metadata read is implicit). Workflows permission permits synchronizing release commits that change workflow files. Do not grant Administration permission or add the App to any ruleset bypass list. Installation tokens are repository-scoped and revoked when the job ends. Missing credentials fail the backmerge job rather than silently skipping it.

Enable repository auto-merge. The `develop-ci-protect` ruleset requires PRs and these four GitHub Actions checks: `stable / default`, `stable / no-default-features`, `fmt and clippy`, and `AUR packaging integration`. The repository administrator retains bypass for maintainer version/documentation pushes; the App does not. Feature PRs may still squash, but release backmerge requests use only native merge-commit auto-merge, without bypass. Do not enable a merge queue for this path. Required checks are not strict/up-to-date: the released head stays immutable while PR CI checks the merge with the current base.

If all required checks have already passed when the job inspects the PR, it requests a normal merge commit with an expected-head SHA instead of enabling auto-merge on an already-ready PR. GitHub still enforces the same rules; the App has no bypass.

Tag/SHA mismatch, a moved `main` before scheduling, a changed backmerge head, absent required checks, conflicts or unresolved mergeability stop automation for maintainer action. Existing matching PRs are reused; closed PRs are not silently reopened or replaced. The release job never force-pushes or deletes a branch. After a `release-backmerge/<tag>` PR merges into `develop`, `backmerge-cleanup.yml` deletes that branch only if it still points to the merged head SHA; a moved branch is kept and the cleanup job fails for maintainer review. Unmerged or closed PRs keep their branch. Resolve conflicts through a separate reviewed PR rather than modifying the pinned head; rerunning then skips once the released commit is contained. `develop` to `main` releases still require the maintainer's manual web PR confirmation. Only tags containing this workflow support automatic backmerge; rerunning an older release does not retrofit it.

### AUR packaging

Maintain the three package recipes under `packaging/aur/`; the AUR repositories are publishing destinations, not a second source of recipe changes. Do not add nested Git repositories or generated `.SRCINFO` files here.

- `cnmplayer/PKGBUILD.in` and `cnmplayer-bin/PKGBUILD.in` are rendered from the release tag. The sync downloads the source archive and both binary archives, computes their SHA-256 checksums, then generates complete `PKGBUILD` and `.SRCINFO` files. CI does not write release metadata back to this repository.
- `release.yml` checks out the release tag for packaging as well as compilation. Tags published before these templates were introduced do not contain this packaging setup. The normal release path syncs stable packages only after successful publication; `workflow_dispatch` with `sync_aur=true` requires the release assets to exist already.
- `aur-git.yml` runs on every push to `develop`. It compares the repository's `cnmplayer-git/PKGBUILD` and freshly generated `.SRCINFO` with AUR, and commits/pushes only when either differs. Ordinary source commits do not cause VCS version-only updates.
- `cnmplayer-git` uses `_basever` as the AUR display and version-ordering base; bump it when a new release tag is published.
- New upstream releases normally use `pkgrel=1`. For a packaging fix to an already released version, increment `pkgrel` in the relevant template/recipe before republishing. Keep any emergency AUR-side recipe correction in the main repository as well.
- Publishing jobs use the `AUR_SSH_KEY` repository secret. Pull request packaging checks need no secret and use isolated local Git remotes; they never contact AUR or download release assets.

On Arch Linux with `git`, `python`, and `makepkg` available, run the offline checks:

```bash
python .github/scripts/test_aur_sync.py -v
```

To inspect generated stable metadata for an existing release without publishing, run `bash .github/scripts/aur_sync.sh render v0.7.1 /tmp/cnmplayer-aur-preview`. To compare without committing or pushing, use `bash .github/scripts/aur_sync.sh release v0.7.1 true` or `bash .github/scripts/aur_sync.sh git true`. These commands only render recipes/metadata; they do not compile or install CNMPlayer. Actual build validation still requires an isolated Arch build environment.



## TUI-specific requirements

A patch that "works on my machine" is not enough for a terminal UI.

- **The keyboard is the primary interface.** Design keyboard-first: every
  function must be reachable and operable with the keyboard alone, and the
  keyboard path is the reference behaviour when the two disagree. Mouse
  interaction is an optional layer on top of it — a convenience for
  non-essential features, never the only way to reach something.
- **Basic functionality must work in a plain TTY.** `KMSCON` is the reference environment: no emulator-only escape sequences, and mouse reporting may not be available at all. A Nerd Font must be installed for the icon set. Login, browsing, playback control and quitting must all stay usable.
- **Rendering changes need rendering evidence.** For anything that changes what
  is drawn — layout, animation, cover art, visualizers, colors — attach a
  screenshot or a short recording to the pull request.
- **State your environment**: terminal emulator (name and version), font, terminal size, and `TERM` value. The icon set is fixed to Nerd Font glyphs; there is no runtime font-capability probe. When you touch input handling, keys or keybinds, also try a bare `KMSCON`-style TTY.
- **Cover the small-window thresholds.** Host content pages switch to the flat
  layout below the thresholds documented in README → *Small window mode*; verify
  at the boundary sizes, including the `Terminal too small` case.
- **Exercise the keyboard path for the widgets you touch, plus the mouse path
  where one exists**: the collapsed player bar's previous / play-pause / next,
  like and repeat-mode buttons and its progress bar are clickable, and the
  sidebar supports the wheel, a single click and a double click (400 ms
  window).
- **Check both UI languages** (`language = "zh"` / `"en"`) when you add or change
  user-visible strings.
- **The visualizers are internal.** `bars` is a Rust port of Cava's algorithm and
  needs no external `cava` binary; when you touch the spectrum or the
  oscilloscope, exercise playing, paused and post-track-change states.
