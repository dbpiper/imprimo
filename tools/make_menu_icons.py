"""Menu icons: Lucide SVGs from crates/imprimo-app/ui/icons drawn in a fixed gray at 36 px.

macOS: the app marks the menu images as templates, so the system colours them for a light
or dark menu (and dimmed for disabled items) – one black variant is enough. The 24 px icon
sits in a 30 px box (36 px image, shown at 18 pt), so it looks the size of system menu icons.
  python3 tools/make_menu_icons.py
"""
import os
import re

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ICONS = os.path.join(ROOT, "crates", "imprimo-app", "ui", "icons")
OUT = os.path.join(ICONS, "menu")
NAMES = [
    "folder-open", "folder", "wand-sparkles", "clock", "save", "copy", "package", "file-output", "printer", "log-out",
    "settings-2", "download", "upload",
    "droplet", "book-open", "folder-down", "files",
    "square", "layout-grid", "zoom-in", "zoom-out", "maximize", "scan",
    "file-text", "lightbulb", "keyboard", "info", "settings", "scroll-text", "refresh-cw", "bug", "code", "heart",
]
os.makedirs(OUT, exist_ok=True)
for f in os.listdir(OUT):
    os.remove(os.path.join(OUT, f))
for name in NAMES:
    svg = open(os.path.join(ICONS, name + ".svg")).read()
    svg = re.sub(r'width="24"', 'width="36"', svg, count=1)
    svg = re.sub(r'height="24"', 'height="36"', svg, count=1)
    svg = svg.replace('viewBox="0 0 24 24"', 'viewBox="-3 -3 30 30"', 1)
    svg = svg.replace('stroke-width="2"', 'stroke-width="1.9"', 1)
    out = svg.replace('stroke="currentColor"', 'stroke="#000000"').replace('fill="currentColor"', 'fill="#000000"')
    open(os.path.join(OUT, f"{name}.svg"), "w").write(out)
print(len(NAMES), "menu icons")
