#!/bin/sh
set -eu

repo="${POCKET_TERMINAL_REPO:-0x0077/pocket-terminal}"
version="${POCKET_TERMINAL_VERSION:-latest}"
bin_dir="${POCKET_TERMINAL_INSTALL_DIR:-$HOME/.local/bin}"

fail() {
    echo "pocket-terminal install: $*" >&2
    exit 1
}

[ "$(uname -s)" = Darwin ] || fail "only macOS is supported for now"
case "$(uname -m)" in
    arm64) target=aarch64-apple-darwin ;;
    x86_64) target=x86_64-apple-darwin ;;
    *) fail "unsupported CPU: $(uname -m)" ;;
esac

if [ "$version" = latest ]; then
    base="https://github.com/$repo/releases/latest/download"
else
    base="https://github.com/$repo/releases/download/$version"
fi
archive="pocket-terminal-$target.tar.gz"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT INT TERM

echo "Downloading $archive from $repo ($version)"
curl -fsSL --proto '=https' --tlsv1.2 -o "$work/$archive" "$base/$archive" || fail "download failed"
curl -fsSL --proto '=https' --tlsv1.2 -o "$work/$archive.sha256" "$base/$archive.sha256" || fail "checksum download failed"

expected="$(awk '{print $1}' "$work/$archive.sha256")"
actual="$(shasum -a 256 "$work/$archive" | awk '{print $1}')"
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
    fail "checksum mismatch, refusing to install"
fi

tar -xzf "$work/$archive" -C "$work"
mkdir -p "$bin_dir"
install -m 755 "$work/pocket-terminal" "$bin_dir/pocket-terminal"
echo "Installed $bin_dir/pocket-terminal"

case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "Add it to your PATH:  echo 'export PATH=\"$bin_dir:\$PATH\"' >> ~/.zshrc && exec zsh" ;;
esac

if ! command -v tailscale >/dev/null 2>&1 && [ ! -d /Applications/Tailscale.app ] && ! command -v cloudflared >/dev/null 2>&1; then
    echo "To reach your Mac from a phone on cellular, install one of:"
    echo "  Tailscale (recommended, end-to-end encrypted): https://tailscale.com/download"
    echo "  cloudflared (zero setup):                       brew install cloudflared"
fi
echo "Run it in your project:  pocket-terminal claude --continue"
