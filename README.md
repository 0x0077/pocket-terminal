# Pocket Terminal

Keep driving a terminal program on your Mac from your phone.

Start Claude Code (or any command) through Pocket Terminal before you leave, scan the QR code, and keep reading its output, answering it and approving its permission prompts from your phone over cellular data. The program keeps running on your Mac the whole time; your phone is just another window into it.

[中文说明](README.zh-CN.md)

- **Chat view for Claude Code**: messages, Markdown replies, tool calls as compact cards, and permission prompts as big buttons. The raw terminal is one tap away.
- **Real terminal for everything else**: colors, cursor, CJK text, 600 lines of scrollback, shortcut keys (Esc, Ctrl+C, Shift+Tab, arrows).
- **Survives network switches**: moving between Wi-Fi and cellular reconnects on its own and resumes where it left off. Input typed while offline is queued and delivered exactly once.
- **Works with your Mac locked**: input goes straight into the program's pseudo-terminal. No screen sharing, no Accessibility permission, no clipboard tricks.
- **Single small binary**: one ~7 MB executable with the phone app embedded. No Node.js, no runtime downloads, no account.

> The phone interface is currently in Chinese. macOS only for now.

## Install

```sh
curl -fsSL https://github.com/0x0077/pocket-terminal/releases/latest/download/install.sh | sh
```

The script picks the build for your CPU (Apple Silicon or Intel), verifies its SHA-256 checksum and installs it to `~/.local/bin`. Set `POCKET_TERMINAL_VERSION=v0.1.0` to pin a version or `POCKET_TERMINAL_INSTALL_DIR` to change the location. To uninstall, delete the file.

You also need one way for your phone to reach your Mac from outside your home network:

| | [Tailscale](https://tailscale.com/download) (recommended) | `cloudflared` |
| --- | --- | --- |
| Setup | Install on Mac and phone, sign in to the same account | `brew install cloudflared` on the Mac only |
| Live output | WebSocket push, lowest latency | Long polling, a little slower |
| Privacy | End-to-end encrypted between your devices | Cloudflare terminates HTTPS and can see the traffic |
| Address | Stable | Changes every start, rescan the QR code |

Pocket Terminal picks Tailscale when it finds it and falls back to Cloudflare otherwise.

## Usage

In your project folder:

```sh
pocket-terminal claude --continue
```

Everything after `pocket-terminal` is the command to run. A QR code appears in the terminal; scan it with your phone camera. Keep using the Mac as usual: output still shows in your terminal window and your keyboard still works. Whichever side you used last decides the terminal size, and the Mac gets its size back a few seconds after the phone leaves.

Other examples:

```sh
pocket-terminal zsh                    # any shell or TUI
pocket-terminal --tailscale claude     # force Tailscale
pocket-terminal --cloudflare claude    # force a Cloudflare quick tunnel
pocket-terminal --local claude         # this Mac only, http://127.0.0.1:7443
```

Pocket Terminal exits when the hosted program exits. Closing the phone page never stops anything on the Mac.

**Before you rely on it:** turn off Wi-Fi on your phone and test once over cellular. Your Mac must stay powered on, online and awake (closing the lid usually puts it to sleep).

## How the chat view works

When the command is `claude`, Pocket Terminal adds a `SessionStart` hook through `--settings`, so Claude Code reports which transcript file it writes. The server follows that file and sends new entries to the phone, which renders them as chat. Choices such as permission prompts are read from the live terminal screen and turned into buttons; tapping one sends the same arrow keys and Enter you would press.

Because the hook uses `--settings`, the chat view is skipped (terminal view only) when you pass your own `--settings` or run `claude -p`. Replies appear when Claude Code writes them to the transcript, so they show up a block at a time rather than word by word.

## Security

- **Pairing code**: a random 256-bit code, carried in the QR code's `#pair=` fragment, which browsers never send to servers. The page removes it from the address bar right away and keeps it in the phone's local storage until you tap 断开 (disconnect). Anyone holding the QR code can control the program, so don't share screenshots of it.
- **Every API call is authenticated**, requests and WebSocket connections from other origins are rejected, and terminal text is never inserted into the page as HTML.
- **Local state** lives in `.pocket-terminal/` in the folder you started from: the pairing code, TLS keys for direct mode, and a log, all owner-only. Add it to your `.gitignore`. Delete `.pocket-terminal/token` to revoke a phone (Cloudflare mode makes a new code on every start).
- **The log records that input arrived** (type and size), never its content.
- **Cloudflare mode is not end-to-end encrypted**: Cloudflare decrypts and forwards the traffic. Use Tailscale if that matters to you.

Found a vulnerability? See [SECURITY.md](SECURITY.md).

## Advanced connection modes

| Flag | What it does |
| --- | --- |
| `--public-url https://host:port --listen 0.0.0.0:port` | Your own public address. Pocket Terminal creates a self-signed certificate; check its SHA-256 fingerprint on the pairing page before trusting it. |
| `--listen 0.0.0.0:7443 --tls-host 192.168.1.20` | Same LAN only, over HTTPS. |
| `--remote --relay HOST --relay-secret-file FILE` | Through your own [bore](https://github.com/ekzhang/bore) relay. See [deploy/README.md](deploy/README.md). |
| `--state-dir DIR` | Where to keep the pairing code and keys (default `.pocket-terminal`). |
| `--no-open` | Don't open the local pairing page in a browser. |

Running `pocket-terminal` with no command starts the older, experimental automation mode, which reads and types into existing Terminal.app and Warp windows through macOS Accessibility. It is far less reliable than hosting a command and needs Accessibility permission.

## Limitations

- macOS only. Linux support is planned.
- A program that is already running can't be attached to; start it through Pocket Terminal (`claude --continue` resumes your last conversation).
- The phone UI is in Chinese.

## Build from source

Requires Rust (stable), the Wasm target and `wasm-bindgen-cli`:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
sh scripts/build.sh            # builds the phone app, then target/release/pocket-terminal
```

Checks run in CI:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo clippy -p pocket-web --target wasm32-unknown-unknown --all-targets
cargo test --workspace
```

Layout: `crates/server` (Rust server, PTY host, connection modes), `crates/web` (phone app in Rust compiled to WebAssembly), `crates/protocol` (types shared by both), `web/` (HTML and CSS, embedded into the binary at build time).

Releases: bump `version` in `Cargo.toml` and push a matching tag such as `v0.1.0`; the release workflow builds both macOS binaries, checksums them and publishes them with `install.sh`.

## License

[MIT](LICENSE). Pocket Terminal is an independent project and is not affiliated with Anthropic.
