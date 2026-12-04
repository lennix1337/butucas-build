#!/usr/bin/env python3
"""Contact sheets of the title's UI shapes a diagnostics run collected.

  python scripts/ui-shapes.py <folder of VICTORY_DUMP_UI> [out.png] [--all]

Reads shapes.txt and the <hash>.shape files (the folder holds game data: it stays
outside the repository), groups the shapes that sit together in one draw (an
icon is a disc, a rim and a glyph at one place), draws each group in the
colours and place the title gave it, and prints its hashes under it. Groups
that hold only hashes of the glyph table (GLYPHS and TRIGGER_OUTLINES in
crates/victory-gpu/src/prompts.rs) are left out unless --all. Look at the
picture, name each unknown icon (d-pad up, Menu, View, a badge, a hold ring,
a size of A...), and add its hashes to the table with its kind.
"""
import re, struct, sys
from collections import defaultdict
from PIL import Image, ImageDraw

CELL, COLS, NEAR, MAX_EXTENT = 200, 6, 0.04, 0.2


def known(root):
    src = open(root + "/crates/victory-gpu/src/prompts.rs", encoding="utf-8").read()
    return {int(h.replace("_", ""), 16) for h in re.findall(r"0x([0-9a-f_]{19})", src)}


def read_shape(path):
    b = open(path, "rb").read()
    nv, nt = struct.unpack_from("<II", b, 0)
    verts = [struct.unpack_from("<IIff", b, 8 + 16 * i) for i in range(nv)]
    at = 8 + 16 * nv
    tris = [struct.unpack_from("<HHH", b, at + 6 * t) for t in range(nt)]
    return verts, tris


LINE = re.compile(
    r"^([0-9a-f]{16}) frame (\d+) tris (\d+) verts (\d+) elem (\d+) vs (\S*) +indices (\d+) colour ([0-9a-f]{8}) "
    r".* sx (\S+) sy (\S+) tx (\S+) ty (\S+)$"
)


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    folder = args[0]
    out = args[1] if len(args) > 1 else folder + "/sheet.png"
    root = __file__.rsplit("scripts", 1)[0].rstrip("/\\") or "."
    skip = set() if "--all" in sys.argv else known(root)
    groups = defaultdict(list)  # (frame, vs, indices) -> members
    seen = set()
    for line in open(folder + "/shapes.txt", encoding="utf-8"):
        m = LINE.match(line.strip())
        if not m or m[1] in seen:
            continue
        seen.add(m[1])
        h = int(m[1], 16)
        groups[(m[2], m[6], m[7])].append((h, m[8], float(m[9]), float(m[10]), float(m[11]), float(m[12])))
    clusters = []
    for members in groups.values():
        done = [False] * len(members)
        for i, a in enumerate(members):
            if done[i]:
                continue
            c = [a]
            done[i] = True
            for j, b in enumerate(members):
                if not done[j] and any(abs(b[4] - x[4]) <= NEAR and abs(b[5] - x[5]) <= NEAR for x in c):
                    c.append(b)
                    done[j] = True
            clusters.append(c)
    shown = []
    for c in clusters:
        if len(c) > 8 or all(m[0] in skip for m in c):
            continue
        pts = []
        for h, colour, sx, sy, tx, ty in c:
            verts, _ = read_shape(f"{folder}/{h:016x}.shape")
            pts += [(sx * v[2] + tx, sy * v[3] + ty) for v in verts]
        xs, ys = [p[0] for p in pts], [p[1] for p in pts]
        if max(max(xs) - min(xs), max(ys) - min(ys)) > MAX_EXTENT:
            continue
        shown.append((c, (min(xs), min(ys), max(xs), max(ys))))
    rows = (len(shown) + COLS - 1) // COLS or 1
    img = Image.new("RGB", (COLS * CELL, rows * (CELL + 30)), (110, 110, 110))
    d = ImageDraw.Draw(img)
    for k, (c, (x0, y0, x1, y1)) in enumerate(shown):
        ox, oy = (k % COLS) * CELL, (k // COLS) * (CELL + 30)
        scale = (CELL - 20) / max(x1 - x0, y1 - y0, 1e-9)
        for h, colour, sx, sy, tx, ty in c:
            verts, tris = read_shape(f"{folder}/{h:016x}.shape")
            rgb = tuple(int(colour[i : i + 2], 16) for i in (6, 4, 2))  # the word is ABGR
            P = [(ox + 10 + (sx * v[2] + tx - x0) * scale, oy + 10 + (sy * v[3] + ty - y0) * scale) for v in verts]
            for t in tris:
                d.polygon([P[t[0]], P[t[1]], P[t[2]]], fill=rgb)
        d.text((ox + 4, oy + CELL - 4), "\n".join(f"{m[0]:016x}"[:16] for m in c[:2]), fill=(255, 255, 0))
        d.text((ox + 4, oy + CELL + 14), f"#{k} {len(c)} shapes", fill=(255, 255, 0))
    img.save(out)
    print(f"{len(shown)} icons of {len(clusters)} groups -> {out}")
    for k, (c, _) in enumerate(shown):
        print(k, " ".join(f"{m[0]:016x}" for m in c))


main()
