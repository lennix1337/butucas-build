//! The embedded `rt_sites.toml` through the real parser and the run's own reader: every program and site of it.
//! A test binary of its own, because the reader takes the switch from the environment, once.

use victory_shader::emit::sites;

#[test]
fn the_embedded_table_reads_whole() {
    // SAFETY: the only test of this process; nothing reads the environment beside it.
    unsafe {
        std::env::set_var("VICTORY_RT_HOST", "1");
        std::env::remove_var("VICTORY_TITLE_DIR");
    }
    sites::host_binds();
    let programs: Vec<u64> = (0..sites::PROGRAMS).map_while(sites::program_hash).collect();
    assert_eq!((programs.len(), sites::sites_listed()), (7, 31));
    for &hash in &programs {
        assert!(sites::listed(hash));
    }
}
