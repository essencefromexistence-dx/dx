# Building DX Code locally

DX Code release binaries are built from this Windows workstation. No GitHub
Actions, CircleCI, or other hosted CI/CD service is required or used.

## Prebuilt-first rule

The DX fork has no published patched binaries, so the application itself must be
compiled from this repository. Compilers and Linux system libraries are consumed
as prebuilt packages: MSVC on Windows, Ubuntu packages inside WSL, and the
existing LLVM/macOS SDK toolchain for the macOS cross-build.

## Output

Artifacts are copied to `G:\Dx\release` with a `.json` manifest and `.sha256`
checksum:

| Target | Artifact |
| --- | --- |
| Windows x64 | `dx-code-windows-x64.exe` |
| Linux x64 | `dx-code-linux-x64` |
| macOS x64 | `dx-code-macos-x64` |
| macOS arm64 | `dx-code-macos-arm64` |

Build logs are written to `G:\Temp\UserTemp\opencode\dx-code-builds`.

## Build one target

```powershell
cd G:\Dx\code
powershell -ExecutionPolicy Bypass -File scripts\build-all-targets.ps1 `
  -Targets linux-x64 -Jobs 2
```

The working tree must be clean so the artifact manifest names the commit that
actually produced the binary. The script checks for at least 12 GB free on `G:`
before every target.

## Build the three x64 operating systems

```powershell
powershell -ExecutionPolicy Bypass -File G:\Dx\code\scripts\build-all-targets.ps1 `
  -Targets windows-x64,linux-x64,macos-x64 -Jobs 2
```

Run targets one at a time when disk space is limited. Each target uses an
isolated Cargo target directory where applicable, so the Windows build is not
overwritten by a Linux or macOS build.

## Platform notes

### Windows

Built natively with MSVC. `WebView2Loader.dll` is copied beside the release
executable when Cargo produces it.

### Linux

Built inside WSL distro `Colab1` (Ubuntu 24.04). Missing development packages
are installed through the repository's `script/linux`, which uses prebuilt
Ubuntu packages. WSL1 does not implement the `F_OFD_SETLKW` lock used by
`systemd-sysusers`; if package configuration hits that kernel limitation, the
script backs up affected maintainer scripts and makes only that call non-fatal.
The resulting binary dynamically links the normal GTK, Wayland, X11, ALSA,
OpenSSL, and WebKitGTK runtime libraries.

### macOS

Cross-compiled inside WSL with LLVM 18 and the existing SDK at
`/opt/macos-sdk14/MacOSX14.5.sdk`. Apple's `metal` compiler is not available on
Linux, so this target enables `gpui_platform/runtime_shaders`: the Metal source
is embedded and compiled on the Mac at runtime. The cross-link wrapper normalizes
`webrtc-sys`'s `Appkit` framework typo to `AppKit` and drops a Linux-only rpath.
`webrtc-sys` requires Darwin compiler-rt; because no standalone prebuilt
`libclang_rt.osx.a` exists for this toolchain,
`build-macos-compiler-rt.sh` builds only the builtins from LLVM 18.1.3's official
source. Both source URLs and SHA-256 hashes are pinned in that script and copied
to the generated runtime metadata. The build also applies the one-line
`Slice::iterator::element_type` compatibility fix from open cxx PR #1723 to the
local Cargo source and generated headers; released cxx does not contain it yet.
The output is an **unsigned** Mach-O binary.
It cannot be run, signed, notarized, or release-qualified on Windows; those steps
require a Mac.

MIT OR Apache-2.0
updated: 2026-11-29 00:00 UTC
