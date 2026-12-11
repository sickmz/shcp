# Verification status

## 2026-12-11 · Files view and updater report

Started from a clean `main` at `48c5506490cc474fd431d8ee9bb6f39934f558f2`, matching the local `origin/main` tracking ref. `docs/quality/PLAN.md`, the previous `docs/quality/STATUS.md`, and `CODEX_START_HERE.md` were absent from the checkout. The root `AGENTS.md` is ignored and local to this checkout.

- **Folder size implemented.** The **Calculate** action in the **Size** column sums regular files recursively over SFTP, including hidden files. It excludes symlinks, directory metadata, and special files. Missing data or a failed listing produces an error in the view. Navigation, refresh, and disconnect discard the cached results. Calculations stop between directory reads when the view cancels them.
- **Files focus implemented.** A click in the card header transfers focus to the list unless a child such as the filter already took focus. The Workspace container previously took focus from clicks on header controls such as Back and Up.
- **Updater diagnosed.** The `v0.5.0` code uses ureq 3.5.1 with the default WebPKI roots. Its `UnknownIssuer` error is consistent with a TLS inspection certificate signed by a corporate CA absent from those roots. The issuer on the affected PC remains unconfirmed. This increment changes Files behavior. Updater work covered diagnosis.

### Verification

Windows NT 10.0.26300, `x86_64-pc-windows-msvc`, rustc 1.99.1 and Cargo 1.99.1. Tests use disposable profiles and temp directories under `target/quality/files-feedback-48c5506/`. The selected tests use in-memory SFTP and the GPUI test platform. They do not read user credentials, use a personal SSH agent, or start the installed app. Evidence under `target/` is local and ignored by Git.

| Command | Exit | Evidence |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 0 | Formatted workspace |
| `git diff --check` | 0 | Git reported line-ending conversion warnings |
| `cargo check --offline --locked --workspace` | 0 | `target/quality/files-feedback-48c5506/check.log` |
| `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` | 0 | `target/quality/files-feedback-48c5506/clippy.log` |
| `cargo test --offline --locked -p shcp-core --lib transfer::tests` | 0 | 19 passed. See `target/quality/files-feedback-48c5506/core-tests.log` |
| `cargo test --offline --locked -p shcp-app -- files_view::tests files_format::tests workspace::tests::files_header_clicks_keep_keyboard_focus_in_files` | 0 | 12 passed, including the GPUI test-context click and focus checks. See `target/quality/files-feedback-48c5506/app-tests.log` |

Cargo reported a future-compatibility warning in `proc-macro-error2` 2.0.1. Windows end-to-end rendering and GPU behavior are unverified. The TLS error was reviewed from the screenshot and release source. The affected PC and network were unavailable for reproduction. All changes remain uncommitted.

### Local executable

On the same revision and local source changes, `cargo build --offline --locked --release -p shcp-app --bin shcp` linked `target/release/deps/shcp.exe`. Cargo exited 101 when Windows denied replacement of the older `target/release/shcp.exe`. The linked executable was copied to `target/release/shcp-files.exe`. Its PE header identifies Windows x64, its binary contains the folder-size action, and its SHA-256 matches the linked output. The app was not launched. The executable and `target/quality/files-feedback-48c5506/release-build.log` are local and ignored by Git.

SHA-256 `DA8A4F06F4014615B13B24FEDED4989AE8562A79536BBA2DFA0A8167D82EC0E8`

**Next step** Confirm the issuer presented for `api.github.com` on the affected PC to establish which certificate chain the updater receives.

## 2026-12-11 · Automatic folder sizes

Continued on `main` at `48c5506490cc474fd431d8ee9bb6f39934f558f2` with the preceding Files fixes in the worktree. `docs/quality/PLAN.md` and `CODEX_START_HERE.md` are still absent. The snapshot above describes the build that had a **Calculate** action.

The current Files view starts size calculations in the background for visible directory rows. HTTPS update behavior was outside this increment. A directory can reuse a recent result when revisited within 30 seconds. Refresh and disconnect clear the cache. Navigation and scrolling cancel calculations for rows the user leaves. The limit is three in-flight calculations per view and per SSH session. The server sums regular-file lengths using GNU `find` and `awk` when available. SFTP covers unsupported servers, failed commands and totals outside `awk`'s exact integer range. The view marks unavailable totals with a dash.

### Verification

Windows NT 10.0.26300, `x86_64-pc-windows-msvc`, rustc and Cargo 1.99.1. Tests used isolated temp and profile paths, an unused SSH-agent endpoint, in-memory SFTP, and a loopback SSH server accepting test authentication before credential lookup.

| Command | Exit | Evidence under `target/quality/automatic-folder-size/` |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 0 | Formatted workspace |
| `git diff --check` | 0 | Git reported line-ending conversion warnings |
| `cargo test --offline --locked -p shcp-core --lib -- transfer::tests folder_size_uses_the_server_total_only_when_the_command_succeeds` | 0 | 20 passed, including fragmented SSH output and rejection of a partial total. `core-tests-final.log` |
| `cargo test --offline --locked -p shcp-app -- files_view::tests files_format::tests workspace::tests::files_header_clicks_keep_keyboard_focus_in_files` | 0 | 12 passed, including the GPUI focus regression. `app-tests-final.log` |
| `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` | 0 | `clippy.log` |
| `rustc --edition 2024 target/quality/automatic-folder-size/shell-fixture.rs -o target/quality/automatic-folder-size/shell-fixture.exe` and Git Bash `--noprofile --norc -c` with `PATH=/usr/bin:/bin` | 0 | The generated server command returned 8 bytes for nested and hidden test files, zero for an empty folder, and exit 1 for a missing folder. The fixture name included spaces and an apostrophe. `posix-command.log` |
| `cargo build --offline --locked --release -p shcp-app --bin shcp --target-dir target/quality/automatic-folder-size/build` with `CARGO_BUILD_BUILD_DIR` set to the absolute workspace `target` path | 0 | `release-build.log` and `build/release/shcp.exe`. Verified the PE x64 header and the automatic-size strings in the executable. |

The initial SSH fixture run was stopped when its handler left the rejected SFTP request unanswered. The fixture now responds explicitly and the rerun passed. The normal app was not launched. Real-host performance and Windows end-to-end rendering remain unverified. Evidence and builds under `target/` are local and ignored by Git. Source and status changes remain uncommitted.

Executable SHA-256 `524D74479CAF5921CD20ED7E27A114708E475D4EA3DED04327B0DFEB500722B7`

**Next step** Check the fill-in time of the Size column on a representative remote folder through an isolated Windows app session.
