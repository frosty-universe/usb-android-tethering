#!/bin/sh
# usb-android-tethering installer.
#
#   Install:    curl -fsSL https://raw.githubusercontent.com/frosty-universe/usb-android-tethering/main/install.sh | sh
#   Uninstall:  curl -fsSL https://raw.githubusercontent.com/frosty-universe/usb-android-tethering/main/install.sh | sh -s -- --uninstall
#
# No prebuilt binary is published. This downloads the tagged source archive, builds it
# with cargo (Rust 1.88+), and runs `sudo usb-android-tethering install`.
# Nothing is installed if any step fails.
#
# Environment: UAT_VERSION=vX.Y.Z builds that tag instead of the latest release.
# Homebrew does the same build: brew install frosty-universe/usb-android-tethering/usb-android-tethering
set -eu

REPO="frosty-universe/usb-android-tethering"
BIN="/Library/PrivilegedHelperTools/usb-android-tethering"

color() { [ -t "$1" ] && [ -z "${NO_COLOR:-}" ]; }
say()  { if color 1; then printf '\033[1;32m==>\033[0m %s\n' "$*"; else printf '==> %s\n' "$*"; fi; }
fail() { if color 2; then printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; else printf 'error: %s\n' "$*" >&2; fi; exit 1; }
# The time limits make a dead or stalled connection fail instead of hanging.
fetch() {
  curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 \
    --connect-timeout 30 --speed-limit 1 --speed-time 60 "$@"
}
NET_HINT="Check your internet connection (behind a proxy, set https_proxy), then run this again."

# Everything runs from main: a truncated `curl | sh` download then executes nothing, and a
# child that reads stdin cannot swallow the rest of the script.
main() {
[ "$(uname -s)" = "Darwin" ] || fail "this tool is for macOS only"
for tool in curl tar sudo; do
  command -v "$tool" >/dev/null 2>&1 || fail "'$tool' is required but was not found"
done

case "${1:-}" in
  "")
    ;;
  --uninstall)
    [ -x "$BIN" ] || fail "usb-android-tethering is not installed; nothing to remove.
  (If the service is still there but its program is gone, run the installer again, then --uninstall.)"
    say "Removing usb-android-tethering (you may be asked for your password)…"
    sudo "$BIN" uninstall --purge || fail "uninstall failed; run: sudo $BIN uninstall --purge"
    say "Uninstalled. Your network settings are back to how they were."
    exit 0
    ;;
  -h|--help)
    printf 'usage: install.sh [--uninstall]\n\nBuilds usb-android-tethering from the tagged source and installs the background service.\nRequires Rust 1.88+ (cargo) and the Xcode Command Line Tools. No prebuilt binary is downloaded.\nUAT_VERSION=vX.Y.Z builds that tag instead of the latest release.\n\nHomebrew: brew install frosty-universe/usb-android-tethering/usb-android-tethering\n'
    exit 0
    ;;
  *)
    fail "unknown option: $1 (try --help)"
    ;;
esac

# Under sudo, cargo would leave root-owned files in your home folder.
if [ "$(id -u)" = 0 ] && [ -n "${SUDO_USER:-}" ]; then
  fail "run this without sudo; it asks for your password only when it needs it"
fi

case "${UAT_VERSION:-}" in
  "") ;;
  *[!0-9A-Za-z.+-]*) fail "UAT_VERSION must look like vX.Y.Z (got '$UAT_VERSION')" ;;
  v[0-9]*) ;;
  *) fail "UAT_VERSION must look like vX.Y.Z (got '$UAT_VERSION')" ;;
esac

# Everything the build and the install need is checked now, not minutes later.
{ xcode-select -p && xcrun --find cc; } >/dev/null 2>&1 \
  || fail "the Xcode Command Line Tools are missing. Run: xcode-select --install
  When that has finished, run this again."
# rustup's folder is not on PATH in a terminal that was open while Rust was installed.
command -v cargo >/dev/null 2>&1 || PATH="$PATH:${CARGO_HOME:-$HOME/.cargo}/bin"
command -v cargo >/dev/null 2>&1 || fail "cargo was not found. Install Rust 1.88+ (https://rustup.rs), then run this again.
  Or install with Homebrew, which builds the same source:
    brew install frosty-universe/usb-android-tethering/usb-android-tethering
    sudo usb-android-tethering install"
# From /, so that a toolchain pinned by the current folder does not count: the build is elsewhere.
rustv=$(cd / && rustc --version) \
  || fail "rustc does not run. With rustup, run: rustup default stable"
v=${rustv#rustc }
major=${v%%.*}
minor=${v#*.}
minor=${minor%%.*}
case "$major.$minor" in
  1.[0-9] | 1.[0-7][0-9] | 1.8[0-7])
    fail "Rust 1.88+ is required, found $rustv. Run: rustup update stable (Homebrew: brew upgrade rust)" ;;
esac
sudo -n true 2>/dev/null || (: </dev/tty) 2>/dev/null \
  || fail "installing needs your password and there is no terminal to ask for it; run this in Terminal"

if [ -n "${UAT_VERSION:-}" ]; then
  tag=$UAT_VERSION
else
  say "Finding the latest release…"
  # The page redirects to .../releases/tag/<tag>. The API would allow 60 requests an hour per address.
  latest=$(fetch -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest") \
    || fail "could not reach github.com. $NET_HINT"
  tag=${latest##*/releases/tag/}
fi
# The tag goes into a URL and a path, so GitHub's answer is checked like UAT_VERSION.
case $tag in
  *[!0-9A-Za-z.+-]*) fail "could not determine a release tag (got '$tag'). Set UAT_VERSION=vX.Y.Z and run this again." ;;
  v[0-9]*) ;;
  *) fail "could not determine a release tag (got '$tag'). Set UAT_VERSION=vX.Y.Z and run this again." ;;
esac

tmp=$(mktemp -d) || fail "could not create a temporary folder; check TMPDIR and free disk space"
trap 'rm -rf "$tmp"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

say "Downloading source $tag…"
url="https://github.com/$REPO/archive/refs/tags/$tag.tar.gz"
fetch -o "$tmp/src.tar.gz" "$url" \
  || fail "download failed: $url
  Nothing was installed. $NET_HINT"
tar -xzf "$tmp/src.tar.gz" -C "$tmp" \
  || fail "could not extract the source archive; nothing was installed. Check free disk space and run this again."
dir="$tmp/usb-android-tethering-${tag#v}"
[ -f "$dir/Cargo.toml" ] || fail "source archive has no Cargo.toml; nothing was installed"

say "Building $tag from source (this can take a few minutes)…"
# --target-dir beats CARGO_TARGET_DIR and cargo config, which would move the binary.
( cd "$dir" && cargo build --locked --release --target-dir "$dir/target" ) \
  || fail "build failed; nothing was installed. The first 'error' above says why
  (often: no connection to crates.io, or a full disk). Fix that and run this again."
built="$dir/target/release/usb-android-tethering"
[ -x "$built" ] || fail "build did not produce usb-android-tethering; nothing was installed.
  Remove any build.target setting (CARGO_BUILD_TARGET or cargo config) and run this again."
gotver=$("$built" --version 2>&1) || fail "built binary does not run on this Mac"
[ "$gotver" = "usb-android-tethering ${tag#v}" ] \
  || fail "built binary reports '$gotver', expected $tag"

say "Installing the background service (you may be asked for your password)…"
# Separate, so that a refused password is not reported as a half-done install.
sudo true || fail "sudo was refused; nothing was installed. Run this again from an administrator account."
trap 'printf "\ninterrupted while installing; run this again to finish, or with --uninstall to remove\n" >&2; exit 130' INT
sudo "$built" install \
  || fail "service install failed; the binary at $BIN may have been updated.
  Fix the error above and run this again."

cat <<EOF

  ✔ Installed. Next:
    1. Connect your Android phone with a USB data cable.
    2. On the phone, turn on USB tethering
       (Settings → search for "USB tethering").
    3. Check the connection (the command is not on your PATH):
         $BIN status

  Uninstall any time:
    curl -fsSL https://raw.githubusercontent.com/frosty-universe/usb-android-tethering/main/install.sh | sh -s -- --uninstall

EOF
}

main "$@"
