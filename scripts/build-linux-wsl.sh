#!/usr/bin/env bash
# Build the DX Code Linux x64 release binary from this Windows host via WSL.
# No CI/CD and no external build service are used.
set -euo pipefail

JOBS="${1:-2}"
SKIP_DEPS="${2:-0}"
TARGET="x86_64-unknown-linux-gnu"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_DIR="${DX_CARGO_TARGET_DIR:-$REPO_ROOT/target/linux-x64}"
RELEASE_DIR="${DX_RELEASE_DIR:-/mnt/g/Dx/release}"
ARTIFACT="$TARGET_DIR/$TARGET/release/dx-code"
DEST="$RELEASE_DIR/dx-code-linux-x64"

mkdir -p "$RELEASE_DIR" "$TARGET_DIR"
[[ -f "$HOME/.cargo/env" ]] && source "$HOME/.cargo/env"

repair_wsl1_sysusers() {
  if [[ "$(uname -r)" != 4.4.*Microsoft* ]]; then
    return 0
  fi
  echo "WSL1 detected: applying the systemd-sysusers F_OFD_SETLKW workaround."
  echo "Affected package scripts are backed up as *.dxcode-wsl1.bak."
  local file
  for file in /var/lib/dpkg/info/*.postinst; do
    if grep -qE '^[[:space:]]*systemd-sysusers' "$file" &&
      ! grep -qE '^[[:space:]]*systemd-sysusers.*\|\| true' "$file"; then
      [[ -e "$file.dxcode-wsl1.bak" ]] || cp -a "$file" "$file.dxcode-wsl1.bak"
      sed -i '/^[[:space:]]*systemd-sysusers/ s/$/ || true/' "$file"
    fi
  done
  dpkg --configure -a
  apt-get -f install -y
}

required_packages=(
  gcc g++ libasound2-dev libfontconfig-dev libgit2-dev libglib2.0-dev
  libgtk-3-dev libjavascriptcoregtk-4.1-dev libsoup-3.0-dev libssl-dev
  libva-dev libvulkan1 libwayland-dev libwebkit2gtk-4.1-dev libx11-xcb-dev
  libxkbcommon-x11-dev libzstd-dev make cmake clang lld llvm jq git curl
  gettext-base elfutils libsqlite3-dev musl-tools musl-dev build-essential
  pipewire xdg-desktop-portal
)

if [[ "$SKIP_DEPS" != "1" ]]; then
  missing=()
  for package in "${required_packages[@]}"; do
    if ! dpkg-query -W -f='${Status}' "$package" 2>/dev/null | grep -q 'install ok installed'; then
      missing+=("$package")
    fi
  done
  if ((${#missing[@]})); then
    echo "Installing missing prebuilt Ubuntu packages: ${missing[*]}"
    # The upstream script is checked out with CRLF on Windows. Feed WSL a
    # sanitized stream so Bash never sees carriage returns as commands.
    if ! bash <(tr -d '\r' < "$REPO_ROOT/script/linux"); then
      repair_wsl1_sysusers
      bash <(tr -d '\r' < "$REPO_ROOT/script/linux")
    fi
  fi
fi

for command in cargo rustc clang lld protoc pkg-config; do
  command -v "$command" >/dev/null || { echo "Missing command: $command" >&2; exit 1; }
done
pkg-config --exists gtk+-3.0 wayland-client x11 xkbcommon xkbcommon-x11 alsa openssl webkit2gtk-4.1 javascriptcoregtk-4.1 || {
  echo "One or more Linux development modules are missing. Run without -SkipDependencyInstall." >&2
  exit 1
}

cd "$REPO_ROOT"
export CARGO_TARGET_DIR="$TARGET_DIR"
export CARGO_INCREMENTAL=0
export CARGO_NET_GIT_FETCH_WITH_CLI=true
export PROTOC=/usr/bin/protoc
export RUST_MIN_STACK=16777216

echo "Repository: $REPO_ROOT"
echo "Commit: $(git rev-parse HEAD)"
echo "Target: $TARGET"
echo "Target directory: $TARGET_DIR"
rustc -V
cargo -V
df -h "$TARGET_DIR"

cargo build -p zed --release --bin dx-code --locked --target "$TARGET" -j "$JOBS"

test -s "$ARTIFACT" || { echo "Build did not produce $ARTIFACT" >&2; exit 1; }
file "$ARTIFACT"
readelf -h "$ARTIFACT" | grep -E 'Class:|Machine:|Type:'

install -m 0755 "$ARTIFACT" "$DEST"
sha256sum "$DEST" > "$DEST.sha256"
commit="$(git rev-parse HEAD)"
bytes="$(stat -c %s "$DEST")"
sha256="$(sha256sum "$DEST" | awk '{print $1}')"
built_utc="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
cat > "$DEST.json" <<JSON
{
  "artifact": "dx-code-linux-x64",
  "commit": "$commit",
  "target": "$TARGET",
  "built_utc": "$built_utc",
  "bytes": $bytes,
  "sha256": "$sha256",
  "command": "cargo build -p zed --release --bin dx-code --locked --target $TARGET -j $JOBS"
}
JSON

echo "Installed: $DEST"
echo "SHA-256: $sha256"
