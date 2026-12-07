# PresentMon API-only fallback

On affected Windows builds PresentMon 2.6 can return exit code 0 without a CSV
when normal GPU and display event tracking is enabled. A benign D3D11 DXGI
flip-model window confirmed that `--no_track_display --no_track_gpu` produced
385 API-only data rows during an elevated 12-second capture, while normal mode
reported success but wrote no CSV. The alternative collector requires elevation.

Before an independently authorized capture starts, pre-arm the helper:

```powershell
gsudo powershell -NoProfile -ExecutionPolicy Bypass -File scripts/capture/presentmon-window.ps1 -CaptureDir D:/VIctory-data/profile/<new-capture-dir> -Collector ApiOnly
```

This remains an explicit opt-in: `-Collector V2` is still the default. The
helper waits for the capture-owned `game.pid`, `t0` and `window` markers; it
does not start a game or overwrite a capture. It validates PID, a single swap
chain, at least 101 matched rows and 90% of the designated time window, then
writes `presentmon-api-only.csv`, `presentmon-ApiOnly-validation.json`, and
`presentmon-status.txt` with `state=COMPLETE_API_ONLY` and
`displayed_p95_p99=UNMEASURED`. The helper preserves UTC/QPC start/end anchors.

On the 2026-12-06 Windows host, PresentMon's `CPUStartDateTime` was offset
three hours from the runner's local wall clock, despite matching the same
60-second recording in duration and event count. The parser now **fails
closed** unless it can uniquely align the CSV clock against *both* UTC
start/stop anchors recorded by the collector, considering fixed 15-minute
offsets and validating the first and last event. The raw CSV remains intact,
and the shift is explicitly reported. This only calibrates CPU timestamps;
it cannot supply display/scanout timestamps.

To inspect a saved API-only CSV without recording:

```powershell
python -B -I scripts/capture/presentmon_api_diagnose.py D:/VIctory-data/profile/<run>/presentmon-api-only.csv --pid <pid> --window-file D:/VIctory-data/profile/<run>/window
```

Where the CSV/OS clock differs, also supply
`--collector-start-unix-ms <value> --collector-stop-unix-ms <value>` from
the capture's `presentmon-status.txt`; without those independent anchors,
out-of-window timestamps remain rejected rather than being guessed.

`FrameTime` and `CPUStartDateTime` measure the PresentMon CPU/API presentation
stream. The CSV has neither `MsBetweenDisplayChange` nor `PresentMode` and
cannot establish displayed p95/p99, hardware scanout, GPU busy, frame generation
output, or independent flip. `display_diagnose.py` is reserved for full-display
PresentMon output. A successful API-only run must never be reported as a
qualified monitor/display measurement.
