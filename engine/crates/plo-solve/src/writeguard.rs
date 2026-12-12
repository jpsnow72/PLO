//! Guarded result-file writes for the solve binaries (issue #59).
//!
//! A flop solve runs for hours to days and only at the very end serializes
//! its result (9–27 GB for a flop) and writes it in one shot. When the
//! target disk was already full — or a second engine finishing in the same
//! minutes filled it — the write died mid-file (ENOSPC) and the whole solve
//! was lost: no checkpointing exists, so nothing could be salvaged. Seven
//! finished solves were lost this way on 2026-11-27/28.
//!
//! [`write_result_file`] is the single write path used by `solve-flop`,
//! `solve-turn`, and `solve-river` when they write to a file (the stdout
//! path is untouched). It changes only WHEN and HOW the bytes land, never
//! their content:
//!
//! 1. **Pre-write space wait.** The required space is the exact payload
//!    length (every caller serializes the full JSON in memory first, so
//!    the length is always known) plus a 2 GiB reserve. If the target
//!    filesystem has less free, the process prints
//!    `WAITING_FOR_SPACE free_gb=<n> need_gb=<n>` to stderr (GB = GiB,
//!    integer floor) and re-checks every 60 s. The flop-rescue daemon and
//!    the runner's own split-and-delete settle path free space in exactly
//!    this window, so a finish that would have died now lands minutes
//!    later. After 6 hours of waiting it gives up and attempts the write
//!    anyway (the pre-#59 behaviour).
//! 2. **Atomic appearance.** The payload is written to
//!    `<result_path>.tmp-<pid>` in the same directory, fsync'd, then
//!    renamed onto the final path. A reader (runner settle check, rescue
//!    daemon) therefore only ever sees a complete result file or no file
//!    at all — never a torn prefix. On any write error the temp file is
//!    removed before the error propagates.
//!
//! Free space comes from `statvfs(2)`, declared directly as an FFI binding
//! below: the workspace carries zero external crates (no `libc` crate), and
//! pulling in a crates.io dependency for one syscall was judged worse than
//! a small cfg-gated binding. The binding is active on 64-bit Unix (every
//! host the engine ships to: the Linux burn boxes and gate hosts). On any
//! other target (including the Windows runner package) free space reports
//! as unknown and the wait is skipped — the atomic write still applies, so
//! behaviour there is strictly today's plus atomicity.
//!
//! Test hooks (production defaults in parentheses): the gate simulates a
//! full disk on a small tmpfs, so two env knobs keep that test fast —
//! `PLO_WRITE_WAIT_POLL_SECS` (60) and `PLO_WRITE_WAIT_MAX_SECS` (21600).
//! Unparseable values fall back to the defaults.

use std::env;
use std::fs;
use std::io::{self, Write};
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
/// gives up after the configured maximum wait (the write is then attempted
/// anyway, exactly as before this guard existed).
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

/// Write `payload` to `path` so the file appears atomically: staged at
/// `<path>.tmp-<pid>`, fsync'd, renamed over `path`. On error the temp
/// file is removed and the error returned unchanged.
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

/// The solve binaries' result write (issue #59): wait until the target
/// filesystem can hold `payload` plus [`RESERVE_BYTES`], then land it
/// atomically. Byte-identical to the payload passed in, always.
pub fn write_result_file(path: &Path, payload: &[u8]) -> io::Result<()> {
    let required = (payload.len() as u64).saturating_add(RESERVE_BYTES);
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    wait_for_space(dir, required);
    write_file_atomic(path, payload)
}

/// Writer used by [`write_result_file_streaming`]: counts bytes and,
/// every [`STREAM_CHECK_EVERY`] bytes written, re-checks the target
/// filesystem's free space, pausing via the same wait as the pre-write
/// check whenever the reserve would be breached — so a disk that fills
/// DURING a multi-GB stream pauses the write instead of killing the
/// finished solve with ENOSPC, exactly the protection issue #59 added
/// for the in-memory path.
struct SpaceGuardWriter {
    inner: io::BufWriter<fs::File>,
    dir: PathBuf,
    written: u64,
    since_check: u64,
}

const STREAM_CHECK_EVERY: u64 = 32 * 1024 * 1024;

impl Write for SpaceGuardWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        self.since_check += n as u64;
        if self.since_check >= STREAM_CHECK_EVERY {
            self.since_check = 0;
            if let Some(free) = free_space_bytes(&self.dir) {
                if free < RESERVE_BYTES {
                    // Flush first so the wait is not holding buffered
                    // bytes hostage, then block until the reserve is
                    // available again (same give-up semantics as
                    // wait_for_space: after the max wait the write
                    // proceeds and surfaces any real error itself).
                    self.inner.flush()?;
                    wait_for_space(&self.dir, RESERVE_BYTES + STREAM_CHECK_EVERY);
                }
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Streaming variant of [`write_result_file`] for payloads too large
/// to hold in memory (a catalog flop result is 9–27 GB; building it as
/// one buffer is what OOM-killed the 2026-12 Colab finalizations).
///
/// Same contract as the in-memory path, adapted to a stream whose
/// exact length is unknown until it finishes:
/// 1. Pre-write wait until free space covers `min_expected_bytes`
///    (a caller-supplied lower bound on the payload) plus
///    [`RESERVE_BYTES`].
/// 2. The payload is produced by `produce` into a guarded writer over
///    `<path>.tmp-<pid>`; free space is re-checked as the file grows
///    (see [`SpaceGuardWriter`]).
/// 3. fsync, then atomic rename onto `path`. On any error the temp
///    file is removed before the error propagates.
///
/// Returns the number of bytes written.
pub fn write_result_file_streaming(
    path: &Path,
    min_expected_bytes: u64,
    produce: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<u64> {
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    wait_for_space(&dir, min_expected_bytes.saturating_add(RESERVE_BYTES));
    let tmp = tmp_path_for(path);
    let outcome = (|| -> io::Result<u64> {
        let file = fs::File::create(&tmp)?;
        let mut writer = SpaceGuardWriter {
            inner: io::BufWriter::with_capacity(8 * 1024 * 1024, file),
            dir: dir.clone(),
            written: 0,
            since_check: 0,
        };
        produce(&mut writer)?;
        writer.flush()?;
        let written = writer.written;
        writer.inner.get_ref().sync_all()?;
        drop(writer);
        fs::rename(&tmp, path)?;
        Ok(written)
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "plo-writeguard-test-{}-{tag}-{n}",
            process::id()
        ));
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn atomic_write_round_trips_and_leaves_no_temp() {
        let dir = scratch_dir("roundtrip");
        let target = dir.join("result.json");
        let payload = br#"{"board":"Qs Jd Tc","nodes":[]}"#;
        write_file_atomic(&target, payload).expect("atomic write");
        assert_eq!(fs::read(&target).expect("read back"), payload);
        assert!(!tmp_path_for(&target).exists(), "temp must be renamed away");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn atomic_write_replaces_an_existing_file() {
        let dir = scratch_dir("replace");
        let target = dir.join("result.json");
        fs::write(&target, b"stale").expect("seed stale file");
        write_file_atomic(&target, b"fresh").expect("atomic replace");
        assert_eq!(fs::read(&target).expect("read back"), b"fresh");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn result_write_with_space_available_is_byte_identical() {
        // On hosts where free space is reportable, temp_dir has far more
        // than a tiny payload + reserve... unless the host disk is nearly
        // full, in which case the wait would (correctly) engage; keep the
        // payload tiny and skip rather than hang when free space is known
        // to be under the requirement.
        let dir = scratch_dir("result");
        if let Some(free) = free_space_bytes(&dir) {
            if free < RESERVE_BYTES + 1024 {
                fs::remove_dir_all(&dir).ok();
                return;
            }
        }
        let target = dir.join("result.json");
        let payload = b"{}".repeat(1024);
        write_result_file(&target, &payload).expect("guarded write");
        assert_eq!(fs::read(&target).expect("read back"), payload);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn streaming_write_round_trips_and_leaves_no_temp() {
        let dir = scratch_dir("streaming");
        if let Some(free) = free_space_bytes(&dir) {
            if free < RESERVE_BYTES + 1024 {
                fs::remove_dir_all(&dir).ok();
                return;
            }
        }
        let target = dir.join("result.json");
        let chunk = b"{\"nodes\":[".to_vec();
        let tail = b"]}".to_vec();
        let written = write_result_file_streaming(&target, 15, |w| {
            w.write_all(&chunk)?;
            w.write_all(&tail)
        })
        .expect("streaming write");
        assert_eq!(written, (chunk.len() + tail.len()) as u64);
        let mut expected = chunk.clone();
        expected.extend_from_slice(&tail);
        assert_eq!(fs::read(&target).expect("read back"), expected);
        assert!(!tmp_path_for(&target).exists(), "temp must be renamed away");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn streaming_write_removes_temp_on_producer_error() {
        let dir = scratch_dir("streaming-err");
        // Same guard as the other result-write tests: on a host whose
        // temp filesystem cannot hold the reserve (this VM's 512 MiB
        // tmpfs), the pre-write wait would correctly engage for hours;
        // skip rather than hang.
        if let Some(free) = free_space_bytes(&dir) {
            if free < RESERVE_BYTES + 1024 {
                fs::remove_dir_all(&dir).ok();
                return;
            }
        }
        let target = dir.join("result.json");
        let result = write_result_file_streaming(&target, 0, |w| {
            w.write_all(b"partial")?;
            Err(io::Error::new(io::ErrorKind::Other, "boom"))
        });
        assert!(result.is_err());
        assert!(!target.exists(), "no result may appear on error");
        assert!(!tmp_path_for(&target).exists(), "temp must be removed");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn free_space_is_reported_on_unix_and_never_panics() {
        let dir = scratch_dir("freespace");
        let free = free_space_bytes(&dir);
        #[cfg(all(unix, target_pointer_width = "64"))]
        assert!(free.is_some(), "statvfs must succeed on a real directory");
        #[cfg(not(all(unix, target_pointer_width = "64")))]
        assert!(free.is_none(), "unknown platforms report None");
        // A path that does not exist: statvfs fails -> None -> callers
        // proceed and surface the real write error, as before the guard.
        assert!(free_space_bytes(&dir.join("no-such-subdir")).is_none());
        fs::remove_dir_all(&dir).ok();
    }
}
