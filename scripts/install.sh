#!/bin/sh
# Put a runnable herdr-notify at ./bin/herdr-notify.
#
# Prebuilt binary first, source build as the fallback. That order is
# deliberate: requiring a Rust toolchain would make the plugin uninstallable on
# a machine that has none, which is precisely the kind of machine whose agents
# you want to be told about.
set -eu

VERSION="v0.1.0"
REPO="diegopzz/herdr-notify"
OUT="bin/herdr-notify"

mkdir -p bin

os="$(uname -s)"
arch="$(uname -m)"
case "$os-$arch" in
  Linux-x86_64)   target="x86_64-unknown-linux-gnu" ;;
  Linux-aarch64)  target="aarch64-unknown-linux-gnu" ;;
  Darwin-arm64)   target="aarch64-apple-darwin" ;;
  Darwin-x86_64)  target="x86_64-apple-darwin" ;;
  *)              target="" ;;
esac

fetch() {
  # $1 url, $2 dest
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    return 1
  fi
}

if [ -n "$target" ]; then
  base="https://github.com/$REPO/releases/download/$VERSION"
  tgz="herdr-notify-$VERSION-$target.tar.gz"
  tmp="$(mktemp -d)"
  if fetch "$base/$tgz" "$tmp/$tgz" 2>/dev/null; then
    # Verify before running it. An unverified download that we then execute is
    # a supply-chain hole, and a plugin install is exactly the moment a user
    # has decided to trust this repo and nothing else.
    if fetch "$base/$tgz.sha256" "$tmp/$tgz.sha256" 2>/dev/null; then
      want="$(cut -d' ' -f1 < "$tmp/$tgz.sha256")"
      if command -v sha256sum >/dev/null 2>&1; then
        got="$(sha256sum "$tmp/$tgz" | cut -d' ' -f1)"
      else
        got="$(shasum -a 256 "$tmp/$tgz" | cut -d' ' -f1)"
      fi
      if [ "$want" != "$got" ]; then
        echo "herdr-notify: checksum mismatch for $tgz" >&2
        echo "  expected $want" >&2
        echo "  got      $got" >&2
        rm -rf "$tmp"
        exit 1
      fi
    else
      echo "herdr-notify: no .sha256 published for $tgz — refusing to run an unverified binary" >&2
      rm -rf "$tmp"
      exit 1
    fi
    tar -xzf "$tmp/$tgz" -C "$tmp"
    mv "$tmp/herdr-notify" "$OUT"
    chmod 0755 "$OUT"
    rm -rf "$tmp"
    echo "herdr-notify: installed prebuilt $VERSION ($target)"
    exit 0
  fi
  rm -rf "$tmp"
fi

if command -v cargo >/dev/null 2>&1; then
  echo "herdr-notify: no prebuilt for ${target:-$os-$arch}; building from source"
  cargo build --release
  cp target/release/herdr-notify "$OUT"
  chmod 0755 "$OUT"
  exit 0
fi

echo "herdr-notify: no prebuilt binary for ${target:-$os-$arch} and no cargo to build one." >&2
echo "Install Rust (https://rustup.rs) and reinstall the plugin." >&2
exit 1
