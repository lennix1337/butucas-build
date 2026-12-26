//! `VICTORY_REPLAY_LATE="<point> <folder> [word..]"` (replay only, diagnostics; a process of its own): when does a
//! pipeline made late keep the driver's first code, and what gives it the better one
//! (docs/findings-driver-tiers-2026-12-22.md, docs/findings-late-game-2026-12-23.md). The recorded pipelines are made as usual; at `point` the pipelines the
//! folder's shaders change are made, under root signatures the driver has never seen (another at each start).
//!
//! Points: `device` (nothing of the frame yet), `filled` (memory full, the recorded pipelines made, the driver not yet
//! quiet), `settled` (it is quiet), `recorded` (lists of the recorded set recorded), `ran` (and executed once),
//! `ran:<n>` (executed n times).
//!
//! Words: `hold` (the driver's threads stopped until the other sets are recorded), `peek` (with `hold before`: lists of
//! the late set recorded while they are stopped), `codes=<folder>@<n>` (that many compute programs `0.cs` .. of the
//! folder, a view to write at root 0 and a constant at 1, made, finished, recorded and dispatched once), `early` (nothing: for the log), `pre:<mode>,<action>` and `post:<mode>,<action>`
//! (`SetBackgroundProcessingMode` before and after the late creation, the numbers of `d3d12.h`; an event is waited for
//! where the action signals one), `again` (the late pipelines let go and made a second time), `beside` (made a second
//! time under the same root signatures while the first ones live), `sleep:<s>` (rest before the late creation), `rest:<s>` (rest after it),
//! `release` (the pipelines of the `first` sets let go before it), `ballast:<MB>` (that much more of the card's memory taken before the late creation), `store` (the late pipelines stored into a library once the driver is quiet and loaded from it), `keep` (the
//! processor time is reported, nothing is run), `plain` (the late pipelines under the recorded root signatures: what the
//! driver has of them), `before` (with `plain`: the late pipelines are made before the `first` sets and recorded after them), `first=<folder>` (that folder's pipelines made before the late ones, and kept; more than one in turn), `recordfirst` (lists of those recorded, never executed), `runfirst` (lists
//! of those recorded and executed), `finished` (with `hold before`: the `first` sets are made and waited for before the
//! threads are stopped, and recorded after the `before` ones are made; so what counts is recorded with the better code
//! while the late pipelines still wait for theirs), `control=<folder>` (that folder's pipelines made after all of it,
//! under root signatures the driver has never seen, and run turn by turn with the others: an arm's positive control,
//! which reads slow only if what was recorded before it took the driver past its limit).
//!
//! What it prints (`late:` lines): the processor seconds the driver's background threads used for the late pipelines,
//! and in the report the frame's time with the lists of the late set; `VICTORY_REPLAY_STAMPS=<file>` writes the command
//! times of the last loops to `<file>.base.<n>` and `<file>.late.<n>`.

use super::*;
use crate::host::hurry_driver;

pub(super) fn run(folder: &Path, options: &Options, spec: &str) -> Result<Vec<(String, Report)>> {
    let mut words = spec.split_whitespace();
    let point = words.next().context("VICTORY_REPLAY_LATE: a point")?;
    let set = PathBuf::from(words.next().context("VICTORY_REPLAY_LATE: a folder of shaders")?);
    let words: Vec<&str> = words.collect();
    let (point, runs) = point.split_once(':').map_or((point, 1), |(p, n)| (p, n.parse().unwrap_or(1)));
    let mut player = Player::read(folder, options)?;
    let mut late = None;
    if point == "device" {
        late = Some(player.late(&set, &words, options)?);
        if words.contains(&"keep") {
            // (Nothing of the frame has gone to the card: this only leaves the pipelines in the driver's store.)
            return Ok(Vec::new());
        }
    }
    player.fill(options)?;
    if point == "filled" {
        late = Some(player.late(&set, &words, options)?);
    }
    player.settle_driver(&|| true)?;
    if point == "settled" {
        late = Some(player.late(&set, &words, options)?);
    }
    // (A pipeline map of its own for each set: the lists name pipelines by number.)
    let early = player.pipelines.clone();
    let mut base = player.prepare(options)?;
    if point == "recorded" {
        late = Some(player.late(&set, &words, options)?);
    }
    if point == "ran" {
        for _ in 0..runs {
            player.once(options, &mut base)?;
        }
        late = Some(player.late(&set, &words, options)?);
    }
    let (late, control) = late.context("VICTORY_REPLAY_LATE: an unknown point")?;
    if words.contains(&"keep") {
        return Ok(Vec::new());
    }
    player.pipelines = late;
    let mut sets = vec![("base", base, Vec::new()), ("late", player.prepare(options)?, Vec::new())];
    if let Some(control) = control {
        player.pipelines = control;
        sets.push(("control", player.prepare(options)?, Vec::new()));
    }
    let _awake = if options.awake { crate::host::awake::start(&player.device, || true) } else { None };
    for turn in 0..options.loops.max(1) as usize {
        // (Each turn begins with the next one.)
        for i in 0..sets.len() {
            let n = sets.len();
            let (_, sends, stamps) = &mut sets[(turn + i) % n];
            stamps.push(player.once(options, sends)?);
        }
    }
    if let Ok(file) = std::env::var("VICTORY_REPLAY_STAMPS") {
        for (name, sends, stamps) in &sets {
            for (turn, one) in stamps.iter().enumerate().skip(2) {
                player.write_stamps(&sends.0, one, Path::new(&format!("{file}.{name}.{turn}")))?;
            }
        }
    }
    drop(early);
    let mut out = Vec::new();
    for (name, sends, stamps) in sets {
        out.push((name.into(), player.finish(options, sends, &stamps, false)?));
    }
    Ok(out)
}

/// The frame's pipelines with a set's in them, by their numbers.
type Pipelines = HashMap<u32, ID3D12PipelineState>;

impl Player {
    /// Makes the set's pipelines now, waits for the driver, and says what its threads did. The map of the frame's
    /// pipelines with those in, and the one of `control=`; the player's own stays as it was.
    fn late(&mut self, set: &Path, words: &[&str], options: &Options) -> Result<(Pipelines, Option<Pipelines>)> {
        let word = |name: &str| words.iter().find_map(|w| w.strip_prefix(name));
        if let Some(s) = word("sleep:") {
            std::thread::sleep(std::time::Duration::from_secs(s.parse()?));
        }
        let firsts: Vec<&Path> = words.iter().filter_map(|w| w.strip_prefix("first=")).map(Path::new).collect();
        let mut finished = Vec::new();
        if words.contains(&"finished") {
            for first in &firsts {
                finished.push(self.make_first(first)?);
            }
        }
        // (`hold`: the driver's threads are stopped from here until the other sets have been recorded, which is what
        // idle priority does to them on a busy PC. The waits below then see nothing at work and go on.)
        let mut held = words.contains(&"hold").then(Held::default);
        let mut stopped_at = 0.0;
        if let Some(held) = &mut held {
            held.stop();
            stopped_at = hurry_driver();
        }
        if words.contains(&"before") {
            // (Made now and held under their keys: the late creation below hands back these same objects.)
            let was = self.pipelines.clone();
            self.make_pipelines(Some(set), &[])?;
            self.settle_driver(&|| true)?;
            tracing::info!("late: the late set made before the others, {} pipelines held", self.made.len());
            if words.contains(&"peek") {
                // Lists with them while the driver's second pass has not reached them.
                drop(self.prepare(options)?);
            }
            self.pipelines = was;
        }
        if words.contains(&"finished") {
            for made in finished {
                self.record_first(made, words, options)?;
            }
        } else {
            for first in &firsts {
                let made = self.make_first(first)?;
                self.record_first(made, words, options)?;
            }
        }
        // `codes=<folder>@<n>`: compute pipelines of the programs `0.cs` .. of the folder, each with the root signature it
        // names (a view to write at 0, one constant at 1), recorded, dispatched once and held: what does the driver count?
        for spec in words.iter().filter_map(|w| w.strip_prefix("codes=")) {
            let (folder, n) = spec.rsplit_once('@').context("codes=<folder>@<n>")?;
            let each: std::io::Result<Vec<_>> = (0..n.parse::<u32>()?).map(|i| std::fs::read(Path::new(folder).join(format!("{i}.cs")))).collect();
            self.record_compute(each?)?;
        }
        if let Some(held) = held.take() {
            let before = hurry_driver();
            tracing::info!("late: {:.2} s of the driver's threads while they were to be stopped", before - stopped_at);
            drop(held);
            self.unsettled = true;
            self.settle_driver(&|| true)?;
            tracing::info!("late: the driver's threads let go, {:.2} s of theirs until quiet", hurry_driver() - before);
        }
        if words.contains(&"release") {
            // (Only what the frame as recorded names stays.)
            let kept: Vec<ID3D12PipelineState> = self.pipelines.values().cloned().collect();
            self.made.retain(|_, p| kept.contains(p));
        }
        if let Some(mb) = word("ballast:") {
            for _ in 0..mb.parse::<u32>()? / 256 {
                // (Kept to the process's end.)
                std::mem::forget(gpu::buffer(&self.device, D3D12_HEAP_TYPE_DEFAULT, 256 << 20, D3D12_RESOURCE_FLAG_NONE)?);
            }
        }
        let compute = self.frame.pipelines.iter().filter(|p| p.parts.iter().any(|part| matches!(part, wire::Part::Code { kind, .. } if *kind == wire::subobject::CS))).count();
        tracing::info!("late: {compute} of the frame's {} pipelines are compute", self.frame.pipelines.len());
        // SAFETY: live pipelines.
        let bytes: usize = self.pipelines.values().map(|p| unsafe { p.GetCachedBlob().map_or(0, |b| b.GetBufferSize()) }).sum();
        tracing::info!("late: {:.1} MB of compiled code in the frame's own", bytes as f64 / 1e6);
        if let Some([budget, used, pc]) = self.memory() {
            tracing::info!("late: before the late ones: {used} MB of the card's memory used, budget {budget} MB; {pc} MB of the PC's; {} pipelines held", self.made.len());
        }
        // A root signature no program of the driver's cache was made with.
        let n = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_micros() % 0x7fff_ffff) as u32;
        let others = self.other_roots(0x1000_0000 + n % 0x1000_0000)?;
        if let Some(mode) = word("pre:") {
            self.background(mode)?;
        }
        let was = self.pipelines.clone();
        self.nonce = (!words.contains(&"plain")).then_some((n, others));
        let (before, began) = (hurry_driver(), Instant::now());
        let made = self.make_pipelines(Some(set), &[])?;
        let making = (hurry_driver() - before, began.elapsed().as_secs_f64());
        // What the driver would hand a library now, and after its threads are done.
        let first_code: Vec<(u32, [u8; 32])> = self.pipelines.iter().filter(|(id, p)| was.get(id) != Some(p)).map(|(id, p)| Ok((*id, blob(p)?))).collect::<Result<_>>()?;
        if let Some(mode) = word("post:") {
            self.background(mode)?;
        }
        self.unsettled = true;
        self.settle_driver(&|| true)?;
        tracing::info!(
            "late: {} pipelines made in {:.1} s with {:.2} s of the background threads; {:.2} s of theirs until quiet, {:.1} s",
            made.compiled, making.1, making.0, hurry_driver() - before - making.0, began.elapsed().as_secs_f64() - making.1
        );
        if let Some(s) = word("rest:") {
            // (Does the pass only come late? The threads are kept raised meanwhile.)
            let before = hurry_driver();
            for _ in 0..s.parse::<u32>()? {
                std::thread::sleep(std::time::Duration::from_secs(1));
                hurry_driver();
            }
            tracing::info!("late: {s} s of rest after the late ones, {:.2} s of the background threads in them", hurry_driver() - before);
        }
        let new: Vec<u32> = self.pipelines.iter().filter(|(id, p)| was.get(id) != Some(p)).map(|(id, _)| *id).collect();
        let mut changed = 0;
        for (id, before) in &first_code {
            changed += usize::from(blob(&self.pipelines[id])? != *before);
        }
        tracing::info!("late: the driver's cached blob of {changed} of {} late pipelines is another once its threads are quiet", first_code.len());
        if words.contains(&"again") || words.contains(&"beside") {
            let first = if words.contains(&"beside") { Some(self.pipelines.clone()) } else { None };
            for id in &new {
                if let Some(key) = self.keys.get(id) {
                    self.made.remove(key);
                }
                if first.is_none() {
                    self.pipelines.remove(id);
                }
            }
            let (before, began) = (hurry_driver(), Instant::now());
            let made = self.make_pipelines(Some(set), &[])?;
            let making = hurry_driver() - before;
            self.unsettled = true;
            self.settle_driver(&|| true)?;
            tracing::info!("late: {} made a second time in {:.1} s; {:.2} s of the background threads then, {:.2} s after", made.compiled, began.elapsed().as_secs_f64(), making, hurry_driver() - before - making);
            drop(first);
        }
        if words.contains(&"store") {
            // SAFETY: a library of no bytes; live pipelines under names of their own; a buffer of the size asked.
            unsafe {
                let device: ID3D12Device1 = self.device.cast()?;
                let library: ID3D12PipelineLibrary = device.CreatePipelineLibrary(&[])?;
                for id in &new {
                    library.StorePipeline(&windows::core::HSTRING::from(id.to_string()), &self.pipelines[id])?;
                }
                let mut bytes = vec![0u8; library.GetSerializedSize()];
                library.Serialize(&mut bytes)?;
                tracing::info!("late: {} stored, {} bytes", new.len(), bytes.len());
            }
        }
        self.nonce = None;
        let late = std::mem::replace(&mut self.pipelines, was);
        let control = word("control=").map(|folder| self.control(Path::new(folder))).transpose()?;
        Ok((late, control))
    }

    /// `control=` above: the folder's pipelines made now under root signatures of their own, and the driver waited for.
    fn control(&mut self, set: &Path) -> Result<Pipelines> {
        // (A range of register spaces of its own, below the late set's.)
        let name = 0x0800_0000 + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_micros() % 0x0800_0000) as u32;
        let was = self.pipelines.clone();
        self.nonce = Some((name, self.other_roots(name)?));
        let (before, began, held) = (hurry_driver(), Instant::now(), self.made.len());
        self.make_pipelines(Some(set), &[])?;
        self.unsettled = true;
        self.settle_driver(&|| true)?;
        tracing::info!(
            "late: control: {} pipelines made after all of it, quiet after {:.1} s with {:.2} s of the background threads",
            self.made.len() - held, began.elapsed().as_secs_f64(), hurry_driver() - before
        );
        self.nonce = None;
        Ok(std::mem::replace(&mut self.pipelines, was))
    }

    /// The frame's root signatures with one constant more, in register space `name`.
    fn other_roots(&self, name: u32) -> Result<HashMap<u32, ID3D12RootSignature>> {
        let mut others = HashMap::new();
        for (id, blob) in &self.frame.roots {
            if let Some(bytes) = root_flags::another(&blob.0, name) {
                // SAFETY: a blob the host serialized.
                others.insert(*id, unsafe { self.device.CreateRootSignature(0, &bytes) }.context("a root signature with one constant more")?);
            }
        }
        Ok(others)
    }

    /// The pipelines of a `first=` folder, made and waited for; nothing is recorded with them yet.
    fn make_first(&mut self, set: &Path) -> Result<Pipelines> {
        let was = self.pipelines.clone();
        let began = Instant::now();
        self.make_pipelines(Some(set), &[])?;
        self.settle_driver(&|| true)?;
        // SAFETY: live pipelines.
        let bytes: usize = self.pipelines.iter().filter(|(id, p)| was.get(id) != Some(p)).map(|(_, p)| unsafe { p.GetCachedBlob().map_or(0, |b| b.GetBufferSize()) }).sum();
        tracing::info!("late: {:.1} MB of compiled code in the new ones of them", bytes as f64 / 1e6);
        tracing::info!("late: another set made first ({:.1} s), {} pipelines held", began.elapsed().as_secs_f64(), self.made.len());
        Ok(std::mem::replace(&mut self.pipelines, was))
    }

    /// Lists of a `first=` set recorded (`recordfirst`) and executed (`runfirst`).
    fn record_first(&mut self, made: Pipelines, words: &[&str], options: &Options) -> Result<()> {
        if !words.contains(&"runfirst") && !words.contains(&"recordfirst") {
            return Ok(());
        }
        let was = std::mem::replace(&mut self.pipelines, made);
        let mut lists = self.prepare(options)?;
        for _ in 0..if words.contains(&"runfirst") { 3 } else { 0 } {
            self.once(options, &mut lists)?;
        }
        self.pipelines = was;
        tracing::info!("late: lists of another set recorded");
        Ok(())
    }

    /// `codes=` above.
    fn record_compute(&mut self, each: Vec<Vec<u8>>) -> Result<()> {
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        let (n, began) = (each.len(), Instant::now());
        let (out, _) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_DEFAULT, 1 << 16, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        // SAFETY: root signatures the compiler serialized with the programs, a list of our own whose dispatches of one
        // group write four bytes of a buffer of ours each, waited for before it goes.
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            // (Made on eight threads: hundreds of large programs take a thread several minutes.)
            let device = &self.device;
            let mut kept = Vec::new();
            for part in each.chunks(each.len().div_ceil(8).max(1)) {
                for bytes in part {
                    let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
                    kept.push((root, None::<ID3D12PipelineState>));
                }
            }
            let size = each.len().div_ceil(8).max(1);
            std::thread::scope(|scope| {
                for (part, made) in each.chunks(size).zip(kept.chunks_mut(size)) {
                    scope.spawn(move || {
                        for (code, (root, pipeline)) in part.iter().zip(made) {
                            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                                pRootSignature: std::mem::transmute_copy(root),
                                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                                ..Default::default()
                            };
                            *pipeline = device.CreateComputePipelineState(&desc).ok();
                        }
                    });
                }
            });
            // (The driver's better code first, as a set made before the others has it when its lists are recorded.)
            self.unsettled = true;
            self.settle_driver(&|| true)?;
            for (root, pipeline) in &kept {
                list.SetComputeRootSignature(root);
                list.SetPipelineState(pipeline.as_ref().context("a compute pipeline")?);
                list.SetComputeRootUnorderedAccessView(0, out.GetGPUVirtualAddress());
                list.SetComputeRoot32BitConstant(1, 0, 0);
                list.Dispatch(1, 1, 1);
            }
            list.Close()?;
            self.worker.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, true, false, None)?;
            self.worker.queue.Signal(&fence, 1)?;
            fence.SetEventOnCompletion(1, event)?;
            WaitForSingleObject(event, INFINITE);
            let bytes: usize = kept.iter().filter_map(|(_, p)| p.as_ref()).map(|p| p.GetCachedBlob().map_or(0, |b| b.GetBufferSize())).sum();
            tracing::info!("late: {:.1} MB of compiled code in them, as the driver gives it for a library", bytes as f64 / 1e6);
            // (Held to the process's end.)
            std::mem::forget(kept);
        }
        tracing::info!("late: {n} compute pipelines made, recorded and dispatched in {:.1} s", began.elapsed().as_secs_f64());
        Ok(())
    }

    /// `SetBackgroundProcessingMode` with `<mode>,<action>` as `d3d12.h` numbers them.
    fn background(&self, spec: &str) -> Result<()> {
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        let (mode, action) = spec.split_once(',').context("<mode>,<action>")?;
        let (mode, action) = (D3D12_BACKGROUND_PROCESSING_MODE(mode.parse()?), D3D12_MEASUREMENTS_ACTION(action.parse()?));
        let device: ID3D12Device6 = self.device.cast()?;
        let signals = action == D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS || action == D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS_HIGH_PRIORITY;
        // SAFETY: a live device; an event of our own where the action signals one; a place for the answer.
        unsafe {
            let event = if signals { Some(CreateEventW(None, true, false, None)?) } else { None };
            let mut more = windows::core::BOOL(-1);
            let began = Instant::now();
            let result = device.SetBackgroundProcessingMode(mode, action, event, Some(&mut more));
            if let (Ok(()), Some(event)) = (&result, event) {
                WaitForSingleObject(event, 120_000);
            }
            tracing::info!("late: mode {spec}: {result:?}, further {}, signalled after {:.1} s", more.0, began.elapsed().as_secs_f64());
        }
        Ok(())
    }
}

/// The driver's background threads, stopped until this is dropped.
#[derive(Default)]
struct Held(Vec<windows_sys::Win32::Foundation::HANDLE>);

impl Held {
    fn stop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
        use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadDescription, OpenThread, SuspendThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME};
        // SAFETY: as `hurry_driver`: a snapshot of our own with a sized entry, names the system's and freed, handles kept
        // only for the threads stopped. The threads are idle when stopped: nothing was made since they fell quiet.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut more = Thread32First(all, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == GetCurrentProcessId() {
                    let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        let mut name = std::ptr::null_mut();
                        let driver = GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() && {
                            let length = (0..).take_while(|&i| *name.add(i) != 0).count();
                            String::from_utf16_lossy(std::slice::from_raw_parts(name, length)).starts_with("D3D Background Thread")
                        };
                        LocalFree(name.cast());
                        if driver && SuspendThread(thread) != u32::MAX {
                            self.0.push(thread);
                        } else {
                            CloseHandle(thread);
                        }
                    }
                }
                more = Thread32Next(all, &mut entry) != 0;
            }
            CloseHandle(all);
        }
        tracing::info!("late: {} of the driver's threads stopped", self.0.len());
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::ResumeThread;
        for &thread in &self.0 {
            // SAFETY: a handle we opened and stopped once.
            unsafe {
                ResumeThread(thread);
                CloseHandle(thread);
            }
        }
    }
}

/// The digest of what `GetCachedBlob` gives for a pipeline.
fn blob(pipeline: &ID3D12PipelineState) -> Result<[u8; 32]> {
    // SAFETY: a live pipeline; the blob's bytes are read while it lives.
    unsafe {
        let blob = pipeline.GetCachedBlob()?;
        Ok(*blake3::hash(std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())).as_bytes())
    }
}
