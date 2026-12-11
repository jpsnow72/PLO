//! Issue #61: engine checkpointing — resumable solves.
//!
//! Acceptance coverage:
//! - Bit-identity, per street: N iterations uninterrupted vs a run
//!   checkpointed at N/2 (a first solve with budget N/2, checkpoints
//!   on every iteration) and resumed to N with the same checkpoint
//!   file. Final strategies and EVs must be *exactly* equal — the
//!   checkpoint captures the full DCFR state, so any divergence is a
//!   state-capture bug.
//! - A checkpoint written for one spot is refused by a different
//!   spot (hash mismatch is a hard error, never a silent restart).
//! - Kill -9: the `solve-flop` binary is killed mid-run; its last
//!   checkpoint survives, and a second invocation with a raised
//!   budget (same spot — the budget is not part of the checkpoint
//!   hash) resumes from it and finishes.

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use plo_cards::Card;
use plo_eval::PloRange;
use plo_solve::{
    load_checkpoint, solve_flop, solve_flop_with_checkpoint, solve_river,
    solve_river_with_checkpoint, solve_turn, solve_turn_with_checkpoint, BucketConfig,
    CheckpointSettings, CheckpointStreet, DcfrConfig, FlopGame, FlopSpot, NodeStrategy, RiverGame,
    RiverSpot, TreeConfig, TurnGame, TurnSpot,
};

fn scratch_dir(tag: &str) -> PathBuf {
    // NOT temp_dir(): on the gate VM /tmp is a 512 MiB tmpfs, and
    // the solve bins' #59 writeguard (correctly) waits for
    // payload + 2 GiB free before writing a result — on tmpfs that
    // wait never ends. Scratch lives under the crate's target dir
    // (real disk) instead.
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("checkpoint-test-scratch")
        .join(format!("plo-checkpoint-it-{}-{tag}", std::process::id()));
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn settings(file: PathBuf) -> CheckpointSettings {
    let mut settings = CheckpointSettings::new(file, 0x61_0001);
    settings.every_secs = 0;
    settings.every_iters = 1;
    settings
}

fn full_config(max_iterations: usize) -> DcfrConfig {
    DcfrConfig {
        max_iterations,
        target_exploitability_pct: 0.0,
        check_interval: 0,
        ..DcfrConfig::default()
    }
}

fn assert_strategies_identical(a: &[NodeStrategy], b: &[NodeStrategy], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}: strategy node count differs");
    for (x, y) in a.iter().zip(b.iter()) {
        assert_eq!(x.decision_id, y.decision_id, "{what}: decision id differs");
        assert_eq!(
            x.frequencies, y.frequencies,
            "{what}: frequencies differ at decision {}",
            x.decision_id
        );
    }
}

// --- River -----------------------------------------------------------------

fn river_game() -> RiverGame {
    let spot = RiverSpot {
        board: Card::parse_n::<5>("As Ks Qs 7d 2c").unwrap(),
        oop_range: PloRange::from_str_specs(&[
            ("Ts 9s 3c 4c", 1.0),
            ("3d 4d 5c 6c", 1.0),
            ("Ah Ad 8h 8d", 0.6),
        ])
        .unwrap(),
        ip_range: PloRange::from_str_specs(&[
            ("Jd Td 8h 9h", 1.0),
            ("8s 6s 3h 4h", 0.8),
            ("Qd Jc 9d 8c", 1.0),
        ])
        .unwrap(),
        starting_pot: 100.0,
        effective_stack: 100.0,
        tree_config: TreeConfig::default(),
    };
    RiverGame::new(spot).unwrap()
}

#[test]
fn river_checkpoint_resume_is_bit_identical() {
    let game = river_game();
    let n = 300usize;
    let uninterrupted = solve_river(&game, &full_config(n));

    let file = scratch_dir("river").join("checkpoint.bin");
    let settings = settings(file.clone());
    let first = solve_river_with_checkpoint(&game, &full_config(n / 2), &settings);
    assert_eq!(first.iterations, n / 2);
    let stored = load_checkpoint(
        &file,
        CheckpointStreet::River,
        &full_config(n),
        settings.spot_hash,
    )
    .expect("load checkpoint")
    .expect("checkpoint written by first half");
    assert_eq!(stored.iterations, n / 2);

    let resumed = solve_river_with_checkpoint(&game, &full_config(n), &settings);
    assert_eq!(resumed.iterations, n);
    assert_strategies_identical(&uninterrupted.strategies, &resumed.strategies, "river");
    assert_eq!(uninterrupted.oop_game_ev, resumed.oop_game_ev);
    assert_eq!(uninterrupted.ip_game_ev, resumed.ip_game_ev);
    assert_eq!(
        uninterrupted.exploitability.nash_distance_pct,
        resumed.exploitability.nash_distance_pct
    );
    for (x, y) in uninterrupted.oop_evs.iter().zip(resumed.oop_evs.iter()) {
        assert_eq!(x.ev, y.ev, "river OOP combo EV differs");
    }
    for (x, y) in uninterrupted.ip_evs.iter().zip(resumed.ip_evs.iter()) {
        assert_eq!(x.ev, y.ev, "river IP combo EV differs");
    }
    fs::remove_file(&file).ok();
}

#[test]
#[should_panic(expected = "checkpoint restore failed")]
fn river_checkpoint_from_another_spot_is_refused() {
    let game = river_game();
    let file = scratch_dir("river-refuse").join("checkpoint.bin");
    let settings = settings(file);
    let _ = solve_river_with_checkpoint(&game, &full_config(20), &settings);
    // Same file, different hash: the restore must hard-fail.
    let mut wrong = settings.clone();
    wrong.spot_hash = 0xDEAD;
    let _ = solve_river_with_checkpoint(&game, &full_config(40), &wrong);
}

// --- Turn ------------------------------------------------------------------

fn reduced_menu() -> TreeConfig {
    TreeConfig {
        bet_sizes: vec![1.0],
        include_all_in_bet: false,
        raise_sizes: vec![],
        include_all_in_raise: false,
        max_raises: 0,
    }
}

fn turn_game() -> TurnGame {
    let spot = TurnSpot {
        board: Card::parse_n::<4>("As Ks Qs 7d").unwrap(),
        oop_range: PloRange::from_str_specs(&[
            ("Kc 9c 3d 4d", 1.0),
            ("Ah Ad 5h 6h", 0.7),
            ("Ts 9s 8c 9d", 1.0),
        ])
        .unwrap(),
        ip_range: PloRange::from_str_specs(&[
            ("Jh Th 8h 9h", 1.0),
            ("2c 3c 4h 5d", 0.5),
            ("Qd Jc 9d 8c", 0.9),
        ])
        .unwrap(),
        starting_pot: 100.0,
        effective_stack: 100.0,
        turn_config: reduced_menu(),
        river_config: reduced_menu(),
    };
    TurnGame::new(spot).unwrap()
}

#[test]
fn turn_checkpoint_resume_is_bit_identical() {
    let game = turn_game();
    let n = 120usize;
    let uninterrupted = solve_turn(&game, &full_config(n));

    let file = scratch_dir("turn").join("checkpoint.bin");
    let settings = settings(file.clone());
    let first = solve_turn_with_checkpoint(&game, &full_config(n / 2), &settings);
    assert_eq!(first.iterations, n / 2);
    let stored = load_checkpoint(
        &file,
        CheckpointStreet::Turn,
        &full_config(n),
        settings.spot_hash,
    )
    .expect("load checkpoint")
    .expect("checkpoint written by first half");
    assert_eq!(stored.iterations, n / 2);

    let resumed = solve_turn_with_checkpoint(&game, &full_config(n), &settings);
    assert_eq!(resumed.iterations, n);
    assert_strategies_identical(&uninterrupted.strategies, &resumed.strategies, "turn");
    assert_eq!(uninterrupted.oop_game_ev, resumed.oop_game_ev);
    assert_eq!(uninterrupted.ip_game_ev, resumed.ip_game_ev);
    assert_eq!(
        uninterrupted.exploitability.nash_distance_pct,
        resumed.exploitability.nash_distance_pct
    );
    fs::remove_file(&file).ok();
}

// --- Flop ------------------------------------------------------------------

fn no_raise_menu() -> TreeConfig {
    TreeConfig {
        bet_sizes: vec![0.75],
        include_all_in_bet: false,
        raise_sizes: vec![],
        include_all_in_raise: false,
        max_raises: 0,
    }
}

fn flop_game() -> FlopGame {
    let spot = FlopSpot {
        board: Card::parse_n::<3>("9c 8d 3h").unwrap(),
        oop_range: PloRange::from_str_specs(&[
            ("As Ah Kd Qc", 1.0),
            ("Ts Js Qh Kh", 1.0),
            ("7s 6s 5d 4d", 1.0),
            ("9s 9h Ad Kd", 0.8),
        ])
        .unwrap(),
        ip_range: PloRange::from_str_specs(&[
            ("Ks Kh Qd Jc", 1.0),
            ("Th Jh Qs Ks", 1.0),
            ("7h 6h 5s 4s", 1.0),
            ("9d 9s Ac Kc", 0.8),
        ])
        .unwrap(),
        starting_pot: 100.0,
        effective_stack: 150.0,
        flop_config: no_raise_menu(),
        turn_config: no_raise_menu(),
        river_config: no_raise_menu(),
        bucket_config: BucketConfig::Exact,
    };
    FlopGame::new(spot).unwrap()
}

#[test]
fn flop_checkpoint_resume_is_bit_identical() {
    let game = flop_game();
    let n = 200usize;
    let uninterrupted = solve_flop(&game, &full_config(n));

    let file = scratch_dir("flop").join("checkpoint.bin");
    let settings = settings(file.clone());
    let first = solve_flop_with_checkpoint(&game, &full_config(n / 2), &settings);
    assert_eq!(first.iterations, n / 2);
    let stored = load_checkpoint(
        &file,
        CheckpointStreet::Flop,
        &full_config(n),
        settings.spot_hash,
    )
    .expect("load checkpoint")
    .expect("checkpoint written by first half");
    assert_eq!(stored.iterations, n / 2);

    let resumed = solve_flop_with_checkpoint(&game, &full_config(n), &settings);
    assert_eq!(resumed.iterations, n);
    assert_strategies_identical(
        &uninterrupted.flop_strategies,
        &resumed.flop_strategies,
        "flop street",
    );
    assert_eq!(
        uninterrupted.subtree_strategies.len(),
        resumed.subtree_strategies.len()
    );
    for (i, (x, y)) in uninterrupted
        .subtree_strategies
        .iter()
        .zip(resumed.subtree_strategies.iter())
        .enumerate()
    {
        assert_strategies_identical(x, y, &format!("flop subtree {i}"));
    }
    assert_eq!(uninterrupted.oop_game_ev, resumed.oop_game_ev);
    assert_eq!(uninterrupted.ip_game_ev, resumed.ip_game_ev);
    assert_eq!(
        uninterrupted.exploitability.nash_distance_pct,
        resumed.exploitability.nash_distance_pct
    );
    fs::remove_file(&file).ok();
}

// --- Kill -9 + resume through the binary ------------------------------------

const FLOP_SPOT_JSON: &str = r#"{
  "board": "9c 8d 3h",
  "oop_range": ["As Ah Kd Qc:1.0", "Ts Js Qh Kh:1.0", "7s 6s 5d 4d:1.0", "9s 9h Ad Kd:0.8"],
  "ip_range": ["Ks Kh Qd Jc:1.0", "Th Jh Qs Ks:1.0", "7h 6h 5s 4s:1.0", "9d 9s Ac Kc:0.8"],
  "pot": 100.0,
  "stacks": 150.0,
  "flop_bet_sizes": [0.75],
  "turn_bet_sizes": [0.75],
  "river_bet_sizes": [0.75],
  "max_raises": 0,
  "include_all_in": false,
  "max_iterations": MAX_ITERS,
  "target_exploitability_pct": 0.0
}"#;

fn wait_for_checkpoint(file: &PathBuf, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if file.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    file.exists()
}

fn spawn_flop_bin(spot_path: &PathBuf, out_path: &PathBuf, ckpt_dir: &PathBuf) -> Child {
    // stderr goes to a file, never a pipe: the engine prints a
    // CHECKPOINT line per checkpoint, and an undrained pipe fills
    // after ~1000 lines and blocks the engine mid-write (a real
    // deadlock this test suite caught in its first version).
    let log = fs::File::create(out_path.with_extension("stderr.log")).expect("create stderr log");
    Command::new(env!("CARGO_BIN_EXE_solve-flop"))
        .arg(spot_path)
        .arg(out_path)
        .env("PLO_CHECKPOINT_DIR", ckpt_dir)
        .env("PLO_CHECKPOINT_EVERY_ITERS", "5")
        .env("PLO_CHECKPOINT_EVERY_SECS", "0")
        .env("PLO_PROGRESS_EVERY", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn solve-flop")
}

#[test]
fn flop_binary_kill9_then_resume_finishes() {
    let dir = scratch_dir("kill9");
    let ckpt_dir = dir.join("ckpt");
    let ckpt_file = ckpt_dir.join("checkpoint.bin");

    // First run: an effectively unbounded budget — it cannot finish
    // before we kill it.
    let spot1 = dir.join("spot-long.json");
    fs::write(&spot1, FLOP_SPOT_JSON.replace("MAX_ITERS", "2000000")).expect("write spot");
    let out1 = dir.join("result-long.json");
    let mut child = spawn_flop_bin(&spot1, &out1, &ckpt_dir);
    assert!(
        wait_for_checkpoint(&ckpt_file, Duration::from_secs(120)),
        "checkpoint must appear while the long solve runs"
    );
    child.kill().expect("kill -9 the solve");
    let _ = child.wait();
    assert!(!out1.exists(), "killed solve must not produce a result");

    // The surviving checkpoint holds real progress.
    let bytes = fs::read(&ckpt_file).expect("read checkpoint after kill");
    assert!(bytes.len() > 100, "checkpoint must carry buffer state");

    // Second run: same spot, small budget (the budget is excluded
    // from the checkpoint hash, so the resume is accepted). It must
    // resume past iteration 0 and finish at the new budget.
    let spot2 = dir.join("spot-short.json");
    fs::write(&spot2, FLOP_SPOT_JSON.replace("MAX_ITERS", "30")).expect("write spot");
    let out2 = dir.join("result-short.json");
    let output = Command::new(env!("CARGO_BIN_EXE_solve-flop"))
        .arg(&spot2)
        .arg(&out2)
        .env("PLO_CHECKPOINT_DIR", &ckpt_dir)
        .env("PLO_CHECKPOINT_EVERY_ITERS", "5")
        .env("PLO_CHECKPOINT_EVERY_SECS", "0")
        .env("PLO_PROGRESS_EVERY", "0")
        .stdin(Stdio::null())
        .output()
        .expect("run resumed solve-flop");
    assert!(
        output.status.success(),
        "resumed solve must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("CHECKPOINT_RESUMED iter="),
        "resumed solve must report its resume point: {stderr}"
    );
    let result = fs::read_to_string(&out2).expect("read resumed result");
    let iter_field = result
        .split("\"iterations\":")
        .nth(1)
        .and_then(|rest| {
            rest.trim_start()
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|n| n.parse::<usize>().ok())
        })
        .expect("resumed result must carry an iterations field");
    assert!(
        iter_field >= 30,
        "resumed result must reach at least the new budget, got {iter_field}"
    );
    fs::remove_dir_all(&dir).ok();
}

// --- SIGTERM flush through the binary ---------------------------------------

#[cfg(unix)]
#[test]
fn flop_binary_sigterm_flushes_checkpoint_then_resume_finishes() {
    let dir = scratch_dir("sigterm");
    let ckpt_dir = dir.join("ckpt");
    let ckpt_file = ckpt_dir.join("checkpoint.bin");
    let spot1 = dir.join("spot-long.json");
    fs::write(&spot1, FLOP_SPOT_JSON.replace("MAX_ITERS", "2000000")).expect("write spot");
    let out1 = dir.join("result-long.json");
    let mut child = spawn_flop_bin(&spot1, &out1, &ckpt_dir);
    assert!(
        wait_for_checkpoint(&ckpt_file, Duration::from_secs(120)),
        "checkpoint must appear while the long solve runs"
    );
    // SIGTERM (not -9): the engine must flush and exit 143.
    let pid = child.id();
    let sent = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()
        .expect("send SIGTERM");
    assert!(sent.success());
    let status = child.wait().expect("wait for solve-flop");
    assert_eq!(
        status.code(),
        Some(143),
        "SIGTERM flush exit must be 143, got {status}"
    );
    assert!(!out1.exists(), "terminated solve must not produce a result");
    assert!(ckpt_file.exists(), "flushed checkpoint must survive");
    fs::remove_dir_all(&dir).ok();
}
