//! Pure helpers for `nlhe-gen`: card rendering, action label/token mapping,
//! and the exploitability-report math that translates the postflop-solver
//! crate's bias-subtracted EV pair into our house `ExploitabilityReport`
//! shape (see `plo-solve`'s `br.rs` for the definitions being matched).

use std::time::{SystemTime, UNIX_EPOCH};

use postflop_solver::{Action, Card};

/// Rank characters by crate rank index (0 = deuce .. 12 = ace).
pub const RANK_CHARS: &[u8; 13] = b"23456789TJQKA";
/// Suit characters by crate suit index (0 = club, 1 = diamond, 2 = heart,
/// 3 = spade) — the crate's `card_to_string` convention, which is also our
/// document convention (`"As"`, `"Kd"`, `"7c"`).
pub const SUIT_CHARS: &[u8; 4] = b"cdhs";

/// Renders one crate card the way our solve documents render cards.
pub fn card_str(card: Card) -> String {
    let rank = RANK_CHARS[(card / 4) as usize] as char;
    let suit = SUIT_CHARS[(card % 4) as usize] as char;
    let mut s = String::with_capacity(2);
    s.push(rank);
    s.push(suit);
    s
}

/// Parses one two-character card label (`"As"`, `"kd"` tolerated on suit
/// case) into a crate card id (`4 * rank + suit`). Returns `None` for
/// anything that is not exactly one rank char + one suit char.
pub fn parse_card_label(label: &str) -> Option<Card> {
    let bytes = label.as_bytes();
    if bytes.len() != 2 {
        return None;
    }
    let rank = RANK_CHARS.iter().position(|&r| r == bytes[0])? as u8;
    let suit = SUIT_CHARS
        .iter()
        .position(|&s| s == bytes[1].to_ascii_lowercase())? as u8;
    Some(rank * 4 + suit)
}

/// Renders a two-card combo the way our documents key combos: the higher
/// card first (the crate's `hole_to_string` order), space-separated
/// (`"As Kd"`) — the UI splits combo keys on spaces.
pub fn combo_str(card1: Card, card2: Card) -> String {
    let (hi, lo) = if card1 >= card2 {
        (card1, card2)
    } else {
        (card2, card1)
    };
    format!("{} {}", card_str(hi), card_str(lo))
}

/// Maps a crate action to our document's (label, history token) pair,
/// using the exact vocabulary the UI's `actionToken` understands
/// (ui/src/lib/solveTree.ts mirrors `plo-solve` game.rs):
/// Check->X, Fold->F, Call->C, Bet(n)->B(n), BetAllIn(n)->BAI(n),
/// Raise(n)->R(n), RaiseAllIn(n)->RAI(n).
///
/// The crate has a single `AllIn(amount)` variant; whether it is a bet or
/// a raise depends on whether the player is facing a bet, which the
/// caller supplies as `to_call` (the amount the player must call before
/// acting, in chips, on the current street).
pub fn action_label_token(action: &Action, to_call: i32) -> (String, String) {
    match action {
        Action::Check => ("Check".to_string(), "X".to_string()),
        Action::Fold => ("Fold".to_string(), "F".to_string()),
        Action::Call => ("Call".to_string(), "C".to_string()),
        Action::Bet(amount) => (format!("Bet({amount})"), format!("B({amount})")),
        Action::Raise(amount) => (format!("Raise({amount})"), format!("R({amount})")),
        Action::AllIn(amount) => {
            if to_call > 0 {
                (
                    format!("RaiseAllIn({amount})"),
                    format!("RAI({amount})"),
                )
            } else {
                (format!("BetAllIn({amount})"), format!("BAI({amount})"))
            }
        }
        Action::None | Action::Chance(_) => {
            unreachable!("not a decision-node action: {action:?}")
        }
    }
}

/// Our house exploitability report (same fields, same definitions as
/// `plo_solve::ExploitabilityReport`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExplReport {
    /// (eps_OOP + eps_IP) as % of the starting pot.
    pub nash_distance_pct: f64,
    /// eps_OOP + eps_IP, in chips.
    pub nash_distance_chips: f64,
    /// Mean per-player exploitability as % of the starting pot.
    pub mean_exploitability_pct: f64,
    /// Mean per-player exploitability in chips.
    pub mean_exploitability_chips: f64,
    /// OOP's best-response gain in chips (BR_EV - strategy EV).
    pub oop_exploitability_chips: f64,
    /// IP's best-response gain in chips.
    pub ip_exploitability_chips: f64,
    /// OOP's EV in chips playing an exact best response.
    pub oop_br_ev: f64,
    /// IP's EV in chips playing an exact best response.
    pub ip_br_ev: f64,
    /// OOP's EV in chips under the solved strategy.
    pub oop_strategy_ev: f64,
    /// IP's EV in chips under the solved strategy.
    pub ip_strategy_ev: f64,
}

/// Builds the house report from the crate's two exact evaluators.
///
/// `compute_mes_ev` and `compute_current_ev` both return per-player EVs
/// with the (starting pot)/2 bias subtracted (documented crate behaviour:
/// it makes the pair zero-sum). The bias cancels in every gain, so the
/// per-player exploitabilities are exact as computed here; the +pot/2
/// shift on the absolute EVs restores our convention that the two
/// strategy EVs sum to the starting pot (the same convention the root
/// `expected_values` extraction already follows — the spike verified
/// OOP 29.799 + IP 25.201 = 55.000 on the fixture spot).
pub fn expl_report(mes_ev: [f32; 2], current_ev: [f32; 2], starting_pot: f64) -> ExplReport {
    let half = starting_pot / 2.0;
    let oop_br_ev = mes_ev[0] as f64 + half;
    let ip_br_ev = mes_ev[1] as f64 + half;
    let oop_strategy_ev = current_ev[0] as f64 + half;
    let ip_strategy_ev = current_ev[1] as f64 + half;
    let oop_exploitability_chips = (oop_br_ev - oop_strategy_ev).max(0.0);
    let ip_exploitability_chips = (ip_br_ev - ip_strategy_ev).max(0.0);
    let nash_distance_chips = oop_exploitability_chips + ip_exploitability_chips;
    let mean_exploitability_chips = 0.5 * nash_distance_chips;
    ExplReport {
        nash_distance_pct: 100.0 * nash_distance_chips / starting_pot,
        nash_distance_chips,
        mean_exploitability_pct: 100.0 * mean_exploitability_chips / starting_pot,
        mean_exploitability_chips,
        oop_exploitability_chips,
        ip_exploitability_chips,
        oop_br_ev,
        ip_br_ev,
        oop_strategy_ev,
        ip_strategy_ev,
    }
}

/// Formats a float the way `plo-solve`'s json.rs formats document floats
/// (fixed six decimals).
pub fn fmt_f6(v: f64) -> String {
    format!("{v:.6}")
}

/// Formats one action EV the way `plo-solve`'s json.rs does (issue #8
/// precision discipline): three decimals, with values that round to zero
/// canonicalised to `0.000` so the payload never carries `-0.000`.
pub fn fmt_action_ev(v: f64) -> String {
    let v = if v.abs() < 0.0005 { 0.0 } else { v };
    format!("{v:.3}")
}

/// Current time as an ISO 8601 UTC string (`2026-12-01T13:24:00Z`), the
/// shape the API writes into meta sidecars as `finished_at`. Implemented
/// by hand (civil-from-days) to keep the crate dependency-free.
pub fn iso8601_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    iso8601_from_unix(secs)
}

fn iso8601_from_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    // Howard Hinnant's civil-from-days algorithm (public domain).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_round_trip_matches_crate_convention() {
        assert_eq!(card_str(0), "2c");
        assert_eq!(card_str(5), "3d");
        assert_eq!(card_str(51), "As");
        assert_eq!(parse_card_label("As"), Some(51));
        assert_eq!(parse_card_label("Kd"), Some(45));
        assert_eq!(parse_card_label("7c"), Some(20));
        assert_eq!(parse_card_label("10s"), None);
        assert_eq!(parse_card_label("Ax"), None);
        for id in 0..52u8 {
            assert_eq!(parse_card_label(&card_str(id)), Some(id));
        }
    }

    #[test]
    fn combo_renders_high_card_first() {
        // As = 51, Kd = 45, 2c = 0.
        assert_eq!(combo_str(45, 51), "As Kd");
        assert_eq!(combo_str(51, 45), "As Kd");
        assert_eq!(combo_str(0, 51), "As 2c");
    }

    #[test]
    fn action_labels_match_ui_vocabulary() {
        assert_eq!(
            action_label_token(&Action::Check, 0),
            ("Check".to_string(), "X".to_string())
        );
        assert_eq!(
            action_label_token(&Action::Bet(75), 0),
            ("Bet(75)".to_string(), "B(75)".to_string())
        );
        assert_eq!(
            action_label_token(&Action::Raise(225), 75),
            ("Raise(225)".to_string(), "R(225)".to_string())
        );
        // The same crate AllIn is a bet when facing nothing, a raise when
        // facing a bet.
        assert_eq!(
            action_label_token(&Action::AllIn(972), 0),
            ("BetAllIn(972)".to_string(), "BAI(972)".to_string())
        );
        assert_eq!(
            action_label_token(&Action::AllIn(972), 50),
            ("RaiseAllIn(972)".to_string(), "RAI(972)".to_string())
        );
    }

    #[test]
    fn expl_report_recovers_house_definitions() {
        // Fixture-shaped numbers: pot 55, strategy EVs 29.8 / 25.2 (sum =
        // pot), BR EVs 30.1 / 25.5. The crate hands us the bias-subtracted
        // pair (subtract 27.5 from every absolute EV).
        let report = expl_report([30.1 - 27.5, 25.5 - 27.5], [29.8 - 27.5, 25.2 - 27.5], 55.0);
        assert!((report.oop_strategy_ev - 29.8).abs() < 1e-6);
        assert!((report.ip_strategy_ev - 25.2).abs() < 1e-6);
        assert!((report.oop_br_ev - 30.1).abs() < 1e-6);
        // Derived quantities are differences of f32-recovered values: tolerance is a few f32 ulps at this magnitude (1 ulp at 30 = 1.9e-6); still ~500x tighter than the 0.5% working target.
        assert!((report.oop_exploitability_chips - 0.3).abs() < 1e-5);
        assert!((report.ip_exploitability_chips - 0.3).abs() < 1e-5);
        assert!((report.nash_distance_chips - 0.6).abs() < 1e-5);
        assert!((report.mean_exploitability_chips - 0.3).abs() < 1e-5);
        assert!((report.nash_distance_pct - 100.0 * 0.6 / 55.0).abs() < 1e-5);
    }

    #[test]
    fn expl_report_clamps_float_noise_below_zero() {
        // A perfectly solved game can price a best response a hair under
        // the strategy EV for one player while the other still gains;
        // the negative side clamps at zero (br.rs does .max(0)).
        let report = expl_report([0.0, 0.0], [0.001, -0.001], 100.0);
        assert_eq!(report.oop_exploitability_chips, 0.0);
        assert!((report.ip_exploitability_chips - 0.001).abs() < 1e-9);
        assert!((report.nash_distance_chips - 0.001).abs() < 1e-9);
    }

    #[test]
    fn iso8601_known_instants() {
        assert_eq!(iso8601_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601_from_unix(1_767_225_600), "2026-01-01T00:00:00Z");
        assert_eq!(iso8601_from_unix(1_767_312_061), "2026-01-02T00:01:01Z");
    }

    #[test]
    fn action_ev_format_canonicalises_negative_zero() {
        assert_eq!(fmt_action_ev(-0.0004), "0.000");
        assert_eq!(fmt_action_ev(12.34567), "12.346");
        assert_eq!(fmt_action_ev(-2.5), "-2.500");
    }
}
