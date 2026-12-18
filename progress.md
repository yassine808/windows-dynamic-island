# Progress — windows-dynamic-island

## Plan
- [x] P0: shortcut key blocklist, hit-rect unification, recording stops dictation, late-result guard, parked-pointer guard, transcript-on-success, useMic cancel, hold intent
- [x] P1: DPI refresh, atomic settings, STT fatal set + restart reset + stop-stuck, AltGr, thumbnail cap, art tri-state, set_box lock, hold commit, tint guard, StartAsync timeout
- [x] P2: numpad/NumLock, grab_focus on main thread, CSP, net rate, mixer errors + async, nvidia-smi timeout/path, installer autostart, StartupApproved, single-instance order, empty Run guard, fullscreen cache, migration logs, recorder pump, media deadlines, stt poll, contrast
- [x] Verify: cargo test, tsc, vite build, Tauri bundle
- [x] Commit and push
- [x] Add the Ambient light setting
- [x] Release 0.1.4 and install it
- [x] Authenticode signing pipeline and signed 0.1.4 build
- [x] Add Heimdall launcher feature to the island: vendor heimdall-core, port launcher backend, Search page UI, verify, commit and push

## Log

### 2026-11-27 — Fix audit findings
- Goal: implement the judged fixes from the four-agent audit, then test.
- Done: all P0/P1/P2 edits across Rust and React; `cargo check --all-targets` clean; `cargo test` 8/8; `npm run build` clean.
- Verified: `cargo test` — 8 passed, 0 failed (includes bare-key rejection and shortcut round-trip). `npm run build` — tsc + vite production build succeeded.
- Next: finish the Tauri bundle build, review the diff, commit by group, push.

### 2026-11-27 — Final verification
- Goal: prove the release bundle runs under the new production CSP, then ship.
- Done: rebuilt `IslandWin_0.1.3_x64-setup.exe`; swapped the installed instance for the fresh release exe for 10 s and restored the installed app; added `stt_stop` so a hold release cannot start a failed session; moved layout re-placement to the main thread to avoid a cross-thread `SetWindowPos`/mutex deadlock; keyed the fullscreen cache on the window rect; dropped the bare-name `nvidia-smi` fallback.
- Verified: fresh exe log shows `[js] stt: browser engine available`, `[js] mic permission granted`, `[js] spawn: seeded`, `[js] fullscreen`, `[stats] GPU detected through nvidia-smi`, `[win] island box`, and no frontend listener failures. `cargo test` — 8 passed. `npm run tauri build` — bundle at `src-tauri/target/release/bundle/nsis/IslandWin_0.1.3_x64-setup.exe` (2.42 MiB). Installed app restored; HKCU Run value back to the installed path.
- Next: none.

### 2026-11-27 — Ambient light setting
- Goal: add a Settings switch for the cover-colour glow around the island.
- Done: persisted `ambient` preference (default on), gated the halo tint and opacity while keeping the waveform accent, added the Settings row, and tightened the settings row gap so six rows fit the existing 286 px page. Also committed the CSP hardening left from the previous session.
- Verified: `npm run typecheck`, `npm run build`, `node scripts/design-check.mjs` all pass. Headless-browser check at 530x446: the six-row Settings page fits, Off stores `ambient=off` and survives a reload, glow opacity stays 0; On restores opacity 0.16.
- Next: none.

### 2026-11-27 — Release 0.1.4
- Goal: ship the ambient light setting and the audit fixes as a GitHub release, then install it locally.
- Done: bumped package, Cargo and Tauri to 0.1.4; updated the README installer name; built `IslandWin_0.1.4_x64-setup.exe` (2.42 MiB); tagged `v0.1.4`; published the release with the setup. Stopped 0.1.3, silent-installed 0.1.4 over it, and launched the installed app.
- Verified: `cargo test --locked` - 8 passed. Installer SHA-256 `506bc613546f72c96712d2aa4d71561b8be819c92f5fa0ffa6dd48d5bf17a00c` matches the release asset. Installed exe reports 0.1.4. Startup log shows autostart on, hotkey hooks, tray icon, both monitors, the Madonna media session, STT engine ready, the island box, and click-through toggling.
- Next: none.

### 2026-11-28 - Authenticode signing pipeline
- Goal: sign the release binaries and make the signing repeatable.
- Done: added `scripts/lib/signing.mjs` and `scripts/lib/powershell.mjs` (store certificate selection, `signtool` discovery, sign + timestamp), `scripts/package.mjs` (signing `tauri build` wrapper), `scripts/sign.mjs` (sign existing files) and `scripts/verify-signatures.mjs` (release gate). Wired `npm run package`, `sign` and `verify:signatures`; documented the flow in `docs/SIGNING.md` and updated `AGENTS.md` and the README. Tauri signs the binary it hands to NSIS and then restores the unsigned build output, so `package.mjs` signs `target/release/islandwin.exe` once more after the build.
- Verified: `npm run package` with `WINDOWS_CERT_SHA1=E67DEFE41D4E1004B3F93808216462F644A9B10F` signed `islandwin.exe` and `IslandWin_0.1.4_x64-setup.exe`, both timestamped. `verify-signatures` accepts them with `ALLOW_SELF_SIGNED=1` and refuses them without it, which is the intended release behaviour. Extracted the setup with 7-Zip: the embedded `islandwin.exe` is signed too. `tsc --noEmit`, design check and `cargo test --locked` pass.
- Next: none.

### 2026-12-18 — Heimdall launcher inside the island
- Goal: bring Heimdall's launcher into IslandWin without rewriting it, as a Search page in the overlay.
- Done: vendored `heimdall-core` (MIT) under `src-tauri/vendor/heimdall-core`; ported the launcher backend to `src-tauri/src/launcher/` with `launcher_*` commands and `launcher://files` / `launcher://info` events; reused the overlay focus grab/release; added the Search page (apps, files, settings, open windows, calculator, Base64, web prefixes, quick notes, path browse, preview pane, context menu, keyboard shortcuts) as page 7 in `src/App.tsx` with styles in `src/styles.css`; documented it and the MIT attribution in `README.md`.
- Verified: `npm run typecheck`, `npm run build`, `node scripts/design-check.mjs` pass; `cargo check --all-targets --locked` clean; `cargo test --locked` 17 passed; 75-assertion headless Chromium smoke test against the dev server passes (layout, scroll, preview, menu, modes, focus restore, confirm re-arm, page switch).
- Next: none.

### 2026-12-18 - Launcher hotkey, no recents, outside-click collapse
- Goal: Alt+Space opens the Search page directly from anywhere (press again to close); never show or save recent items/history; clicking outside the island collapses Search (or a pinned card) back to its previous page and tucked state.
- Done: added `src-tauri/src/launcher/hotkey.rs` (low-level keyboard hook reading Heimdall `config.toml`: `hotkey`, `passthrough`, `game_mode`, Win tap, Double Ctrl) wired from `launcher::init` and emitting `launcher://open`; `App.tsx` listens and opens/closes Search, remembers the page/tucked state before Search, and edge-detects outside presses in the Tauri pointer feed; stripped `WS_SYSMENU` from the borderless overlay in `main.rs` and set `DeviceEventFilter::Always` so Alt taps no longer trap the webview in a system-menu loop and the keyboard hook keeps firing while the overlay has focus; dictation focus now brings the overlay to the foreground through `AttachThreadInput`; `History` no longer records or returns recent items and clears any loaded usage data; README and progress updated.
- Verified: live debug build over Vite/CDP - Alt+Space opens Search directly with focus, stays open 3+ s idle, native keys/Escape/calculator work, empty query shows no recent rows, second Alt+Space closes and collapses, outside click closes Search and restores page 2 collapsed, `history.json` untouched, no page errors. `npm run typecheck`, `npm run build`, `node scripts/design-check.mjs` pass; `cargo check --all-targets --locked` clean; `cargo test --locked` 18 passed.
- Next: none.
