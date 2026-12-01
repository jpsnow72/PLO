//! Guarded file writes for `nlhe-gen` — a mirror of `plo-solve`'s
//! `writeguard.rs` (issue #59), extended with a streaming assembler.
//!
//! Why mirrored rather than reused: plo-solve's `write_result_file` takes
//! the whole payload in memory. An NLHE flop document runs to multiple GB
//! of JSON (the solved tree is ~1M decision nodes), so this crate streams:
//! node fragments are appended to per-part scratch files during the tree
//! walk, then each output file is assembled by copying its scratch file
//! between a header and a footer. The guard semantics are identical to
//! the original:
//!
//! 1. **Pre-write space wait.** Required space = exact final size plus a
//!    2 GiB reserve. While the target filesystem has less free, print
//!    `WAITING_FOR_SPACE free_gb=<n> need_gb=<n>` to stderr and re-check
//!    every 60 s; after 6 hours, give up and attempt the write anyway.
//! 2. **Atomic appearance.** Every output is staged at
//!    `<path>.tmp-<pid>` in the same directory, fsync'd, then renamed
//!    onto the final path. A reader only ever sees a complete file or no
//!    file. On any error the temp file is removed.
//!
//! Free space comes from the same direct `statvfs(2)` FFI binding as the
//! original (the workspace carries no `libc` dependency); on targets
//! where it cannot be reported the wait is skipped and the atomic write
//! still applies.
//!
//! Test hooks (production defaults in parentheses), same env names as
//! plo-solve: `PLO_WRITE_WAIT_POLL_SECS` (60), `PLO_WRITE_WAIT_MAX_SECS`
//! (21600).

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

/// Bytes kept free on top of the payload itself while waiting (2 GiB).
pub const RESERVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const GIB: u64 = 1024 * 1024 * 1024;
const DEFAULT_POLL_SECS: u64 = 60;
const DEFAULT_MAX_WAIT_SECS: u64 = 6 * 3600;

fn env_secs(name: &str, default: u64) -> u64 {
    match env::var(name) {
        Ok(raw) => raw.trim().parse().unwrap_or(default),
        Err(_) => default,
    }
}

/// Free bytes available to a non-root writer on the filesystem holding
/// `dir`, or `None` when the platform cannot say (see module docs).
#[cfg(all(unix, target_pointer_width = "64"))]
fn free_space_bytes(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int};
    use std::os::unix::ffi::OsStrExt;

    // Leading fields of `struct statvfs` (glibc and musl agree on these
    // five, in this order, all 64-bit on 64-bit targets). The buffer is
    // oversized and zeroed; libc fills only its own struct size.
    #[repr(C)]
    #[allow(dead_code)] // trailing fields are kernel-filled layout, never read
    struct Statvfs {
        f_bsize: u64,
        f_frsize: u64,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        _rest: [u64; 16],
    }

    extern "C" {
        fn statvfs(path: *const c_char, buf: *mut Statvfs) -> c_int;
    }

    let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut buf = Statvfs {
        f_bsize: 0,
        f_frsize: 0,
        f_blocks: 0,
        f_bfree: 0,
        f_bavail: 0,
        _rest: [0; 16],
    };
    if unsafe { statvfs(c_path.as_ptr(), &mut buf) } != 0 {
        return None;
    }
    let unit = if buf.f_frsize != 0 { buf.f_frsize } else { buf.f_bsize };
    if unit == 0 {
        return None;
    }
    // u128 intermediate: f_bavail * unit cannot overflow it.
    let free = (buf.f_bavail as u128) * (unit as u128);
    Some(free.min(u64::MAX as u128) as u64)
}

#[cfg(not(all(unix, target_pointer_width = "64")))]
fn free_space_bytes(_dir: &Path) -> Option<u64> {
    None
}

/// Block until the filesystem holding `dir` has at least `required_bytes`
/// free, printing `WAITING_FOR_SPACE` lines to stderr while it does not.
/// Returns immediately when the free space is unknown or sufficient, and
/// gives up after the configured maximum wait (the write is then
/// attempted anyway, exactly as before this guard existed).
fn wait_for_space(dir: &Path, required_bytes: u64) {
    let poll = Duration::from_secs(env_secs("PLO_WRITE_WAIT_POLL_SECS", DEFAULT_POLL_SECS).max(1));
    let max_wait = Duration::from_secs(env_secs("PLO_WRITE_WAIT_MAX_SECS", DEFAULT_MAX_WAIT_SECS));
    let start = Instant::now();
    loop {
        let free = match free_space_bytes(dir) {
            Some(free) => free,
            None => return,
        };
        if free >= required_bytes {
            return;
        }
        if start.elapsed() >= max_wait {
            eprintln!(
                "WAITING_FOR_SPACE gave up after {}s (free_gb={} need_gb={}); attempting write anyway",
                max_wait.as_secs(),
                free / GIB,
                required_bytes / GIB,
            );
            return;
        }
        eprintln!(
            "WAITING_FOR_SPACE free_gb={} need_gb={}",
            free / GIB,
            required_bytes / GIB,
        );
        thread::sleep(poll);
    }
}

/// The temp path a payload is staged at before its atomic rename:
/// `<path>.tmp-<pid>` beside the final file.
fn tmp_path_for(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp-{}", process::id()));
    PathBuf::from(name)
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Write `payload` to `path` so the file appears atomically: staged at
/// `<path>.tmp-<pid>`, fsync'd, renamed over `path`. On error the temp
/// file is removed and the error returned unchanged. (Identical to
/// plo-solve's `write_file_atomic`; used here for meta sidecars.)
pub fn write_file_atomic(path: &Path, payload: &[u8]) -> io::Result<()> {
    let tmp = tmp_path_for(path);
    let outcome = (|| -> io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    outcome
}

/// The streaming assembler: writes `header`, then the full contents of
/// the scratch file at `body_path`, then `footer` to `path`, with the
/// same space wait (sized on the exact total) and atomic landing as
/// [`write_file_atomic`]. The scratch file is NOT consumed or removed —
/// the caller owns its lifecycle. Returns the total bytes written.
pub fn write_streamed_file(
    path: &Path,
    header: &[u8],
    body_path: &Path,
    footer: &[u8],
) -> io::Result<u64> {
    let body_len = fs::metadata(body_path)?.len();
    let total = (header.len() as u64)
        .saturating_add(body_len)
        .saturating_add(footer.len() as u64);
    wait_for_space(parent_dir(path), total.saturating_add(RESERVE_BYTES));

    let tmp = tmp_path_for(path);
    let outcome = (|| -> io::Result<()> {
        let mut out = fs::File::create(&tmp)?;
        out.write_all(header)?;
        let mut body = fs::File::open(body_path)?;
        io::copy(&mut body, &mut out)?;
        out.write_all(footer)?;
        out.sync_all()?;
        drop(out);
        fs::rename(&tmp, path)
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    outcome.map(|_| total)
}

/// Reads a whole (small) file to bytes; used by the stdout output mode to
/// replay an assembled document body. Kept here so all file plumbing for
/// outputs lives in one module.
pub fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "nlhe-gen-writeguard-test-{}-{tag}-{n}",
            process::id()
        ));
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn atomic_write_round_trips_and_leaves_no_temp() {
        let dir = scratch_dir("roundtrip");
        let target = dir.join("result.json");
        let payload = br#"{"board":"As Kd 7c","nodes":[]}"#;
        write_file_atomic(&target, payload).expect("atomic write");
        assert_eq!(fs::read(&target).expect("read back"), payload);
        assert!(!tmp_path_for(&target).exists(), "temp must be renamed away");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn streamed_write_concatenates_header_body_footer() {
        let dir = scratch_dir("streamed");
        // Skip the space wait if this host is nearly full (the wait would
        // correctly engage for payload + 2 GiB reserve; the test payload
        // is tiny but the reserve is not).
        if let Some(free) = free_space_bytes(&dir) {
            if free < RESERVE_BYTES + 4096 {
                fs::remove_dir_all(&dir).ok();
                return;
            }
        }
        let body_path = dir.join("body.scratch");
        fs::write(&body_path, b"NODE1,\nNODE2").expect("seed body");
        let target = dir.join("doc.json");
        let total = write_streamed_file(&target, b"{\"nodes\":[\n", &body_path, b"\n]}\n")
            .expect("streamed write");
        let expected = b"{\"nodes\":[\nNODE1,\nNODE2\n]}\n";
        assert_eq!(total, expected.len() as u64);
        assert_eq!(fs::read(&target).expect("read back"), expected);
        assert!(body_path.exists(), "scratch file is caller-owned");
        assert!(!tmp_path_for(&target).exists(), "temp must be renamed away");
        fs::remove_dir_all(&dir).ok();
    }
}
