"""Resolves the writer census (VICTORY_ANNOUNCE_CENSUS) to functions of the title.

usage: python scripts/announce-resolve.py <census folder> --image <title exe> --fd <fast-decomp exe> [--notes <notes file>]...

Writes report.txt into the census folder (which stays outside the repository). Per category: the functions that
touched the memory, with how often, how much, in which regions and from which callers. A function whose address
appears in one of the --notes files is marked "noted".
"""

import argparse
import bisect
import collections
import csv
import json
import struct
import subprocess
from pathlib import Path

FILES = ["writers", "descriptors", "fences", "readers", "textures"]
MOST = 80


def image_base(path):
    with open(path, "rb") as f:
        head = f.read(4096)
    nt = struct.unpack_from("<I", head, 0x3C)[0]
    return struct.unpack_from("<Q", head, nt + 24 + 24)[0]


def functions(fd, image):
    out = subprocess.run([fd, "functions", image, "--json"], check=True, capture_output=True, text=True).stdout
    all_ = sorted((int(f["address"], 16), f["size"], f["name"]) for f in json.loads(out))
    return all_, [f[0] for f in all_]


def rows(folder, name):
    path = folder / name
    if not path.exists():
        return []
    with open(path, newline="") as f:
        return list(csv.DictReader(f))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("folder", type=Path)
    ap.add_argument("--image", required=True)
    ap.add_argument("--fd", required=True)
    ap.add_argument("--notes", action="append", default=[])
    args = ap.parse_args()
    base = image_base(args.image)
    funcs, starts = functions(args.fd, args.image)
    notes = " ".join(Path(n).read_text(encoding="utf-8", errors="replace").lower() for n in args.notes)

    def name(code):
        """An RVA ("0x..") as its function; anything else as it is."""
        if not code.startswith("0x"):
            return code or "-"
        va = base + int(code, 16)
        i = bisect.bisect_right(starts, va) - 1
        if i < 0 or va >= funcs[i][0] + funcs[i][1]:
            return f"{va:#x} (no function)"
        start, _, label = funcs[i]
        mark = " [noted]" if f"{start:#x}" in notes else ""
        plain = "" if label.startswith("sub_") else f" {label}"
        return f"{start:#x}+{va - start:#x}{plain}{mark}"

    meta = {r["key"]: r["value"] for r in rows(args.folder, "meta.csv")}
    labels = []
    for key, value in meta.items():
        if key.startswith("global_"):
            labels.append((int(value, 16), key[7:]))
        elif key == "chunk_area":
            labels.append((int(value.split("..")[0], 16), "chunk area"))
    coverage = rows(args.folder, "coverage.csv")
    regions = {}
    for r in coverage:
        at, size = int(r["region"], 16), int(r["bytes"])
        tags = [tag for p, tag in labels if at <= p < at + size]
        tags += ["write-combined"] if r["write_combined"] == "1" else []
        regions[r["region"]] = f"{r['region']} ({size / 2**20:.1f} MB {r['kind']}{', ' if tags else ''}{', '.join(tags)})"

    out = ["Writer census", ""]
    out += [f"{k}: {v}" for k, v in meta.items()]
    out += ["", "Coverage (64 KiB blocks): watched, written, written with a writer seen, armed, card-written"]
    for r in coverage:
        w, s = int(r["written_blocks"]), int(r["written_with_writer"])
        if int(r["watched_blocks"]) + w + int(r["card_blocks"]) == 0:
            continue
        share = f"{100 * s / w:.0f} %" if w else "-"
        by = " <- ".join(name(c) for c in r["allocated_by"].split(";")[:3] if c)
        out.append(f"  {regions[r['region']]}: {r['watched_blocks']}, {w}, {s} ({share}), {r['armed_blocks']}, {r['card_blocks']}; allocated by {by or '-'}")

    for file in FILES:
        # (what, the function that did it) -> counts, regions, call chains. Where the access is ours or a stub, or the
        # row is a call and not a fault, the first title frame of the stack is the function.
        groups = {}
        for r in rows(args.folder, f"{file}.csv"):
            stack = [c for c in r["stack"].split(";") if c]
            code, callers = r["rip"], stack
            if not code.startswith("0x"):
                via = code or "call"
                code, callers = (stack[0], stack[1:]) if stack else ("", [])
            else:
                via = "direct"
            key = (r["what"], via.split("+")[0], name(code).split("+0x")[0], name(code))
            g = groups.setdefault(key, [0, 0, collections.Counter(), collections.Counter()])
            g[0] += int(r["count"])
            g[1] += int(r["bytes"])
            g[2][regions.get(r["region"], r["region"])] += int(r["count"])
            g[3][" <- ".join(name(c) for c in callers[:5])] += int(r["count"])
        out += ["", f"== {file}: {len(groups)} sites =="]
        for what in sorted({k[0] for k in groups}):
            mine = sorted((kv for kv in groups.items() if kv[0][0] == what), key=lambda kv: -kv[1][0])
            out += ["", f"-- {what}: {len(mine)} sites"]
            for (_, via, _, site), (count, size, where, chains) in mine[:MOST]:
                out.append(f"  {site} [{via}] x{count}, {size} B; in {'; '.join(w for w, _ in where.most_common(3))}")
                out += [f"      from {c} (x{n})" for c, n in chains.most_common(3) if c]
            if len(mine) > MOST:
                out.append(f"  ... {len(mine) - MOST} more in {file}.csv")

    report = args.folder / "report.txt"
    report.write_text("\n".join(out) + "\n", encoding="utf-8")
    print(report)


if __name__ == "__main__":
    main()
