#!/bin/sh
# rux installer: downloads a prebuilt binary from GitHub Releases.
# Usage: curl -fsSL https://raw.githubusercontent.com/spacecorps/rux/main/install.sh | sh
# Env:   RUX_VERSION (default: latest), RUX_INSTALL_DIR (default: ~/.rux/bin)
set -eu

REPO="spacecorps/rux"
DIR="${RUX_INSTALL_DIR:-$HOME/.rux/bin}"

os=$(uname -s)
arch=$(uname -m)
case "$os-$arch" in
  Darwin-arm64)  target="aarch64-apple-darwin" ;;
  Darwin-x86_64) target="x86_64-apple-darwin" ;;
  Linux-x86_64)  target="x86_64-unknown-linux-gnu" ;;
  Linux-aarch64|Linux-arm64) target="aarch64-unknown-linux-gnu" ;;
  *) echo "rux: unsupported platform $os-$arch. Build from source: cargo install --git https://github.com/$REPO" >&2; exit 1 ;;
esac

if [ -n "${RUX_VERSION:-}" ]; then
  base="https://github.com/$REPO/releases/download/$RUX_VERSION"
else
  base="https://github.com/$REPO/releases/latest/download"
fi
asset="rux-$target.tar.gz"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "rux: downloading $asset"
curl -fsSL "$base/$asset" -o "$tmp/$asset"
curl -fsSL "$base/$asset.sha256" -o "$tmp/$asset.sha256"

# Verify checksum before extracting anything.
expected=$(cut -d' ' -f1 "$tmp/$asset.sha256")
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$asset" | cut -d' ' -f1)
else
  actual=$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)
fi
if [ "$expected" != "$actual" ]; then
  echo "rux: checksum mismatch (expected $expected, got $actual)" >&2
  exit 1
fi

mkdir -p "$DIR"
tar -xzf "$tmp/$asset" -C "$tmp"
install -m 755 "$tmp/rux" "$DIR/rux"
echo "rux: installed to $DIR/rux"

case ":$PATH:" in
  *":$DIR:"*) ;;
  *) echo "rux: add it to your PATH:  export PATH=\"$DIR:\$PATH\"" ;;
esac
"$DIR/rux" --version
