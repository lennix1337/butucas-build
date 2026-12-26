//! A frame loaded once and run on request (`victory replay --serve`): every pipeline made stays made, the lists of
//! the last arms stay recorded, and each request says the time of each loop and the hashes of what the frame writes.

use super::*;

/// One of the sets of a request.
pub struct Arm {
    /// `VICTORY_REPLAY_X` for this arm alone.
    pub words: String,
    /// What `victory replay` would have been given: the folder of shaders, the experiments.
    pub options: Options,
}

/// What one arm did.
#[derive(Debug, Default)]
pub struct Answer {
    /// Per loop, from the first list's start to the last one's end.
    pub frame_ms: Vec<f64>,
    /// Per loop, the presented picture's hash.
    pub pictures: Vec<String>,
    /// Loops whose picture has the recorded bytes.
    pub exact: usize,
    /// Each texture the frame's shaders write: the hash of all it holds after each of the last loops.
    pub textures: BTreeMap<String, Vec<String>>,
    /// Pipelines made with shaders of the folder given; those refused with them; those the driver was asked for now.
    pub swapped: usize,
    pub refused: usize,
    pub compiled: usize,
    /// The lists were recorded for this request, not kept from one before.
    pub recorded: bool,
}

/// Arms whose lists are kept, and the most one request may have.
pub const KEPT: usize = 8;

/// Loops after which the textures are read: two, so that one that differs from itself shows.
const SAMPLES: u32 = 2;

/// Lists recorded before, by what they were made of.
struct Kept {
    key: [u8; 32],
    /// The pipelines the lists name ([`Player::made`]): alive as long as the lists are.
    pipelines: Vec<[u8; 32]>,
    pair: (Sends, Report),
    /// The report before any loop.
    fresh: Report,
}

/// Where a subresource lies in the buffer textures are read back into.
struct Sub {
    at: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
    row: u64,
}

pub struct Resident {
    player: Player,
    load: Options,
    filled: bool,
    /// The notes of the load: what each arm adds is dropped with it.
    notes: usize,
    kept: Vec<Kept>,
    /// The buffer textures are read back into, its mapping and size.
    back: Option<(ID3D12Resource, usize, u64)>,
}

/// The driver of the card a replay runs on: times measured under another are not compared.
pub fn driver() -> Result<String> {
    // SAFETY: plain creation and queries.
    let v = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        factory.EnumAdapters1(0)?.CheckInterfaceSupport(&IDXGIDevice::IID)?
    };
    Ok(format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff))
}

impl Resident {
    /// The device, and the frame's recorded pipelines: the driver's work of a new executable, done before the card is
    /// taken, with little of the card's memory held.
    pub fn open(folder: &Path, load: &Options) -> Result<Resident> {
        let mut player = Player::read(folder, load)?;
        player.make_pipelines(None, &[])?;
        // (Here, before the card is asked for, when it is the first request that starts the server.)
        player.settle_driver(&|| true)?;
        Ok(Resident { player, load: load.clone(), filled: false, notes: 0, kept: Vec::new(), back: None })
    }

    /// The frame's memory on the card (some 9 GB), once.
    pub fn fill(&mut self) -> Result<()> {
        if !self.filled {
            self.player.fill(&self.load)?;
            for note in self.player.notes.iter().filter(|n| n.starts_with("loaded in") || n.contains("of the card's memory")) {
                tracing::info!("{note}");
            }
            self.notes = self.player.notes.len();
            self.filled = true;
        }
        Ok(())
    }

    /// Runs the arms turn by turn, their order turned each loop. With `stamps`, the command times of every loop but the
    /// first `skip` go to `<stamps>.<arm>.<loop>`, and the picture of an arm that differs from the first one's to
    /// `<stamps>.<arm>.png`. `wanted` is asked before each turn and while the driver is waited for.
    pub fn run(&mut self, arms: &[Arm], loops: u32, skip: u32, stamps: Option<&Path>, wanted: &dyn Fn() -> bool) -> Result<Vec<Answer>> {
        anyhow::ensure!((1..=KEPT).contains(&arms.len()), "1 to {KEPT} arms a request");
        for a in arms {
            let o = &a.options;
            anyhow::ensure!(
                !o.skip_clamps && o.batch_clamps == 0 && !o.compare && o.shaders_b.is_none() && o.require_shaders.is_empty(),
                "--skip-clamps, --batch-clamps, --compare and --require-shader are for a replay of its own"
            );
        }
        self.fill()?;
        let began = Instant::now();
        let mut answers: Vec<Answer> = Vec::new();
        let mut now: Vec<Kept> = Vec::new();
        let options: Vec<Options> = arms.iter().map(|a| Options { loops, ..a.options.clone() }).collect();
        // Every arm's pipelines before any list: one wait then serves them all.
        let mut compiled = Vec::with_capacity(arms.len());
        for (arm, o) in arms.iter().zip(&options) {
            compiled.push(self.pipelines_of(&arm.words, o)?.compiled);
        }
        for ((arm, o), compiled) in arms.iter().zip(&options).zip(compiled) {
            let (kept, mut answer) = self.ready(&arm.words, o, wanted)?;
            answer.compiled += compiled;
            now.push(kept);
            answers.push(answer);
        }
        tracing::info!(s = began.elapsed().as_secs_f64(), "arms ready");
        let began = Instant::now();
        let awake = options.iter().any(|o| o.awake).then(|| crate::host::awake::start(&self.player.device, || true));
        let n = arms.len();
        let mut times: Vec<Vec<Vec<u64>>> = vec![Vec::new(); n];
        let (mut restoring, mut running, mut reading) = (0.0, 0.0, 0.0);
        for turn in 0..loops {
            anyhow::ensure!(wanted(), "who asked is gone");
            for step in 0..n {
                let k = if turn % 2 == 0 { step } else { n - 1 - step };
                let at = Instant::now();
                self.player.restore(options[k].restore)?;
                restoring += at.elapsed().as_secs_f64();
                let at = Instant::now();
                times[k].push(self.player.once(&options[k], &mut now[k].pair)?);
                running += at.elapsed().as_secs_f64();
                if turn + SAMPLES >= loops {
                    let at = Instant::now();
                    for (name, hash) in self.textures()? {
                        answers[k].textures.entry(name).or_default().push(hash);
                    }
                    reading += at.elapsed().as_secs_f64();
                }
            }
        }
        drop(awake);
        tracing::info!(s = began.elapsed().as_secs_f64(), restoring, running, reading, loops, arms = n, "loops done");
        let began = Instant::now();
        for (k, kept) in now.iter().enumerate() {
            let report = &kept.pair.1;
            answers[k].frame_ms.clone_from(&report.frame_ms);
            answers[k].pictures = report.pictures.iter().map(|p| p.1.clone()).collect();
            answers[k].exact = report.exact_pictures;
            if let Some(file) = stamps {
                for (turn, one) in times[k].iter().enumerate().skip(skip as usize) {
                    self.player.write_stamps(&kept.pair.0, one, Path::new(&format!("{}.{k}.{turn}", file.display())))?;
                }
                if k > 0 && answers[k].pictures.last() != answers[0].pictures.last() {
                    self.png(&now[0], &format!("{}.0.png", file.display()))?;
                    self.png(kept, &format!("{}.{k}.png", file.display()))?;
                }
            }
        }
        tracing::info!(s = began.elapsed().as_secs_f64(), "written");
        // The newest last; the oldest go.
        self.kept.extend(now);
        let over = self.kept.len().saturating_sub(KEPT);
        self.kept.drain(..over);
        // And with them the pipelines no kept lists name: every set asked for stayed otherwise, for as long as the
        // server lived (17.5 GB of the process's memory, 22/12).
        let named: HashSet<[u8; 32]> = self.kept.iter().flat_map(|k| k.pipelines.iter().copied()).collect();
        self.player.made.retain(|key, _| named.contains(key));
        self.player.pipelines.clear();
        Ok(answers)
    }

    /// The pipelines of an arm, made or found.
    fn pipelines_of(&mut self, words: &str, o: &Options) -> Result<Swapped> {
        self.player.words = Some(words.to_owned());
        self.player.pipelines.clear();
        self.player.notes.truncate(self.notes);
        self.player.make_pipelines(o.shaders.as_deref(), &[])
    }

    /// The pipelines of an arm and its lists: kept ones where nothing they are made of differs.
    fn ready(&mut self, words: &str, o: &Options, wanted: &dyn Fn() -> bool) -> Result<(Kept, Answer)> {
        let made = self.pipelines_of(words, o)?;
        let mut hash = blake3::Hasher::new();
        // (Where the shaders came from is in the pipelines' keys; how often and where to is not the lists'.)
        let lists = Options { shaders: None, image: None, loops: 0, awake: false, ..o.clone() };
        hash.update(format!("{words}\0{lists:?}\0").as_bytes());
        for (id, key) in &self.player.keys {
            hash.update(&id.to_le_bytes());
            hash.update(key);
        }
        let key = *hash.finalize().as_bytes();
        let kept = self.kept.iter().position(|k| k.key == key).map(|i| self.kept.remove(i));
        let answer = Answer {
            swapped: made.swapped,
            refused: made.refused,
            compiled: made.compiled,
            recorded: kept.is_none(),
            ..Default::default()
        };
        let mut kept = match kept {
            Some(k) => k,
            None => {
                self.player.settle_driver(wanted)?;
                let pair = self.player.prepare(o)?;
                Kept { key, pipelines: self.player.keys.values().copied().collect(), fresh: pair.1.clone(), pair }
            }
        };
        kept.pair.1 = kept.fresh.clone();
        Ok((kept, answer))
    }

    /// The last picture of an arm, as a file.
    fn png(&self, kept: &Kept, file: &str) -> Result<()> {
        if let (Some(p), Some(picture)) = (self.player.frame.presents.last(), &kept.pair.1.last_picture) {
            std::fs::write(file, crate::capture::png(p.width, p.height, &picture.rgb))?;
        }
        Ok(())
    }

    /// The hash of all that each texture the frame's shaders write holds now, every level, slice and plane of it.
    fn textures(&mut self) -> Result<Vec<(String, String)>> {
        let player = &mut self.player;
        let mut all: Vec<(u32, Vec<Sub>)> = Vec::new();
        let mut total = 0u64;
        for r in &player.frame.resources {
            if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0
                || r.desc.samples[0] > 1
                || !player.card_writes.contains(&r.id)
                || !player.objects.contains_key(&r.id)
            {
                continue;
            }
            let desc = gpu::to_desc(&r.desc);
            let mut subs = Vec::new();
            for sub in 0..gpu::subresources(&r.desc) {
                let mut at = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                let (mut rows, mut row, mut bytes) = (0, 0, 0);
                total = total.next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
                // SAFETY: outputs for one subresource.
                unsafe {
                    player.device.GetCopyableFootprints(&desc, sub, 1, total, Some(&mut at), Some(&mut rows), Some(&mut row), Some(&mut bytes));
                }
                total += bytes;
                subs.push(Sub { at, rows, row });
            }
            all.push((r.id, subs));
        }
        // The largest first, so that no thread is left alone with one at the end.
        all.sort_by_key(|(_, subs)| std::cmp::Reverse(subs.iter().map(|s| u64::from(s.rows) * u64::from(s.at.Footprint.Depth) * s.row).sum::<u64>()));
        if self.back.as_ref().is_none_or(|b| b.2 < total) {
            let (back, data) = gpu::buffer(&player.device, D3D12_HEAP_TYPE_READBACK, total.max(1), D3D12_RESOURCE_FLAG_NONE)?;
            tracing::info!(mb = total >> 20, textures = all.len(), "textures read back");
            self.back = Some((back, data as usize, total));
        }
        let Some((back, data, _)) = &self.back else { bail!("no buffer to read textures into") };
        let states = if player.fresh { &player.start } else { &player.end };
        let objects = &player.objects;
        player.worker.run(|list| {
            for (id, subs) in &all {
                let res = &objects[id].res;
                let state = states.get(id).cloned().unwrap_or(vec![COMMON]);
                let (mut before, mut after) = (Vec::new(), Vec::new());
                gpu::moves(res, &state, &[COPY_SOURCE], &mut before);
                gpu::moves(res, &[COPY_SOURCE], &state, &mut after);
                // SAFETY: an open list; live resources; the buffer holds every footprint.
                unsafe {
                    barriers(list, &before);
                    for (i, s) in subs.iter().enumerate() {
                        list.CopyTextureRegion(&gpu::placed_location(back, s.at), 0, 0, 0, &gpu::sub_location(res, i as u32), None);
                    }
                    barriers(list, &after);
                }
            }
        })?;
        let data = *data;
        let next = AtomicUsize::new(0);
        let hashes: std::sync::Mutex<Vec<(u32, String)>> = std::sync::Mutex::default();
        std::thread::scope(|scope| {
            for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
                scope.spawn(|| {
                    while let Some((id, subs)) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let mut hash = blake3::Hasher::new();
                        for s in subs {
                            let pitch = u64::from(s.at.Footprint.RowPitch);
                            // Rows only: what pads them is not written by the copy.
                            for y in 0..u64::from(s.rows) * u64::from(s.at.Footprint.Depth) {
                                // SAFETY: a row of a footprint inside the mapping, which the copy has filled.
                                hash.update(unsafe { std::slice::from_raw_parts((data + (s.at.Offset + y * pitch) as usize) as *const u8, s.row as usize) });
                            }
                        }
                        hashes.lock().unwrap_or_else(|e| e.into_inner()).push((*id, hash.finalize().to_hex()[..16].to_owned()));
                    }
                });
            }
        });
        let hashes = hashes.into_inner().unwrap_or_else(|e| e.into_inner());
        Ok(hashes.into_iter().map(|(id, hash)| (player.called(id), hash)).collect())
    }
}
