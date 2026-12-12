//! Phase-boundary RSS logging (finalization-memory fix).
//!
//! A catalog flop solve holds ~15 GB of solver tables and produces a
//! 9–27 GB result JSON; in 2026-12 the post-iteration finalization of
//! `solve-flop` OOM-killed three consecutive runs in a 51 GB VM
//! because the whole output was built as one in-memory `String` while
//! the solver state and the full result were still resident (see
//! FINALIZATION-NOTES.md). These one-line stderr markers —
//!
//! ```text
//! PHASE_RSS phase=<name> rss_mb=<n>
//! ```
//!
//! are emitted at the phase boundaries of a flop solve and its result
//! write so a run's memory timeline is readable from the logs the
//! runner already captures. On Linux the value is the process VmRSS
//! from `/proc/self/status`; elsewhere it reports 0 (the markers still
//! delimit the phases). Logging never fails the solve.

/// Current resident set size of this process in MiB (0 when unknown).
pub fn current_rss_mb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                    {
                        return kb / 1024;
                    }
                }
            }
        }
        0
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// Emits one `PHASE_RSS` marker line to stderr.
pub fn phase_rss(phase: &str) {
    eprintln!("PHASE_RSS phase={phase} rss_mb={}", current_rss_mb());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_is_reported_on_linux_and_never_panics() {
        let mb = current_rss_mb();
        #[cfg(target_os = "linux")]
        assert!(mb > 0, "VmRSS must parse on Linux");
        #[cfg(not(target_os = "linux"))]
        assert_eq!(mb, 0);
        phase_rss("test");
    }
}
