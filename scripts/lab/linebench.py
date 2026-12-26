"""The line's bench of a submission's refreshes (crates/victory-gpu/src/host/line_bench.rs) with the
player's switches (apps/victory/play-defaults.txt).

    python scripts/lab/linebench.py <victory_gpu test exe> [KEY=VALUE ...]

The exe is the one `cargo test --locked --profile quick -p victory-gpu --lib --no-run` names.
KEY=VALUE pairs go over the player's (LINEBENCH_*, or any VICTORY_ switch; an empty value unsets one).
"""
import os
import pathlib
import subprocess
import sys

TEST = "host::line_bench::line_cost_of_a_frames_refreshes"


def environment(overrides):
    env = {k: v for k, v in os.environ.items() if not k.startswith("VICTORY_")}
    defaults = pathlib.Path(__file__).resolve().parents[2] / "apps/victory/play-defaults.txt"
    for line in defaults.read_text(encoding="utf-8").splitlines():
        key, sep, value = line.strip().partition("=")
        if sep and key.startswith("VICTORY_"):
            env[key] = value
    # The bench has no card heap of the title's.
    env.pop("VICTORY_NATIVE_R2", None)
    env.pop("VICTORY_NATIVE_R2_LAYOUT", None)
    env.update(overrides)
    return {k: v for k, v in env.items() if v != ""}


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    exe = sys.argv[1]
    overrides = dict(a.split("=", 1) for a in sys.argv[2:])
    sys.exit(subprocess.run([exe, TEST, "--exact", "--ignored", "--nocapture", "--test-threads=1"],
                            env=environment(overrides)).returncode)
