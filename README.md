# IslandWin

A Dynamic Island for Windows: media controls, dictation, timers, volume and system stats in one
small pill on the edge of your screen.

![Dictation: the collapsed pill shows words as you speak](docs/listening.png)

## Download

**[Download the latest version](https://github.com/yassine808/windows-dynamic-island/releases/latest)**

Windows 10/11 · no administrator rights · 2.4 MB

## Install

1. Download `IslandWin_0.1.4_x64-setup.exe`.
2. Run it. No administrator rights are needed.
3. IslandWin starts with Windows by default. You can turn that off in its Settings.

## What it does

- **Media** — shows the song and cover from Spotify or a browser. Hover for prev / play / next and seek.
- **Dictation** — hold the shortcut and speak; the words are typed into the field you are in.
- **Timer** — 5, 15 or 25 minutes, or set your own. The island rings when time is up.
- **Mixer** — speaker and microphone volume, with mute.
- **Stats** — CPU, RAM, network and NVIDIA GPU.
- **Search** — find apps, files on every drive, Windows settings and open windows; do math, Base64
  and web lookups; preview files, take quick notes and run system actions.

| Media | Dictation |
| --- | --- |
| ![Media controls](docs/media.png) | ![Dictation page](docs/dictation.png) |

| Timer | Settings |
| --- | --- |
| ![Timer](docs/timer.png) | ![Settings](docs/settings.png) |

## How to use

- Hover over the pill to expand it; move away to collapse.
- Drag it to a screen edge. It snaps there and tucks away when idle.
- Scroll the mouse wheel over it to switch pages.
- Dictation shortcut is `Ctrl+Alt+Space` by default; change it on the Dictation page.
- In windowed or borderless fullscreen games the island tucks into the edge; in exclusive fullscreen
  it hides. You can change this in Settings.
- The tray icon opens Settings. Right-click it to quit.

### Search

Press `Alt+Space` from anywhere to open the Search page (press it again to close), or open the
last page (the grid icon). Clicking outside the island closes Search and collapses it back to the
page and edge state it was opened from. Recent items and usage history are never shown or saved.

- Type to find apps, files on every drive, Windows settings and open windows. `Enter` opens,
  `Ctrl+Enter` reveals the file and `Alt+Enter` opens properties.
- `Shift+Space` or `Ctrl+P` toggles the preview pane; right-click a row for its menu.
- `Tab` completes a folder or path; type a path like `C:\Users` to browse it.
- `?` lists tips, file filters (`ext:pdf`, `type:image`, `in:downloads`, `size:>100mb`, `mod:week`)
  and every prefix: `>` for open windows, `g` / `ddg` / `yt` / `gh` / `wiki` for web search,
  `2 * (3 + 4)` for the calculator, `b64` / `b64d` for Base64 and `note buy milk` for quick notes.
- `Ctrl+C` copies the path.

## Requirements

Windows 10 or 11. WebView2 comes with Windows 11; the installer adds it on Windows 10 if needed.

Dictation uses Windows speech recognition, so turn on **Settings > Privacy > Speech > Online speech
recognition**.

## Your data

Settings and logs are kept in `%APPDATA%\Windows Dynamic Island`. Upgrading or uninstalling does not
delete them. Uninstall from Windows Settings > Apps.

Media, volume and stats are read locally. Dictation audio goes to Microsoft's speech service.

The launcher shares Heimdall's config in `%APPDATA%\Heimdall`. The global hotkey (`hotkey`,
default `Alt+Space`, plus `passthrough` and `game_mode`, which releases it only for exclusive
fullscreen games) is read from that config. Recent items and usage history are never read, shown,
or saved. File search asks Heimdall's indexer service when it is running and otherwise scans the
drives locally; notes go to the notes file configured there.

## Build from source

![CI](https://github.com/yassine808/windows-dynamic-island/actions/workflows/ci.yml/badge.svg)

Needs Node 20+, Rust (stable MSVC) and WebView2.

```sh
npm install
npm run tauri dev    # live app
npm run package      # signed installer (see docs/SIGNING.md)
```

`npm run package` signs the app and the installer when a code-signing certificate is installed, and
builds unsigned when none is. `npm run verify:signatures` checks the result.

CI runs typecheck, the production build, the design checks, `cargo check`, `cargo test` and a secret
scan on every push. See [`.github/workflows/ci.yml`](.github/workflows/ci.yml).

## Credits

The Search page is adapted from [Heimdall](https://github.com/Kryzern/Heimdall) by Ethan Dsouza
(Kryzern), used under the MIT License. The vendored search engine lives in
[`src-tauri/vendor/heimdall-core`](src-tauri/vendor/heimdall-core) with its
[`LICENSE`](src-tauri/vendor/heimdall-core/LICENSE); the Tauri port is in
[`src-tauri/src/launcher`](src-tauri/src/launcher).
