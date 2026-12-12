//! Finalization-memory fix: the streamed flop result writer must
//! produce byte-identical output to the in-memory formatter (the
//! in-memory string is what every pre-fix result on disk was made
//! with, so any byte difference would silently change the result
//! format), and the guarded streaming file write must land exactly
//! those bytes.

use plo_solve::{
    format_flop_solve_result_json, format_flop_solve_result_json_to, parse_flop_spot_json,
    solve_flop, write_result_file_streaming, FlopGame,
};

const SPOT_JSON: &str = r#"{
    "board": "9c 8d 3h",
    "oop_range": ["As Ah Kd Qc:1.0", "Ts Js Qh Kh:1.0", "7s 6s 5d 4d:1.0"],
    "ip_range": ["Ks Kh Qd Jc:1.0", "Th Jh Qs Ks:1.0", "7h 6h 5s 4s:1.0"],
    "pot": 100.0,
    "stacks": 150.0,
    "flop_bet_sizes": [0.75],
    "turn_bet_sizes": [0.75],
    "river_bet_sizes": [0.75],
    "flop_raise_sizes": [],
    "turn_raise_sizes": [],
    "river_raise_sizes": [],
    "include_all_in": false,
    "max_iterations": 20,
    "target_exploitability_pct": 0.0
}"#;

#[test]
fn streamed_flop_output_is_byte_identical_to_in_memory() {
    let (spot, dcfr_cfg) = parse_flop_spot_json(SPOT_JSON).unwrap();
    let game = FlopGame::new(spot).unwrap();
    let result = solve_flop(&game, &dcfr_cfg);

    let in_memory = format_flop_solve_result_json(&game, &result);

    let mut streamed: Vec<u8> = Vec::new();
    let written = format_flop_solve_result_json_to(&game, &result, &mut streamed).unwrap();
    assert_eq!(written, in_memory.len() as u64);
    assert_eq!(
        streamed,
        in_memory.as_bytes(),
        "streamed flop JSON must be byte-identical to the in-memory formatter"
    );

    // And through the guarded streaming file write (tmp + rename).
    // Scratch on the real disk under the crate dir, NOT temp_dir: the
    // guard's space wait needs payload + 2 GiB free, and some hosts
    // (this VM) mount /tmp as a 512 MiB tmpfs where the wait would
    // correctly engage instead of writing.
    let dir = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("plo-streaming-output-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("result.json");
    let landed = write_result_file_streaming(&target, in_memory.len() as u64, |w| {
        format_flop_solve_result_json_to(&game, &result, w)?;
        Ok(())
    })
    .unwrap();
    assert_eq!(landed, in_memory.len() as u64);
    assert_eq!(std::fs::read(&target).unwrap(), in_memory.as_bytes());
    std::fs::remove_dir_all(&dir).ok();
}
