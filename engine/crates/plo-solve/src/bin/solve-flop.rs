//! CLI binary `solve-flop`: reads a flop spot as JSON (from a file path argument or
//! `stdin`), solves the three-street flop+turn+river game using Discounted CFR
//! (exact on the flop street unless the spot JSON requests bucketing), measures
//! exact best-response exploitability in the unabstracted game via the flop
//! checker in `br.rs`, and writes the strategy + measured exploitability as JSON.

use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process;

use plo_solve::{
    canonical_spot_hash, estimate_flop_result_bytes, format_flop_solve_result_json,
    format_flop_solve_result_json_to, parse_flop_spot_json, phase_rss, solve_flop,
    solve_flop_with_checkpoint, spot_config_hash, validate_locks_flop,
    write_result_file_streaming, CheckpointSettings, FlopGame,
};

fn main() {
    if let Err(err) = run() {
        eprintln!("solve-flop error: {err}");
        process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut input_path: Option<String> = None;
    let mut output_path: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: solve-flop [SPOT_JSON_PATH] [--input PATH] [--output PATH]\n\
                     If no input path is given, reads spot JSON from stdin and writes solution JSON to stdout."
                );
                return Ok(());
            }
            "-i" | "--input" => {
                i += 1;
                if i >= args.len() {
                    return Err("missing value for --input".into());
                }
                input_path = Some(args[i].clone());
            }
            "-o" | "--output" => {
                i += 1;
                if i >= args.len() {
                    return Err("missing value for --output".into());
                }
                output_path = Some(args[i].clone());
            }
            arg => {
                if input_path.is_none() {
                    input_path = Some(arg.to_string());
                } else if output_path.is_none() {
                    output_path = Some(arg.to_string());
                } else {
                    return Err(format!("unexpected argument: {arg}").into());
                }
            }
        }
        i += 1;
    }

    let raw_json = match input_path {
        Some(path) => fs::read_to_string(path)?,
        None => {
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            buf
        }
    };

    let (spot, dcfr_config) = parse_flop_spot_json(&raw_json)?;
    let game = FlopGame::new(spot)?;
    phase_rss("game_built");
    // Nodelocks are validated against the built tree before any iteration
    // runs: a bad lock is a hard error and no solve is started.
    validate_locks_flop(&game, &dcfr_config.locks)?;
    // Issue #61: checkpointing via env only (see solve-river).
    let spot_hash = canonical_spot_hash(&raw_json, &dcfr_config)
        .unwrap_or_else(|_| spot_config_hash(raw_json.as_bytes(), &dcfr_config));
    let checkpoint = CheckpointSettings::from_env(spot_hash);
    let result = match &checkpoint {
        Some(settings) => solve_flop_with_checkpoint(&game, &dcfr_config, settings),
        None => solve_flop(&game, &dcfr_config),
    };
    phase_rss("solve_returned");

    match output_path {
        // Issue #59 guarded write (wait for disk space, land atomically),
        // streamed: a catalog flop's result is 9–27 GB, and building it
        // as one in-memory string OOM-killed finalization in the
        // 2026-12 Colab runs (see FINALIZATION-NOTES.md). The streamed
        // bytes are identical to format_flop_solve_result_json's.
        Some(path) => {
            let estimate = estimate_flop_result_bytes(&game, &result);
            phase_rss("write_start");
            let written = write_result_file_streaming(Path::new(&path), estimate, |w| {
                format_flop_solve_result_json_to(&game, &result, w)?;
                Ok(())
            })?;
            eprintln!("RESULT_WRITTEN bytes={written}");
            phase_rss("write_done");
        }
        None => {
            let out_json = format_flop_solve_result_json(&game, &result);
            print!("{out_json}");
        }
    }

    Ok(())
}
