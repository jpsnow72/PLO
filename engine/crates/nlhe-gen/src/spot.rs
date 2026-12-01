//! The `nlhe-gen` spot file: parsing, validation, and translation into
//! the postflop-solver crate's `CardConfig` / `TreeConfig`.
//!
//! The schema is documented in NLHE-GEN-NOTES.md. Parsing reuses
//! `plo_solve::JsonValue` — the same zero-dependency parser the PLO spot
//! files go through — so both generators accept exactly the same JSON
//! dialect.

use plo_solve::JsonValue;
use postflop_solver::{
    BetSizeOptions, BoardState, Card, CardConfig, Range, TreeConfig, NOT_DEALT,
};

use crate::model::parse_card_label;

/// One street's bet-size menu: pot-relative bet sizes, pot-relative
/// raise sizes, and whether an explicit all-in bet is on the menu.
#[derive(Clone, Debug, PartialEq)]
pub struct StreetMenu {
    pub bet_pcts: Vec<f64>,
    pub raise_pcts: Vec<f64>,
    pub all_in: bool,
}

impl StreetMenu {
    /// House defaults mirroring the PLO catalog menus (SIZING-NOTES.md)
    /// and the 2026-12-01 spike's proven crate configuration: flop
    /// 33/75 with a pot raise and no explicit all-in bet (all-ins still
    /// arise from the crate's all-in thresholds); turn and river
    /// 50/pot/all-in with a pot raise.
    pub fn default_for_street(street: usize) -> Self {
        match street {
            0 => StreetMenu {
                bet_pcts: vec![33.0, 75.0],
                raise_pcts: vec![100.0],
                all_in: false,
            },
            _ => StreetMenu {
                bet_pcts: vec![50.0, 100.0],
                raise_pcts: vec![100.0],
                all_in: true,
            },
        }
    }

    /// Builds the crate's options via its string grammar (`"33%, 75%"`,
    /// `"a"` = all-in) — the exact construction the spike verified.
    pub fn bet_size_options(&self) -> Result<BetSizeOptions, String> {
        let mut bet_parts: Vec<String> = self.bet_pcts.iter().map(|p| fmt_pct(*p)).collect();
        if self.all_in {
            bet_parts.push("a".to_string());
        }
        let bet_str = bet_parts.join(", ");
        let raise_str = self
            .raise_pcts
            .iter()
            .map(|p| fmt_pct(*p))
            .collect::<Vec<_>>()
            .join(", ");
        BetSizeOptions::try_from((bet_str.as_str(), raise_str.as_str()))
    }
}

/// Formats a pot-relative percent for the crate's size grammar: whole
/// percents without a decimal point (`"33%"`), fractional ones trimmed
/// (`"33.5%"`).
fn fmt_pct(p: f64) -> String {
    if (p - p.round()).abs() < 1e-9 {
        format!("{}%", p.round() as i64)
    } else {
        let s = format!("{p:.2}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        format!("{s}%")
    }
}

/// A fully parsed and validated spot, ready to build a game from.
#[derive(Clone, Debug)]
pub struct Spot {
    pub name: Option<String>,
    pub id: Option<String>,
    pub spot_id: Option<String>,
    /// Board cards in deal order (3, 4, or 5).
    pub board: Vec<Card>,
    /// Canonical board string (`"As Kd 7c"`), as stored in the document.
    pub board_str: String,
    pub starting_pot: i32,
    pub effective_stack: i32,
    pub oop_range_str: String,
    pub ip_range_str: String,
    pub oop_range: Range,
    pub ip_range: Range,
    pub oop_range_set: Option<String>,
    pub ip_range_set: Option<String>,
    /// Bet-size menus in street order [flop, turn, river].
    pub menus: [StreetMenu; 3],
    pub target_exploitability_pct: f64,
    pub max_iterations: u64,
    pub check_every: usize,
    pub compressed: bool,
    pub add_allin_threshold: f64,
    pub force_allin_threshold: f64,
    pub merging_threshold: f64,
}

impl Spot {
    /// The street the solve starts on (0 = flop, 1 = turn, 2 = river).
    pub fn start_street(&self) -> usize {
        self.board.len() - 3
    }

    pub fn initial_state(&self) -> BoardState {
        match self.start_street() {
            0 => BoardState::Flop,
            1 => BoardState::Turn,
            _ => BoardState::River,
        }
    }

    /// The dealt turn card, when the board starts at the turn or river.
    pub fn dealt_turn(&self) -> Option<Card> {
        self.board.get(3).copied()
    }

    /// The dealt river card, when the board starts at the river.
    pub fn dealt_river(&self) -> Option<Card> {
        self.board.get(4).copied()
    }

    pub fn card_config(&self) -> CardConfig {
        CardConfig {
            range: [self.oop_range.clone(), self.ip_range.clone()],
            flop: [self.board[0], self.board[1], self.board[2]],
            turn: self.dealt_turn().unwrap_or(NOT_DEALT),
            river: self.dealt_river().unwrap_or(NOT_DEALT),
        }
    }

    pub fn tree_config(&self) -> Result<TreeConfig, String> {
        let flop = self.menus[0].bet_size_options()?;
        let turn = self.menus[1].bet_size_options()?;
        let river = self.menus[2].bet_size_options()?;
        Ok(TreeConfig {
            initial_state: self.initial_state(),
            starting_pot: self.starting_pot,
            effective_stack: self.effective_stack,
            rake_rate: 0.0,
            rake_cap: 0.0,
            flop_bet_sizes: [flop.clone(), flop],
            turn_bet_sizes: [turn.clone(), turn],
            river_bet_sizes: [river.clone(), river],
            turn_donk_sizes: None,
            river_donk_sizes: None,
            add_allin_threshold: self.add_allin_threshold,
            force_allin_threshold: self.force_allin_threshold,
            merging_threshold: self.merging_threshold,
        })
    }
}

/// The share of a uniform full range's weight the parsed range carries,
/// as a percent: sum of the range's per-combo weights over all 1,326
/// combos, divided by 1,326. Recorded as provenance in the meta sidecar
/// (the crate takes explicit weighted ranges, so unlike PLO there is no
/// sampling step — this is a description of the range itself).
pub fn range_coverage_pct(range: &Range) -> f64 {
    let raw = range.raw_data();
    if raw.is_empty() {
        return 0.0;
    }
    let total: f64 = raw.iter().map(|w| *w as f64).sum();
    100.0 * total / raw.len() as f64
}

fn opt_string(root: &JsonValue, key: &str) -> Result<Option<String>, String> {
    match root.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| format!("\"{key}\" must be a string")),
    }
}

fn req_number(root: &JsonValue, key: &str) -> Result<f64, String> {
    root.get(key)
        .and_then(|v| v.as_f64())
        .ok_or_else(|| format!("missing or non-numeric required field \"{key}\""))
}

fn opt_number(root: &JsonValue, key: &str) -> Option<f64> {
    root.get(key).and_then(|v| v.as_f64())
}

/// Chip amounts in the crate are `i32`; a spot value must be a positive
/// integer in range.
fn req_chips(root: &JsonValue, key: &str) -> Result<i32, String> {
    let v = req_number(root, key)?;
    if v.fract() != 0.0 || v < 1.0 || v > i32::MAX as f64 {
        return Err(format!(
            "\"{key}\" must be a positive integer chip amount, got {v}"
        ));
    }
    Ok(v as i32)
}

/// Parses the board from a string (`"As Kd 7c"`, `"AsKd7c"`) or an array
/// of card strings, into crate card ids in deal order.
fn parse_board(root: &JsonValue) -> Result<Vec<Card>, String> {
    let val = root
        .get("board")
        .ok_or_else(|| "missing required field \"board\"".to_string())?;
    let labels: Vec<String> = match val {
        JsonValue::String(s) => {
            if s.contains(char::is_whitespace) {
                s.split_whitespace().map(|t| t.to_string()).collect()
            } else {
                let bytes = s.as_bytes();
                if bytes.len() % 2 != 0 {
                    return Err(format!("\"board\" string \"{s}\" has odd length"));
                }
                bytes
                    .chunks(2)
                    .map(|pair| String::from_utf8_lossy(pair).into_owned())
                    .collect()
            }
        }
        JsonValue::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(
                    item.as_str()
                        .ok_or_else(|| "\"board\" array elements must be card strings".to_string())?
                        .to_string(),
                );
            }
            out
        }
        _ => return Err("\"board\" must be a string or array of card strings".to_string()),
    };
    if !(3..=5).contains(&labels.len()) {
        return Err(format!(
            "\"board\" must carry 3, 4, or 5 cards, got {}",
            labels.len()
        ));
    }
    let mut seen = [false; 52];
    let mut cards = Vec::with_capacity(labels.len());
    for label in &labels {
        let card = parse_card_label(label)
            .ok_or_else(|| format!("invalid card label \"{label}\" in \"board\""))?;
        if seen[card as usize] {
            return Err(format!("duplicate card \"{label}\" in \"board\""));
        }
        seen[card as usize] = true;
        cards.push(card);
    }
    Ok(cards)
}

fn parse_range_field(root: &JsonValue, key: &str) -> Result<(String, Range), String> {
    let s = root
        .get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing or non-string required field \"{key}\""))?;
    if s.trim().is_empty() {
        return Err(format!("\"{key}\" must not be empty"));
    }
    let range: Range = s
        .parse()
        .map_err(|e| format!("\"{key}\" is not a valid range string: {e}"))?;
    if range.is_empty() {
        return Err(format!("\"{key}\" parses to an empty range"));
    }
    Ok((s.to_string(), range))
}

fn parse_pct_list(value: Option<&JsonValue>, key: &str) -> Result<Option<Vec<f64>>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let arr = value
        .as_array()
        .ok_or_else(|| format!("\"{key}\" must be an array of numbers"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let n = item
            .as_f64()
            .ok_or_else(|| format!("\"{key}\" must contain numbers"))?;
        if !n.is_finite() || n <= 0.0 || n > 1000.0 {
            return Err(format!("\"{key}\" entries must be in (0, 1000], got {n}"));
        }
        out.push(n);
    }
    if out.is_empty() {
        return Err(format!("\"{key}\" must not be empty"));
    }
    Ok(Some(out))
}

fn parse_menu(root: &JsonValue, street_key: &str, street: usize) -> Result<StreetMenu, String> {
    let mut menu = StreetMenu::default_for_street(street);
    let Some(sizes) = root.get("bet_sizes") else {
        return Ok(menu);
    };
    let Some(street_val) = sizes.get(street_key) else {
        return Ok(menu);
    };
    if let Some(bets) = parse_pct_list(street_val.get("bet"), &format!("bet_sizes.{street_key}.bet"))? {
        menu.bet_pcts = bets;
    }
    if let Some(raises) =
        parse_pct_list(street_val.get("raise"), &format!("bet_sizes.{street_key}.raise"))?
    {
        menu.raise_pcts = raises;
    }
    if let Some(ai) = street_val.get("all_in") {
        match ai {
            JsonValue::Bool(b) => menu.all_in = *b,
            _ => return Err(format!("\"bet_sizes.{street_key}.all_in\" must be a boolean")),
        }
    }
    Ok(menu)
}

/// Parses and validates a spot document. `compressed_override` (from the
/// `NLHE_GEN_COMPRESSED` env var, resolved by the caller) wins over the
/// spot's own `compressed` field, which itself defaults to `true`.
pub fn parse_spot(input: &str, compressed_override: Option<bool>) -> Result<Spot, String> {
    let root = JsonValue::parse(input).map_err(|e| format!("invalid spot JSON: {e}"))?;

    let game = opt_string(&root, "game")?;
    match game.as_deref() {
        Some(g) if g.eq_ignore_ascii_case("nlhe") => {}
        Some(g) => return Err(format!("\"game\" must be \"nlhe\", got \"{g}\"")),
        None => return Err("missing required field \"game\" (must be \"nlhe\")".to_string()),
    }

    // Rake changes the crate's exploitability accounting (it switches to
    // a different formula branch); v1 of the generator is rake-free, like
    // the spike and the PLO catalog. Refuse a raked spot loudly rather
    // than solving a different game than the document describes.
    for key in ["rake_rate", "rake_cap"] {
        if let Some(v) = opt_number(&root, key) {
            if v != 0.0 {
                return Err(format!(
                    "\"{key}\" is not supported by nlhe-gen v1 (rake-free solves only)"
                ));
            }
        }
    }

    let board = parse_board(&root)?;
    let board_str = board
        .iter()
        .map(|c| crate::model::card_str(*c))
        .collect::<Vec<_>>()
        .join(" ");
    let (oop_range_str, oop_range) = parse_range_field(&root, "oop_range")?;
    let (ip_range_str, ip_range) = parse_range_field(&root, "ip_range")?;

    let target_exploitability_pct = opt_number(&root, "target_exploitability_pct")
        .or_else(|| opt_number(&root, "target_exploitability"))
        .unwrap_or(0.5);
    if !target_exploitability_pct.is_finite() || target_exploitability_pct < 0.0 {
        return Err(format!(
            "\"target_exploitability_pct\" must be a finite number >= 0, got {target_exploitability_pct}"
        ));
    }

    let max_iterations = opt_number(&root, "max_iterations")
        .or_else(|| opt_number(&root, "iterations"))
        .unwrap_or(100_000.0);
    if max_iterations.fract() != 0.0 || max_iterations < 1.0 || max_iterations > u32::MAX as f64 {
        return Err(format!(
            "\"max_iterations\" must be an integer in [1, {}], got {max_iterations}",
            u32::MAX
        ));
    }

    let check_every_f = opt_number(&root, "check_every").unwrap_or(10.0);
    if check_every_f.fract() != 0.0 || check_every_f < 1.0 {
        return Err(format!(
            "\"check_every\" must be a positive integer, got {check_every_f}"
        ));
    }

    let compressed = match compressed_override {
        Some(v) => v,
        None => match root.get("compressed") {
            None | Some(JsonValue::Null) => true,
            Some(JsonValue::Bool(b)) => *b,
            Some(_) => return Err("\"compressed\" must be a boolean".to_string()),
        },
    };

    let threshold = |key: &str, default: f64| -> Result<f64, String> {
        match opt_number(&root, key) {
            None => Ok(default),
            Some(v) if v.is_finite() && v >= 0.0 => Ok(v),
            Some(v) => Err(format!("\"{key}\" must be a finite number >= 0, got {v}")),
        }
    };

    Ok(Spot {
        name: opt_string(&root, "name")?,
        id: opt_string(&root, "id")?,
        spot_id: opt_string(&root, "spot_id")?,
        board_str,
        board,
        starting_pot: req_chips(&root, "starting_pot").or_else(|_| req_chips(&root, "pot"))?,
        effective_stack: req_chips(&root, "effective_stack")
            .or_else(|_| req_chips(&root, "stacks"))?,
        oop_range_str,
        ip_range_str,
        oop_range,
        ip_range,
        oop_range_set: opt_string(&root, "oop_range_set")?,
        ip_range_set: opt_string(&root, "ip_range_set")?,
        menus: [
            parse_menu(&root, "flop", 0)?,
            parse_menu(&root, "turn", 1)?,
            parse_menu(&root, "river", 2)?,
        ],
        target_exploitability_pct,
        max_iterations: max_iterations as u64,
        check_every: check_every_f as usize,
        compressed,
        add_allin_threshold: threshold("add_allin_threshold", 1.5)?,
        force_allin_threshold: threshold("force_allin_threshold", 0.15)?,
        merging_threshold: threshold("merging_threshold", 0.1)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_LIKE: &str = r#"{
        "game": "nlhe",
        "board": "As Kd 7c",
        "starting_pot": 55,
        "effective_stack": 972,
        "oop_range": "66+,A8s+,AJo+",
        "ip_range": "22+,A2s+,A9o+",
        "target_exploitability_pct": 0.5,
        "max_iterations": 1000
    }"#;

    #[test]
    fn parses_minimal_spot_with_house_defaults() {
        let spot = parse_spot(FIXTURE_LIKE, None).expect("parse");
        assert_eq!(spot.board_str, "As Kd 7c");
        assert_eq!(spot.start_street(), 0);
        assert_eq!(spot.starting_pot, 55);
        assert_eq!(spot.effective_stack, 972);
        assert!(spot.compressed, "compressed storage is the default");
        assert_eq!(spot.check_every, 10);
        assert_eq!(
            spot.menus[0],
            StreetMenu { bet_pcts: vec![33.0, 75.0], raise_pcts: vec![100.0], all_in: false }
        );
        assert_eq!(
            spot.menus[1],
            StreetMenu { bet_pcts: vec![50.0, 100.0], raise_pcts: vec![100.0], all_in: true }
        );
    }

    #[test]
    fn board_forms_and_streets() {
        let turn = parse_spot(
            &FIXTURE_LIKE.replace("As Kd 7c", "AsKd7c2d"),
            None,
        )
        .expect("concatenated turn board");
        assert_eq!(turn.board_str, "As Kd 7c 2d");
        assert_eq!(turn.start_street(), 1);
        assert_eq!(turn.dealt_turn(), Some(1)); // 2d = 4*0 + 1
        let river = parse_spot(
            &FIXTURE_LIKE.replace("\"As Kd 7c\"", "[\"As\", \"Kd\", \"7c\", \"2d\", \"Th\"]"),
            None,
        )
        .expect("array river board");
        assert_eq!(river.start_street(), 2);
        assert_eq!(river.dealt_river(), Some(34)); // Th = 4*8 + 2
    }

    #[test]
    fn rejects_bad_spots() {
        assert!(parse_spot(&FIXTURE_LIKE.replace("nlhe", "plo"), None).is_err());
        assert!(parse_spot(&FIXTURE_LIKE.replace("As Kd 7c", "As Kd As"), None).is_err());
        assert!(parse_spot(&FIXTURE_LIKE.replace("55", "55.5"), None).is_err());
        assert!(parse_spot(
            &FIXTURE_LIKE.replace("\"target_exploitability_pct\": 0.5", "\"rake_rate\": 0.05"),
            None
        )
        .is_err());
    }

    #[test]
    fn menu_override_and_env_compression_override() {
        let custom = FIXTURE_LIKE.replace(
            "\"target_exploitability_pct\": 0.5,",
            "\"bet_sizes\": {\"flop\": {\"bet\": [25, 125], \"raise\": [100], \"all_in\": true}}, \"target_exploitability_pct\": 0.5,",
        );
        let spot = parse_spot(&custom, Some(false)).expect("parse custom");
        assert_eq!(spot.menus[0].bet_pcts, vec![25.0, 125.0]);
        assert!(spot.menus[0].all_in);
        assert!(!spot.compressed, "env override wins over the default");
        let options = spot.menus[0].bet_size_options().expect("options build");
        assert_eq!(options.bet.len(), 3, "25%, 125%, all-in");
    }

    #[test]
    fn pct_formatting_matches_crate_grammar() {
        assert_eq!(fmt_pct(33.0), "33%");
        assert_eq!(fmt_pct(33.5), "33.5%");
        assert_eq!(fmt_pct(125.25), "125.25%");
    }
}
