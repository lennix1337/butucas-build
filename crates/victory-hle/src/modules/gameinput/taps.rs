//! Pad presses that fall between two of the title's reads. Its input update
//! takes the buttons from the one current reading, once a frame, and walks no
//! older ones: a button or trigger pressed and let go inside a long frame was
//! never seen, and two quick presses arrived as one hold.
//!
//! A press the title has not taken stays down in the readings until it takes
//! one, at most [`KEEP`]; a second press shows a release before it. Held
//! buttons, releases and sticks pass as they are, and a trigger is only shown
//! at a level it had. What waits is dropped when input is taken from the title
//! ([`Taps::forget`]). `VICTORY_PAD_TAPS=0` turns it off.
// Adapted from Tequila (recompdev, commit 191058d; its taps from larpcity/larp
// commit a5be5808), GPL-3.0-or-later.

use super::PadState;

/// How long (microseconds) a press waits for the title: longer than the
/// hitches of a busy scene, not a loading screen's.
const KEEP: u64 = 1_000_000;
/// The most presses waiting per button: the one the title takes next and one
/// more. More would still be coming after a mashed button was let go.
const MOST: u8 = 2;
/// A trigger past the first is pressed, and stays so until under the second:
/// a finger resting half way is one press.
const PRESSED: f32 = 0.5;
const LET_GO: f32 = 0.25;
/// The two triggers, after the fourteen buttons.
const TRIGGERS: usize = 14;

/// One device's presses. Fed by the poll ([`Taps::poll`]) and by the title's
/// reads ([`Taps::read`]), both under the hub's lock.
#[derive(Clone, Copy, Default)]
pub(super) struct Taps {
    /// Held at the last poll.
    down: u16,
    /// Down in the reading the title took last.
    shown: u16,
    /// Presses per button the title has not taken yet, and when they go stale.
    waiting: [u8; 16],
    until: [u64; 16],
    /// Per trigger: the furthest since it was pressed last, and the least
    /// since it was let go last.
    peak: [f32; 2],
    valley: [f32; 2],
}

/// The buttons down in `pad`, the triggers as two more.
fn bits(pad: &PadState) -> u16 {
    (pad.buttons & 0x3FFF) as u16
        | (u16::from(pad.left_trigger > PRESSED) << TRIGGERS)
        | (u16::from(pad.right_trigger > PRESSED) << (TRIGGERS + 1))
}

impl Taps {
    /// What the next reading is to say while the host says `pad`.
    pub(super) fn poll(&mut self, mut pad: PadState, now: u64) -> PadState {
        let mut down = (pad.buttons & 0x3FFF) as u16;
        for (i, level) in [pad.left_trigger, pad.right_trigger].into_iter().enumerate() {
            let bit = 1u16 << (TRIGGERS + i);
            if self.down & bit == 0 {
                if level > PRESSED {
                    (down, self.peak[i]) = (down | bit, level);
                } else {
                    self.valley[i] = self.valley[i].min(level);
                }
            } else if level < LET_GO {
                self.valley[i] = level;
            } else {
                (down, self.peak[i]) = (down | bit, self.peak[i].max(level));
            }
        }
        let pressed = down & !self.down;
        self.down = down;
        // Bits to show down for a press not taken, and to show up first
        // because the title last saw them down.
        let (mut press, mut lift) = (0u16, 0u16);
        for i in 0..self.waiting.len() {
            let bit = 1u16 << i;
            if now >= self.until[i] {
                self.waiting[i] = 0;
            }
            if pressed & bit != 0 {
                self.waiting[i] = (self.waiting[i] + 1).min(MOST);
                self.until[i] = now + KEEP;
            }
            if self.waiting[i] != 0 {
                if self.shown & bit == 0 { press |= bit } else { lift |= bit }
            }
        }
        pad.buttons = (pad.buttons | u32::from(press & 0x3FFF)) & !u32::from(lift & 0x3FFF);
        for (i, level) in [&mut pad.left_trigger, &mut pad.right_trigger].into_iter().enumerate() {
            let bit = 1u16 << (TRIGGERS + i);
            if press & bit != 0 && *level <= PRESSED {
                *level = self.peak[i];
            }
            if lift & bit != 0 && *level > PRESSED {
                *level = self.valley[i];
            }
        }
        pad
    }

    /// Drops the presses not taken; what is down, and what the title saw down,
    /// stay, so a button held across it is not let go and pressed again.
    pub(super) fn forget(&mut self) {
        self.waiting = Default::default();
    }

    /// The title took a reading that says `pad`: a button it sees down and did
    /// not before is a press taken.
    pub(super) fn read(&mut self, pad: &PadState) {
        let seen = bits(pad);
        for (i, waiting) in self.waiting.iter_mut().enumerate() {
            if seen & !self.shown & (1 << i) != 0 {
                *waiting = waiting.saturating_sub(1);
            }
        }
        self.shown = seen;
    }
}
