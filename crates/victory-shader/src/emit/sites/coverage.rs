//! What the host asks to know which of the title's programs walk structures, before it takes
//! the title's structure builds over (`victory-gpu` `bvh/found.rs`).

/// Whether a program of `container` holds a structure walk: a node test in its decoded code.
/// The words are looked at first ([`super::has_node_test`]): a container without one is not
/// decoded. A program with such a word whose code cannot be built counts as walking: what
/// cannot be read is not known to leave the structures alone.
pub fn walks_structures(container: &[u8]) -> bool {
    if !super::has_node_test(container) {
        return false;
    }
    // (a word of that form need not be an instruction)
    let Ok(c) = crate::Container::parse(container) else {
        return false;
    };
    let Ok(programs) = crate::native::container_programs(container, &c) else {
        return false;
    };
    programs.iter().any(|native| {
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::spill::build(native)));
        built.ok().and_then(Result::ok).is_none_or(|p| {
            p.blocks
                .iter()
                .any(|b| b.insts.iter().any(|i| i.name().starts_with("image_bvh")))
        })
    })
}
