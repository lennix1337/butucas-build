//! Why shaders do not translate, said once per reason. Each failed
//! translation is logged on its own line (`Shader::translated`), and the list
//! of containers that pipelines from pieces keep between runs
//! (`pieces::refuse_untranslated`) answers with one fixed sentence, so with
//! the list on the causes of the day were hidden behind "did not translate in
//! an earlier run". Here each distinct reason is counted (shaders that failed
//! now, stages refused because of the list, and how many of the list came
//! from earlier runs, which the list stores the reason of), and one line per
//! reason goes to the log at the first world frame. The reasons are the
//! translator's own words with offsets taken out, so one cause is one line.
//! The list is keyed by the translator's identity (`shader_cache::translation`): a
//! changed translator never meets an old entry and retries every stage.
//!
//! Which thread: workers note failures, the title's thread notes refusals and
//! the presenting thread writes the lines; every touch is one short lock.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What is known of one reason.
#[derive(Default)]
struct Reason {
    /// Shaders that failed in this run.
    now: u32,
    /// Of those, the ones no report has counted yet ([`report_new`]).
    unreported: u32,
    /// Stages refused at creation because the list had them.
    refused: u32,
    /// Entries of the list from earlier runs of this translator.
    earlier: u32,
    /// The stage and hash of the first shader of this run, or of the list.
    first: Option<(String, String)>,
}

static REASONS: Mutex<BTreeMap<String, Reason>> = Mutex::new(BTreeMap::new());

/// `error` as one reason: hexadecimal numbers (code offsets) replaced, so that
/// the same cause at two places counts once.
pub(crate) fn reason_of(error: &str) -> String {
    let mut out = String::with_capacity(error.len());
    let mut rest = error;
    while let Some(at) = rest.find("0x") {
        let (head, tail) = rest.split_at(at);
        out.push_str(head);
        let digits = tail[2..].bytes().take_while(u8::is_ascii_hexdigit).count();
        if digits == 0 {
            out.push_str("0x");
        } else {
            out.push_str("<n>");
        }
        rest = &tail[2 + digits..];
    }
    out.push_str(rest);
    out
}

/// A shader of this run did not translate.
pub(crate) fn failed(stage: &str, hash: &str, error: &str) {
    let mut reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    let r = reasons.entry(reason_of(error)).or_default();
    r.now += 1;
    r.unreported += 1;
    UNREPORTED.fetch_add(1, Ordering::Relaxed);
    r.first.get_or_insert_with(|| (stage.to_owned(), hash.to_owned()));
}

/// Shaders that failed since the last [`report_new`].
static UNREPORTED: AtomicU64 = AtomicU64::new(0);

/// One line for the shaders that failed since the last one: how many, and by
/// which reasons. At info: most of them are programs of the known book, made
/// ahead and never drawn with (d5-1129-1625: 1,700 refused while loading, one
/// of them asked for by the world). A draw or dispatch that is lost because of
/// one says so itself, at warn, once per pipeline (`super::note_unbuilt`).
fn report_new() {
    if UNREPORTED.swap(0, Ordering::Relaxed) == 0 {
        return;
    }
    let mut reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    let mut list: Vec<(u32, String)> = Vec::new();
    for (reason, r) in reasons.iter_mut() {
        if r.unreported > 0 {
            list.push((r.unreported, reason.rsplit(": ").next().unwrap_or(reason).to_owned()));
            r.unreported = 0;
        }
    }
    drop(reasons);
    list.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let total: u32 = list.iter().map(|r| r.0).sum();
    let text: Vec<String> = list.iter().take(8).map(|(n, why)| format!("{n} x {why}")).collect();
    tracing::info!(
        shaders = total,
        reasons = list.len(),
        id = "E-GPU-PIPELINE-SHADER-DOES-TRANSLATE-PIPELINES",
        "shaders do not translate (a draw lost to one warns on its own): {}{}",
        text.join("; "),
        if list.len() > 8 { "; others" } else { "" }
    );
}

/// A stage was refused at creation because the list has it, with `reason`
/// (the one stored with its entry).
pub(crate) fn refused(reason: &str) {
    let mut reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    reasons.entry(reason.to_owned()).or_default().refused += 1;
}

/// An entry of the list, read at load: `hash` failed in an earlier run for `reason`.
pub(crate) fn earlier(hash: &str, reason: &str) {
    let mut reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    let r = reasons.entry(reason.to_owned()).or_default();
    r.earlier += 1;
    r.first.get_or_insert_with(|| ("earlier run".to_owned(), hash.to_owned()));
}

/// Set once the lines were written.
static SAID: AtomicBool = AtomicBool::new(false);
/// Whether the world's frames (not a loading screen's) have begun: the first
/// look that saw a frame of [`WORLD_DRAWS`] draws or more has been made.
pub(crate) fn world_up() -> bool {
    SAID.load(Ordering::Relaxed)
}

/// Draws run and presents counted as of the last look.
static LOOK: Mutex<(u64, u64)> = Mutex::new((0, 0));
/// Presents seen, to look every few of them.
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// Draws a frame from which a frame is the world's, not a loading screen's
/// (the same count `scripts/capture/capture.sh` calls `WORLD_DRAWS`).
pub(crate) const WORLD_DRAWS: f64 = 1000.0;

/// A frame was presented: the first time the frames since the last look held
/// the world's draws, the lines are written. Costs one atomic add and, every
/// 16th frame, one lock.
pub(crate) fn presented() {
    let presents = PRESENTS.fetch_add(1, Ordering::Relaxed) + 1;
    // About every 4 seconds at 60 fps: the failures of the time since.
    if presents.is_multiple_of(256) && UNREPORTED.load(Ordering::Relaxed) > 0 {
        report_new();
    }
    if SAID.load(Ordering::Relaxed) || !presents.is_multiple_of(16) {
        return;
    }
    let drawn = crate::draw::drawn();
    let per = {
        let mut look = LOOK.lock().unwrap_or_else(|e| e.into_inner());
        let per = drawn.saturating_sub(look.0) as f64 / presents.saturating_sub(look.1).max(1) as f64;
        *look = (drawn, presents);
        per
    };
    if per >= WORLD_DRAWS && !SAID.swap(true, Ordering::Relaxed) {
        summary();
    }
}

/// One line per distinct reason, and one for the total, at info.
fn summary() {
    let reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    let (mut now, mut refused, mut earlier) = (0, 0, 0);
    for (reason, r) in reasons.iter() {
        let (stage, hash) = r.first.as_ref().map_or(("", ""), |(s, h)| (s.as_str(), h.as_str()));
        tracing::info!(
            now = r.now,
            refused = r.refused,
            earlier = r.earlier,
            stage,
            hash,
            "shaders that do not translate, by reason: {reason}"
        );
        now += r.now;
        refused += r.refused;
        earlier += r.earlier;
    }
    tracing::info!(
        reasons = reasons.len(),
        now,
        refused,
        earlier,
        "shaders that do not translate at the first world frame (this run, refused by the list, from earlier runs)"
    );
}
