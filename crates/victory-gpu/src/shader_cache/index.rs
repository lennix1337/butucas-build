//! For each program, which sets of questions its translations have asked
//! (`victory_shader::asked`): one append-only file beside the cache entries
//! for each translator and host, read once. A lookup asks each set again and
//! looks for the entry of those answers.
//!
//! This is only where to look. The entry's key is made of the questions and
//! their answers, so a record that is lost, torn or written by two processes
//! at once costs a translation, never a stale one.
//!
//! A record is `VQ1\n`, the payload's length, 8 bytes of its BLAKE3 and the
//! payload: `S` a set's id and its questions, or `P` a program's content hash
//! and a set id.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use victory_shader::asked::Questions;

const MAGIC: &[u8; 4] = b"VQ1\n";
type SetId = [u8; 16];

#[derive(Default)]
struct State {
    sets: HashMap<SetId, Arc<Questions>>,
    /// Each program's sets, the one asked last at the end.
    programs: HashMap<[u8; 32], Vec<SetId>>,
}

/// Any thread that translates; the lock is held for a lookup or one append.
pub(super) struct Index {
    path: PathBuf,
    state: Mutex<State>,
}

fn set_id(encoded: &[u8]) -> SetId {
    let mut id = [0; 16];
    id.copy_from_slice(&blake3::hash(encoded).as_bytes()[..16]);
    id
}

fn record(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&blake3::hash(payload).as_bytes()[..8]);
    out.extend_from_slice(payload);
}

/// The payload of the whole record that starts `bytes`, and its length.
fn read_record(bytes: &[u8]) -> Option<(&[u8], usize)> {
    let head = bytes.get(..16)?;
    if &head[..4] != MAGIC {
        return None;
    }
    let len = u32::from_le_bytes(head[4..8].try_into().ok()?) as usize;
    let end = 16usize.checked_add(len)?;
    let payload = bytes.get(16..end)?;
    (blake3::hash(payload).as_bytes()[..8] == head[8..16]).then_some((payload, end))
}

impl State {
    /// `program`'s newest set is `id`; whether that is news.
    fn point(&mut self, program: [u8; 32], id: SetId) -> bool {
        let all = self.programs.entry(program).or_default();
        if all.contains(&id) {
            return false;
        }
        all.push(id);
        true
    }

    fn take(&mut self, payload: &[u8]) {
        match payload.split_first() {
            Some((b'S', rest)) => {
                if let Some((id, text)) = rest.split_first_chunk::<16>()
                    && let Some(questions) = Questions::decode(text)
                {
                    self.sets.insert(*id, Arc::new(questions));
                }
            }
            Some((b'P', rest)) => {
                if let Some((program, id)) = rest.split_first_chunk::<32>()
                    && let Ok(id) = SetId::try_from(id)
                {
                    self.point(*program, id);
                }
            }
            _ => {}
        }
    }
}

impl Index {
    pub(super) fn load(path: PathBuf) -> Index {
        let mut state = State::default();
        let bytes = std::fs::read(&path).unwrap_or_default();
        let mut at = 0;
        while at < bytes.len() {
            match read_record(&bytes[at..]) {
                Some((payload, len)) => {
                    state.take(payload);
                    at += len;
                }
                // (a torn record: on to the next one that reads)
                None => at += 1 + bytes[at + 1..].windows(4).position(|w| w == MAGIC).unwrap_or(bytes.len() - at - 1),
            }
        }
        Index { path, state: Mutex::new(state) }
    }

    /// The sets the translations of `program` have asked, the newest first.
    pub(super) fn of(&self, program: &[u8; 32]) -> Vec<Arc<Questions>> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let ids = state.programs.get(program).map(Vec::as_slice).unwrap_or_default();
        ids.iter().rev().filter_map(|id| state.sets.get(id).cloned()).collect()
    }

    /// A translation of `program` asked `questions`.
    pub(super) fn add(&self, program: [u8; 32], questions: Questions) {
        let encoded = questions.encode();
        let id = set_id(&encoded);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        if let std::collections::hash_map::Entry::Vacant(set) = state.sets.entry(id) {
            set.insert(Arc::new(questions));
            record(&mut out, &[b"S", &id[..], &encoded].concat());
        }
        if state.point(program, id) {
            record(&mut out, &[b"P", &program[..], &id].concat());
        }
        if out.is_empty() {
            return;
        }
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| f.write_all(&out));
        if let Err(e) = written {
            tracing::warn!(error = %e, id = "E-GPU-SHADER-CACHE-SHADER-INDEX", "the shader cache's index was not written; the next run translates again");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_come_back_and_a_torn_record_loses_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        let a = Questions::decode(b"1 VICTORY_A\n").unwrap();
        let b = Questions::decode(b"1 VICTORY_A\n1 VICTORY_B\n").unwrap();
        let index = Index::load(path.clone());
        assert!(index.of(&[1; 32]).is_empty());
        index.add([1; 32], a.clone());
        index.add([2; 32], a.clone());
        index.add([1; 32], b.clone());
        index.add([1; 32], a.clone());
        let read = Index::load(path.clone());
        assert_eq!(read.of(&[1; 32]), [Arc::new(b.clone()), Arc::new(a.clone())]);
        assert_eq!(read.of(&[2; 32]), [Arc::new(a.clone())]);

        // a torn end, and damage in the first record
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(b"VQ1\n\xff\xff");
        bytes[20] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let read = Index::load(path.clone());
        // (the set `a` was in the damaged record: its programs have only what else they asked)
        assert_eq!(read.of(&[1; 32]), [Arc::new(b.clone())]);
        assert!(read.of(&[2; 32]).is_empty());
        // and it is written anew after the damage
        read.add([2; 32], a.clone());
        assert_eq!(Index::load(path).of(&[2; 32]), [Arc::new(a)]);
    }
}
