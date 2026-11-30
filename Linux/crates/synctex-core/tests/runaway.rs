//! A corrupt `.synctex` whose form refs expand without end once grew the
//! parser to 33 GB. It must now fail fast within a bounded footprint, so the
//! app falls back to the CLI. Its own test binary keeps the peak RSS honest.
use std::path::Path;
use std::time::{Duration, Instant};
use synctex_core::native::SyncTeXIndex;

#[test]
fn cyclic_form_refs_fail_fast_in_bounded_memory() {
    let pdf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../Fixtures/synctex/corrupt/cyclic-form-ref/main.pdf");
    let started = Instant::now();
    assert!(SyncTeXIndex::open(&pdf).is_none(), "a runaway parse must not produce an index");
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let peak_kib: u64 = status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
            .unwrap();
        assert!(peak_kib < 256 * 1024, "peak RSS {peak_kib} KiB");
    }
}

/// Hundreds of thousands of empty boxes cost the parser more than its
/// budget; the refused allocation once landed on an unchecked upstream
/// handle and crashed. It must answer or refuse, never crash.
#[test]
fn a_refused_allocation_mid_parse_does_not_crash() {
    let pdf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../Fixtures/synctex/corrupt/dense-hboxes/main.pdf");
    if let Some(index) = SyncTeXIndex::open(&pdf) {
        index.edit(1, 100.0, 100.0, "main.pdf").unwrap();
    }
}
