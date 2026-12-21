//! Device-free reference for a bounded, lossless *full snapshot* transport.
//! No CPU-side reference, change classification, queue or landing logic.
//! The format is intentionally simple enough for a future GPU producer.
//!
//! Packet (little endian), exactly one nonempty piece of at most 64 KiB:
//! - bytes 0..4: ASCII `VSR0` (raw) or `VSR1` (word runs);
//! - bytes 4..8: exact decoded byte count, checked against caller's size;
//! - raw: all snapshot bytes verbatim;
//! - runs: a stream of u32 controls for the complete 4-byte words, then
//!   the final 0..3 bytes verbatim. Control bit 31 means repeat; bits 0..30
//!   are a nonzero word count. A repeat carries one word, a literal carries
//!   count words. The stream must end exactly when all words are decoded.
//!   A packed packet must be strictly smaller than the raw packet.
//!
//! Each packet is bounded by 8 + snapshot length. No trailing/padding bytes
//! are allowed in the packet slice (an outer slot may be larger). The
//! decoder validates the complete packet before writing any destination
//! byte. Structural validation is not an integrity checksum or proof of
//! snapshot identity: the caller must associate the packet with its copy,
//! generation, declared extent and actual fetch epoch and retain it until
//! decoding completes. A future transport must validate every packet of
//! a landing before publishing any of it; this module does not land bytes.

pub(crate) const MAX_SNAPSHOT: usize = super::BLOCK;
pub(crate) const HEADER: usize = 8;
pub(crate) const MAX_PACKET: usize = HEADER + MAX_SNAPSHOT;
#[cfg(test)]
const RAW: [u8; 4] = *b"VSR0";
#[cfg(test)]
const RUNS: [u8; 4] = *b"VSR1";
#[cfg(test)]
const REPEAT: u32 = 1 << 31;
#[cfg(test)]
const COUNT: u32 = REPEAT - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Raw,
    Runs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Errors of the reference decoder, not a live transport yet.
pub(crate) enum Error {
    SnapshotSize,
    PacketSize,
    Header,
    Length,
    Run,
}

fn size_ok(len: usize) -> bool {
    (1..=MAX_SNAPSHOT).contains(&len)
}

fn word(bytes: &[u8], at: usize) -> &[u8] {
    &bytes[at * 4..(at + 1) * 4]
}

fn run_len(bytes: &[u8], at: usize, words: usize) -> usize {
    let first = word(bytes, at);
    let mut end = at + 1;
    while end < words && word(bytes, end) == first {
        end += 1;
    }
    end - at
}

/// Try word runs, including zeros and any other repeated 32-bit pattern.
/// Runs shorter than three words remain in literals. No claim of optimal
/// compression: this is a deterministic conservative reference encoder.
/// One decision walk shared by sizing and encoding. The visitor sees only
/// tokens that fit strictly below raw size, including reserved tail bytes.
/// If a later token cannot fit, discard all earlier tokens and use raw.
fn plan(bytes: &[u8], mut emit: impl FnMut(usize, usize, bool)) -> Option<usize> {
    let words = bytes.len() / 4;
    let tail = bytes.len() % 4;
    let limit = HEADER + bytes.len() - tail;
    let mut used = HEADER;
    let mut token = |from: usize, count: usize, repeat: bool| {
        if count == 0 {
            return true;
        }
        let n = if repeat { 4 } else { count * 4 };
        if used + 4 + n >= limit {
            return false;
        }
        used += 4 + n;
        emit(from, count, repeat);
        true
    };
    let (mut at, mut literal) = (0, 0);
    while at < words {
        let n = run_len(bytes, at, words);
        if n >= 3 {
            if !token(literal, at - literal, false) || !token(at, n, true) {
                return None;
            }
            at += n;
            literal = at;
        } else {
            at += n;
        }
    }
    if !token(literal, words - literal, false) || used >= limit {
        return None;
    }
    Some(used + tail)
}

/// Allocation-free size of the exact reference encoding of the *entire*
/// snapshot, including its header. Intended for observation of stable
/// fetch bytes only; this neither encodes nor estimates delta compression.
pub(crate) fn encoded_len(snapshot: &[u8]) -> Result<(Mode, usize), Error> {
    if !size_ok(snapshot.len()) {
        return Err(Error::SnapshotSize);
    }
    let result = match plan(snapshot, |_, _, _| {}) {
        Some(n) => (Mode::Runs, n),
        None => (Mode::Raw, HEADER + snapshot.len()),
    };
    debug_assert!(result.1 <= MAX_PACKET);
    Ok(result)
}

/// Encode the entire supplied snapshot. Exactly one bounded allocation;
/// when the packed representation is not strictly smaller, reuse it for
/// raw. The input can be unaligned and need not be a multiple of four.
#[cfg(test)] // Reference protocol only until a real transport exists.
pub(crate) fn encode(snapshot: &[u8]) -> Result<Vec<u8>, Error> {
    if !size_ok(snapshot.len()) {
        return Err(Error::SnapshotSize);
    }
    let mut out = Vec::with_capacity(HEADER + snapshot.len());
    out.extend_from_slice(&RUNS);
    out.extend_from_slice(&(snapshot.len() as u32).to_le_bytes());
    if let Some(n) = plan(snapshot, |from, count, repeat| {
        let control = count as u32 | if repeat { REPEAT } else { 0 };
        let n = if repeat { 4 } else { count * 4 };
        out.extend_from_slice(&control.to_le_bytes());
        out.extend_from_slice(&snapshot[from * 4..from * 4 + n]);
    }) {
        out.extend_from_slice(&snapshot[snapshot.len() / 4 * 4..]);
        debug_assert_eq!(out.len(), n);
    } else {
        out.truncate(HEADER);
        out[..4].copy_from_slice(&RAW);
        out.extend_from_slice(snapshot);
    }
    Ok(out)
}

/// A checked walk of the packed body. No arithmetic depends on an
/// unbounded count from the wire: count is checked against remaining
/// decoded words before computing lengths or accessing payload bytes.
#[cfg(test)]
fn walk(mut stream: &[u8], mut words: usize, mut consume: impl FnMut(usize, bool, &[u8])) -> Result<(), Error> {
    while words != 0 {
        if stream.len() < 4 {
            return Err(Error::Run);
        }
        let control = u32::from_le_bytes(stream[..4].try_into().unwrap());
        stream = &stream[4..];
        let count = (control & COUNT) as usize;
        let repeat = control & REPEAT != 0;
        if count == 0 || count > words {
            return Err(Error::Run);
        }
        let n = if repeat { 4 } else { count * 4 };
        if stream.len() < n {
            return Err(Error::Run);
        }
        consume(count, repeat, &stream[..n]);
        stream = &stream[n..];
        words -= count;
    }
    if !stream.is_empty() {
        return Err(Error::Run);
    }
    Ok(())
}

/// Validate all structure against the *caller-owned* expected size.
/// No allocations, no writes to output, no read of a held reference.
#[cfg(test)]
pub(crate) fn validate(packet: &[u8], expected_len: usize) -> Result<Mode, Error> {
    if !size_ok(expected_len) {
        return Err(Error::SnapshotSize);
    }
    if packet.len() < HEADER || packet.len() > HEADER + expected_len || packet.len() > MAX_PACKET {
        return Err(Error::PacketSize);
    }
    let mode = if packet[..4] == RAW {
        Mode::Raw
    } else if packet[..4] == RUNS {
        Mode::Runs
    } else {
        return Err(Error::Header);
    };
    let len = u32::from_le_bytes(packet[4..HEADER].try_into().unwrap()) as usize;
    if len != expected_len {
        return Err(Error::Length);
    }
    let body = &packet[HEADER..];
    match mode {
        Mode::Raw if body.len() == len => Ok(mode),
        Mode::Raw => Err(Error::PacketSize),
        Mode::Runs => {
            let tail = len % 4;
            if body.len() >= len || body.len() < tail {
                return Err(Error::PacketSize);
            }
            walk(&body[..body.len() - tail], len / 4, |_, _, _| {})?;
            Ok(mode)
        }
    }
}

/// Decode into caller-provided scratch of exactly the expected size. The
/// immutable packet is checked in full first; if malformed, *no* byte of
/// scratch changes. The second walk is of the same checked packet and
/// therefore cannot encounter a structural error. No landing is done here.
#[cfg(test)]
pub(crate) fn decode_into(packet: &[u8], out: &mut [u8]) -> Result<(), Error> {
    let mode = validate(packet, out.len())?;
    let body = &packet[HEADER..];
    if mode == Mode::Raw {
        out.copy_from_slice(body);
        return Ok(());
    }
    let tail = out.len() % 4;
    let (stream, tail) = body.split_at(body.len() - tail);
    let mut at = 0;
    walk(stream, out.len() / 4, |count, repeat, data| {
        let n = count * 4;
        let dst = &mut out[at..at + n];
        if repeat {
            for word in dst.as_chunks_mut::<4>().0 {
                word.copy_from_slice(data);
            }
        } else {
            dst.copy_from_slice(data);
        }
        at += n;
    })?;
    out[at..].copy_from_slice(tail);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(bytes: &[u8]) -> Mode {
        let packet = encode(bytes).unwrap();
        assert!(packet.len() <= HEADER + bytes.len());
        let mode = validate(&packet, bytes.len()).unwrap();
        assert_eq!(encoded_len(bytes), Ok((mode, packet.len())));
        let mut out = vec![0xa5; bytes.len()];
        decode_into(&packet, &mut out).unwrap();
        assert_eq!(out, bytes);
        assert_eq!(packet, encode(bytes).unwrap());
        mode
    }

    fn refused(packet: &[u8], size: usize) {
        let mut out = vec![0xa5; size];
        assert!(validate(packet, size).is_err());
        assert!(decode_into(packet, &mut out).is_err());
        assert!(out.iter().all(|&b| b == 0xa5), "malformed packet changed output");
    }

    #[test]
    fn format_golden_repeat_and_tail() {
        let mut input = [0x12, 0x34, 0x56, 0x78].repeat(3);
        input.extend_from_slice(&[0x9a, 0xbc, 0xde]);
        let expected = [b'V', b'S', b'R', b'1', 15, 0, 0, 0, 3, 0, 0, 128, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde];
        assert_eq!(encode(&input).unwrap(), expected);
        assert_eq!(roundtrip(&input), Mode::Runs);
        assert_eq!(encode(&[1, 2, 3]).unwrap(), [b'V', b'S', b'R', b'0', 3, 0, 0, 0, 1, 2, 3]);
    }

    #[test]
    fn dense_raw_and_maximum_repeat() {
        let input: Vec<u8> = (0..MAX_SNAPSHOT as u32 / 4).flat_map(u32::to_le_bytes).collect();
        assert_eq!(roundtrip(&input), Mode::Raw);
        assert_eq!(encode(&input).unwrap().len(), MAX_PACKET);
        assert_eq!(roundtrip(&vec![0; MAX_SNAPSHOT]), Mode::Runs);
        assert_eq!(roundtrip(&vec![0x7d; MAX_SNAPSHOT]), Mode::Runs);
        assert_eq!(roundtrip(&[0; 8]), Mode::Raw); // tie is raw
        assert_eq!(encode(&[]), Err(Error::SnapshotSize));
        assert_eq!(encode(&vec![0; MAX_SNAPSHOT + 1]), Err(Error::SnapshotSize));
        assert_eq!(encoded_len(&[]), Err(Error::SnapshotSize));
        assert_eq!(encoded_len(&vec![0; MAX_SNAPSHOT + 1]), Err(Error::SnapshotSize));
    }

    #[test]
    fn mixed_literal_runs_unaligned_and_partial_word_tails() {
        for tail in 0..4 {
            let mut input = vec![0xfe];
            input.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
            input.extend_from_slice(&[0x41, 0x82, 0x09, 0x13].repeat(32));
            input.extend_from_slice(&[1, 2, 3, 4]);
            input.extend_from_slice(&[0; 64]);
            input.extend_from_slice(&[0x93, 0x25, 0x72][..tail]);
            assert_eq!(roundtrip(&input[1..]), Mode::Runs);
        }
    }

    #[test]
    fn generated_roundtrips_sparse_patterns_and_noise() {
        let mut random = 0x5f17_ae13u32;
        let mut next = || {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random
        };
        for i in 0..512 {
            let len = if i % 17 == 0 { MAX_SNAPSHOT - i % 4 } else { 1 + next() as usize % 2048 };
            let mut bytes = Vec::with_capacity(len);
            while bytes.len() < len {
                let word = next().to_le_bytes();
                let run = if i % 3 == 0 { 1 } else { 1 + next() as usize % 25 };
                for _ in 0..run {
                    let n = (len - bytes.len()).min(4);
                    bytes.extend_from_slice(&word[..n]);
                }
            }
            roundtrip(&bytes);
        }
    }

    #[test]
    fn malformed_packets_never_write_even_after_a_valid_prefix() {
        let mut bytes = vec![0; 128];
        bytes[64..].fill(7);
        bytes.extend_from_slice(&[1, 2, 3]);
        let packet = encode(&bytes).unwrap();
        assert_eq!(validate(&packet, bytes.len()), Ok(Mode::Runs));
        // Every truncation, including within the tail or second token.
        for n in 0..packet.len() {
            refused(&packet[..n], bytes.len());
        }
        for control in [0, REPEAT, COUNT, u32::MAX, REPEAT | 17, REPEAT | 15] {
            let mut bad = packet.clone();
            // First run of 16 words is intact; second must supply 16 more.
            bad[16..20].copy_from_slice(&control.to_le_bytes());
            refused(&bad, bytes.len());
        }
        let mut bad = packet.clone();
        bad.push(0);
        refused(&bad, bytes.len());
        let mut bad = packet.clone();
        bad[3] = b'9';
        refused(&bad, bytes.len());
        let mut bad = packet.clone();
        bad[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        refused(&bad, bytes.len());
        refused(&packet, bytes.len() - 1);
        refused(&packet, 0);
        refused(&packet, MAX_SNAPSHOT + 1);
        let raw = encode(&[1, 2, 3, 4]).unwrap();
        refused(&raw[..raw.len() - 1], 4);
        let mut too_long = raw.clone();
        too_long.push(0);
        refused(&too_long, 4);
        let mut same_size = raw;
        same_size[..4].copy_from_slice(&RUNS);
        refused(&same_size, 4);
    }
}
