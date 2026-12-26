//! `VICTORY_REPLAY_MULCOUNT=<slot>,<MiB>,<file>` (replay only): the counters of the translator's
//! `VICTORY_LEGACY_MUL_COUNT`, a buffer of ours with a raw unordered view at `<slot>` of every view heap. After each
//! loop its whole contents, counted since the load, go to `<file>.<loop>`.
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use super::super::gpu;
use super::{NONE, Player};

pub(super) struct Counts {
    pub(super) slot: u32,
    bytes: u64,
    file: PathBuf,
    buffer: ID3D12Resource,
    loops: u32,
}

impl Player {
    /// The buffer, when asked for; refused where the capture has a view at the slot.
    pub(super) fn make_counts(&mut self) -> Result<()> {
        let Ok(asked) = std::env::var("VICTORY_REPLAY_MULCOUNT") else { return Ok(()) };
        let mut words = asked.splitn(3, ',');
        let (Some(at), Some(mib), Some(file)) = (words.next(), words.next(), words.next()) else {
            bail!("VICTORY_REPLAY_MULCOUNT=<slot>,<MiB>,<file>");
        };
        let (at, mib): (u32, u64) = (at.parse()?, mib.parse()?);
        let of_views = |h: &u32| {
            self.frame.descriptor_heaps.iter().any(|d| d.id == *h && d.kind == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0)
        };
        let taken = |slot: u32| {
            self.frame.descriptor_heaps.iter().filter(|h| of_views(&h.id)).any(|h| {
                h.runs.iter().any(|(first, n, s)| s.res != NONE && slot >= *first && slot - first < *n)
            }) || self.frame.submits.iter().flat_map(|s| &s.views).any(|v| v.1 == slot && of_views(&v.0))
        };
        if taken(at) {
            let free = (1..at).rev().find(|&slot| !taken(slot));
            bail!("the capture has a view at slot {at}: the next free slot below is {free:?}");
        }
        let bytes = mib << 20;
        let (buffer, _) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        let sizes: Vec<u32> = self.frame.descriptor_heaps.iter().filter(|h| of_views(&h.id)).map(|h| h.count).collect();
        self.note(format!("legacy multiply counters: {mib} MiB at view slot {at}; view heaps of {sizes:?}"));
        let file = PathBuf::from(file);
        self.write_views(&file)?;
        self.counts = Some(Counts { slot: at, bytes, file, buffer, loops: 0 });
        Ok(())
    }

    /// What each view heap slot holds, to `<file>.views`: the heap, the slot (and how many after it), the view's
    /// kind, the resource with its size and format, and the view's own format. A line per run at the frame's start,
    /// then a line for each view a submission set.
    fn write_views(&self, file: &std::path::Path) -> Result<()> {
        use std::fmt::Write;
        let mut out = String::new();
        let mut line = |when: &str, heap: u32, at: u32, n: u32, s: &super::super::wire::Slot| {
            let r = self.frame.resources.iter().find(|r| r.id == s.res);
            let view = if s.described != 0 { i32::from_le_bytes([s.desc[0], s.desc[1], s.desc[2], s.desc[3]]) } else { -1 };
            let (dimension, width, height, format) = r.map_or((0, 0, 0, -1), |r| (r.desc.dimension, r.desc.width, r.desc.height, r.desc.format));
            let _ = writeln!(out, "{when}\t{heap}\t{at}\t{n}\t{}\t{}\t{dimension}\t{width}\t{height}\t{format}\t{view}", s.kind, s.res);
        };
        for h in self.frame.descriptor_heaps.iter().filter(|h| h.kind == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0) {
            for (first, n, s) in &h.runs {
                if s.res != NONE {
                    line("start", h.id, *first, *n, s);
                }
            }
        }
        for (k, submit) in self.frame.submits.iter().enumerate() {
            for (heap, at, s) in &submit.views {
                if s.res != NONE {
                    line(&k.to_string(), *heap, *at, 1, s);
                }
            }
        }
        let to = format!("{}.views", file.display());
        std::fs::write(&to, out).with_context(|| to.clone())
    }

    /// The counters' view in a view heap's slot.
    ///
    /// # Safety
    /// `at` is that slot of a heap that has it.
    pub(super) unsafe fn count_view(&self, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
        let Some(counts) = &self.counts else { return };
        let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT(39), // R32_TYPELESS
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: (counts.bytes / 4) as u32,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a live buffer of that many words, and the caller's slot.
        unsafe { self.device.CreateUnorderedAccessView(&counts.buffer, None, Some(&d), at) };
    }

    /// The counters as they are after a loop, to their file.
    pub(super) fn dump_counts(&mut self) -> Result<()> {
        let Some(counts) = &mut self.counts else { return Ok(()) };
        counts.loops += 1;
        let file = PathBuf::from(format!("{}.{}", counts.file.display(), counts.loops));
        let (from, bytes) = (counts.buffer.clone(), counts.bytes);
        let (to, data) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_FLAG_NONE)?;
        // SAFETY: two buffers of ours of one size; the run is waited for.
        self.worker.run(|list| unsafe { list.CopyResource(&to, &from) })?;
        // SAFETY: the mapping of a readback buffer of `bytes`, written by the run just waited for.
        let all = unsafe { std::slice::from_raw_parts(data, bytes as usize) };
        std::fs::write(&file, all).with_context(|| format!("{}", file.display()))
    }
}
