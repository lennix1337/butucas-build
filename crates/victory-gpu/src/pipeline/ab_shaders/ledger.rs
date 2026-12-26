//! The paired result of a comparison of shader sets (`ab_shaders`): two phases next to each other,
//! one of each arm, give one difference; the result is the median of those.

/// Frames a phase needs to count.
const FEWEST: usize = 10;
/// Two phases whose draws a frame differ by more than this share saw different scenes.
const DRAWS_APART: f64 = 0.10;

/// A counted phase.
pub(super) struct Phase {
    pub(super) number: u64,
    /// The set's arm (else the game's).
    pub(super) set: bool,
    /// Frame times in ms, sorted.
    pub(super) frames: Vec<f32>,
    pub(super) draws: f64,
    /// The card's busy ms a frame, direct and compute queue; `None` without stamps.
    pub(super) card: Option<[f64; 2]>,
    /// Binds of the set's arm with no second PSO yet.
    pub(super) missed: u64,
}

/// Pairs left out, by why.
#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct LeftOut {
    pub(super) few_frames: u32,
    pub(super) not_made: u32,
    pub(super) draws: u32,
}

pub(super) struct Ledger {
    waiting: Option<Phase>,
    /// Set minus game, one a counted pair: the frame's p50, p95, the direct and the compute queue.
    p50: Vec<f64>,
    p95: Vec<f64>,
    card: Vec<f64>,
    compute: Vec<f64>,
    /// Every counted frame: the game's, the set's.
    all: [Vec<f32>; 2],
    pub(super) left_out: LeftOut,
}

/// The value `share` of the way through `sorted`.
fn at(sorted: &[f64], share: f64) -> f64 {
    sorted.get(((sorted.len() as f64 - 1.0).max(0.0) * share).round() as usize).copied().unwrap_or(0.0)
}

fn of_frames(sorted: &[f32], share: f64) -> f64 {
    sorted.get((sorted.len() as f64 * share) as usize).or(sorted.last()).copied().map_or(0.0, f64::from)
}

fn sorted(values: &[f64]) -> Vec<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v
}

/// `median [first quartile .. third]`, or a dash with nothing.
fn spread(values: &[f64]) -> String {
    if values.is_empty() {
        return "-".into();
    }
    let v = sorted(values);
    format!("{:+.2} ms [{:+.2} .. {:+.2}]", at(&v, 0.5), at(&v, 0.25), at(&v, 0.75))
}

impl Ledger {
    pub(super) const fn new() -> Self {
        Ledger {
            waiting: None,
            p50: Vec::new(),
            p95: Vec::new(),
            card: Vec::new(),
            compute: Vec::new(),
            all: [Vec::new(), Vec::new()],
            left_out: LeftOut { few_frames: 0, not_made: 0, draws: 0 },
        }
    }

    pub(super) fn pairs(&self) -> usize {
        self.p50.len()
    }

    /// Takes a phase in; whether it closed a pair (counted or left out). A pair is the phases `2k`
    /// and `2k + 1` of different arms.
    pub(super) fn add(&mut self, phase: Phase) -> bool {
        let Some(first) = self.waiting.take().filter(|f| f.number + 1 == phase.number && f.number / 2 == phase.number / 2 && f.set != phase.set)
        else {
            self.waiting = Some(phase);
            return false;
        };
        let (game, set) = if phase.set { (first, phase) } else { (phase, first) };
        if game.frames.len() < FEWEST || set.frames.len() < FEWEST {
            self.left_out.few_frames += 1;
        } else if set.missed > 0 {
            self.left_out.not_made += 1;
        } else if (game.draws - set.draws).abs() > DRAWS_APART * game.draws.max(set.draws) {
            self.left_out.draws += 1;
        } else {
            self.p50.push(of_frames(&set.frames, 0.5) - of_frames(&game.frames, 0.5));
            self.p95.push(of_frames(&set.frames, 0.95) - of_frames(&game.frames, 0.95));
            if let (Some(a), Some(b)) = (game.card, set.card) {
                self.card.push(b[0] - a[0]);
                if a[1] > 0.0 || b[1] > 0.0 {
                    self.compute.push(b[1] - a[1]);
                }
            }
            self.all[0].extend(game.frames);
            self.all[1].extend(set.frames);
        }
        true
    }

    pub(super) fn report(&self) -> String {
        let l = &self.left_out;
        let mut text = format!(
            "  {} pairs (left out: {} of other draws, {} with a pipeline not made yet, {} short)\n",
            self.pairs(),
            l.draws,
            l.not_made,
            l.few_frames
        );
        if self.pairs() == 0 {
            return text;
        }
        text.push_str(&format!("  set minus game, median of the pairs [quartiles]: card {}", spread(&self.card)));
        if !self.compute.is_empty() {
            text.push_str(&format!(", compute queue {}", spread(&self.compute)));
        }
        text.push_str(&format!(", p50 {}, p95 {}\n", spread(&self.p50), spread(&self.p95)));
        if !self.card.is_empty() {
            text.push_str(&format!("  card lower in {} of {} pairs\n", self.card.iter().filter(|&&d| d < 0.0).count(), self.card.len()));
        }
        let [game, set] = self.all.each_ref().map(|frames| {
            let mut v = frames.clone();
            v.sort_by(f32::total_cmp);
            format!("p50 {:.2} p95 {:.2} ({} frames)", of_frames(&v, 0.5), of_frames(&v, 0.95), v.len())
        });
        text.push_str(&format!("  all counted frames: game {game}, set {set}"));
        text
    }

    /// The overlay's word.
    pub(super) fn short(&self) -> String {
        if self.pairs() == 0 {
            return "AB MEASURING".into();
        }
        let (name, values) = if self.card.is_empty() { ("P50", &self.p50) } else { ("CARD", &self.card) };
        format!("AB {name} {:+.2} N{}", at(&sorted(values), 0.5), self.pairs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phase(number: u64, set: bool, ms: f32, card: f64) -> Phase {
        Phase { number, set, frames: vec![ms; 20], draws: 9000.0, card: Some([card, 0.0]), missed: 0 }
    }

    #[test]
    fn a_pair_gives_set_minus_game_whichever_came_first() {
        let mut l = Ledger::new();
        assert!(!l.add(phase(0, false, 20.0, 12.0)));
        assert!(l.add(phase(1, true, 19.0, 11.0)));
        assert!(!l.add(phase(2, true, 18.0, 10.5)));
        assert!(l.add(phase(3, false, 20.0, 12.0)));
        assert_eq!((l.p50.clone(), l.card.clone()), (vec![-1.0, -2.0], vec![-1.0, -1.5]));
        assert_eq!(l.short(), "AB CARD -1.00 N2");
        assert!(l.report().contains("card lower in 2 of 2"), "{}", l.report());
        assert!(l.compute.is_empty());
    }

    #[test]
    fn phases_of_two_pairs_or_of_one_arm_are_not_paired() {
        let mut l = Ledger::new();
        // (1 and 2 are neighbours of different pairs; a lost phase leaves 2 alone)
        assert!(!l.add(phase(1, false, 20.0, 12.0)));
        assert!(!l.add(phase(2, true, 19.0, 11.0)));
        assert!(!l.add(phase(4, false, 20.0, 12.0)));
        assert!(!l.add(phase(5, false, 20.0, 12.0)));
        assert_eq!(l.pairs(), 0);
    }

    #[test]
    fn pairs_of_other_scenes_or_unmade_pipelines_are_left_out_and_counted() {
        let mut l = Ledger::new();
        let mut other = phase(1, true, 19.0, 11.0);
        other.draws = 6000.0;
        l.add(phase(0, false, 20.0, 12.0));
        assert!(l.add(other));
        let mut unmade = phase(3, true, 19.0, 11.0);
        unmade.missed = 1;
        l.add(phase(2, false, 20.0, 12.0));
        assert!(l.add(unmade));
        let mut short = phase(5, true, 19.0, 11.0);
        short.frames.truncate(3);
        l.add(phase(4, false, 20.0, 12.0));
        assert!(l.add(short));
        assert_eq!(l.pairs(), 0);
        assert_eq!(l.left_out, LeftOut { few_frames: 1, not_made: 1, draws: 1 });
    }
}
