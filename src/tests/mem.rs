use super::{in_use_bytes, mapped_bytes, purge_all_arenas, rlimit_as_new_soft, set_rlimit_as_bytes, HeapStats};
use crate::MIB;

// A stand-in for `RLIM_INFINITY`; the function treats `inf` purely as an
// opaque sentinel.
const INF: u128 = u128::MAX;
const G: u128 = 1024 * 1024 * 1024;

#[test]
fn lowers_unlimited_soft_to_target() {
    // Competition case: cgroup-enforced cap is invisible, so getrlimit
    // reports unlimited. We install the target.
    assert_eq!(rlimit_as_new_soft(INF, INF, 32 * G, INF), Some(32 * G));
}

#[test]
fn lowers_finite_soft_above_target() {
    assert_eq!(rlimit_as_new_soft(64 * G, 64 * G, 32 * G, INF), Some(32 * G));
}

#[test]
fn never_raises_soft_already_at_or_below_target() {
    // A tighter limit already imposed (e.g. by ulimit/cgroup) is left alone.
    assert_eq!(rlimit_as_new_soft(16 * G, 64 * G, 32 * G, INF), None);
    assert_eq!(rlimit_as_new_soft(32 * G, 32 * G, 32 * G, INF), None);
}

#[test]
fn clamps_to_finite_hard_limit_below_target() {
    // Soft unlimited but hard limit finite and below target: clamp to hard,
    // never exceed it (the kernel would reject, and we can't raise it).
    assert_eq!(rlimit_as_new_soft(INF, 20 * G, 32 * G, INF), Some(20 * G));
}

#[test]
fn in_use_before_a_purge_is_what_the_purge_leaves() {
    // A large buffer just freed: its pages stay held until a purge, unless
    // the allocator returns them at once. Either way the bytes in use read
    // before the purge are the address space after it, up to what the other
    // tests allocate meanwhile.
    let buffer = vec![1u8; 256 * MIB as usize];
    drop(std::hint::black_box(buffer));
    let before = HeapStats::read();
    purge_all_arenas().expect("purge");
    let after = HeapStats::read();
    let left = after.mapped + after.retained;
    assert!(before.in_use().abs_diff(left) < 64 * MIB, "in use {} MiB before, {} MiB after the purge", before.in_use() / MIB, left / MIB);
}

/// In a child process, since the limit is process-wide: hold the pages of a
/// freed buffer, lower `RLIMIT_AS` so that a larger request fits only once
/// they are returned, and ask for it.
#[test]
fn a_request_refused_with_pages_held_succeeds_after_the_purge() {
    const CHILD: &str = "TIDIDI_CNF_TEST_PURGE_ON_REFUSAL";
    let size = 256 * MIB as usize;
    if std::env::var_os(CHILD).is_none() {
        let exe = std::env::current_exe().expect("test binary");
        let out = std::process::Command::new(exe)
            .args(["--exact", "mem::tests::a_request_refused_with_pages_held_succeeds_after_the_purge", "--test-threads=1", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .expect("run the child");
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && text.contains("1 passed"), "child: {text}");
        return;
    }
    let buffer = vec![1u8; size];
    drop(std::hint::black_box(buffer));
    let held = mapped_bytes() - in_use_bytes();
    assert!(held >= size as u64 / 2, "a freed buffer of {} MiB left {} MiB held", size as u64 / MIB, held / MIB);
    let statm = std::fs::read_to_string("/proc/self/statm").expect("statm");
    let pages: u64 = statm.split_whitespace().next().and_then(|p| p.parse().ok()).expect("statm size");
    // Safety: `sysconf` with a valid name has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    assert!(set_rlimit_as_bytes(pages * page + size as u64 / 2), "lower RLIMIT_AS");
    let mut larger: Vec<u8> = Vec::new();
    assert!(larger.try_reserve_exact(size + size / 4).is_ok(), "the request was refused after the purge");
}
