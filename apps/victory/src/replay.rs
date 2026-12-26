//! `victory replay`: a captured frame run again (docs/replay.md).

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Parser, ValueEnum};
use victory_hle::replay::play::{self, Options};

/// Which replay this build is: a hash of the sources that run a frame and time it (`build.rs`). Times of two builds of
/// one identity can be compared, whatever else differs between them.
pub(crate) const IDENTITY: &str = env!("VICTORY_REPLAY_IDENTITY");

#[derive(Clone, Copy, ValueEnum)]
enum Timing {
    /// Each list.
    Lists,
    /// Each command (adds some time of its own).
    Detailed,
}

#[derive(Clone, Copy, ValueEnum)]
enum Buffers {
    AsRecorded,
    /// All in the card's memory.
    Vram,
    /// All in the PC's memory.
    Sysmem,
    /// All in CPU-visible card memory (a GPU_UPLOAD heap).
    Gpuup,
}

#[derive(Args)]
pub(crate) struct Replay {
    /// The folder given as VICTORY_RECORD (its last capture) or a capture.
    folder: PathBuf,
    /// How often the frame is run.
    #[arg(long, default_value_t = 5)]
    loops: u32,
    /// Do not put back, between runs, what a run changed.
    #[arg(long)]
    no_restore: bool,
    #[arg(long, value_enum, default_value_t = Timing::Lists)]
    timing: Timing,
    /// Pipelines listed with detailed timing.
    #[arg(long, default_value_t = 20)]
    top: usize,
    /// Where the picture goes (default: replay.png in the capture).
    #[arg(long)]
    image: Option<PathBuf>,
    /// Run the frame unchanged first, and print both.
    #[arg(long)]
    compare: bool,
    /// Leave out unordered-access barriers.
    #[arg(long)]
    no_barriers: bool,
    /// The lists the title meant for its compute queue (queues.txt of a capture)
    /// run only their barriers: a ceiling of what that queue could hide. The
    /// picture changes.
    #[arg(long)]
    skip_compute_queue: bool,
    /// The lists the title meant for its compute queue run on a compute queue,
    /// with the title's own waits for memory values (queues.txt and deps.txt of
    /// a capture). The copies that stand for the CPU's writes wait for both
    /// queues. Compare the textures with the one-queue run's.
    #[arg(long, conflicts_with_all = ["upcopies", "pixel"])]
    two_queues: bool,
    /// Join barrier calls with no work between them.
    #[arg(long)]
    merge_barriers: bool,
    /// Leave out the argument clamps: what they bound is kept from a first run.
    #[arg(long)]
    skip_clamps: bool,
    /// The argument clamps in batches, as VICTORY_INDIRECT_BATCH does (2:
    /// a wait before every indirect dispatch).
    #[arg(long, num_args = 0..=1, default_missing_value = "1", default_value_t = 0)]
    batch_clamps: u32,
    /// Leave out the hash and compare passes over card buffers.
    #[arg(long)]
    skip_hash_passes: bool,
    /// Leave out only the one-group dispatches of those passes (what a table of runs could save at most).
    #[arg(long)]
    skip_small_compares: bool,
    /// Leave out all title draws and dispatches, keeping only the layer's own
    /// passes, copies, clears and barriers (measures the layer's card overhead).
    #[arg(long)]
    skip_title_work: bool,
    /// The compare's results of an earlier run (`--images <folder> --texture <the results buffer>` writes them): the compare passes keep only the pieces it found changed.
    #[arg(long)]
    compare_oracle: Option<PathBuf>,
    /// Where buffers lie.
    #[arg(long, value_enum, default_value_t = Buffers::AsRecorded)]
    buffers: Buffers,
    /// With --buffers, only the buffers all of these match: `name=<text>`,
    /// `min=<bytes>`, `max=<bytes>`, `seen=<No, Cached, Combined>`,
    /// `id=<a>..<b>`, or `!` and one of those (may be given several times).
    #[arg(long)]
    only_buffers: Vec<String>,
    /// Requires a capture with one recorded submission; merging several is
    /// refused because the replay does not reconstruct buffer state decay.
    #[arg(long)]
    one_submit: bool,
    /// Let copies of what the CPU wrote also overwrite what the card wrote in
    /// the replay (as the recorded commands say).
    #[arg(long)]
    no_merge: bool,
    /// A full wait after every draw, dispatch, copy and clear.
    #[arg(long)]
    wait_all: bool,
    /// Each list sent on its own, and waited for.
    #[arg(long)]
    wait_lists: bool,
    /// Milliseconds to wait after sending each submission: the card stands
    /// idle between them, as it does while the title prepares the next.
    #[arg(long, default_value_t = 0.0)]
    pace: f64,
    /// Keep the card's clocks up meanwhile (VICTORY_CARD_AWAKE=1).
    #[arg(long)]
    awake: bool,
    /// The system's breadcrumbs after every command (VICTORY_D3D12_DRED=light).
    #[arg(long)]
    breadcrumbs: bool,
    /// Run only these lists, by their place in the frame (`3..7`, or `5`);
    /// of the others only barriers.
    #[arg(long)]
    only: Option<String>,
    /// Leave out what runs a pipeline whose name or DXIL hash has this in it
    /// (may be given several times).
    #[arg(long = "skip-shader")]
    skip_shader: Vec<String>,
    /// Find the commands that make identical runs differ: each list is run
    /// this often from the same memory.
    #[arg(long, num_args = 0..=1, default_missing_value = "3")]
    diverge: Option<u32>,
    /// Find where the picture's variants are decided: from each list on, the
    /// rest of the frame is run this often from the same memory.
    #[arg(long, num_args = 0..=1, default_missing_value = "5")]
    diverge_picture: Option<u32>,
    /// Run each draw of one list (--lists) whose pipeline's name has this in
    /// it alone, --diverge times: how many outcomes it has.
    #[arg(long)]
    draws: Option<String>,
    /// Say which lists (with --lists: commands) change words of buffers:
    /// `<resource>:<offset>:<bytes>` (hexadecimal; repeatable).
    #[arg(long)]
    watch: Vec<String>,
    /// With --diverge-picture and one list in --lists: its commands (`0..900`)
    /// and how many are stepped over at a time.
    #[arg(long)]
    commands: Option<String>,
    #[arg(long, default_value_t = 1)]
    step: usize,
    /// With --diverge and --diverge-picture: only these lists (`3..7`).
    #[arg(long)]
    lists: Option<String>,
    /// With --diverge: the most commands named of one list.
    #[arg(long, default_value_t = 4)]
    roots: u32,
    /// Name resources the frame changes that the replay does not put back.
    #[arg(long)]
    check_written: bool,
    /// Run the frame twice and say which words the copies of the CPU's sides
    /// of card buffers bring that the card holds another value of, and what
    /// shaders wrote that was not declared as written.
    #[arg(long)]
    upcopies: bool,
    /// Run the frame once with a copy of each indirect execution's count and first records taken
    /// just before it, and say how many of them run nothing (zero groups, vertices or instances).
    #[arg(long)]
    args_census: bool,
    /// Name what the heap slots hold that a command's constants name:
    /// `<list>:<command>`.
    #[arg(long)]
    slots: Option<String>,
    /// Only write the DXIL of pipelines with this in their name to the
    /// capture's `shaders` folder.
    #[arg(long)]
    dump: Option<String>,
    /// Only write the frame's buffers and the commands of these lists (`3..7`).
    #[arg(long)]
    listing: Option<String>,
    /// Only write what the dispatches of these lists have bound (`3..7`).
    #[arg(long)]
    flow: Option<String>,
    /// With --flow: draws too.
    #[arg(long)]
    flow_draws: bool,
    /// Only say how many of the title's unordered-access waits touch nothing the
    /// commands joined to them wrote (a bound; heap slots read from each place
    /// as --flow-slots says).
    #[arg(long)]
    hazards: bool,
    /// Inspect adjacent direct dispatches and binding/hazard refusals; no GPU.
    #[arg(long)]
    dispatch_census: bool,
    /// Count runs of ExecuteIndirect calls one call could stand for, by what may differ between neighbours; no GPU.
    #[arg(long)]
    ei_census: bool,
    /// With --flow: heap slots shown from each place named.
    #[arg(long, default_value_t = 40)]
    flow_slots: u32,
    /// Run the frame once and save textures as pictures in this folder, with
    /// what values they hold (see --texture, --until).
    #[arg(long)]
    images: Option<PathBuf>,
    /// With --images: `<resource>[.<subresource>]` (repeatable); none: all
    /// that the frame's shaders write.
    #[arg(long)]
    texture: Vec<String>,
    /// With --images and no --texture: from this many texels on.
    #[arg(long, default_value_t = 4096)]
    least: u64,
    /// With --images: the widest picture.
    #[arg(long, default_value_t = 960)]
    width: u32,
    /// With --images: the values too.
    #[arg(long)]
    raw: bool,
    /// The last command that runs, `<list>:<command>`; after it only barriers.
    #[arg(long)]
    until: Option<String>,
    /// Say which commands change the pixel: `<x>,<y>` of the presented
    /// picture, or `<resource>[.<subresource>]:<x>,<y>` of a texture
    /// (repeatable). With --lists, only those are looked into.
    #[arg(long)]
    pixel: Vec<String>,
    /// With --pixel: the size of the picture the points are of (`1280x720`),
    /// if it is another than the presented one's.
    #[arg(long)]
    of: Option<String>,
    /// With --pixel: depth targets too.
    #[arg(long)]
    depth: bool,
    /// With --pixel: leave out textures that shaders may write (unordered
    /// access).
    #[arg(long)]
    targets_only: bool,
    /// With --pixel: under each command that changed the texel, what it had
    /// bound (textures with format, dimension, swizzle and layout; root
    /// constants), this many slots of each table or place its constants name.
    /// 0: nothing.
    #[arg(long, default_value_t = 8)]
    bound_slots: u32,
    /// With --pixel: indirect calls whose draws are run one by one:
    /// `<list>:<command>` (repeatable).
    #[arg(long)]
    split: Vec<String>,
    /// Take shaders from this folder where it has them (`<hash>.dxil`, by the
    /// hash the runtime names the title's shader by).
    #[arg(long)]
    shaders: Option<PathBuf>,
    /// With --compare: the folder the second run's shaders are from.
    #[arg(long, requires = "compare")]
    shaders_b: Option<PathBuf>,
    /// Require these exact shader hashes to be substituted successfully in
    /// every pipeline that names them, in each supplied shader folder.
    #[arg(long = "require-shader", requires = "shaders")]
    require_shader: Vec<String>,
    /// Only translate the capture's shaders, into this folder (for --shaders),
    /// with the translator's settings of this run. Set VICTORY_HOST_NVIDIA=1
    /// for NVIDIA (defaults to wave32 and no RDNA). USER_ZERO changes the
    /// binding ABI and cannot be substituted into recorded root signatures.
    /// Containers are looked up in
    /// `containers` beside the capture, and first collected there from the title's files.
    #[arg(long)]
    retranslate: Option<PathBuf>,
    /// With --retranslate: only these exact capture title hashes (repeatable).
    #[arg(long = "retranslate-target", requires = "retranslate")]
    retranslate_target: Vec<String>,
    /// With --retranslate: the view heap's null slot, and where raw twins of
    /// views start, as the capture's shaders have them (0: none).
    #[arg(long, default_value_t = 0)]
    view_limit: u32,
    #[arg(long, default_value_t = 0)]
    raw_views: u32,
    /// With --retranslate: the heap slot of the index buffer of tables
    /// (`VICTORY_NATIVE_DRAW`; 0: tables are slots).
    #[arg(long, default_value_t = 0)]
    index_tables: u32,
    /// Show every shader-visible view heap an index buffer whose word k is k at this slot:
    /// shaders made with `--retranslate --index-tables <slot>` (give them as `--shaders-b`)
    /// then read the same views, so the picture must be the same and the time is the cost
    /// of reading the index.
    #[arg(long, default_value_t = 0)]
    index_identity: u32,
    /// Use the D3D12 debug layer (slow).
    #[arg(long)]
    debug_layer: bool,
    /// Load the frame once and answer requests put into this folder, until a game starts, another has the card or
    /// there is nothing to do (docs/replay.md "A resident replay"; `lab\pass\pass.py` asks).
    #[arg(long)]
    serve: Option<PathBuf>,
    /// Only say which replay this build is and which driver is here.
    #[arg(long)]
    identity: bool,
    /// Only make the pipelines as recorded and as this folder of shaders changes them (repeatable), wait for the
    /// driver's better code of them and keep it: nothing of the frame goes to the card. For a resident replay's asker,
    /// outside the card's line (docs/replay.md "Warmed outside the card's line"). Given before the capture, so that no
    /// guard takes the process for a replay on the card.
    #[arg(long, requires = "warm_lock")]
    warm: Vec<PathBuf>,
    /// With --warm: the file whose holder alone warms.
    #[arg(long)]
    warm_lock: Option<PathBuf>,
}

impl Replay {
    /// Whether this asks for the frame to be run and timed, and nothing else: no other mode, and none of the options
    /// that change the player's own buffers or need a run beside this one (`--skip-clamps`, `--batch-clamps`,
    /// `--compare`, `--require-shader`).
    fn runs(&self) -> bool {
        let r = self;
        r.dump.is_none() && r.listing.is_none() && r.flow.is_none() && !r.hazards && !r.dispatch_census && !r.ei_census
            && r.retranslate.is_none() && r.diverge.is_none() && r.diverge_picture.is_none() && r.watch.is_empty()
            && !r.check_written && !r.upcopies && !r.args_census && r.slots.is_none() && r.images.is_none() && r.pixel.is_empty()
            && r.serve.is_none() && r.warm_lock.is_none() && !r.identity && !r.skip_clamps && r.batch_clamps == 0 && !r.compare
            && r.shaders_b.is_none() && r.require_shader.is_empty()
    }
}

/// The words of a command line after `replay`.
#[derive(Parser)]
#[command(no_binary_name = true)]
struct Line {
    #[command(flatten)]
    replay: Replay,
}

/// The options of an arm of a resident replay, or of the server's own load.
fn asked(capture: &std::path::Path, words: &[String]) -> Result<Options> {
    let line = [capture.as_os_str().to_owned()].into_iter().chain(words.iter().map(Into::into));
    let r = Line::try_parse_from(line)?.replay;
    anyhow::ensure!(r.runs() && r.folder == capture, "a resident replay only runs its frame: {words:?}");
    options(&r)
}

/// The options the arguments stand for.
fn options(r: &Replay) -> Result<Options> {
    let until = match &r.until {
        Some(text) => Some(
            text.split_once(':')
                .and_then(|(l, c)| Some((l.parse().ok()?, c.parse().ok()?)))
                .with_context(|| format!("--until {text}: not <list>:<command>"))?,
        ),
        None => None,
    };
    let only = match &r.only {
        Some(text) => Some(
            range(text)
                .with_context(|| format!("--only {text}: not a list or a range of lists (3..7)"))?,
        ),
        None => None,
    };
    Ok(Options {
        loops: r.loops.max(1),
        restore: !r.no_restore,
        detailed: matches!(r.timing, Timing::Detailed),
        top: r.top,
        image: r.image.clone(),
        buffers: match r.buffers {
            Buffers::AsRecorded => play::Buffers::AsRecorded,
            Buffers::Vram => play::Buffers::Card,
            Buffers::Sysmem => play::Buffers::Pc,
            Buffers::Gpuup => play::Buffers::GpuUpload,
        },
        only_buffers: r.only_buffers.clone(),
        no_barriers: r.no_barriers,
        skip_compute_queue: r.skip_compute_queue,
        two_queues: r.two_queues,
        merge_barriers: r.merge_barriers,
        skip_clamps: r.skip_clamps,
        batch_clamps: r.batch_clamps,
        skip_hash_passes: r.skip_hash_passes,
        skip_small_compares: r.skip_small_compares,
        skip_title_work: r.skip_title_work,
        compare_oracle: match &r.compare_oracle {
            Some(file) => {
                let bytes = std::fs::read(file)?;
                Some(std::sync::Arc::new(bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect()))
            }
            None => None,
        },
        one_submit: r.one_submit,
        join: play::join_lists(),
        index_identity: r.index_identity,
        merge: !r.no_merge,
        wait_all: r.wait_all,
        wait_lists: r.wait_lists,
        pace: r.pace,
        awake: r.awake,
        only,
        until,
        skip_shaders: r.skip_shader.clone(),
        shaders: r.shaders.clone(),
        shaders_b: r.shaders_b.clone(),
        require_shaders: r.require_shader.clone(),
        compare: r.compare,
        debug: r.debug_layer,
        breadcrumbs: r.breadcrumbs,
    })
}

/// `3..7` (both included) or `5`.
fn range(text: &str) -> Option<(u32, u32)> {
    match text.split_once("..") {
        Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
        None => text.trim().parse().ok().map(|n| (n, n)),
    }
}

/// Two numbers with `by` between them.
fn pair(text: &str, by: char) -> Option<(u32, u32)> {
    let (a, b) = text.split_once(by)?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

pub(crate) fn run(r: Replay) -> Result<()> {
    anyhow::ensure!(r.require_shader.is_empty() || (r.dump.is_none() && r.listing.is_none() && !r.hazards && !r.dispatch_census && !r.ei_census && r.flow.is_none() && r.retranslate.is_none()),
        "--require-shader applies to an actual replay, not capture inspection or retranslation");
    if let Some(text) = &r.dump {
        for line in play::dump(&r.folder, text)? {
            println!("{line}");
        }
        return Ok(());
    }
    if let Some(text) = &r.listing {
        let lists = range(text).with_context(|| format!("--listing {text}"))?;
        return play::listing(&r.folder, lists, &mut |line| println!("{line}"));
    }
    if r.dispatch_census {
        return play::dispatch_census::run(&r.folder, &mut |line| println!("{line}"));
    }
    if r.ei_census {
        return play::ei_census::run(&r.folder, &mut |line| println!("{line}"));
    }
    if r.hazards {
        return play::look::hazards(&r.folder, r.flow_slots, &mut |line| println!("{line}"));
    }
    if let Some(text) = &r.flow {
        let lists = range(text).with_context(|| format!("--flow {text}"))?;
        return play::look::flow(&r.folder, lists, r.flow_draws, r.flow_slots, &mut |line| println!("{line}"));
    }
    if let Some(into) = &r.retranslate {
        return victory_xlate::retranslate(&r.folder, into, r.view_limit, r.raw_views, r.index_tables, &r.retranslate_target);
    }
    if r.identity {
        println!("replay = \"{IDENTITY}\"\ndriver = \"{}\"", play::resident::driver()?);
        return Ok(());
    }
    let options = options(&r)?;
    if let Some(folder) = &r.serve {
        // The server's command line holds the capture too: the options are of what comes after it.
        return crate::serve::run(&r.folder, folder, &|words| asked(&r.folder, words.get(1..).unwrap_or(words)));
    }
    if let Some(lock) = &r.warm_lock {
        return crate::serve::warm(&r.folder, &r.warm, lock, &options);
    }
    if let Some(text) = &r.slots {
        let (list, command) = text
            .split_once(':')
            .and_then(|(l, c)| Some((l.parse().ok()?, c.parse().ok()?)))
            .with_context(|| format!("--slots {text}: not <list>:<command>"))?;
        let player = play::Player::load(&r.folder, &options)?;
        return player.slots(list, command, &mut |line| println!("{line}"));
    }
    if let Some(folder) = &r.images {
        let mut which = Vec::new();
        for text in &r.texture {
            let (id, sub) = text.split_once('.').unwrap_or((text, "0"));
            let bad = || format!("--texture {text}");
            which.push((id.parse().with_context(bad)?, sub.parse().with_context(bad)?));
        }
        let images = play::look::Images {
            which,
            least: r.least,
            folder: folder.clone(),
            width: r.width,
            raw: r.raw,
        };
        let mut player = play::Player::load(&r.folder, &options)?;
        return player.images(&options, &images, &mut |line| println!("{line}"));
    }
    if !r.pixel.is_empty() {
        let mut player = play::Player::load(&r.folder, &options)?;
        let mut pixels = play::pixel::Pixels {
            depth: r.depth,
            written: !r.targets_only,
            bound: r.bound_slots,
            ..Default::default()
        };
        if let Some(text) = &r.lists {
            pixels.lists = Some(range(text).with_context(|| format!("--lists {text}"))?);
        }
        let of = match &r.of {
            Some(text) => Some(pair(text, 'x').with_context(|| format!("--of {text}"))?),
            None => None,
        };
        for text in &r.pixel {
            let bad = || format!("--pixel {text}");
            match text.split_once(':') {
                Some((what, at)) => {
                    let (id, sub) = what.split_once('.').unwrap_or((what, "0"));
                    let (x, y) = pair(at, ',').with_context(bad)?;
                    let id = id.parse().with_context(bad)?;
                    let sub = sub.parse().with_context(bad)?;
                    pixels.texels.push((id, sub, x, y));
                }
                None => {
                    let (mut x, mut y) = pair(text, ',').with_context(bad)?;
                    if let (Some((w, h)), Some((pw, ph))) = (of, player.picture_size()) {
                        x = x * pw / w.max(1);
                        y = y * ph / h.max(1);
                    }
                    pixels.points.push((x, y));
                }
            }
        }
        for text in &r.split {
            pixels
                .split
                .push(pair(text, ':').with_context(|| format!("--split {text}"))?);
        }
        return player.pixel(&options, &pixels, &mut |line| println!("{line}"));
    }
    if r.check_written {
        let mut player = play::Player::load(&r.folder, &options)?;
        return player.check_written(&mut |line| println!("{line}"));
    }
    if r.args_census {
        let mut player = play::Player::load(&r.folder, &options)?;
        return player.args_census(&options, &mut |line| println!("{line}"));
    }
    if r.upcopies {
        let mut player = play::Player::load(&r.folder, &options)?;
        return player.upcopies(&options, &mut |line| println!("{line}"));
    }
    let mut watched = Vec::new();
    for text in &r.watch {
        let mut n = text
            .split(':')
            .map(|p| u64::from_str_radix(p.trim_start_matches("0x"), 16));
        let mut next = || {
            n.next()
                .and_then(Result::ok)
                .with_context(|| format!("--watch {text}"))
        };
        let id = text
            .split(':')
            .next()
            .and_then(|p| p.parse().ok())
            .with_context(|| format!("--watch {text}"))?;
        let _ = next();
        watched.push((id, next()?, next()?));
    }
    if let Some(runs) = r
        .diverge
        .or(r.diverge_picture)
        .or((!watched.is_empty()).then_some(2))
    {
        let lists = match &r.lists {
            Some(text) => Some(range(text).with_context(|| format!("--lists {text}"))?),
            None => None,
        };
        let search = play::diverge::Search {
            runs: runs.max(2),
            lists,
            roots: r.roots,
            wait_all: options.wait_all,
            options: options.clone(),
        };
        let mut player = play::Player::load(&r.folder, &options)?;
        if !watched.is_empty() {
            return player.watch(&search, &watched, &mut |line| println!("{line}"));
        }
        if let Some(text) = &r.draws {
            return player.diverge_draws(&search, text, &mut |line| println!("{line}"));
        }
        if r.diverge_picture.is_some() {
            let commands = match &r.commands {
                Some(text) => Some(range(text).with_context(|| format!("--commands {text}"))?),
                None => None,
            };
            return player
                .diverge_picture(&search, commands, r.step, &mut |line| println!("{line}"));
        }
        return player.diverge(&search, &mut |line| println!("{line}"));
    }
    let reports = play::replay(&r.folder, &options)?;
    for (what, report) in &reports {
        println!("{}", report.text(what));
    }
    if let [(_, before), (_, after)] = &reports[..] {
        println!("{:+.2} ms", after.median_ms() - before.median_ms());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn ranges() {
        assert_eq!(super::range("3..7"), Some((3, 7)));
        assert_eq!(super::range("5"), Some((5, 5)));
        assert_eq!(super::range("x"), None);
        assert_eq!(super::pair("12,7", ','), Some((12, 7)));
        assert_eq!(super::pair("12", ','), None);
        assert_eq!(super::range("1..x"), None);
    }
}
