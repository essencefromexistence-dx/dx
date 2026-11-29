#!/usr/bin/env bash
# Cross-build an unsigned DX Code macOS binary from this Windows host via WSL.
# The existing macOS SDK and LLVM toolchain are reused; no CI/CD is involved.
set -euo pipefail

TARGET="${1:-x86_64-apple-darwin}"
JOBS="${2:-2}"
case "$TARGET" in
  x86_64-apple-darwin)
    UPPER=X86_64_APPLE_DARWIN
    TARGET_ENV=x86_64_apple_darwin
    TARGET_DIR_NAME=macos-x64
    ARTIFACT_NAME=dx-code-macos-x64
    ;;
  aarch64-apple-darwin)
    UPPER=AARCH64_APPLE_DARWIN
    TARGET_ENV=aarch64_apple_darwin
    TARGET_DIR_NAME=macos-arm64
    ARTIFACT_NAME=dx-code-macos-arm64
    ;;
  *)
    echo "Unsupported macOS target: $TARGET" >&2
    exit 1
    ;;
esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SDK_ROOT="${DX_MACOS_SDK:-/opt/macos-sdk14/MacOSX14.5.sdk}"
LLVM_BIN="${DX_LLVM_BIN:-/usr/bin}"
TARGET_DIR="${DX_CARGO_TARGET_DIR:-$REPO_ROOT/target/$TARGET_DIR_NAME}"
RELEASE_DIR="${DX_RELEASE_DIR:-/mnt/g/Dx/release}"
ARTIFACT="$TARGET_DIR/$TARGET/release/dx-code"
DEST="$RELEASE_DIR/$ARTIFACT_NAME"
WRAPPER="/tmp/dx-code-clang-$TARGET.sh"

[[ -d "$SDK_ROOT" ]] || { echo "macOS SDK not found: $SDK_ROOT" >&2; exit 1; }
mkdir -p "$RELEASE_DIR" "$TARGET_DIR"
[[ -f "$HOME/.cargo/env" ]] && source "$HOME/.cargo/env"

cat > "$WRAPPER" <<WRAPPER_EOF
#!/bin/sh
exec "$LLVM_BIN/clang" --target=$TARGET -isysroot "$SDK_ROOT" -fuse-ld=lld -L"$SDK_ROOT/usr/lib" "\$@"
WRAPPER_EOF
chmod +x "$WRAPPER"

cd "$REPO_ROOT"
export CARGO_TARGET_DIR="$TARGET_DIR"
export CARGO_INCREMENTAL=0
export CARGO_NET_GIT_FETCH_WITH_CLI=true
export PROTOC=/usr/bin/protoc
export SDKROOT="$SDK_ROOT"
export MACOSX_DEPLOYMENT_TARGET=12.0
export LIBCLANG_PATH="$LLVM_BIN/../lib/llvm-18/lib"
export COREAUDIO_SDK_PATH="$SDK_ROOT"
export BINDGEN_EXTRA_CLANG_ARGS="-isysroot $SDK_ROOT -F $SDK_ROOT/System/Library/Frameworks"
export "CARGO_TARGET_${UPPER}_LINKER=$WRAPPER"
export "CARGO_TARGET_${UPPER}_AR=$LLVM_BIN/llvm-ar-18"
export "CARGO_TARGET_${UPPER}_RANLIB=$LLVM_BIN/llvm-ranlib-18"
export "CC_${TARGET_ENV}=$WRAPPER"
export "CXX_${TARGET_ENV}=$WRAPPER"
export "AR_${TARGET_ENV}=$LLVM_BIN/llvm-ar-18"
export "RANLIB_${TARGET_ENV}=$LLVM_BIN/llvm-ranlib-18"
export AR="$LLVM_BIN/llvm-ar-18"
export RANLIB="$LLVM_BIN/llvm-ranlib-18"

echo "Repository: $REPO_ROOT"
echo "Commit: $(git rev-parse HEAD)"
echo "Target: $TARGET"
echo "SDK: $SDK_ROOT"
echo "Target directory: $TARGET_DIR"
rustc -V
cargo -V
df -h "$TARGET_DIR"

rustup target add "$TARGET"
cargo build -p zed --release --bin dx-code --locked --target "$TARGET" -j "$JOBS"

test -s "$ARTIFACT" || { echo "Build did not produce $ARTIFACT" >&2; exit 1; }
file "$ARTIFACT"
install -m 0755 "$ARTIFACT" "$DEST"
sha256sum "$DEST" > "$DEST.sha256"
commit="$(git rev-parse HEAD)"
bytes="$(stat -c %s "$DEST")"
sha256="$(sha256sum "$DEST" | awk '{print $1}')"
built_utc="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
cat > "$DEST.json" <<JSON
{
  "artifact": "$ARTIFACT_NAME",
  "commit": "$commit",
  "target": "$TARGET",
  "built_utc": "$built_utc",
  "bytes": $bytes,
  "sha256": "$sha256",
  "signed": false,
  "command": "cargo build -p zed --release --bin dx-code --locked --target $TARGET -j $JOBS"
}
JSON

echo "Installed unsigned macOS binary: $DEST"
echo "SHA-256: $sha256"
echo "macOS runtime verification, signing and notarization require a Mac."
