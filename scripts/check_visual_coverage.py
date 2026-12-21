#!/usr/bin/env python3
"""校验安装器 WizardPage 页面集合与 .github/visual-manifest.toml 声明覆盖一致。"""

from __future__ import annotations

import pathlib
import re
import sys
import tomllib

# WizardPage 枚举变体名到 visual-manifest.toml surface id 的显式映射。
PAGE_TO_SURFACE = {
    "Welcome": "welcome",
    "Maintenance": "maintenance",
    "License": "license",
    "Options": "options",
    "UninstallConfirm": "uninstall-confirm",
    "Installing": "installing",
    "Complete": "complete",
    "Error": "error",
}


def parse_wizard_pages(view_model_path: pathlib.Path) -> set[str]:
    text = view_model_path.read_text(encoding="utf-8")
    match = re.search(r"pub\s+enum\s+WizardPage\s*\{(.*?)\n\}", text, re.DOTALL)
    if not match:
        raise ValueError(f"未在 {view_model_path} 中找到 pub enum WizardPage")
    pages: set[str] = set()
    for raw_line in match.group(1).splitlines():
        line = raw_line.split("//", 1)[0].strip()
        if not line or line.startswith("#"):
            continue
        variant = line.rstrip(",").strip()
        if re.fullmatch(r"[A-Z][A-Za-z0-9_]*", variant):
            pages.add(variant)
    return pages


def main() -> int:
    root = pathlib.Path(".").resolve()
    vm_path = root / "crates" / "unbound-installer-ui" / "src" / "view_model.rs"
    manifest_path = root / ".github" / "visual-manifest.toml"

    if not vm_path.is_file():
        print(f"ERROR: 缺少文件 {vm_path}", file=sys.stderr)
        return 1
    if not manifest_path.is_file():
        print(f"ERROR: 缺少文件 {manifest_path}", file=sys.stderr)
        return 1

    pages = parse_wizard_pages(vm_path)
    if not pages:
        print("ERROR: 未能解析出任何 WizardPage 变体", file=sys.stderr)
        return 1

    with manifest_path.open("rb") as fh:
        manifest = tomllib.load(fh)

    boards = {
        str(b.get("id", "")).strip()
        for b in manifest.get("visual_boards", [])
        if isinstance(b, dict) and str(b.get("id", "")).strip()
    }
    surfaces = manifest.get("surfaces", [])
    surface_ids: set[str] = set()
    errors: list[str] = []

    for surface in surfaces:
        if not isinstance(surface, dict):
            continue
        sid = str(surface.get("id", "")).strip()
        board = str(surface.get("board", "")).strip()
        if not sid:
            errors.append("存在缺少 id 的 [[surfaces]] 条目")
            continue
        surface_ids.add(sid)
        if board not in boards:
            errors.append(f"surface '{sid}' 引用了未声明的 board '{board}'")
        states = surface.get("states") or []
        flows = surface.get("flows") or []
        if not states and not flows:
            errors.append(f"surface '{sid}' 未声明任何 states 或 flows")
        for kind, items in (("state", states), ("flow", flows)):
            for item in items:
                if not isinstance(item, dict):
                    continue
                iid = str(item.get("id", "")).strip()
                script = str(item.get("script", "")).strip()
                if not script:
                    errors.append(f"{kind} '{sid}/{iid}' 的 script 为空")

    unmapped = sorted(p for p in pages if p not in PAGE_TO_SURFACE)
    if unmapped:
        errors.append(f"存在未加入映射表的 WizardPage 变体: {', '.join(unmapped)}")

    expected_surfaces = {PAGE_TO_SURFACE[p] for p in pages if p in PAGE_TO_SURFACE}
    missing = sorted(expected_surfaces - surface_ids)
    if missing:
        errors.append(f"visual-manifest.toml 缺少以下页面 surface: {', '.join(missing)}")

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    print(
        f"OK: 已核对 {len(pages)} 个 WizardPage 变体，{len(boards)} 个模块画廊，"
        f"{len(surface_ids)} 个界面覆盖全部对齐。"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
