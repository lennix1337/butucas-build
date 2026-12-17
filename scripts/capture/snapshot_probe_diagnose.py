"""Analyze actual snapshot_probe::log counters, not PCIe traffic or speedups.

The probe publishes coherent per-fetch totals under one mutex. The Meter
calls late_line about once a second; zero-fetch resets may print nothing.
The reset precedes its timestamp, so the prior-prior observed probe line
is a conservative lower bound on the preceding reset in a single process.
Only entire reporting periods bounded inside the requested window count.
This bounds counter publication, not the start/end of each GPU fetch.
"""

import argparse
import json
import math
import re
from datetime import datetime
from pathlib import Path


FIELDS = (
    "fetches", "physical_bytes", "tiles", "samples", "sample_bytes",
    "vsr_packet_bytes", "vsp_packet_bytes", "vsr_packed", "vsp_packed",
    "unsupported_tiles", "capped", "invalid_fetches", "scan_ns",
)
PREFIX = "snapshot transport probe "
FORMAT = re.compile(
    r"snapshot transport probe 1/64: " +
    " ".join(rf"{key}=([0-9]+)" for key in FIELDS) + "$"
)
STAMP = re.compile(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)\s+")
ANSI = re.compile(r"\x1b\[[0-9;]*m")
TILE = 4096
SCAN_LIMIT = 1 << 20


def read_window(path):
    words = path.read_text(encoding="utf-8-sig").split()
    if len(words) != 2:
        raise ValueError("window must contain exactly two Unix timestamps")
    window = tuple(map(float, words))
    check_window(window)
    return window


def check_window(window):
    start, end = window
    if not math.isfinite(start) or not math.isfinite(end) or start >= end:
        raise ValueError("window must be finite and increasing")


def parse_line(line):
    line = ANSI.sub("", line.rstrip())
    if PREFIX not in line:
        return None
    timestamp = STAMP.match(line)
    match = FORMAT.fullmatch(line[line.index(PREFIX):])
    if not timestamp or not match:
        raise ValueError("malformed or unsupported snapshot probe report")
    values = [int(v) for v in match.groups()]
    if any(v >= 2**64 for v in values):
        raise ValueError("snapshot probe counter exceeds u64")
    at = datetime.fromisoformat(timestamp[1].replace("Z", "+00:00")).timestamp()
    return at, dict(zip(FIELDS, values))


def invariant_errors(c):
    """Validate necessary bounds, not unreported per-tile correlations."""
    f, p, t, s, b, r, v, rp, vp, u, cap, invalid, ns = (c[k] for k in FIELDS)
    checks = [
        (f + invalid > 0, "empty emitted report"),
        (f <= t <= p <= TILE * t, "fetch/tile/physical byte bounds"),
        (f != 0 or not any((p, t, s, b, r, v, rp, vp, u, cap, ns)),
         "valid-fetch counters without a valid fetch"),
        (s + cap <= t, "sampled plus capped tiles exceed physical tiles"),
        (s <= b <= TILE * s, "sample byte bounds"),
        (t - s <= p - b <= TILE * (t - s), "unsampled byte bounds"),
        (b <= f * SCAN_LIMIT, "per-fetch scan cap exceeded"),
        (cap == 0 or b > SCAN_LIMIT - TILE, "cap reported without sufficient sampled bytes"),
        (0 <= rp <= s and 0 <= u <= s and 0 <= vp <= s - u,
         "packed or unsupported tile bounds"),
        # VSR: 8-byte header; each packed tile saves at least one dword
        # against its raw packet; packed minimum is a header + one token.
        (9 * (s - rp) + 16 * rp <= r <= b + 8 * s - 4 * rp,
         "VSR packet size bounds"),
        (rp != 0 or r == b + 8 * s, "VSR raw-only packet byte mismatch"),
        ((b + 8 * s - r) % 4 == 0, "VSR savings must be word-aligned"),
        # VSP: 32-byte header, dword padding, at least one dword body
        # (tag or data). Only unsupported lengths may need 0..3 padding.
        (36 * s <= v <= b + 32 * s + 3 * u - 4 * vp,
         "VSP packet size bounds"),
        (v % 4 == 0, "VSP packet bytes not dword-aligned"),
        (vp != 0 or b + 32 * s <= v <= b + 32 * s + 3 * u,
         "VSP raw-only packet byte mismatch"),
        (u != 0 or b % 4 == 0, "supported sample bytes not dword-aligned"),
    ]
    return [message for ok, message in checks if not ok]


def ratio(numerator, denominator):
    return numerator / denominator if denominator else None


def analyze(lines, window):
    check_window(window)
    start, end = window
    rows = []
    for number, line in enumerate(lines, 1):
        try:
            parsed = parse_line(line)
            if parsed is None:
                continue
            at, counts = parsed
            if rows and at <= rows[-1][0]:
                raise ValueError("duplicate or nonmonotonic probe timestamp")
            errors = invariant_errors(counts)
            if errors:
                # Unlike merge_oracle, this is a coherent mutex snapshot.
                # A violated invariant cannot be explained by split swaps.
                raise ValueError("; ".join(errors))
            rows.append((at, counts))
        except ValueError as exc:
            raise ValueError(f"line {number}: {exc}") from exc
    retained = []
    for i, (at, counts) in enumerate(rows):
        if i < 2 or rows[i - 2][0] < start or at > end:
            continue
        retained.append((rows[i - 2][0], at, counts))
    c = {k: sum(r[2][k] for r in retained) for k in FIELDS}
    f, t, s, b = (c[k] for k in ("fetches", "tiles", "samples", "sample_bytes"))
    # The standalone DEFAULT packing experiment uses 8 bytes per tile
    # and 8 bytes per batch. Probe batches are fetches, not GPU allocations;
    # a future bounded transport can split or decline some fetches.
    control = None
    if retained and f:
        control = {
            "formula": "8 bytes per tile + 8 bytes per batch",
            "all_observed_tiles_if_one_batch_per_valid_fetch_bytes": 8 * (t + f),
            "sample_tiles_entries_only_bytes": 8 * s,
            "sample_only_if_one_batch_per_represented_fetch_bytes_range": (
                [8 * (s + sum(r[2]["samples"] > 0 for r in retained)),
                 8 * (s + sum(min(r[2]["samples"], r[2]["fetches"]) for r in retained))]),
            "note": "Hypothetical control plane only; batch count/eligibility are not measured. Never added to packet ratios.",
        }
    return {
        "status": ("NO_WHOLE_REPORTS" if not retained else
                   "NO_VALID_FETCHES" if not f else
                   "NO_SAMPLED_TILES" if not s else "OBSERVED_SAMPLES"),
        "window_unix": list(window),
        "coverage": {
            "observed_nonempty_reports": len(rows),
            "whole_reports": len(retained),
            "excluded_reports": len(rows) - len(retained),
            "unanchored_initial_reports": min(2, len(rows)),
            "nominal_sampling_one_in": 64,
            "sampled_tile_fraction": ratio(s, t),
            "sampled_byte_fraction": ratio(b, c["physical_bytes"]),
            "selected_tile_fraction_including_caps": ratio(s + c["capped"], t),
            "capped_fraction_of_selected_tiles": ratio(c["capped"], s + c["capped"]),
            "unsupported_fraction_of_sampled_tiles": ratio(c["unsupported_tiles"], s),
            "invalid_fetch_fraction": ratio(c["invalid_fetches"], f + c["invalid_fetches"]),
        },
        "raw_totals": c if retained else None,
        "sample_packet_ratios": {
            "vsr_packet_bytes_per_sample_byte": ratio(c["vsr_packet_bytes"], b),
            "vsp_packet_bytes_per_sample_byte": ratio(c["vsp_packet_bytes"], b),
            "vsr_packed_tile_fraction": ratio(c["vsr_packed"], s),
            "vsp_packed_tile_fraction": ratio(c["vsp_packed"], s),
            "vsp_packed_fraction_of_supported_samples": ratio(c["vsp_packed"], s - c["unsupported_tiles"]),
        } if retained else None,
        "hypothetical_control_metadata": control,
        "retained_report_bounds_unix": [[lo, hi] for lo, hi, _ in retained],
        "limits": [
            "Single sequential Meter capture only. Prior-prior probe timestamp bounds the preceding reset; first two reports excluded. Silent resets may intervene.",
            "Whole reporting periods refer to coherent counter publication, not individual GPU fetch timestamps. No imputation for missing logs.",
            "Physical bytes are requested valid fetch extents, including auxiliary torn-check ranges; invalid-fetch byte/tile sizes are unknown.",
            "Samples are exact observed bytes/tiles, not all fetches or representative of future captures. Unsupported samples are costed as raw VSP.",
            "VSR/VSP packet totals include their own headers and padding; VSP is a size model, not actual encoded transfer.",
            "Control metadata estimates are separate hypothetical layout arithmetic, not measured or extrapolated traffic.",
            "scan_ns includes traversal of valid fetches, not only sampled encoding; no PCIe savings, FPS or performance prediction.",
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path, help="capture directory or game.log")
    parser.add_argument("--window-file", type=Path, help="default: sibling window")
    args = parser.parse_args()
    path = args.capture / "game.log" if args.capture.is_dir() else args.capture
    try:
        with path.open(encoding="utf-8-sig", errors="replace") as stream:
            result = analyze(stream, read_window(args.window_file or path.with_name("window")))
    except (OSError, ValueError, OverflowError) as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
