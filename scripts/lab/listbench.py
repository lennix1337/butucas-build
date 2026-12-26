"""The list-thread bench of a frame's descriptor tables (crates/victory-gpu/src/draw/tables_bench.rs)
with the player's switches (apps/victory/play-defaults.txt), but for four the bench cannot have (below).

    python scripts/lab/listbench.py <victory_gpu test exe> [KEY=VALUE ...]

The exe is the one `cargo test --locked --profile quick -p victory-gpu --lib --no-run` names.
KEY=VALUE pairs go over the player's (LISTBENCH_THREADS, LISTBENCH_FRAMES, LISTBENCH_PAST, or any VICTORY_ switch).
"""
import os
import pathlib
import subprocess
import sys

TEST = "draw::tables_bench::list_cost_of_a_frames_tables"
# LISTBENCH_TEST=lists: the whole list path beside the tables (crates/victory-gpu/src/list/thin/list_bench.rs).
LISTS = "list::thin::list_bench::list_cost_of_a_frames_lists"


def environment(overrides):
    env = {k: v for k, v in os.environ.items() if not k.startswith("VICTORY_")}
    defaults = pathlib.Path(__file__).resolve().parents[2] / "apps/victory/play-defaults.txt"
    for line in defaults.read_text(encoding="utf-8").splitlines():
        key, sep, value = line.strip().partition("=")
        if sep and key.startswith("VICTORY_"):
            env[key] = value
    # The player runs level 2 with the wide layout. At level 2 the card's heap is only handed out once
    # the title's chunk count was raised for the ring of tables, which the loader's hooks do: without
    # them the bench stops at its start. So level 1 (one heap, no gap before it): the place of a card
    # fill's source is the same subtraction, with no gap in it. And no translating threads of the layer's own.
    env["VICTORY_NATIVE_R2"] = "1"
    env.pop("VICTORY_NATIVE_R2_LAYOUT", None)
    env["VICTORY_THIN"] = "0"
    # The bench's textures lie in committed memory, not in views of the title's pages: without this
    # each upload asks the kernel what of them is mapped, which the title's textures are not asked.
    env["VICTORY_TEXTURE_FILL"] = "0"
    env.update(overrides)
    return env


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    exe = sys.argv[1]
    overrides = dict(a.split("=", 1) for a in sys.argv[2:])
    test = TEST
    if overrides.get("LISTBENCH_TEST") == "lists":
        test = LISTS
        # The steady game has made its pipelines: the clamp's skip is not held back (the layer
        # waits 20 s after the last pipeline).
        overrides.setdefault("VICTORY_CLAMP_SKIP_QUIET_MS", "0")
    sys.exit(subprocess.run([exe, test, "--exact", "--ignored", "--nocapture", "--test-threads=1"],
                            env=environment(overrides)).returncode)
