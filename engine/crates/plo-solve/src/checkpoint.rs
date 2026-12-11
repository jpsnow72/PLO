//! Resumable-solve checkpointing (issue #61).
//!
//! The engine had no checkpointing: a killed solve lost everything. That
//! cost ~380 CPU-hours in the Nov 22 timeout cliff alone, and it is the
//! blocker for running long flop solves on reclaimable capacity (EC2
//! Spot, Colab background runtimes, any host with a session cap): those
//! hosts guarantee the process WILL be killed, so a solve that cannot
//! resume cannot run there at all.
//!
//! ## What is stored
//!
//! One checkpoint file per solve, written at a cadence (default hourly)
//! and flushed on SIGTERM:
//!
//! - format version (this module writes [`CHECKPOINT_FORMAT_VERSION`]),
//! - street tag (river / turn / flop),
//! - iterations completed,
//! - the DCFR parameters ($\alpha$, $\beta$, $\gamma$) the state was
//!   produced under,
//! - a caller-supplied spot/config hash ([`spot_config_hash`]) binding
//!   the checkpoint to one exact spot + parameter set — a checkpoint
//!   whose hash or parameters do not match the requesting solve is
//!   refused, never silently applied,
//! - per decision node, in deterministic order: cumulative regrets,
//!   cumulative strategy, and current strategy, as lossless `f64`.
//!
//! `current_strategy` is stored even though it is nominally "derived":
//! with alternating updates, a node's current strategy at a checkpoint
//! boundary is regret-matching applied to the regret snapshot from
//! *that player's last half-iteration*, not to the regrets as they
//! stand at the boundary — so it is NOT recoverable from regrets +
//! cumulative strategy alone, and omitting it makes a resumed run
//! diverge from the uninterrupted one. Storing it is what makes the
//! acceptance property — bit-identical strategies/EVs for
//! N iterations straight vs checkpoint at N/2 + resume + N/2 — actually
//! hold. The format is versioned precisely so a future revision can
//! revisit this if the loop structure changes.
//!
//! For a flop solve the sections are grouped: group 0 is the flop
//! street's own buffers, groups 1.. are the turn subtrees' solver
//! states in subtree order (an empty group for a dead subtree).
//!
//! ## Writes
//!
//! Writes go through the #59 writeguard atomic path
//! ([`crate::writeguard::write_file_atomic`]: temp file in the same
//! directory, fsync, rename over the previous checkpoint). The
//! writeguard *space wait* is deliberately NOT applied: a checkpoint
//! is the salvage path under exactly the conditions (disk pressure, a
//! kill already in flight) where waiting up to 6 hours for space would
//! lose the state it exists to save, and each write replaces the
//! previous checkpoint of the same solve rather than accumulating.
//!
//! ## Cadence and signals
//!
//! [`CheckpointSettings::from_env`] is the bins' configuration path:
//!
//! - `PLO_CHECKPOINT_DIR` — directory holding `checkpoint.bin`
//!   (or `PLO_CHECKPOINT_FILE` for an explicit file path). Unset =
//!   checkpointing disabled, and the solve is byte-for-byte the
//!   historical one.
//! - `PLO_CHECKPOINT_EVERY_SECS` — wall-clock cadence, default 3600.
//! - `PLO_CHECKPOINT_EVERY_ITERS` — iteration cadence (0 = off). A
//!   test/operator hook: when set, a checkpoint lands every N
//!   iterations regardless of the wall clock.
//!
//! When checkpointing is enabled, a SIGTERM handler (Unix, installed
//! once per process via a direct `signal(2)` FFI declaration — the
//! workspace carries zero external crates, same pattern as
//! writeguard's `statvfs`) sets a flag the solve loops poll once per
//! iteration. On seeing it, the loop writes a final checkpoint and
//! exits the process with code 143 (128 + SIGTERM): from the
//! supervisor's side that is indistinguishable from the kill it sent,
//! except the state is on disk. SIGKILL cannot be caught — that case
//! loses at most one cadence interval, which is what the cadence is
//! for. EC2 interruption-notice polling is a supervisor concern (see
//! the issue); the engine only guarantees this flush contract.
//!
//! ## Cost
//!
//! The per-iteration hook is one atomic load plus, on time-based
//! cadence, one `Instant` read. The capture itself (cloning the buffer
//! arrays and serializing them) runs only when a checkpoint is due;
//! the gate measures its throughput overhead against the ~2% target
//! (see CHECKPOINT-NOTES.md).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::cfr::DcfrConfig;
use crate::game::SolveError;
use crate::json::JsonValue;
use crate::writeguard::write_file_atomic;

/// Checkpoint format version written by this module.
pub const CHECKPOINT_FORMAT_VERSION: u32 = 1;

const MAGIC: &[u8; 8] = b"PLOCHK61";

/// Default wall-clock cadence in seconds (issue #61: default 3600s).
pub const DEFAULT_CHECKPOINT_EVERY_SECS: u64 = 3600;

/// Env var naming the checkpoint directory (file `checkpoint.bin` inside).
pub const CHECKPOINT_DIR_ENV_VAR: &str = "PLO_CHECKPOINT_DIR";
/// Env var naming an explicit checkpoint file path (wins over the dir).
pub const CHECKPOINT_FILE_ENV_VAR: &str = "PLO_CHECKPOINT_FILE";
/// Env var naming the wall-clock cadence in seconds.
pub const CHECKPOINT_EVERY_SECS_ENV_VAR: &str = "PLO_CHECKPOINT_EVERY_SECS";
/// Env var naming the iteration cadence (0/unset = off).
pub const CHECKPOINT_EVERY_ITERS_ENV_VAR: &str = "PLO_CHECKPOINT_EVERY_ITERS";

/// Which solver a checkpoint belongs to. A checkpoint is only ever
/// resumed by the same street's solver.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CheckpointStreet {
    River,
    Turn,
    Flop,
}

impl CheckpointStreet {
    fn tag(self) -> u8 {
        match self {
            CheckpointStreet::River => 0,
            CheckpointStreet::Turn => 1,
            CheckpointStreet::Flop => 2,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(CheckpointStreet::River),
            1 => Some(CheckpointStreet::Turn),
            2 => Some(CheckpointStreet::Flop),
            _ => None,
        }
    }
}

/// One decision node's resumable state: the three `f64` buffer arrays,
/// in the solver's combo-major layout. Lengths must match the node's
/// buffer lengths exactly on restore.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointSection {
    pub regrets: Vec<f64>,
    pub cum_strategy: Vec<f64>,
    pub current_strategy: Vec<f64>,
}

/// A full checkpoint payload: iterations completed plus the buffer
/// sections, grouped (group 0 = the street's own buffers; flop
/// subtree groups follow in subtree order).
#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointData {
    pub iterations: usize,
    pub groups: Vec<Vec<CheckpointSection>>,
}

/// Where and how often one solve checkpoints.
#[derive(Clone, Debug)]
pub struct CheckpointSettings {
    /// The checkpoint file path.
    pub file: PathBuf,
    /// Hash binding the checkpoint to one spot + parameter set
    /// (see [`spot_config_hash`]).
    pub spot_hash: u64,
    /// Wall-clock cadence in seconds (0 = no time-based checkpoints).
    pub every_secs: u64,
    /// Iteration cadence (0 = no iteration-based checkpoints).
    pub every_iters: usize,
}

impl CheckpointSettings {
    /// Settings for an explicit file with the default cadence.
    pub fn new(file: PathBuf, spot_hash: u64) -> Self {
        Self {
            file,
            spot_hash,
            every_secs: DEFAULT_CHECKPOINT_EVERY_SECS,
            every_iters: 0,
        }
    }

    /// The bins' configuration path: reads the checkpoint env vars.
    /// Returns `None` when neither `PLO_CHECKPOINT_DIR` nor
    /// `PLO_CHECKPOINT_FILE` is set (checkpointing disabled — the
    /// historical behaviour). Unparseable cadence values fall back to
    /// the defaults (a typo must never crash a long solve).
    pub fn from_env(spot_hash: u64) -> Option<Self> {
        let file = match std::env::var(CHECKPOINT_FILE_ENV_VAR) {
            Ok(raw) if !raw.trim().is_empty() => PathBuf::from(raw.trim()),
            _ => match std::env::var(CHECKPOINT_DIR_ENV_VAR) {
                Ok(raw) if !raw.trim().is_empty() => {
                    PathBuf::from(raw.trim()).join("checkpoint.bin")
                }
                _ => return None,
            },
        };
        let every_secs = std::env::var(CHECKPOINT_EVERY_SECS_ENV_VAR)
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_CHECKPOINT_EVERY_SECS);
        let every_iters = std::env::var(CHECKPOINT_EVERY_ITERS_ENV_VAR)
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(0);
        Some(Self {
            file,
            spot_hash,
            every_secs,
            every_iters,
        })
    }
}

/// Deterministic hash binding a checkpoint to one exact solve: the
/// raw spot JSON bytes plus the DCFR parameters and nodelocks that
/// shape the iteration math. The iteration *budget*
/// (`max_iterations`, target, check interval) is deliberately NOT
/// hashed — resuming the same spot under a larger budget is the
/// primary use case. FNV-1a 64: deterministic across runs and
/// platforms, no external crates.
pub fn spot_config_hash(spot_json: &[u8], config: &DcfrConfig) -> u64 {
    fn mix(hash: u64, bytes: &[u8]) -> u64 {
        let mut h = hash;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    hash = mix(hash, spot_json);
    for value in [config.alpha, config.beta, config.gamma] {
        hash = mix(hash, &value.to_bits().to_le_bytes());
    }
    // Locks shape the math (pinned strategies); a checkpoint taken
    // under one lock set must never resume under another.
    hash = mix(hash, &(config.locks.len() as u64).to_le_bytes());
    for lock in &config.locks {
        hash = mix(hash, lock.history.as_bytes());
        hash = mix(hash, &(lock.player.index() as u64).to_le_bytes());
        for &f in &lock.frequencies {
            hash = mix(hash, &f.to_bits().to_le_bytes());
        }
    }
    hash
}

/// Top-level spot-JSON keys that describe the iteration *budget*,
/// not the spot: excluded from [`canonical_spot_hash`] so a resumed
/// run may raise the budget (the primary resume use case) without
/// invalidating its checkpoint.
const BUDGET_KEYS: &[&str] = &[
    "max_iterations",
    "iterations",
    "target_exploitability_pct",
    "target_exploitability",
    "check_interval",
];

/// The hash the bins bind checkpoints to: a canonical form of the
/// spot JSON (object keys sorted recursively, numbers hashed by
/// their `f64` bits, budget keys removed — see [`BUDGET_KEYS`])
/// folded into [`spot_config_hash`] with the DCFR parameters and
/// locks. Two spot files that describe the same solve with
/// different budgets or key order hash identically; any difference
/// in board, ranges, pot, stacks, or menus changes the hash.
pub fn canonical_spot_hash(spot_json: &str, config: &DcfrConfig) -> Result<u64, SolveError> {
    let value = JsonValue::parse(spot_json)?;
    let mut canonical: Vec<u8> = Vec::new();
    write_canonical(&value, true, &mut canonical);
    Ok(spot_config_hash(&canonical, config))
}

fn write_canonical(value: &JsonValue, top_level: bool, out: &mut Vec<u8>) {
    match value {
        JsonValue::Null => out.extend_from_slice(b"null"),
        JsonValue::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        JsonValue::Number(n) => {
            out.push(b'n');
            out.extend_from_slice(&n.to_bits().to_le_bytes());
        }
        JsonValue::String(s) => {
            out.push(b's');
            out.extend_from_slice(&(s.len() as u64).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        JsonValue::Array(items) => {
            out.push(b'[');
            out.extend_from_slice(&(items.len() as u64).to_le_bytes());
            for item in items {
                write_canonical(item, false, out);
            }
            out.push(b']');
        }
        JsonValue::Object(entries) => {
            let mut kept: Vec<&(String, JsonValue)> = entries
                .iter()
                .filter(|(key, _)| !(top_level && BUDGET_KEYS.contains(&key.as_str())))
                .collect();
            kept.sort_by(|a, b| a.0.cmp(&b.0));
            out.push(b'{');
            out.extend_from_slice(&(kept.len() as u64).to_le_bytes());
            for (key, val) in kept {
                out.extend_from_slice(&(key.len() as u64).to_le_bytes());
                out.extend_from_slice(key.as_bytes());
                write_canonical(val, false, out);
            }
            out.push(b'}');
        }
    }
}

/// Why a checkpoint could not be written, read, or applied.
#[derive(Debug)]
pub enum CheckpointError {
    /// Filesystem failure while reading or writing the checkpoint.
    Io(io::Error),
    /// The file is not a well-formed checkpoint (truncated, bad
    /// magic, unsupported version, trailing bytes).
    Corrupt(String),
    /// The checkpoint is well-formed but belongs to a different
    /// solve (street, spot hash, or DCFR parameters differ), or its
    /// section shapes do not match the rebuilt game tree.
    Mismatch(String),
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckpointError::Io(err) => write!(f, "checkpoint I/O error: {err}"),
            CheckpointError::Corrupt(msg) => write!(f, "checkpoint file is corrupt: {msg}"),
            CheckpointError::Mismatch(msg) => {
                write!(f, "checkpoint does not match this solve: {msg}")
            }
        }
    }
}

impl std::error::Error for CheckpointError {}

impl From<io::Error> for CheckpointError {
    fn from(err: io::Error) -> Self {
        CheckpointError::Io(err)
    }
}

fn params_of(config: &DcfrConfig) -> (u64, u64, u64) {
    (
        config.alpha.to_bits(),
        config.beta.to_bits(),
        config.gamma.to_bits(),
    )
}

/// Serializes and atomically writes one checkpoint (see module docs
/// for the write path). Creates the parent directory if needed.
pub fn save_checkpoint(
    file: &Path,
    street: CheckpointStreet,
    config: &DcfrConfig,
    spot_hash: u64,
    data: &CheckpointData,
) -> Result<(), CheckpointError> {
    let (alpha, beta, gamma) = params_of(config);
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&CHECKPOINT_FORMAT_VERSION.to_le_bytes());
    out.push(street.tag());
    out.extend_from_slice(&(data.iterations as u64).to_le_bytes());
    out.extend_from_slice(&alpha.to_le_bytes());
    out.extend_from_slice(&beta.to_le_bytes());
    out.extend_from_slice(&gamma.to_le_bytes());
    out.extend_from_slice(&spot_hash.to_le_bytes());
    out.extend_from_slice(&(data.groups.len() as u64).to_le_bytes());
    for group in &data.groups {
        out.extend_from_slice(&(group.len() as u64).to_le_bytes());
        for section in group {
            for array in [
                &section.regrets,
                &section.cum_strategy,
                &section.current_strategy,
            ] {
                out.extend_from_slice(&(array.len() as u64).to_le_bytes());
                for &value in array.iter() {
                    out.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
    }
    if let Some(parent) = file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    write_file_atomic(file, &out)?;
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CheckpointError> {
        if self.pos + n > self.bytes.len() {
            return Err(CheckpointError::Corrupt(format!(
                "truncated at byte {} (need {n}, have {})",
                self.pos,
                self.bytes.len() - self.pos
            )));
        }
        let slice = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, CheckpointError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, CheckpointError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn f64_array(&mut self) -> Result<Vec<f64>, CheckpointError> {
        let len = self.u64()? as usize;
        // Guard the allocation: a corrupt length must not ask for
        // exabytes before the truncation check gets its say.
        if len > (self.bytes.len() - self.pos) / 8 {
            return Err(CheckpointError::Corrupt(format!(
                "array length {len} exceeds remaining checkpoint bytes"
            )));
        }
        let raw = self.take(len * 8)?;
        let mut values = Vec::with_capacity(len);
        for chunk in raw.chunks_exact(8) {
            values.push(f64::from_le_bytes(chunk.try_into().unwrap()));
        }
        Ok(values)
    }
}

/// Loads a checkpoint for `street` + `config` + `spot_hash`.
/// `Ok(None)` when no checkpoint file exists (a fresh solve).
/// A file that exists but does not match is an error, never a
/// silent fresh start: resuming the wrong state would produce a
/// wrong solve that looks finished.
pub fn load_checkpoint(
    file: &Path,
    street: CheckpointStreet,
    config: &DcfrConfig,
    spot_hash: u64,
) -> Result<Option<CheckpointData>, CheckpointError> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CheckpointError::Io(err)),
    };
    let mut reader = Reader {
        bytes: &bytes,
        pos: 0,
    };
    if reader.take(8)? != MAGIC {
        return Err(CheckpointError::Corrupt("bad magic".to_string()));
    }
    let version = reader.u32()?;
    if version != CHECKPOINT_FORMAT_VERSION {
        return Err(CheckpointError::Corrupt(format!(
            "unsupported format version {version} (this build writes {CHECKPOINT_FORMAT_VERSION})"
        )));
    }
    let tag = reader.take(1)?[0];
    let found_street = CheckpointStreet::from_tag(tag)
        .ok_or_else(|| CheckpointError::Corrupt(format!("unknown street tag {tag}")))?;
    if found_street != street {
        return Err(CheckpointError::Mismatch(format!(
            "checkpoint is for {found_street:?}, this solve is {street:?}"
        )));
    }
    let iterations = reader.u64()? as usize;
    let (alpha, beta, gamma) = (reader.u64()?, reader.u64()?, reader.u64()?);
    if (alpha, beta, gamma) != params_of(config) {
        return Err(CheckpointError::Mismatch(
            "DCFR parameters (alpha, beta, gamma) differ from the checkpoint".to_string(),
        ));
    }
    let found_hash = reader.u64()?;
    if found_hash != spot_hash {
        return Err(CheckpointError::Mismatch(format!(
            "spot/config hash differs (checkpoint {found_hash:#x}, this solve {spot_hash:#x})"
        )));
    }
    let group_count = reader.u64()? as usize;
    let mut groups = Vec::with_capacity(group_count);
    for _ in 0..group_count {
        let section_count = reader.u64()? as usize;
        let mut group = Vec::with_capacity(section_count);
        for _ in 0..section_count {
            group.push(CheckpointSection {
                regrets: reader.f64_array()?,
                cum_strategy: reader.f64_array()?,
                current_strategy: reader.f64_array()?,
            });
        }
        groups.push(group);
    }
    if reader.pos != bytes.len() {
        return Err(CheckpointError::Corrupt(format!(
            "{} trailing bytes after checkpoint payload",
            bytes.len() - reader.pos
        )));
    }
    Ok(Some(CheckpointData { iterations, groups }))
}

/// Validates restored sections against the live buffers' shapes:
/// group count, section count, and every array length must match
/// exactly, or the checkpoint belongs to a different tree.
pub fn validate_sections(
    data: &CheckpointData,
    expected: &[Vec<(usize, usize, usize)>],
) -> Result<(), CheckpointError> {
    // expected: per group, per section, (regrets len, cum len, current len)
    if data.groups.len() != expected.len() {
        return Err(CheckpointError::Mismatch(format!(
            "checkpoint has {} section groups, this solve has {}",
            data.groups.len(),
            expected.len()
        )));
    }
    for (g, (group, want_group)) in data.groups.iter().zip(expected.iter()).enumerate() {
        if group.len() != want_group.len() {
            return Err(CheckpointError::Mismatch(format!(
                "group {g}: checkpoint has {} sections, this solve has {}",
                group.len(),
                want_group.len()
            )));
        }
        for (s, (section, want)) in group.iter().zip(want_group.iter()).enumerate() {
            let got = (
                section.regrets.len(),
                section.cum_strategy.len(),
                section.current_strategy.len(),
            );
            if got != *want {
                return Err(CheckpointError::Mismatch(format!(
                    "group {g} section {s}: checkpoint array lengths {got:?}, this solve {want:?}"
                )));
            }
        }
    }
    Ok(())
}

// --- SIGTERM flush ----------------------------------------------------------

static SIGTERM_RECEIVED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_sigterm(_signum: i32) {
    SIGTERM_RECEIVED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_sigterm_handler() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        extern "C" {
            fn signal(signum: i32, handler: usize) -> usize;
        }
        const SIGTERM: i32 = 15;
        unsafe {
            signal(SIGTERM, on_sigterm as *const () as usize);
        }
    });
}

#[cfg(not(unix))]
fn install_sigterm_handler() {}

/// Whether SIGTERM has been received since process start.
pub fn sigterm_received() -> bool {
    SIGTERM_RECEIVED.load(Ordering::SeqCst)
}

/// Per-solve checkpoint driver: owns the cadence state and the
/// SIGTERM contract. The solve loops call [`hook`](Self::hook) once
/// per completed iteration with a capture closure that snapshots
/// the live buffers; the closure runs only when a write is due.
pub struct CheckpointDriver {
    settings: CheckpointSettings,
    street: CheckpointStreet,
    config: DcfrConfig,
    last_write: Instant,
}

impl CheckpointDriver {
    /// Creates a driver and installs the SIGTERM handler.
    pub fn new(
        settings: CheckpointSettings,
        street: CheckpointStreet,
        config: &DcfrConfig,
    ) -> Self {
        install_sigterm_handler();
        Self {
            settings,
            street,
            config: config.clone(),
            last_write: Instant::now(),
        }
    }

    /// The settings this driver writes under.
    pub fn settings(&self) -> &CheckpointSettings {
        &self.settings
    }

    /// Loads any existing checkpoint for this solve (see
    /// [`load_checkpoint`]).
    pub fn restore(&self) -> Result<Option<CheckpointData>, CheckpointError> {
        load_checkpoint(
            &self.settings.file,
            self.street,
            &self.config,
            self.settings.spot_hash,
        )
    }

    /// Per-iteration hook: writes a checkpoint when one is due
    /// (iteration cadence, wall-clock cadence, or a pending
    /// SIGTERM — in which case it flushes and exits 143 after a
    /// successful write; see module docs).
    pub fn hook(&mut self, iterations: usize, capture: impl Fn() -> CheckpointData) {
        let sigterm = sigterm_received();
        let iter_due = self.settings.every_iters > 0 && iterations % self.settings.every_iters == 0;
        let time_due = self.settings.every_secs > 0
            && self.last_write.elapsed().as_secs() >= self.settings.every_secs;
        if !sigterm && !iter_due && !time_due {
            return;
        }
        let data = capture();
        match save_checkpoint(
            &self.settings.file,
            self.street,
            &self.config,
            self.settings.spot_hash,
            &data,
        ) {
            Ok(()) => {
                eprintln!(
                    "CHECKPOINT iter={} file={}",
                    data.iterations,
                    self.settings.file.display()
                );
                self.last_write = Instant::now();
            }
            Err(err) => {
                // A failed checkpoint must not kill a healthy solve
                // (the next cadence gets another chance) — except on
                // SIGTERM, where this was the last chance: report
                // loudly either way.
                eprintln!("CHECKPOINT_ERROR iter={iterations} error={err}");
            }
        }
        if sigterm {
            eprintln!("CHECKPOINT_FLUSHED_ON_SIGTERM iter={iterations}");
            std::process::exit(143);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::locks::NodeLock;

    fn sample_data() -> CheckpointData {
        CheckpointData {
            iterations: 42,
            groups: vec![
                vec![CheckpointSection {
                    regrets: vec![0.5, -1.25, 3.0],
                    cum_strategy: vec![10.0, 20.0, 30.0],
                    current_strategy: vec![0.25, 0.25, 0.5],
                }],
                vec![],
            ],
        }
    }

    fn scratch_file(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("plo-checkpoint-test-{}-{tag}", std::process::id()));
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir.join("checkpoint.bin")
    }

    #[test]
    fn round_trip_is_lossless() {
        let file = scratch_file("roundtrip");
        let config = DcfrConfig::default();
        let data = sample_data();
        save_checkpoint(&file, CheckpointStreet::Turn, &config, 0xABCD, &data)
            .expect("save checkpoint");
        let loaded = load_checkpoint(&file, CheckpointStreet::Turn, &config, 0xABCD)
            .expect("load checkpoint")
            .expect("checkpoint present");
        assert_eq!(loaded, data);
        fs::remove_file(&file).ok();
    }

    #[test]
    fn missing_file_is_a_fresh_solve() {
        let file = scratch_file("missing").with_file_name("no-such-checkpoint.bin");
        let loaded = load_checkpoint(&file, CheckpointStreet::River, &DcfrConfig::default(), 7)
            .expect("load must not error on absence");
        assert!(loaded.is_none());
    }

    #[test]
    fn wrong_spot_hash_is_refused() {
        let file = scratch_file("hash");
        let config = DcfrConfig::default();
        save_checkpoint(&file, CheckpointStreet::River, &config, 111, &sample_data())
            .expect("save checkpoint");
        let err = load_checkpoint(&file, CheckpointStreet::River, &config, 222)
            .expect_err("mismatched hash must be refused");
        assert!(matches!(err, CheckpointError::Mismatch(_)), "got {err}");
        fs::remove_file(&file).ok();
    }

    #[test]
    fn wrong_params_or_street_are_refused() {
        let file = scratch_file("params");
        let config = DcfrConfig::default();
        save_checkpoint(&file, CheckpointStreet::Flop, &config, 5, &sample_data())
            .expect("save checkpoint");
        let mut other = DcfrConfig::default();
        other.alpha = 1.25;
        let err = load_checkpoint(&file, CheckpointStreet::Flop, &other, 5)
            .expect_err("mismatched alpha must be refused");
        assert!(matches!(err, CheckpointError::Mismatch(_)), "got {err}");
        let err = load_checkpoint(&file, CheckpointStreet::Turn, &config, 5)
            .expect_err("mismatched street must be refused");
        assert!(matches!(err, CheckpointError::Mismatch(_)), "got {err}");
        fs::remove_file(&file).ok();
    }

    #[test]
    fn truncated_file_is_corrupt_not_a_fresh_solve() {
        let file = scratch_file("truncated");
        let config = DcfrConfig::default();
        save_checkpoint(&file, CheckpointStreet::River, &config, 9, &sample_data())
            .expect("save checkpoint");
        let bytes = fs::read(&file).expect("read back");
        fs::write(&file, &bytes[..bytes.len() / 2]).expect("truncate");
        let err = load_checkpoint(&file, CheckpointStreet::River, &config, 9)
            .expect_err("truncated checkpoint must error");
        assert!(matches!(err, CheckpointError::Corrupt(_)), "got {err}");
        fs::remove_file(&file).ok();
    }

    #[test]
    fn canonical_hash_ignores_budget_and_key_order_but_not_the_spot() {
        let config = DcfrConfig::default();
        let a = r#"{"board":"As Ks Qs 7d 2c","pot":100.0,"max_iterations":100}"#;
        let b = r#"{"max_iterations":2000000,"target_exploitability_pct":0.3,"pot":100.0,"board":"As Ks Qs 7d 2c"}"#;
        assert_eq!(
            canonical_spot_hash(a, &config).expect("hash a"),
            canonical_spot_hash(b, &config).expect("hash b"),
            "budget and key order must not change the hash"
        );
        let c = r#"{"board":"As Ks Qs 7d 3c","pot":100.0,"max_iterations":100}"#;
        assert_ne!(
            canonical_spot_hash(a, &config).expect("hash a"),
            canonical_spot_hash(c, &config).expect("hash c"),
            "a different board must change the hash"
        );
    }

    #[test]
    fn hash_covers_params_and_locks_but_not_budget() {
        let base = DcfrConfig::default();
        let json = b"{\"board\":\"Ks 7d 2c\"}";
        let h0 = spot_config_hash(json, &base);
        let mut bigger_budget = base.clone();
        bigger_budget.max_iterations = 999_999;
        assert_eq!(spot_config_hash(json, &bigger_budget), h0);
        let mut other_alpha = base.clone();
        other_alpha.alpha = 2.0;
        assert_ne!(spot_config_hash(json, &other_alpha), h0);
        let mut locked = base.clone();
        locked.locks = vec![NodeLock {
            history: "root".to_string(),
            player: crate::game::Player::Oop,
            frequencies: vec![0.5, 0.5],
        }];
        assert_ne!(spot_config_hash(json, &locked), h0);
        assert_ne!(spot_config_hash(b"{}", &base), h0);
    }
}
