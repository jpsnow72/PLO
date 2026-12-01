//! CLI binary `nlhe-gen`: reads an NLHE spot as JSON (from a file path
//! argument or `stdin`), solves it with the postflop-solver crate's
//! Discounted CFR under a manual, target-bound iteration loop, and
//! writes our standard solve document (+ meta sidecar) — a split
//! header + per-turn-card parts for flop starts (issue #57 format), a
//! single whole document for turn/river starts.
//!
//! INTERNAL-ONLY batch tool: see README.md in this crate directory. The
//! AGPL crate it links is never shipped, never embedded in the API or
//! UI, and never invoked on a user's behalf; only its output documents
//! leave this binary.

mod extract;
mod model;
mod spot;
mod writeguard;

use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;

use plo_solve::progress::ProgressReporter;
use postflop_solver::{compute_current_ev, compute_mes_ev, finalize, solve_step, ActionTree, PostFlopGame};

use extract::{Extracted, Extractor};
use model::{iso8601_now, ExplReport};
use spot::{parse_spot, range_coverage_pct, Spot};

fn main() {
    if let Err(err) = run() {
        eprintln!("nlhe-gen error: {err}");
        process::exit(1);
    }
}

/// Measures the current average strategy with the crate's exact
/// best-response evaluators and converts to the house report shape.
/// This is the same pair of evaluators that produces the stored final
/// number, so a progress reading, the stop decision, and the document's
/// certified figure are one quantity (the issue #48 discipline).
fn measure(game: &PostFlopGame, starting_pot: i32) -> ExplReport {
    let mes_ev = compute_mes_ev(game);
    let current_ev = compute_current_ev(game);
    model::expl_report(mes_ev, current_ev, starting_pot as f64)
}

/// The compressed-storage override from `NLHE_GEN_COMPRESSED`
/// (`1`/`true` / `0`/`false`); anything else leaves the spot's own
/// setting (default `true`) in place.
fn compressed_env_override() -> Option<bool> {
    match env::var("NLHE_GEN_COMPRESSED") {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => None,
        },
        Err(_) => None,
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
                    "Usage: nlhe-gen [SPOT_JSON_PATH] [--input PATH] [--output PATH]\n\
                     If no input path is given, reads the spot JSON from stdin.\n\
                     If no output path is given, writes the solve document to stdout\n\
                     (turn/river starts only; flop starts emit the split format and\n\
                     require --output). The meta sidecar lands beside --output as\n\
                     <stem>.meta.json."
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

    let spot = parse_spot(&raw_json, compressed_env_override())?;
    if spot.start_street() == 0 && output_path.is_none() {
        return Err(
            "flop-start spots emit the split format (header + one part per turn card) \
             and require --output <file.json>"
                .into(),
        );
    }

    let action_tree = ActionTree::new(spot.tree_config()?)?;
    let mut game = PostFlopGame::with_config(spot.card_config(), action_tree)?;
    let oop_hands = game.private_cards(0).len();
    let ip_hands = game.private_cards(1).len();
    if oop_hands == 0 || ip_hands == 0 {
        return Err(format!(
            "a range has no combos left after board removal (OOP {oop_hands}, IP {ip_hands})"
        )
        .into());
    }
    let (mem_f32, mem_i16) = game.memory_usage();
    eprintln!(
        "nlhe-gen: board=\"{}\" pot={} stack={} hands OOP {oop_hands} / IP {ip_hands} · \
         tree memory f32 {:.2} GiB / i16 {:.2} GiB · mode {} · target {:.4}% · \
         max_iterations {} · check_every {}",
        spot.board_str,
        spot.starting_pot,
        spot.effective_stack,
        mem_f32 as f64 / 1_073_741_824.0,
        mem_i16 as f64 / 1_073_741_824.0,
        if spot.compressed { "compressed (i16)" } else { "float (f32)" },
        spot.target_exploitability_pct,
        spot.max_iterations,
        spot.check_every,
    );
    game.allocate_memory(spot.compressed);

    // Manual iteration loop (issue #56 lesson: target-bound from day
    // one). The crate's one-shot `solve()` cannot report progress in
    // our format or stop on our house Nash-distance definition, so the
    // loop drives `solve_step` directly and measures with the exact
    // best-response evaluators every `check_every` iterations.
    let reporter = ProgressReporter::new();
    let mut iterations: u64 = 0;
    while iterations < spot.max_iterations {
        solve_step(&game, iterations as u32);
        iterations += 1;
        if iterations % (spot.check_every as u64) == 0 || iterations == spot.max_iterations {
            let current = measure(&game, spot.starting_pot);
            if reporter.due(iterations as usize) {
                reporter.report(iterations as usize, current.nash_distance_pct);
            }
            if spot.target_exploitability_pct > 0.0
                && current.nash_distance_pct <= spot.target_exploitability_pct
            {
                break;
            }
        }
    }
    finalize(&mut game);
    // The stored figure is measured on the finalized average strategy.
    let report = measure(&game, spot.starting_pot);
    eprintln!(
        "nlhe-gen: solved in {iterations} iterations · nash_distance_pct={:.4} (target {:.4})",
        report.nash_distance_pct, spot.target_exploitability_pct
    );

    match output_path {
        Some(out) => {
            let out_path = PathBuf::from(&out);
            let extracted = Extractor::new(game, spot.clone(), &out_path)?
                .extract(&out_path, &report, iterations)?;
            let meta = build_meta(&spot, &report, iterations, &extracted, &out_path);
            let meta_path = meta_path_for(&out_path);
            writeguard::write_file_atomic(&meta_path, meta.as_bytes())
                .map_err(|e| format!("cannot write {}: {e}", meta_path.display()))?;
            eprintln!(
                "nlhe-gen: wrote {} ({} bytes, {} nodes{}) + {}",
                out_path.display(),
                extracted.doc_size,
                extracted.node_count,
                if extracted.split {
                    format!(", split into {} turn parts", extracted.part_paths.len())
                } else {
                    String::new()
                },
                meta_path.display(),
            );
        }
        None => {
            // Stdout mode (turn/river starts only; flop starts were
            // rejected above). Extract through a scratch-named file in
            // the working directory, replay it, and remove it.
            let anchor = PathBuf::from(format!("nlhe-gen-stdout-{}.json", process::id()));
            let extracted = Extractor::new(game, spot.clone(), &anchor)?
                .extract(&anchor, &report, iterations)?;
            debug_assert!(!extracted.split);
            let bytes = writeguard::read_file(&anchor)?;
            let _ = fs::remove_file(&anchor);
            io::Write::write_all(&mut io::stdout(), &bytes)?;
        }
    }

    Ok(())
}

/// `<dir>/<stem>.json` -> `<dir>/<stem>.meta.json` (the library's
/// sidecar naming).
fn meta_path_for(output: &Path) -> PathBuf {
    let file_name = output
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("solve.json");
    let stem = file_name.strip_suffix(".json").unwrap_or(file_name);
    match output.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            parent.join(format!("{stem}.meta.json"))
        }
        _ => PathBuf::from(format!("{stem}.meta.json")),
    }
}

/// Minimal JSON string escaping for the sidecar's free-text fields.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn opt_json_string(value: &Option<String>) -> String {
    match value {
        Some(s) => format!("\"{}\"", json_escape(s)),
        None => "null".to_string(),
    }
}

/// Builds the library meta sidecar: the same fields the API's settle
/// path writes for a PLO solve (api/server.mjs), plus the NLHE game
/// marker and range provenance (the exact range strings solved and each
/// side's coverage of the full 1,326-combo range).
fn build_meta(
    spot: &Spot,
    report: &ExplReport,
    iterations: u64,
    extracted: &Extracted,
    output: &Path,
) -> String {
    let street = ["flop", "turn", "river"][spot.start_street()];
    let file_name = output
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("solve.json");
    let stem = file_name.strip_suffix(".json").unwrap_or(file_name);
    let id = spot
        .id
        .clone()
        .or_else(|| spot.spot_id.clone())
        .unwrap_or_else(|| stem.to_string());
    let name = spot
        .name
        .clone()
        .unwrap_or_else(|| format!("NLHE · {}", spot.board_str));

    let mut out = String::with_capacity(1024);
    out.push_str("{\n");
    out.push_str(&format!("  \"id\": \"{}\",\n", json_escape(&id)));
    out.push_str(&format!("  \"name\": \"{}\",\n", json_escape(&name)));
    out.push_str("  \"game\": \"nlhe\",\n");
    out.push_str(&format!("  \"kind\": \"{street}\",\n"));
    out.push_str(&format!("  \"street\": \"{street}\",\n"));
    out.push_str(&format!("  \"board\": \"{}\",\n", json_escape(&spot.board_str)));
    out.push_str(&format!(
        "  \"oop_range_set\": {},\n",
        opt_json_string(&spot.oop_range_set)
    ));
    out.push_str(&format!(
        "  \"ip_range_set\": {},\n",
        opt_json_string(&spot.ip_range_set)
    ));
    out.push_str(&format!(
        "  \"spot_id\": {},\n",
        opt_json_string(&spot.spot_id)
    ));
    out.push_str("  \"range_expansion\": null,\n");
    out.push_str("  \"locked\": false,\n");
    out.push_str(&format!("  \"starting_pot\": {},\n", spot.starting_pot));
    out.push_str(&format!(
        "  \"effective_stack\": {},\n",
        spot.effective_stack
    ));
    out.push_str(&format!(
        "  \"nash_distance_pct\": {},\n",
        model::fmt_f6(report.nash_distance_pct)
    ));
    out.push_str(&format!("  \"iterations\": {iterations},\n"));
    out.push_str(&format!(
        "  \"target_exploitability_pct\": {},\n",
        model::fmt_f6(spot.target_exploitability_pct)
    ));
    out.push_str(&format!(
        "  \"finished_at\": \"{}\",\n",
        iso8601_now()
    ));
    out.push_str(&format!("  \"node_count\": {},\n", extracted.node_count));
    out.push_str(&format!(
        "  \"oop_range\": \"{}\",\n",
        json_escape(&spot.oop_range_str)
    ));
    out.push_str(&format!(
        "  \"ip_range\": \"{}\",\n",
        json_escape(&spot.ip_range_str)
    ));
    out.push_str(&format!(
        "  \"oop_coverage_pct\": {},\n",
        model::fmt_f6(range_coverage_pct(&spot.oop_range))
    ));
    out.push_str(&format!(
        "  \"ip_coverage_pct\": {},\n",
        model::fmt_f6(range_coverage_pct(&spot.ip_range))
    ));
    if extracted.split {
        out.push_str("  \"split\": true,\n");
        out.push_str(&format!(
            "  \"split_parts_present\": {},\n",
            extracted.part_paths.len()
        ));
    }
    out.push_str(&format!("  \"size_bytes\": {}\n", extracted.doc_size));
    out.push_str("}\n");
    out
}
