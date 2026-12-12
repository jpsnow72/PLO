//! `plo-solve` — Heads-up Pot Limit Omaha river solver (E2), turn solver with chance
//! nodes (E3, [`turn`]), and flop solver with flop-street card bucketing (E4,
//! [`buckets`] + [`flop`]), all using Discounted CFR, plus independent
//! best-response exploitability checkers (`br.rs`), plus the constructed
//! preflop range builder ([`ranges`], methods `constructed-equity-v1` and
//! `constructed-equity-v1.1` continuation sets). Turn/flop traversals fork
//! at chance nodes across worker threads (E5a, [`parallel`]) with
//! bit-identical results at any thread count.

pub mod action_ev;
pub mod br;
pub mod buckets;
pub mod ranges;
pub mod cfr;
pub mod checkpoint;
pub mod flop;
pub mod game;
pub mod json;
pub mod locks;
pub mod mem;
pub mod parallel;
pub mod progress;
pub mod turn;
pub mod writeguard;

pub use action_ev::{
    compute_action_evs_flop, compute_action_evs_river, compute_action_evs_turn, FlopActionEvs,
    NodeActionEvs,
};
pub use br::{
    compute_exploitability, compute_exploitability_flop, compute_exploitability_turn,
    ExploitabilityReport,
};
pub use buckets::{
    assign_buckets, assign_buckets_both, combo_features, BucketAssignment, ComboFeatures,
    FEATURE_DIMS,
};
pub use cfr::{solve_river, solve_river_with_checkpoint, ComboEv, DcfrConfig, NodeStrategy, SolveResult};
pub use checkpoint::{
    canonical_spot_hash, load_checkpoint, save_checkpoint, spot_config_hash, validate_sections,
    CheckpointData, CheckpointDriver, CheckpointError, CheckpointSection, CheckpointSettings,
    CheckpointStreet, CHECKPOINT_FORMAT_VERSION,
};
pub use flop::{
    expand_bucket_strategies, solve_flop, solve_flop_with_checkpoint, solve_flop_with_threads,
    BucketConfig, FlopChild, FlopDecisionNode, FlopGame, FlopNode, FlopSolveResult, FlopSpot,
    FlopSubtree, FlopSubtreeGroup, STOP_CHECK_EVERY, TURN_CARD_DEAL_PROB,
};
pub use game::{
    compute_pot_limit_bounds, legal_bet_sizes, legal_raise_sizes, Action, DecisionNode, Node,
    NodeId, Player, PotLimitBounds, RiverGame, RiverSpot, SolveError, TerminalNode, TreeConfig,
    CHIP_EPS,
};
pub use locks::{
    resolve_locks_flop, resolve_locks_river, resolve_locks_turn, validate_locks_flop,
    validate_locks_river, validate_locks_turn, FlopLockPlan, NodeLock, LOCK_SUM_TOLERANCE,
};
pub use json::{
    estimate_flop_result_bytes, format_flop_solve_result_json, format_flop_solve_result_json_to,
    format_multiway_equity_result_json, format_solve_result_json, format_turn_solve_result_json,
    parse_flop_spot_json, parse_multiway_equity_request_json, parse_spot_json,
    parse_turn_spot_json, run_multiway_equity_request, JsonValue, MultiwayEquityRequest,
    MultiwayModeRequest,
};
pub use mem::{current_rss_mb, phase_rss};
pub use writeguard::{
    write_file_atomic, write_result_file, write_result_file_streaming,
    RESERVE_BYTES as WRITE_RESERVE_BYTES,
};
pub use turn::{
    solve_turn, solve_turn_with_checkpoint, solve_turn_with_threads, ChanceNode, Street,
    TurnDecisionNode, TurnGame, TurnNode, TurnSolveResult, TurnSpot, RIVER_DEAL_PROB,
};
