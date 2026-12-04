//! Census for step D of docs/design-list-translation.md (constant windows by root address):
//! for each pipeline of a capture, how many of the title's constant buffers its shaders read
//! through descriptor tables, how many root dwords the host root signature uses now, and what
//! one root descriptor (2 dwords) for each of those would take, weighted by the draws and
//! dispatches that use the pipeline. Needs a `diagnostics` build (the capture reader), the
//! capture folder and the folder of the title's shader containers that `victory replay
//! --retranslate` keeps beside it. Nothing of the title in the output but counts.
//!
//! cargo run --profile quick -p victory-gpu --features diagnostics --example rootcb_census -- <capture> <containers>

#[cfg(all(windows, feature = "diagnostics"))]
fn main() -> anyhow::Result<()> {
    use std::collections::{BTreeMap, HashMap};
    use victory_shader::{Container, ResourceType, RootType};

    let mut args = std::env::args().skip(1);
    let folder = std::path::PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!("capture folder"))?);
    let containers = std::path::PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!("containers folder"))?);
    // The budget of a root signature, in dwords.
    const BUDGET: u32 = 64;

    // Draws and dispatches by pipeline name.
    let mut uses: BTreeMap<String, u64> = BTreeMap::new();
    let mut pipeline = String::new();
    victory_gpu::replay::play::listing(&folder, (0, u32::MAX), &mut |line| {
        let mut words = line.splitn(4, ' ');
        let (_n, kind) = (words.next(), words.next().unwrap_or(""));
        match kind {
            "Pipeline" => {
                let _id = words.next();
                pipeline = words.next().unwrap_or("").to_owned();
            }
            "Draw" | "DrawIndexed" | "Dispatch" | "DispatchMesh" | "Indirect" => {
                if !pipeline.is_empty() {
                    *uses.entry(pipeline.clone()).or_default() += 1;
                }
            }
            _ => {}
        }
    })?;

    #[derive(Default, Clone, Copy)]
    struct Stage {
        base: u32,
        cbv_entries: u32,
        // Entries the code names and one it reads at a computed place (any).
        computed: bool,
        tables: u32,
        indexed: u32,
    }
    let mut cache: HashMap<String, Option<Stage>> = HashMap::new();
    let mut stage_of = |hash: &str| -> Option<Stage> {
        if let Some(s) = cache.get(hash) {
            return *s;
        }
        let made = (|| {
            let bytes = std::fs::read(containers.join(format!("{hash}.cdxil"))).ok()?;
            let c = Container::parse(&bytes).ok()?;
            let programs = victory_shader::native_programs(c.native_part()?.data).ok()?;
            let p = programs.into_iter().next()?;
            let host = victory_shader::emit::translate(&bytes).ok()?;
            // As `HostPipeline::new` lays it out: user data as root constants, a root CBV 2
            // dwords, a root SRV or UAV 1 (a one-view table) but 2 for the ones that are ours,
            // a sampler table 1.
            let mut s = Stage { base: host.user_data_dwords() + 2 * host.root_cbvs.len() as u32, ..Default::default() };
            for &slot in host.root_srvs.iter().chain(&host.root_uavs) {
                let ours = [
                    victory_shader::emit::SLOT_STRIDES,
                    victory_shader::emit::SLOT_TABLE_STRIDES,
                    victory_shader::emit::SLOT_MEMORY,
                    victory_shader::emit::SLOT_ARENA,
                    victory_shader::emit::SLOT_FAULTS,
                ]
                .contains(&slot);
                s.base += if ours { 2 } else { 1 };
            }
            if !host.static_samplers.is_empty() {
                s.base += 1;
            }
            let mut tables: Vec<u8> = p.used.iter().filter(|u| u.root == RootType::Table).map(|u| u.slot).collect();
            tables.sort_unstable();
            tables.dedup();
            s.tables = tables.len() as u32;
            s.cbv_entries = p
                .used
                .iter()
                .filter(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv)
                .count() as u32;
            s.indexed = host.root_indexed_views.len() as u32;
            s.computed = host.table_reads.iter().any(|r| r.count == victory_shader::resource::TableRead::ANY);
            Some(s)
        })();
        cache.insert(hash.to_owned(), made);
        made
    };

    let (mut draws, mut windows) = (0u64, 0u64);
    let (mut windows_fit, mut windows_fit_computed) = (0u64, 0u64);
    let (mut draws_with, mut draws_fit) = (0u64, 0u64);
    let mut by_base: BTreeMap<u32, u64> = BTreeMap::new();
    let mut by_entries: BTreeMap<u32, u64> = BTreeMap::new();
    let (mut failed, mut failed_draws) = (0usize, 0u64);
    let mut worst = (0u32, String::new());
    for (name, n) in &uses {
        let mut stages = Vec::new();
        let mut ok = true;
        for kind in ["vertex ", "pixel ", "mesh ", "compute ", "geometry "] {
            if let Some(at) = name.find(kind) {
                match name.get(at + kind.len()..at + kind.len() + 16).and_then(&mut stage_of) {
                    Some(s) => stages.push(s),
                    None => ok = false,
                }
            }
        }
        if !ok || stages.is_empty() {
            if failed < 6 {
                println!("not read: {}", name.chars().take(160).collect::<String>());
            }
            failed += 1;
            failed_draws += n;
            continue;
        }
        let base: u32 = stages.iter().map(|s| s.base).sum();
        let entries: u32 = stages.iter().map(|s| s.cbv_entries).sum();
        let computed = stages.iter().any(|s| s.computed);
        draws += n;
        windows += u64::from(entries) * n;
        *by_base.entry(base / 8 * 8).or_default() += n;
        *by_entries.entry(entries).or_default() += n;
        if entries > 0 {
            draws_with += n;
        }
        // With a root descriptor of 2 dwords for each constant buffer.
        let total = base + 2 * entries;
        if total <= BUDGET {
            windows_fit += u64::from(entries) * n;
            draws_fit += if entries > 0 { *n } else { 0 };
            if computed {
                windows_fit_computed += u64::from(entries) * n;
            }
        }
        if total > worst.0 {
            worst = (total, name.clone());
        }
    }
    println!("pipelines {} (not translated or not found: {failed}, {failed_draws} draws)", uses.len());
    println!("draws and dispatches {draws}, with a constant buffer in a table {draws_with}");
    println!("constant windows in tables (draws x entries) {windows}");
    println!(
        "windows whose pipeline fits {BUDGET} dwords with 2 per window: {windows_fit} ({:.1} %); draws {draws_fit} of {draws_with}",
        100.0 * windows_fit as f64 / windows.max(1) as f64
    );
    println!("  of those, pipelines whose code also reads a table slot it computes: {windows_fit_computed}");
    println!("draws by dwords used now (bucket of 8): {by_base:?}");
    println!("draws by constant buffers in tables: {by_entries:?}");
    println!("most dwords with the windows added: {} ({})", worst.0, worst.1.chars().take(80).collect::<String>());
    Ok(())
}

#[cfg(not(all(windows, feature = "diagnostics")))]
fn main() {
    eprintln!("build with --features diagnostics on Windows");
}
