#!/usr/bin/env python3
"""Replace the Dx web-tool logos/favicons in the editor and in every web project.

The 10 status-bar web tools (and the 4 extra projects) each use the same
file names inside their own project:

    public/favicon.svg        app favicon
    public/logo-light.svg     light-theme logo
    public/logo-dark.svg      dark-theme logo
    public/icon.svg           (some projects)
    public/dx-icon.svg        (Train)
    app/icon.svg              (Media)
    src-tauri/icons/*         desktop icon set (kept untouched unless .ico/.png supplied)
    out/... and .dx/www/output/...   generated copies

The editor itself renders the status-bar strip from
`assets/icons/dx_web_tools/<id>-light-transparent.svg` and
`<id>-dark-transparent.svg`.

Usage
-----
    # 1. drop your icons here (one folder per tool):
    #      web/_logos/Whiteboard/favicon.svg
    #      web/_logos/Whiteboard/logo-light.svg
    #      web/_logos/Whiteboard/logo-dark.svg
    #    The folder names below are the project folder names.
    #
    # 2. preview what would change:
    python scripts/replace-web-logos.py --report
    #
    # 3. write the files:
    python scripts/replace-web-logos.py --apply
    #
    #    optional: --only Whiteboard --only Video
    #
    # `--report` also rewrites every LOGOS.md inventory (root, web/ and each
    # project) with the current state of every icon path.

Every copy is recorded. Nothing is deleted; `--apply` overwrites the target
files only when a matching source file exists.
"""
from __future__ import annotations

import argparse
import hashlib
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / "web"
LOGOS = WEB / "_logos"
APP_ICONS = ROOT / "assets" / "icons" / "dx_web_tools"

# project folder -> status-bar icon id (asset name in assets/icons/dx_web_tools)
TOOLS: dict[str, str] = {
    "Whiteboard": "whiteboard",
    "Graphics": "graphics",
    "Spreadsheets": "spreadsheets",
    "Video": "video",
    "Graph": "graph",
    "Media": "media",
    "Train": "train",
    "Router": "route",
    "3D": "3d",
    "Shader": "shader",
    # kept in sync even though they are not on the status-bar strip
    "Cms": "cms",
    "Metasearch": "metasearch",
    "Design": "design",
    "Presentations": "presentations",
}

# base file name -> accepted source extensions, in priority order
PROJECT_LOGOS: dict[str, tuple[str, ...]] = {
    "favicon.svg": (".svg",),
    "favicon.png": (".png",),
    "favicon.ico": (".ico",),
    "logo-light.svg": (".svg",),
    "logo-dark.svg": (".svg",),
    "icon.svg": (".svg",),
    "dx-icon.svg": (".svg",),
    "dx-logo-light.svg": (".svg",),
    "dx-logo-dark.svg": (".svg",),
    "logotext.png": (".png",),
}

STATUSBAR_VARIANTS = ("light-transparent", "dark-transparent")


def rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()[:12]


def copy_dirs(project: Path) -> list[Path]:
    """Copies that must follow the canonical project asset."""
    dirs = []
    for name in ("public", "out", "app"):
        candidate = project / name
        if candidate.is_dir():
            dirs.append(candidate)
    dx_out = project / ".dx" / "www" / "output"
    if dx_out.is_dir():
        dirs.append(dx_out)
    return dirs


def project_targets(project: Path) -> dict[str, Path]:
    """canonical target file -> path inside the project."""
    targets: dict[str, Path] = {}
    dirs = copy_dirs(project)
    for base in PROJECT_LOGOS:
        for base_dir in dirs:
            path = base_dir / base
            if path.exists():
                targets.setdefault(base, path)
                break
    # generated copies of existing canonical assets
    for base, canonical in list(targets.items()):
        for extra in (project / "out", project / ".dx" / "www" / "output"):
            candidate = extra / base
            if candidate.is_file():
                targets[f"copy:{rel(candidate)}"] = candidate
    return targets


def statusbar_targets(icon_id: str) -> dict[str, Path]:
    targets = {}
    for variant in STATUSBAR_VARIANTS:
        name = f"{icon_id}-{variant}.svg"
        targets[f"app:{name}"] = APP_ICONS / name
    return targets


def source_for(project_name: str, base_name: str) -> Path | None:
    folder = LOGOS / project_name
    if not folder.is_dir():
        return None
    stem = Path(base_name).stem
    for ext in PROJECT_LOGOS.get(base_name, (Path(base_name).suffix,)):
        candidate = folder / f"{stem}{ext}"
        if candidate.is_file():
            return candidate
    return None


def plan(project_name: str) -> list[tuple[Path, Path]]:
    project = WEB / project_name
    if not project.is_dir():
        return []
    pairs: list[tuple[Path, Path]] = []
    icon_id = TOOLS[project_name]

    favicon = source_for(project_name, "favicon.svg") or source_for(project_name, "favicon.png")
    for key, target in statusbar_targets(icon_id).items():
        if favicon and target.suffix == favicon.suffix:
            pairs.append((favicon, target))

    for _key, target in project_targets(project).items():
        source = source_for(project_name, target.name)
        if source and target.suffix == source.suffix:
            pairs.append((source, target))
    return pairs


def state(path: Path) -> str:
    if not path.exists():
        return "missing"
    return f"`{sha256(path)}`"


def render_project_logos(project_name: str, pairs: list[tuple[Path, Path]]) -> str:
    project = WEB / project_name
    icon_id = TOOLS[project_name]
    lines = [
        f"# {project_name} logos",
        "",
        f"Status-bar icon id: `{icon_id}`.",
        "",
        "## Where the logo is used",
        "",
        "| Target | Current | Source file |",
        "|---|---|---|",
    ]
    seen = set()
    for source, target in pairs:
        seen.add(target)
        lines.append(f"| `{rel(target)}` | {state(target)} | `{rel(source)}` |")
    for key, target in statusbar_targets(icon_id).items():
        if target in seen:
            continue
        lines.append(
            f"| `{rel(target)}` | {state(target)} | `web/_logos/{project_name}/favicon.svg` |"
        )
    for key, target in project_targets(project).items():
        if target in seen:
            continue
        expected = f"web/_logos/{project_name}/{target.name}"
        lines.append(f"| `{rel(target)}` | {state(target)} | `{expected}` |")
    profile = source_for(project_name, "favicon.svg")
    lines += [
        "",
        "## Replace",
        "",
        f"1. Put the new files in `web/_logos/{project_name}/` "
        "(`favicon.svg`, `logo-light.svg`, `logo-dark.svg`).",
        "2. Run `python scripts/replace-web-logos.py --report` to preview, "
        "then `--apply`.",
        "",
        f"Source folder: {'found' if (LOGOS / project_name).is_dir() else 'not created yet'}.",
        "",
    ]
    return "\n".join(lines)


def render_index(pairs_by_tool: dict[str, list[tuple[Path, Path]]]) -> str:
    lines = [
        "# Dx web-tool logos",
        "",
        "Generated by `scripts/replace-web-logos.py --report`. Do not hand-edit.",
        "",
        "Drop per-tool icons in `web/_logos/<Project>/` as `favicon.svg`, "
        "`logo-light.svg`, `logo-dark.svg`, then run:",
        "",
        "```text",
        "python scripts/replace-web-logos.py --report   # preview",
        "python scripts/replace-web-logos.py --apply    # copy",
        "```",
        "",
        "| Project | Status-bar id | Source folder | Targets |",
        "|---|---|---|---|",
    ]
    for project_name, icon_id in TOOLS.items():
        project = WEB / project_name
        if not project.is_dir():
            continue
        targets = len(statusbar_targets(icon_id)) + len(project_targets(project))
        source_ready = (LOGOS / project_name).is_dir()
        lines.append(
            f"| [{project_name}](web/{project_name}/LOGOS.md) | `{icon_id}` | "
            f"{'ready' if source_ready else 'empty'} | {targets} |"
        )
    lines += [
        "",
        "Status-bar strip: `assets/icons/dx_web_tools/<id>-light-transparent.svg` "
        "and `-dark-transparent.svg` (see `crates/workspace/src/status_bar.rs`).",
        "",
    ]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apply", action="store_true", help="write the files")
    parser.add_argument("--report", action="store_true", help="only report (default)")
    parser.add_argument(
        "--only",
        action="append",
        default=[],
        help="project folder name to limit to (repeatable)",
    )
    args = parser.parse_args()
    apply = args.apply
    selected = args.only or list(TOOLS)

    pairs_by_tool: dict[str, list[tuple[Path, Path]]] = {}
    for project_name in selected:
        pairs_by_tool[project_name] = plan(project_name)

    # inventories (root, web/, per project)
    (ROOT / "LOGOS.md").write_text(render_index(pairs_by_tool), encoding="utf-8")
    (WEB / "LOGOS.md").write_text(render_index(pairs_by_tool), encoding="utf-8")
    for project_name in selected:
        if (WEB / project_name).is_dir():
            (WEB / project_name / "LOGOS.md").write_text(
                render_project_logos(project_name, pairs_by_tool.get(project_name, [])),
                encoding="utf-8",
            )

    copied = 0
    for project_name, pairs in pairs_by_tool.items():
        for source, target in pairs:
            if not apply:
                print(f"would copy {rel(source)} -> {rel(target)}")
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, target)
            copied += 1
            print(f"copied {rel(source)} -> {rel(target)}")

    print()
    print(f"{'applied' if apply else 'dry-run'}: {copied if apply else 0} file(s) written")
    print("inventories: LOGOS.md, web/LOGOS.md, web/<Project>/LOGOS.md")
    if not apply and not any(pairs_by_tool.values()):
        print("note: no source icons found under web/_logos/<Project>/")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
