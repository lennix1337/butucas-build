//! The driver copies marker text during recording. Keep short UTF-16 strings
//! on the recording thread's stack, preserving the complete DRED text.

pub(super) fn with_utf16(text: &str, limit: usize, record: impl FnOnce(&[u16])) {
    let mut units = text.encode_utf16().take(limit);
    let mut stack = [0u16; 121];
    let mut len = 0;
    for unit in units.by_ref() {
        if len == stack.len() - 1 {
            let mut heap = Vec::with_capacity(text.len().saturating_add(1));
            heap.extend_from_slice(&stack[..len]);
            heap.push(unit);
            heap.extend(units);
            heap.push(0);
            return record(&heap);
        }
        stack[len] = unit;
        len += 1;
    }
    record(&stack[..=len]);
}

#[cfg(test)]
mod tests {
    use super::with_utf16;

    #[test]
    fn marker_matches_original_encoding_and_truncation() {
        for text in [String::new(), "copy".into(), "a".repeat(120), "a".repeat(121), format!("{}\u{1f600}end", "a".repeat(119))] {
            for limit in [0, 120, usize::MAX] {
                let expected: Vec<u16> = text.encode_utf16().take(limit).chain([0]).collect();
                with_utf16(&text, limit, |actual| assert_eq!(actual, expected));
            }
        }
    }
}
