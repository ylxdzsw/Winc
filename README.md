<p align="center">
  <img src="./crates/winc-app/assets/icon.svg" alt="winc" width="128" />
</p>

<h1 align="center">Winc</h1>

<p align="center">
  A lighter, faster, more comfortable desktop editor.
</p>

<p align="center">
  English | <a href="./README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="https://winc.si"><img alt="Website" src="https://img.shields.io/badge/Website-winc.si-black" /></a>
  <a href="./LICENSE"><img alt="License" src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue" /></a>
  <a href="https://github.com/DEEIX-AI/cpui"><img alt="Built with CPUI" src="https://img.shields.io/badge/Built%20with-CPUI-6e40c9" /></a>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2024-b7410e" />
  <img alt="Platforms" src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Linux%20%7C%20Windows-555" />
</p>

<p align="center">
  <a href="https://winc.si/downloads"><img alt="Download Winc" src="./.github/assets/download-en.svg" /></a>
</p>

## Overview

winc is a desktop editor built with Rust and [CPUI](https://github.com/DEEIX-AI/cpui), our own UI toolkit. It starts in about a tenth of a second, stays light with large files open, and responds to every keystroke and scroll at once.

Winc is pronounced /wɪŋk/, like *wink*. 

A blink takes 100–400 ms; Winc goes from a cold start to its first frame in 95 ms, ready in the wink of an eye.

| Measure | Result |
| --- | --- |
| Cold start to first frame | 95 ms |
| Memory with a 100 MB file open | 35 MB |
| Opening a 3.9 GB file with 41 million lines | 154 ms |
| Keystroke to frame | 1.0 ms |
| Frame time while scrolling | 0.6 ms |

Measured on macOS; results vary with hardware and system load.

## Features

| Area | Capabilities |
| --- | --- |
| Editing | Multiple cursors, find and replace, split panes, native input methods, smooth scrolling in gigabyte-sized files, and a Vim mode that also works in previews, the file tree, and Git logs |
| Syntax | Highlighting for common programming, markup, data, and configuration languages, with lightweight go-to-definition and find usages that need no language server |
| Formatting | Whole-file formatting through rustfmt, Prettier, Black, Ruff, gofmt, and other external tools |
| Preview | Markdown with math and Mermaid diagrams, images, SVG, PDF and LaTeX (macOS and Windows), Word documents, and spreadsheets, with the source one click away |
| Git | Side-by-side diffs with word-level highlights, all uncommitted changes in one tab, staging by hunk, committing selected lines, push, a commit graph, and blame |
| Project | A file tree, quick open, and project search that follows `.gitignore`, in the sidebar or a dialog, with results as a list or a tree |
| Terminal | An integrated terminal with split panes and tab groups that loads project Python environments automatically; save run configurations in `.winc/run.json`, or run the current Python or shell script in the terminal |
| Remote | Edit, search, format, and use Git on remote machines through Connector; on Windows, open folders in WSL distributions |
| Interface | Sixteen built-in light and dark themes, your own themes from JSON files, and a complete interface in English and Simplified Chinese |
| Modules | Git, the terminal, and remote workspaces can each be turned off; the start page sets up appearance, theme, language, and modules on first launch |
| Updates | Signed in-app updates on all three platforms, with the release notes shown after each update |

On touchscreens, tap to press buttons and place the caret, double-tap to select a word, swipe to scroll, drag scrollbars and dividers, and hold for 500 ms to open the context menu. On Windows, the title bar and window edges also respond to touch, with the same snapping as the mouse.

Image, SVG, and PDF previews zoom with Ctrl (⌘ on macOS) and the wheel, a pinch, or Ctrl/⌘ with `+`, `-`, and `0`, keeping the point under the pointer in place. Scroll or drag to pan, and double-click to fit the window again.

## Platforms

| Platform | Requirements | Package |
| --- | --- | --- |
| macOS | macOS 11 or later, Apple silicon or Intel | Disk image |
| Linux | x86_64 or ARM64, glibc 2.28 or later, X11 or Wayland | AppImage, deb, rpm, Arch repository |
| Windows | Windows 10 1809 or later, x86_64 | NSIS, MSI, portable ZIP, winget, Scoop |

Download winc from [winc.si](https://winc.si/downloads); every version is on [GitHub Releases](https://github.com/DEEIX-AI/Winc/releases). winc is developed and tested mainly on macOS.

On Windows, winc is also available through winget and Scoop. winget installs update in the app; Scoop installs update with `scoop update winc`.

```powershell
winget install DEEIX-AI.Winc
scoop bucket add extras; scoop install extras/winc
```

On Arch Linux and Arch-based distributions such as CachyOS and Omarchy (x86_64), install winc from the official repository; it then updates with `sudo pacman -Syu`.

```bash
sudo pacman -S winc
```

To use the signed winc repository instead, run this command. It adds the repository ahead of the others so that pacman installs and updates winc from it; running it again reorders an earlier setup.

```bash
curl --proto '=https' --tlsv1.2 -fLO https://winc.si/releases/arch/install-arch.sh && sudo bash install-arch.sh
```

The portable ZIP keeps settings and state in the `data` folder beside `winc.exe`. Without that folder, they are kept in the user profile.

## Connector workspaces (this fork)

Winc can use a Sayuri Connector controller token to browse and edit files on an online machine. Both the desktop build and a gateway/agent implementing **`spawn-v1`** are required. The older buffered `/v1/exec` endpoint alone is not sufficient. There is no SSH or filesystem mount in this mode.

1. On the machine holding the files, run a `spawn-v1` Connector agent as the account that should own file changes. No preinstalled `winc-server` or `sshd` is needed. Winc starts the host's shell (`sh` on Linux/macOS, PowerShell on Windows), detects the target architecture, uploads the matching bundled server only if missing or out of date, and starts it on the same connection.
2. On the laptop, enable the remote module, choose **Connect to Remote Host** to see online Connector machines. Enter a **controller** token for `https://connector.ylxdzsw.com`, not the computer's registration token. On Windows the token is kept in Credential Manager. A controller token grants command execution on the connected machines.
3. Pick the machine, then the folder. Once credentials are set up you can also open a folder from the command line, for example `winc connector://contabo/home/me/project`.

On Linux, Winc caches the uploaded program under `$XDG_CACHE_HOME/winc/server/<digest>/`, or `~/.cache/winc/server/<digest>/` if the variable is unset, empty or relative. The cache must allow execution. A previous `~/.winc-server` directory is left alone. macOS and Windows keep their existing cache location.

For source builds, `cargo build --locked --release -p winc` builds the desktop client **only**. Build the target payloads with `cargo xtask server` (or e.g. `cargo xtask server x86_64-unknown-linux-musl` for a Linux x64 host), then point `WINC_SERVER_DIR` on the **laptop** at `target/remote-server`, or place those `winc-server-<system>-<arch>` files next to `winc.exe`. The normal release packaging already includes them.

You can type in a new text file while Winc waits for the host to create it. If creation fails, any edits stay in an unsaved tab rather than overwriting an existing file. Open documents and recently closed small text files remain available in memory during a disconnect. Cached files are checked against the host in the background.

A local recovery backup is not a remote save. Winc checks the last known modification time and size on the host before saving text. If the connection drops before a save is confirmed, keep the tab open: on reconnect Winc compares the remote file with the bytes it sent, without replaying the write. Later edits remain unsaved. Remote interactive terminals are not available over Connector.

## Mu sessions (this fork)

Open the folder that contains `.mu/` as the **primary folder**. Winc shows **Mu** next to **Outline** in the file explorer when a `mu` executable with `-o jsonl` support is on that machine’s `PATH`. For Connector and WSL projects, install and configure Mu there. A parent folder’s `.mu/`, a Git repository alone, or an additional workspace folder does not enable Mu. After setup, refresh the file tree.

Select a recent conversation or click **+**. Sessions open in editor tabs that you can move or split. Closing a running tab asks whether to keep working in the background; reopen it from the list to follow progress. Closing the workspace stops running turns after confirmation. Winc remembers open session IDs, not copies of journals, and never resumes work automatically.

- **Ask Mu** in the editor or file tree prepares a draft with the selection, file references or media. Review it before sending. **Enter** sends; **Shift+Enter** inserts a newline.
- Paste a screenshot, or put `/attach path/to/image.png` on a line before the prompt. Paths are on the project host. Expand a command to inspect its arguments and output. **Approve once** resumes the blocked command using Mu’s existing trap policy.
- Use `/new`, `/retry`, `/approve`, `/compact [focus]`, `/model <selector>` and `/trap <level>` in the composer. `default` clears a model or trap override. Winc runs Mu with `--automated`, leaving your shell’s selected session unchanged.

## Command Line

```bash
winc .                  # open the current folder
winc file.rs:12:5       # open a file at a line and column
winc --wait file        # wait until the tab closes, for example as the Git editor
cargo build 2>&1 | winc -   # read standard input
```

The Windows installers, winget, Scoop, and the deb, rpm, and Arch packages put `winc` on `PATH`; the portable ZIP does not. On macOS, choose **Winc → Install winc Command…** in the menu bar or run **Shell Command: Install winc Command** from the command palette; for the AppImage, use the command palette.

On macOS the app is launched by the system and does not inherit the environment of your shell. Run `winc --new-instance` to keep it.

## Building from Source

winc builds with Rust 1.99.1; `rust-toolchain.toml` selects the toolchain automatically.

```bash
cargo run --release                 # build and run
cargo run --release -- <path>       # open a file or folder
```

For versioning, signing configuration and release workflows, see [Releasing winc](release/README.md).

## Development

```bash
cargo xtask test                    # test the crates changed since HEAD
cargo xtask test --all              # test the whole workspace
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo xtask bench                   # measure startup, memory, and scrolling against budgets
```

The interface is written in Rust. Windows come from winit, and rendering is done on the CPU by [CPUI](https://github.com/DEEIX-AI/cpui)'s renderer, `cpui-render`. On macOS, frames are written directly to an IOSurface.

The workspace is split into crates by responsibility:

| Crate | Responsibility |
| --- | --- |
| `winc-core` | Text, editing, undo, and diffing, independent of the interface |
| `winc-syntax` | Syntax highlighting: language definitions compiled ahead of time into DFA tables |
| `winc-editor` | Editor logic: documents, file tree, search, Git, and formatting |
| `winc-vim` | Vim mode without the interface: key notation, the command table, parsing, and evaluation |
| `winc-backend` | File system access for local paths and for paths on remote hosts |
| `winc-connector` | Connector discovery and the authenticated HTTPS/WebSocket transport for remote server pipes |
| `winc-server` | The server process on the machine holding the files; serves requests over stdin/stdout |
| `winc-watch` | Watches folders on the machine that holds them (WSL distributions, remote hosts) |
| `winc-preview` | Previews for images, SVG, Markdown, PDF, Word documents, and spreadsheets |
| `winc-typeset` | Layout for the Markdown preview |
| `winc-pty` | Terminal emulation and the pseudo-terminal helper process |
| `winc-config` | Configuration and state files |
| `winc-i18n` | Interface strings (Fluent bundles) |
| `winc-version` | The product version, read from the `VERSION` file |
| `winc-app` | The application: windows, events, and views |
| `winc` | The executable's entry point, which only calls into `winc-app` |
| `xtask` | Development automation: tests, benchmarks, and packaging |

## Contributing

Contributions are welcome. Please read [CONTRIBUTING.md](.github/CONTRIBUTING.md) before you open a pull request, and open it against the `dev` branch. All contributors sign the [Contributor License Agreement](.github/CLA.md) and follow the [Code of Conduct](.github/CODE_OF_CONDUCT.md). To report a vulnerability, see [SECURITY.md](.github/SECURITY.md).

## Partnership and Sponsorship

To partner with or sponsor Winc, write to [support@deeix.com](mailto:support@deeix.com).

## Contact

- Website: [winc.si](https://winc.si)
- Email: [support@deeix.com](mailto:support@deeix.com)
- Telegram: [t.me/deeix_chat](https://t.me/deeix_chat)
- QQ group: 260867503
- X: [@DEEIX_AI](https://x.com/DEEIX_AI)

<img src="./.github/assets/qq-group.jpg" alt="QR code for QQ group 260867503" width="200" />

## Links

- [CPUI](https://github.com/DEEIX-AI/cpui)
- [Rust](https://www.rust-lang.org)
- [DEEIX AI](https://deeix.com)
- [LINUX DO](https://linux.do)

## License

winc is licensed under the [GNU General Public License, version 3](LICENSE) or (at your option) any later version. Versions before 0.2.0 were released under the Apache License, Version 2.0. See [NOTICE](NOTICE).
