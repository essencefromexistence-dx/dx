#!/usr/bin/env python3
"""Apply cxx PR #1723 to local Cargo sources and generated macOS headers.

The released cxx header omits Slice::iterator::element_type. Apple's libc++
instantiates std::pointer_traits while checking contiguous_iterator, which
turns that omission into a hard C++20 error. The one-line fix is safe, matches
the upstream open PR, and is needed only by this macOS cross-build.
"""
from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path

MARKER = "class Slice<T>::iterator final {"
ANCHOR = "  using value_type = T;\n"
INSERT = "  using element_type = T;\n"
BACKUP_SUFFIX = ".dxcode-apple-libcxx.bak"


def patch_file(path: Path) -> bool:
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return False
    if MARKER not in text:
        return False
    start = text.index(MARKER)
    end = text.find("\n};", start)
    if end < 0:
        return False
    section = text[start:end]
    if INSERT in section:
        return False
    if ANCHOR not in section:
        return False
    backup = path.with_name(path.name + BACKUP_SUFFIX)
    if not backup.exists():
        shutil.copy2(path, backup)
    section = section.replace(ANCHOR, ANCHOR + INSERT, 1)
    path.write_text(text[:start] + section + text[end:], encoding="utf-8", newline="")
    print(f"patched {path}")
    return True


def main() -> int:
    repo = Path(__file__).resolve().parent.parent
    cargo_home = Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")))
    registry = cargo_home / "registry" / "src"
    candidates: list[Path] = []
    if registry.exists():
        for pattern in (
            "*/cxx-build-*/include/cxx.h",
            "*/cxx-build-*/src/gen/include/cxx.h",
            "*/cxx-*/include/cxx.h",
        ):
            candidates.extend(registry.glob(pattern))
    target = repo / "target" / "macos-x64"
    if target.exists():
        candidates.extend(target.rglob("cxx.h"))

    seen: set[Path] = set()
    patched = 0
    for path in candidates:
        resolved = path.resolve()
        if resolved in seen:
            continue
        seen.add(resolved)
        patched += int(patch_file(path))

    print(f"cxx Apple libc++ compatibility patch: {patched} file(s) updated")
    return 0


if __name__ == "__main__":
    sys.exit(main())
