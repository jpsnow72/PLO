//! Tree extraction: walks the solved `PostFlopGame` depth-first and
//! emits our standard solve document.
//!
//! Navigation follows the crate interpreter's contract (the same one the
//! reference GUI uses): `available_actions` / `play` / `apply_history`
//! with history snapshots for backtracking, `possible_cards` + `play(card)`
//! at chance nodes. The interpreter transparently maps isomorphic chance
//! cards to their representative and un-swaps strategies on read, so the
//! values extracted under a dealt card are that card's own.
//!
//! Histories are assigned during the walk under the frozen NLHE encoding
//! (NLHE-GEN-NOTES.md), identical in shape to the PLO scheme the UI's
//! tree walker derives from payloads: action tokens joined with `/`,
//! street-closing actions leading to `{child}|t:{Card}` turn-subtree
//! roots and `{child}|r:{Card}` river-subtree roots.
//!
//! Output is streamed: node fragments are appended to scratch files
//! (one for a whole document; a header scratch plus one scratch per turn
//! card for the split flop format, issue #57), then assembled through
//! the guarded streaming writer (issue #59 pattern) so a multi-GB
//! document never sits in memory.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use postflop_solver::{Action, Card, PostFlopGame};

use crate::model::{
    action_label_token, card_str, combo_str, fmt_action_ev, fmt_f6, ExplReport,
};
use crate::spot::Spot;
use crate::writeguard::write_streamed_file;

/// One combo's root EV row (the document's `oop_evs` / `ip_evs` shape).
pub struct RootEv {
    pub combo: String,
    pub weight: f64,
    pub ev: f64,
}

/// What extraction produced, for the caller's meta sidecar and report.
pub struct Extracted {
    /// Total decision nodes emitted across the whole tree.
    pub node_count: usize,
    /// Byte size of the main document (the header document when split).
    pub doc_size: u64,
    /// True when the split flop format was emitted.
    pub split: bool,
    /// Turn cards with a part file, in first-encounter order (split only).
    pub turn_cards: Vec<String>,
    /// Part file paths (split only).
    pub part_paths: Vec<PathBuf>,
}

/// Append-only fragment sink for one nodes array.
struct Scratch {
    writer: BufWriter<File>,
    path: PathBuf,
    nodes: usize,
}

impl Scratch {
    fn create(path: PathBuf) -> Result<Self, String> {
        let file = File::create(&path)
            .map_err(|e| format!("cannot create scratch file {}: {e}", path.display()))?;
        Ok(Scratch {
            writer: BufWriter::new(file),
            path,
            nodes: 0,
        })
    }

    fn push(&mut self, fragment: &str) -> Result<(), String> {
        if self.nodes > 0 {
            self.writer.write_all(b",\n").map_err(|e| e.to_string())?;
        }
        self.writer
            .write_all(fragment.as_bytes())
            .map_err(|e| e.to_string())?;
        self.nodes += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<(PathBuf, usize), String> {
        self.writer.flush().map_err(|e| e.to_string())?;
        Ok((self.path, self.nodes))
    }
}

/// Routes node fragments: whole-document mode has one sink; split mode
/// sends flop-street nodes to the header sink and every later street to
/// its turn card's sink.
enum Sink {
    Whole(Scratch),
    Split {
        header: Scratch,
        parts: HashMap<Card, Scratch>,
        order: Vec<Card>,
        scratch_dir: PathBuf,
        stem: String,
    },
}

impl Sink {
    fn route(
        &mut self,
        street: usize,
        turn_card: Option<Card>,
        fragment: &str,
    ) -> Result<(), String> {
        match self {
            Sink::Whole(scratch) => scratch.push(fragment),
            Sink::Split {
                header,
                parts,
                order,
                scratch_dir,
                stem,
            } => {
                if street == 0 {
                    header.push(fragment)
                } else {
                    let card = turn_card.expect("post-flop node without a turn card");
                    if !parts.contains_key(&card) {
                        let path = scratch_dir.join(format!(
                            "{stem}.turn-{}.scratch-{}",
                            card_str(card),
                            std::process::id()
                        ));
                        parts.insert(card, Scratch::create(path)?);
                        order.push(card);
                    }
                    parts
                        .get_mut(&card)
                        .expect("part sink just inserted")
                        .push(fragment)
                }
            }
        }
    }
}

/// The extractor: owns the solved game and walks it once.
pub struct Extractor {
    game: PostFlopGame,
    spot: Spot,
    sink: Sink,
    node_count: usize,
}

impl Extractor {
    /// Creates the scratch sinks beside the output document. `output`
    /// must end in `.json`; its stem names the parts and meta sidecar.
    pub fn new(game: PostFlopGame, spot: Spot, output: &Path) -> Result<Self, String> {
        let dir = match output.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let file_name = output
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "output path has no file name".to_string())?;
        let stem = file_name
            .strip_suffix(".json")
            .ok_or_else(|| "output path must end in .json".to_string())?
            .to_string();
        let pid = std::process::id();
        let sink = if spot.start_street() == 0 {
            Sink::Split {
                header: Scratch::create(dir.join(format!("{stem}.header.scratch-{pid}")))?,
                parts: HashMap::new(),
                order: Vec::new(),
                scratch_dir: dir,
                stem,
            }
        } else {
            Sink::Whole(Scratch::create(
                dir.join(format!("{stem}.nodes.scratch-{pid}")),
            )?)
        };
        Ok(Extractor {
            game,
            spot,
            sink,
            node_count: 0,
        })
    }

    /// Root per-combo EVs for both players (call before the walk; the
    /// cursor must be at the root, which it is on entry).
    fn root_evs(&mut self, player: usize) -> Vec<RootEv> {
        self.game.cache_normalized_weights();
        let evs = self.game.expected_values(player);
        let combos = self.game.private_cards(player).to_vec();
        let range = if player == 0 {
            &self.spot.oop_range
        } else {
            &self.spot.ip_range
        };
        combos
            .iter()
            .enumerate()
            .map(|(i, (c1, c2))| RootEv {
                combo: combo_str(*c1, *c2),
                weight: range.get_weight_by_cards(*c1, *c2) as f64,
                ev: evs.get(i).copied().unwrap_or(0.0) as f64,
            })
            .collect()
    }

    /// Runs the full extraction and assembles the output file(s).
    pub fn extract(
        mut self,
        output: &Path,
        report: &ExplReport,
        iterations: u64,
    ) -> Result<Extracted, String> {
        self.game.back_to_root();
        let oop_evs = self.root_evs(0);
        let ip_evs = self.root_evs(1);

        self.game.back_to_root();
        self.descend(
            "root",
            self.spot.dealt_turn(),
            self.spot.dealt_river(),
            [0, 0],
        )?;

        match self.sink {
            Sink::Whole(scratch) => {
                let header = doc_header(&self.spot, report, iterations, &oop_evs, &ip_evs, None);
                let (scratch_path, _nodes) = scratch.finish()?;
                let size = write_streamed_file(
                    output,
                    format!("{header}  \"nodes\": [\n").as_bytes(),
                    &scratch_path,
                    b"\n  ]\n}\n",
                )
                .map_err(|e| format!("cannot write {}: {e}", output.display()))?;
                let _ = std::fs::remove_file(&scratch_path);
                Ok(Extracted {
                    node_count: self.node_count,
                    doc_size: size,
                    split: false,
                    turn_cards: Vec::new(),
                    part_paths: Vec::new(),
                })
            }
            Sink::Split {
                header: header_scratch,
                parts,
                order,
                scratch_dir,
                stem,
            } => {
                // Only cards that actually received nodes become parts
                // (and split.turn_cards entries): a part the header
                // advertises must exist.
                let mut parts = parts;
                let mut live: Vec<(Card, PathBuf, usize)> = Vec::new();
                for card in &order {
                    let scratch = parts
                        .remove(card)
                        .expect("part sink for ordered card");
                    let (path, nodes) = scratch.finish()?;
                    if nodes > 0 {
                        live.push((*card, path, nodes));
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                let turn_cards: Vec<String> = live.iter().map(|(c, _, _)| card_str(*c)).collect();
                let header = doc_header(
                    &self.spot,
                    report,
                    iterations,
                    &oop_evs,
                    &ip_evs,
                    Some(&turn_cards),
                );
                let (header_path, _nodes) = header_scratch.finish()?;
                let doc_size = write_streamed_file(
                    output,
                    format!("{header}  \"nodes\": [\n").as_bytes(),
                    &header_path,
                    b"\n  ]\n}\n",
                )
                .map_err(|e| format!("cannot write {}: {e}", output.display()))?;
                let _ = std::fs::remove_file(&header_path);

                let mut part_paths = Vec::with_capacity(live.len());
                for (card, scratch_path, _nodes) in live {
                    let part_path =
                        scratch_dir.join(format!("{stem}.turn-{}.json", card_str(card)));
                    let part_header = format!(
                        "{{\n  \"turn_card\": \"{}\",\n  \"nodes\": [\n",
                        card_str(card)
                    );
                    write_streamed_file(
                        &part_path,
                        part_header.as_bytes(),
                        &scratch_path,
                        b"\n  ]\n}\n",
                    )
                    .map_err(|e| format!("cannot write {}: {e}", part_path.display()))?;
                    let _ = std::fs::remove_file(&scratch_path);
                    part_paths.push(part_path);
                }
                Ok(Extracted {
                    node_count: self.node_count,
                    doc_size,
                    split: true,
                    turn_cards,
                    part_paths,
                })
            }
        }
    }

    /// Processes the node the cursor is on after a move: terminal nodes
    /// end the line, chance nodes fan out over every dealable card, and
    /// decision nodes are emitted and recursed into.
    fn descend(
        &mut self,
        history: &str,
        turn_card: Option<Card>,
        river_card: Option<Card>,
        street_bets: [i32; 2],
    ) -> Result<(), String> {
        if self.game.is_terminal_node() {
            return Ok(());
        }
        if self.game.is_chance_node() {
            let mask = self.game.possible_cards();
            let chance_snapshot = self.game.history().to_vec();
            // The board as it stands BEFORE this deal: 3 cards means the
            // deal is the turn, 4 means the river.
            let board_len = self.game.current_board().len();
            for card in 0..52u8 {
                if mask & (1u64 << card) == 0 {
                    continue;
                }
                self.game.play(card as usize);
                let (child_history, child_turn, child_river) = if board_len == 3 {
                    (
                        format!("{history}|t:{}", card_str(card)),
                        Some(card),
                        river_card,
                    )
                } else {
                    (
                        format!("{history}|r:{}", card_str(card)),
                        turn_card,
                        Some(card),
                    )
                };
                self.descend(&child_history, child_turn, child_river, [0, 0])?;
                self.game.apply_history(&chance_snapshot);
            }
            return Ok(());
        }
        self.walk_decision(history, turn_card, river_card, street_bets)
    }

    /// Emits the decision node under the cursor and recurses into every
    /// non-fold action.
    fn walk_decision(
        &mut self,
        history: &str,
        turn_card: Option<Card>,
        river_card: Option<Card>,
        street_bets: [i32; 2],
    ) -> Result<(), String> {
        let player = self.game.current_player();
        let board_now = self.game.current_board();
        let street = board_now.len() - 3;
        let street_name = ["flop", "turn", "river"][street];
        let totals = self.game.total_bet_amount();
        let pot = self.spot.starting_pot as f64 + (totals[0] + totals[1]) as f64;
        let to_call = (street_bets[1 - player] - street_bets[player]).max(0);

        let actions = self.game.available_actions();
        let combos: Vec<(Card, Card)> = self.game.private_cards(player).to_vec();
        let num_hands = combos.len();
        let strategy = self.game.strategy();
        self.game.cache_normalized_weights();
        let detail = self.game.expected_values_detail(player);

        let mut board_mask = [false; 52];
        for c in &board_now {
            board_mask[*c as usize] = true;
        }

        let decision_id = self.node_count;
        let mut frag = String::with_capacity(4096);
        frag.push_str("    {\n");
        frag.push_str(&format!("      \"decision_id\": {decision_id},\n"));
        frag.push_str(&format!("      \"node_id\": {decision_id},\n"));
        frag.push_str(&format!(
            "      \"player\": \"{}\",\n",
            if player == 0 { "OOP" } else { "IP" }
        ));
        frag.push_str(&format!("      \"street\": \"{street_name}\",\n"));
        match turn_card {
            Some(c) => frag.push_str(&format!("      \"turn_card\": \"{}\",\n", card_str(c))),
            None => frag.push_str("      \"turn_card\": null,\n"),
        }
        match river_card {
            Some(c) => frag.push_str(&format!("      \"river_card\": \"{}\",\n", card_str(c))),
            None => frag.push_str("      \"river_card\": null,\n"),
        }
        frag.push_str(&format!("      \"history\": \"{history}\",\n"));
        frag.push_str(&format!("      \"pot\": {},\n", fmt_f6(pot)));
        frag.push_str(&format!("      \"to_call\": {},\n", fmt_f6(to_call as f64)));

        let mut labels: Vec<String> = Vec::with_capacity(actions.len());
        let mut tokens: Vec<String> = Vec::with_capacity(actions.len());
        for action in &actions {
            let (label, token) = action_label_token(action, to_call);
            labels.push(label);
            tokens.push(token);
        }
        frag.push_str("      \"actions\": [");
        for (i, label) in labels.iter().enumerate() {
            if i > 0 {
                frag.push_str(", ");
            }
            frag.push_str(&format!("\"{label}\""));
        }
        frag.push_str("],\n");

        // Blocked combos (holding a dealt board card) emit all-zero rows,
        // the same convention as the PLO documents: the crate's raw row
        // for such a combo is an undefined uniform default and must never
        // reach the document.
        frag.push_str("      \"strategy\": {\n");
        for (j, (c1, c2)) in combos.iter().enumerate() {
            let comma = if j + 1 < num_hands { "," } else { "" };
            let blocked = board_mask[*c1 as usize] || board_mask[*c2 as usize];
            frag.push_str(&format!("        \"{}\": [", combo_str(*c1, *c2)));
            for (a, _) in actions.iter().enumerate() {
                if a > 0 {
                    frag.push_str(", ");
                }
                let v = if blocked {
                    0.0
                } else {
                    strategy.get(a * num_hands + j).copied().unwrap_or(0.0) as f64
                };
                frag.push_str(&fmt_f6(v));
            }
            frag.push_str(&format!("]{comma}\n"));
        }
        frag.push_str("      },\n");

        frag.push_str("      \"combo_action_evs\": {\n");
        for (j, (c1, c2)) in combos.iter().enumerate() {
            let comma = if j + 1 < num_hands { "," } else { "" };
            let blocked = board_mask[*c1 as usize] || board_mask[*c2 as usize];
            frag.push_str(&format!("        \"{}\": [", combo_str(*c1, *c2)));
            for (a, _) in actions.iter().enumerate() {
                if a > 0 {
                    frag.push_str(", ");
                }
                let v = if blocked {
                    0.0
                } else {
                    detail.get(a * num_hands + j).copied().unwrap_or(0.0) as f64
                };
                frag.push_str(&fmt_action_ev(v));
            }
            frag.push_str(&format!("]{comma}\n"));
        }
        frag.push_str("      }\n");
        frag.push_str("    }");

        self.sink.route(street, turn_card, &frag)?;
        self.node_count += 1;

        // Recurse into children.
        for (idx, action) in actions.iter().enumerate() {
            if matches!(action, Action::Fold) {
                continue; // a fold's child is terminal by definition
            }
            // Child history derivation mirrors the UI's childHistory
            // (ui/src/lib/solveTree.ts) and game.rs's examples exactly:
            // the root's children are bare tokens ("X", "B(75)"), every
            // deeper child is parent + "/" + token.
            let child_history = if history == "root" {
                tokens[idx].clone()
            } else {
                format!("{history}/{}", tokens[idx])
            };
            let mut child_bets = street_bets;
            match action {
                Action::Bet(a) | Action::Raise(a) | Action::AllIn(a) => {
                    child_bets[player] = *a;
                }
                Action::Call => {
                    child_bets[player] = child_bets[1 - player];
                }
                _ => {}
            }
            let snapshot = self.game.history().to_vec();
            self.game.play(idx);
            self.descend(&child_history, turn_card, river_card, child_bets)?;
            self.game.apply_history(&snapshot);
        }
        Ok(())
    }
}

/// The document's top-level fields (everything before the nodes array),
/// in the PLO flop document's field order, with the NLHE game marker
/// first and the split marker (when present) after the EV lists.
fn doc_header(
    spot: &Spot,
    report: &ExplReport,
    iterations: u64,
    oop_evs: &[RootEv],
    ip_evs: &[RootEv],
    split_turn_cards: Option<&[String]>,
) -> String {
    let mut out = String::with_capacity(16384);
    out.push_str("{\n");
    out.push_str("  \"game\": \"nlhe\",\n");
    out.push_str(&format!("  \"board\": \"{}\",\n", spot.board_str));
    out.push_str(&format!(
        "  \"starting_pot\": {},\n",
        fmt_f6(spot.starting_pot as f64)
    ));
    out.push_str(&format!(
        "  \"effective_stack\": {},\n",
        fmt_f6(spot.effective_stack as f64)
    ));
    out.push_str(&format!("  \"iterations\": {iterations},\n"));
    out.push_str("  \"locked\": false,\n");
    out.push_str("  \"locks\": [],\n");
    out.push_str("  \"exploitability\": {\n");
    out.push_str(&format!(
        "    \"nash_distance_pct\": {},\n",
        fmt_f6(report.nash_distance_pct)
    ));
    out.push_str(&format!(
        "    \"nash_distance_chips\": {},\n",
        fmt_f6(report.nash_distance_chips)
    ));
    out.push_str(&format!(
        "    \"mean_exploitability_pct\": {},\n",
        fmt_f6(report.mean_exploitability_pct)
    ));
    out.push_str(&format!(
        "    \"mean_exploitability_chips\": {},\n",
        fmt_f6(report.mean_exploitability_chips)
    ));
    out.push_str(&format!(
        "    \"oop_exploitability_chips\": {},\n",
        fmt_f6(report.oop_exploitability_chips)
    ));
    out.push_str(&format!(
        "    \"ip_exploitability_chips\": {},\n",
        fmt_f6(report.ip_exploitability_chips)
    ));
    out.push_str(&format!(
        "    \"oop_br_ev\": {},\n",
        fmt_f6(report.oop_br_ev)
    ));
    out.push_str(&format!(
        "    \"ip_br_ev\": {},\n",
        fmt_f6(report.ip_br_ev)
    ));
    out.push_str(&format!(
        "    \"oop_strategy_ev\": {},\n",
        fmt_f6(report.oop_strategy_ev)
    ));
    out.push_str(&format!(
        "    \"ip_strategy_ev\": {}\n",
        fmt_f6(report.ip_strategy_ev)
    ));
    out.push_str("  },\n");
    push_root_evs(&mut out, "oop_evs", oop_evs);
    push_root_evs(&mut out, "ip_evs", ip_evs);
    if let Some(cards) = split_turn_cards {
        out.push_str("  \"split\": {\n");
        out.push_str("    \"format\": 1,\n");
        out.push_str("    \"turn_cards\": [");
        for (i, card) in cards.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("\"{card}\""));
        }
        out.push_str("]\n");
        out.push_str("  },\n");
    }
    out
}

fn push_root_evs(out: &mut String, key: &str, evs: &[RootEv]) {
    out.push_str(&format!("  \"{key}\": [\n"));
    for (i, ce) in evs.iter().enumerate() {
        let comma = if i + 1 < evs.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"combo\": \"{}\", \"weight\": {}, \"ev\": {}}}{}\n",
            ce.combo,
            fmt_f6(ce.weight),
            fmt_f6(ce.ev),
            comma
        ));
    }
    out.push_str("  ],\n");
}
