#!/usr/bin/env bash
# Build the small Darwin compiler-rt archive required by webrtc-sys.
# No standalone prebuilt libclang_rt.osx.a exists for the installed LLVM 18
# toolchain, so this builds only compiler-rt builtins from LLVM's official
# release source. It does not build LLVM or Clang.
set -euo pipefail

TARGET="${1:-x86_64-apple-darwin}"
JOBS="${2:-2}"
case "$TARGET" in
  x86_64-apple-darwin) ARCH=x86_64 ;;
  aarch64-apple-darwin) ARCH=arm64 ;;
  *) echo "Unsupported compiler-rt target: $TARGET" >&2; exit 1 ;;
esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TOOLCHAIN_DIR="${DX_MACOS_TOOLCHAIN_DIR:-$REPO_ROOT/target/macos-toolchain}"
SDK_ROOT="${DX_MACOS_SDK:-/opt/macos-sdk14/MacOSX14.5.sdk}"
LLVM_BIN="${DX_LLVM_BIN:-/usr/bin}"
VERSION=18.1.3
COMPILER_RT_URL="https://github.com/llvm/llvm-project/releases/download/llvmorg-$VERSION/compiler-rt-$VERSION.src.tar.xz"
CMAKE_URL="https://github.com/llvm/llvm-project/releases/download/llvmorg-$VERSION/cmake-$VERSION.src.tar.xz"
COMPILER_RT_SHA256=9a7df9300413696b0c4f7ff1e2729cb82aca375f35c05d698c44f26a4edf1c27
CMAKE_SHA256=acfecb615d41c5b1a0a31e15324994ca06f7a3f37d8958d719b20de0d217b71b

[[ -d "$SDK_ROOT" ]] || { echo "macOS SDK not found: $SDK_ROOT" >&2; exit 1; }
[[ -f "$HOME/.cargo/env" ]] && source "$HOME/.cargo/env"
mkdir -p "$TOOLCHAIN_DIR" "$TOOLCHAIN_DIR/lib/darwin"
cd "$TOOLCHAIN_DIR"

fetch() {
  local url="$1" file="$2" expected="$3"
  if [[ ! -f "$file" ]]; then
    curl -fL --retry 3 -o "$file" "$url"
  fi
  echo "$expected  $file" | sha256sum -c -
}

fetch "$COMPILER_RT_URL" "compiler-rt-$VERSION.src.tar.xz" "$COMPILER_RT_SHA256"
fetch "$CMAKE_URL" "cmake-$VERSION.src.tar.xz" "$CMAKE_SHA256"
[[ -d "compiler-rt-$VERSION.src" ]] || tar -xf "compiler-rt-$VERSION.src.tar.xz"
[[ -d "cmake-$VERSION.src" ]] || tar -xf "cmake-$VERSION.src.tar.xz"
[[ -e cmake ]] || ln -s "cmake-$VERSION.src" cmake

WRAPPER="$TOOLCHAIN_DIR/clang-$TARGET.sh"
cat > "$WRAPPER" <<WRAPPER_EOF
#!/usr/bin/env bash
args=()
expect_framework=0
for arg in "\$@"; do
  if [ "\$expect_framework" -eq 1 ]; then
    [ "\$arg" = "Appkit" ] && arg="AppKit"
    expect_framework=0
  fi
  case "\$arg" in
    -framework) expect_framework=1 ;;
    -Wl,-rpath,/usr/lib/x86_64-linux-gnu) continue ;;
  esac
  args+=("\$arg")
done
exec "$LLVM_BIN/clang" --target=$TARGET -isysroot "$SDK_ROOT" -fuse-ld=lld "\${args[@]}"
WRAPPER_EOF
chmod +x "$WRAPPER"

BUILD_DIR="$TOOLCHAIN_DIR/compiler-rt-build-$ARCH"
mkdir -p "$BUILD_DIR"
cd "$BUILD_DIR"
CC="$WRAPPER" CXX="$WRAPPER" cmake "$TOOLCHAIN_DIR/compiler-rt-$VERSION.src" \
  -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_SYSTEM_NAME=Darwin \
  -DCMAKE_OSX_SYSROOT="$SDK_ROOT" \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=12.0 \
  -DCMAKE_C_COMPILER="$WRAPPER" \
  -DCMAKE_CXX_COMPILER="$WRAPPER" \
  -DCMAKE_AR="$LLVM_BIN/llvm-ar-18" \
  -DCMAKE_RANLIB="$LLVM_BIN/llvm-ranlib-18" \
  -DCMAKE_LIPO="$LLVM_BIN/llvm-lipo-18" \
  -DCOMPILER_RT_DEFAULT_TARGET_TRIPLE="$TARGET" \
  -DCOMPILER_RT_BUILD_BUILTINS=ON \
  -DCOMPILER_RT_BUILD_CRT=OFF \
  -DCOMPILER_RT_BUILD_SANITIZERS=OFF \
  -DCOMPILER_RT_BUILD_XRAY=OFF \
  -DCOMPILER_RT_BUILD_LIBFUZZER=OFF \
  -DCOMPILER_RT_BUILD_PROFILE=OFF \
  -DCOMPILER_RT_ENABLE_IOS=OFF \
  -DDARWIN_osx_ARCHS="$ARCH" \
  -DDARWIN_osx_BUILTIN_ARCHS="$ARCH" \
  -DDARWIN_macosx_CACHED_SYSROOT="$SDK_ROOT" \
  -DDARWIN_macosx_OVERRIDE_SDK_VERSION=14.5
cmake --build . --target builtins -j "$JOBS"

BUILT="$BUILD_DIR/lib/darwin/libclang_rt.osx.a"
DEST="$TOOLCHAIN_DIR/lib/darwin/libclang_rt.osx.a"
test -s "$BUILT"
install -m 0644 "$BUILT" "$DEST"
sha256sum "$DEST" > "$DEST.sha256"
cat > "$DEST.json" <<JSON
{
  "artifact": "libclang_rt.osx.a",
  "target": "$TARGET",
  "llvm_version": "$VERSION",
  "compiler_rt_url": "$COMPILER_RT_URL",
  "compiler_rt_sha256": "$COMPILER_RT_SHA256",
  "cmake_url": "$CMAKE_URL",
  "cmake_sha256": "$CMAKE_SHA256",
  "built_utc": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
JSON

echo "Installed Darwin compiler runtime: $DEST"
