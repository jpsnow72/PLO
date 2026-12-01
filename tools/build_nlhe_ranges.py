#!/usr/bin/env python3
"""Build the constructed NLHE preflop range sets (method
``constructed-equity-nlhe-v1``), mirroring the PLO ``constructed-equity-v1``
hybrid: score every hand class from exact card features plus seeded Monte
Carlo equities, rank, and fit per-position totals to published totals-level
anchors.  The emitted sets are CONSTRUCTED ranges — never solver output,
never GTO — and every document says so.

Only numpy + the standard library are used.  Generation is deterministic
for a fixed config (single seeded generator, fixed call sequence).

Outputs (under ``data/preflop-nlhe/``):
  * ``class-table.json`` — the 169 classes with multiplicities, features,
    equity passes and scores.
  * ``sets/constructed-nlhe-v1-6max-*.json`` — per-class action maps.
  * ``index.json`` — the set index, mirroring ``data/preflop/index.json``.

``--check`` re-reads the emitted files, recomputes every set's totals from
its emitted hands, and asserts they match the config anchors (within 1pp;
fitted sets match to rounding).
"""

from __future__ import annotations

import argparse
import hashlib
import itertools
import json
import sys
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parents[1]
DATA_DIR = ROOT / "data" / "preflop-nlhe"
RANKS = "23456789TJQKA"  # index 0..12 -> value 2..14
SUITS = "cdhs"

# ---------------------------------------------------------------------------
# Hand classes: 13 pairs + 78 suited + 78 offsuit = 169; 1,326 combos.
# ---------------------------------------------------------------------------


def class_label(r1: int, r2: int, kind: str) -> str:
    """r1 >= r2 are rank values 2..14; kind in {'pair','s','o'}."""
    a, b = RANKS[r1 - 2], RANKS[r2 - 2]
    if kind == "pair":
        return f"{a}{b}"
    return f"{a}{b}{kind}"


def enumerate_classes() -> list[dict]:
    classes: list[dict] = []
    for hi in range(14, 1, -1):
        label = class_label(hi, hi, "pair")
        combos = [(a, b) for a in range(4) for b in range(a + 1, 4)]
        classes.append({
            "hand": label, "kind": "pair", "hi": hi, "lo": hi,
            "combos": [(f"{RANKS[hi-2]}{SUITS[a]}", f"{RANKS[hi-2]}{SUITS[b]}")
                       for a, b in combos],
        })
    for hi in range(14, 1, -1):
        for lo in range(hi - 1, 1, -1):
            for kind, mult in (("s", 4), ("o", 12)):
                combos = []
                if kind == "s":
                    for s in range(4):
                        combos.append((f"{RANKS[hi-2]}{SUITS[s]}",
                                       f"{RANKS[lo-2]}{SUITS[s]}"))
                else:
                    for s1 in range(4):
                        for s2 in range(4):
                            if s1 != s2:
                                combos.append((f"{RANKS[hi-2]}{SUITS[s1]}",
                                               f"{RANKS[lo-2]}{SUITS[s2]}"))
                assert len(combos) == mult
                classes.append({
                    "hand": class_label(hi, lo, kind), "kind": kind,
                    "hi": hi, "lo": lo, "combos": combos,
                })
    classes.sort(key=lambda c: c["hand"])
    total = sum(len(c["combos"]) for c in classes)
    assert len(classes) == 169 and total == 1326, (len(classes), total)
    return classes


def card_id(label: str) -> int:
    """Card id: rank index * 4 + suit index (suit order c,d,h,s)."""
    return RANKS.index(label[0]) * 4 + SUITS.index(label[1])


# ---------------------------------------------------------------------------
# Vectorised 7-card evaluator (numpy).  Score packs category and tiebreak
# ranks into one int64; larger is stronger.  Validated against a slow
# reference evaluator in _selftest().
# ---------------------------------------------------------------------------


def eval7(cards: np.ndarray) -> np.ndarray:
    """cards: (N,7) int array of card ids -> (N,) int64 scores."""
    n = cards.shape[0]
    ranks = cards // 4 + 2          # values 2..14
    suits = cards % 4
    ar = np.arange(13)
    cnt = (ranks[:, :, None] == (ar + 2)[None, None, :]).sum(axis=1)  # (N,13)
    scnt = (suits[:, :, None] == np.arange(4)[None, None, :]).sum(axis=1)
    flush_suit = np.where((scnt >= 5).any(axis=1), np.argmax(scnt, axis=1), -1)
    has_flush = flush_suit >= 0

    def straight_high(rank_present: np.ndarray) -> np.ndarray:
        # rank_present: (N,13) bool for values 2..14.  Add wheel: ace as 1.
        pres = np.concatenate(
            [rank_present[:, 12:13], rank_present], axis=1)  # idx0=wheel A,1..13=2..A
        high = np.zeros(rank_present.shape[0], dtype=np.int64)
        for top in range(14, 4, -1):  # window top value 14..6, then wheel=5
            idx = top - 1  # pres index of value `top` is top-1 (value v -> idx v-1)
            win = pres[:, idx - 4:idx + 1].all(axis=1)
            high = np.where((high == 0) & win, top, high)
        wheel = pres[:, 0:5].all(axis=1)
        high = np.where((high == 0) & wheel, 5, high)
        return high

    st_high = straight_high(cnt > 0)
    # Straight flush: straight within the flush suit.
    sf_high = np.zeros(n, dtype=np.int64)
    if has_flush.any():
        franks = np.where(suits == flush_suit[:, None], ranks, 0)
        fpres = (franks[:, :, None] == (ar + 2)[None, None, :]).any(axis=1)
        sf_high = np.where(has_flush, straight_high(fpres), 0)

    # Tiebreak order for pair-based categories: ranks by (count, value) desc,
    # each repeated by its count; take the first five.
    key = cnt * 16 + (ar + 2)[None, :]
    order = np.argsort(-key, axis=1)                     # (N,13) rank idx desc
    ordered_vals = np.take_along_axis(
        np.broadcast_to((ar + 2)[None, :], (n, 13)), order, axis=1)
    ordered_cnts = np.take_along_axis(cnt, order, axis=1)
    cumcnt = np.cumsum(ordered_cnts, axis=1)
    seq = np.empty((n, 7), dtype=np.int64)
    for j in range(7):
        idx = np.argmax(cumcnt > j, axis=1)
        seq[:, j] = ordered_vals[np.arange(n), idx]
    tb_grouped = seq[:, :5]
    # Flush / high-card tiebreak: five highest ranks (flush suit only for flush).
    tb_flush = np.sort(np.where(suits == flush_suit[:, None], ranks, 0),
                       axis=1)[:, ::-1][:, :5]
    tb_top = np.sort(ranks, axis=1)[:, ::-1][:, :5]

    max_cnt = cnt.max(axis=1)
    n_trips = (cnt == 3).sum(axis=1)
    n_pairs = (cnt == 2).sum(axis=1)
    cat = np.zeros(n, dtype=np.int64)
    tb = tb_top.copy()
    # Assign from weakest to strongest so stronger categories overwrite.
    cat = np.where(n_pairs == 1, 1, cat)
    tb = np.where((n_pairs == 1)[:, None], tb_grouped, tb)
    two_pair = n_pairs >= 2
    cat = np.where(two_pair, 2, cat)
    tb = np.where(two_pair[:, None], tb_grouped, tb)
    if two_pair.any():
        # Three-pair hands: the kicker is the best card outside the two
        # highest pairs (may be the odd card, not the third pair's rank).
        key2 = (cnt == 2) * 100 + (ar + 2)[None, :]
        order2 = np.argsort(-key2, axis=1)
        p_idx = order2[:, :2]
        p_vals = np.take_along_axis(
            np.broadcast_to((ar + 2)[None, :], (n, 13)), p_idx, axis=1)
        excluded = np.zeros((n, 13), dtype=bool)
        excluded[np.arange(n)[:, None], p_idx] = True
        kicker = np.max(np.where((cnt > 0) & ~excluded, (ar + 2)[None, :], 0),
                        axis=1)
        tb_2p = np.stack([p_vals[:, 0], p_vals[:, 0], p_vals[:, 1],
                          p_vals[:, 1], kicker], axis=1)
        tb = np.where(two_pair[:, None], tb_2p, tb)
    trips = (max_cnt == 3) & (n_pairs == 0) & (n_trips == 1)
    cat = np.where(trips, 3, cat)
    tb = np.where(trips[:, None], tb_grouped, tb)
    straight = (st_high > 0) & (sf_high == 0)
    cat = np.where(straight, 4, cat)
    tb = np.where(straight[:, None],
                  np.concatenate([st_high[:, None], np.zeros((n, 4), dtype=np.int64)], axis=1), tb)
    flush = has_flush & (sf_high == 0)
    cat = np.where(flush, 5, cat)
    tb = np.where(flush[:, None], tb_flush, tb)
    full = (n_trips >= 1) & ((n_pairs >= 1) | (n_trips >= 2))
    cat = np.where(full, 6, cat)
    tb = np.where(full[:, None], tb_grouped, tb)
    quads = max_cnt == 4
    cat = np.where(quads, 7, cat)
    tb = np.where(quads[:, None], tb_grouped, tb)
    sflush = sf_high > 0
    cat = np.where(sflush, 8, cat)
    tb = np.where(sflush[:, None],
                  np.concatenate([sf_high[:, None], np.zeros((n, 4), dtype=np.int64)], axis=1), tb)

    score = cat << 20
    for i in range(5):
        score |= tb[:, i].astype(np.int64) << (16 - 4 * i)
    return score


def _eval7_slow(cards: list[int]) -> int:
    """Reference evaluator (itertools), used only by the self-test."""
    def eval5(cs: list[int]) -> int:
        ranks = sorted((c // 4 + 2 for c in cs), reverse=True)
        suits = [c % 4 for c in cs]
        flush = len(set(suits)) == 1
        uniq = sorted(set(ranks), reverse=True)
        straight_high = 0
        if len(uniq) == 5:
            if uniq[0] - uniq[4] == 4:
                straight_high = uniq[0]
            elif uniq == [14, 5, 4, 3, 2]:
                straight_high = 5
        counts = sorted(((ranks.count(r), r) for r in set(ranks)), reverse=True)
        groups = [r for c, r in counts for _ in range(c)]
        if straight_high and flush:
            cat, tb = 8, [straight_high]
        elif counts[0][0] == 4:
            cat, tb = 7, groups
        elif counts[0][0] == 3 and counts[1][0] == 2:
            cat, tb = 6, groups
        elif flush:
            cat, tb = 5, ranks
        elif straight_high:
            cat, tb = 4, [straight_high]
        elif counts[0][0] == 3:
            cat, tb = 3, groups
        elif counts[0][0] == 2 and counts[1][0] == 2:
            cat, tb = 2, groups
        elif counts[0][0] == 2:
            cat, tb = 1, groups
        else:
            cat, tb = 0, ranks
        tb = (tb + [0] * 5)[:5]
        score = cat << 20
        for i in range(5):
            score |= tb[i] << (16 - 4 * i)
        return score
    return max(eval5(list(c)) for c in itertools.combinations(cards, 5))


def _selftest() -> None:
    rng = np.random.default_rng(7)
    hands = np.stack([rng.choice(52, size=7, replace=False)
                      for _ in range(3000)])
    fast = eval7(hands)
    slow = np.array([_eval7_slow([int(c) for c in h]) for h in hands])
    assert (fast == slow).all(), "vectorised evaluator disagrees with reference"
    # Known ordering spot checks.
    royal = np.array([[card_id(c) for c in ("As", "Ks", "Qs", "Js", "Ts", "2c", "3d")]])
    quads = np.array([[card_id(c) for c in ("Ac", "Ad", "Ah", "As", "Kc", "2d", "3h")]])
    assert eval7(royal)[0] > eval7(quads)[0]


# ---------------------------------------------------------------------------
# Monte Carlo equity passes.
# ---------------------------------------------------------------------------

ALL_COMBOS: list[tuple[int, int]] = [
    (a, b) for a in range(52) for b in range(a + 1, 52)
]
COMBO_CLASS = np.zeros(len(ALL_COMBOS), dtype=np.int64)
COMBO_CARDS = np.array(ALL_COMBOS, dtype=np.int64)


def _init_combo_class(classes: list[dict]) -> None:
    lookup = {}
    for idx, cls in enumerate(classes):
        for c1, c2 in cls["combos"]:
            lookup[tuple(sorted((card_id(c1), card_id(c2))))] = idx
    for i, combo in enumerate(ALL_COMBOS):
        COMBO_CLASS[i] = lookup[combo]


def _showdown(rng: np.random.Generator, hero: np.ndarray,
              opp: np.ndarray) -> np.ndarray:
    """hero/opp: (N,2) card ids, disjoint per row.  Returns equity per row."""
    n = hero.shape[0]
    keys = rng.random((n, 52))
    keys[np.arange(n)[:, None], hero] = -1.0
    keys[np.arange(n)[:, None], opp] = -1.0
    board = np.argsort(keys, axis=1)[:, 4:9]
    hero7 = np.concatenate([hero, board], axis=1)
    opp7 = np.concatenate([opp, board], axis=1)
    hs, os_ = eval7(hero7), eval7(opp7)
    return (hs > os_).astype(np.float64) + 0.5 * (hs == os_)


def equity_vs_random(rng, hero_combo_idx: np.ndarray, trials: int) -> float:
    n = trials
    hero = COMBO_CARDS[hero_combo_idx]
    keys = rng.random((n, 52))
    keys[np.arange(n)[:, None], hero] = -1.0
    rest = np.argsort(keys, axis=1)[:, 2:4]
    return float(_showdown(rng, hero, rest).mean())


def equity_vs_range(rng, hero_combo_idx: np.ndarray,
                    opp_weights: np.ndarray, trials: int) -> float:
    """opp_weights: per-combo sampling weights (0 for impossible combos is
    handled by rejection against the hero's cards)."""
    n = trials
    hero = COMBO_CARDS[hero_combo_idx]
    cdf = np.cumsum(opp_weights)
    cdf = cdf / cdf[-1]
    opp = np.empty((n, 2), dtype=np.int64)
    rows = np.arange(n)
    pending = np.ones(n, dtype=bool)
    while pending.any():
        idxs = np.where(pending)[0]
        picks = np.searchsorted(cdf, rng.random(len(idxs)))
        cand = COMBO_CARDS[picks]
        clash = ((cand[:, 0:1] == hero[idxs]).any(axis=1)
                 | (cand[:, 1:2] == hero[idxs]).any(axis=1))
        ok = idxs[~clash]
        opp[ok] = cand[~clash]
        pending[ok] = False
    return float(_showdown(rng, hero, opp).mean())


def class_equities(rng, classes: list[dict], mode: str,
                   opp_weights: np.ndarray | None, trials: int) -> list[float]:
    """One equity value per class: hero combos sampled uniformly from the
    class, so suit-specific effects average inside the class."""
    combo_idx_by_class: list[np.ndarray] = []
    lookup = {combo: i for i, combo in enumerate(ALL_COMBOS)}
    for cls in classes:
        combo_idx_by_class.append(np.array(
            [lookup[tuple(sorted((card_id(a), card_id(b))))]
             for a, b in cls["combos"]], dtype=np.int64))
    out = []
    for ci, idxs in enumerate(combo_idx_by_class):
        hero_idx = idxs[rng.integers(0, len(idxs), size=trials)]
        if mode == "random":
            out.append(equity_vs_random(rng, hero_idx, trials))
        else:
            out.append(equity_vs_range(rng, hero_idx, opp_weights, trials))
    return out


# ---------------------------------------------------------------------------
# Features and scoring (PLO v1 weights and component shapes).
# ---------------------------------------------------------------------------


def features(cls: dict, cfg: dict) -> dict:
    hi, lo, kind = cls["hi"], cls["lo"], cls["kind"]
    f = cfg["features"]
    if kind == "pair":
        pair_c = 0.5 + 0.5 * (hi / 14)
        # Neutral midpoints, not zeros: in PLO a pair class still carried
        # suit/run structure from its other two cards, so the v1 blend
        # never zeroed both slots; a 2-card pair IS the whole hand, and
        # zeroing both would bury every low pair below trash suited
        # connectors (observed in the first generation pass: 22 folded
        # on the button while 32s raised).
        suit_c, conn_c = 0.5, 0.5
    else:
        pair_c = 0.0
        suit_c = f["suitedness_suited"] if kind == "s" else f["suitedness_offsuit"]
        gap = hi - lo
        if lo == 2 and hi == 14:
            gap = 4  # wheel: A-2 plays as a 4-gap low connected hand
        elif hi == 14:
            gap = min(gap, 15 - lo)  # ace-low distance for A-x
        conn_c = {1: 1.0, 2: 0.8, 3: 0.6, 4: 0.4}.get(gap, 0.15)
    high_c = 0.6 * (hi / 14) + 0.4 * ((hi + lo) / 28)
    return {
        "pair_component": round(pair_c, 6),
        "suitedness_component": round(suit_c, 6),
        "connectedness_component": round(conn_c, 6),
        "high_card_component": round(high_c, 6),
    }


def score(eq_r: float, eq_ref: float, feats: dict, cfg: dict) -> float:
    w = cfg["score_weights"]
    return (w["eq_random"] * eq_r + w["eq_reference"] * eq_ref
            + w["pair"] * feats["pair_component"]
            + w["suitedness"] * feats["suitedness_component"]
            + w["connectedness"] * feats["connectedness_component"]
            + w["high_card"] * feats["high_card_component"])


# ---------------------------------------------------------------------------
# Selection: rank by score, fit a target combo-mass % with the PLO v1
# linear ramp + deterministic residual correction.
# ---------------------------------------------------------------------------


def fit_slice(ranked: list[tuple[float, str, int]], target_pct: float,
              ramp_pp: float) -> dict[str, float]:
    """ranked: (score, label, multiplicity) best-first.  Returns label ->
    frequency in [0,1] whose combo-weighted total matches target_pct of
    1,326 combos."""
    total = 1326.0
    target = target_pct / 100.0 * total
    freq: dict[str, float] = {}
    cum = 0.0
    for _s, label, mult in ranked:
        if cum >= target + ramp_pp / 100.0 * total:
            freq[label] = 0.0
            continue
        centre = cum + mult / 2.0
        lo_m, hi_m = target - ramp_pp / 100.0 * total, target + ramp_pp / 100.0 * total
        if centre <= lo_m:
            f = 1.0
        elif centre >= hi_m:
            f = 0.0
        else:
            f = (hi_m - centre) / (hi_m - lo_m)
        freq[label] = f
        cum += mult
    # Residual correction on the boundary class (the one with 0 < f < 1
    # closest to the target mass), falling back to the last positive class.
    achieved = sum(freq[label] * mult for _s, label, mult in ranked)
    resid = target - achieved
    if abs(resid) > 1e-9:
        cands = [(abs(freq[label] - 0.5), label, mult)
                 for _s, label, mult in ranked if 0.0 < freq[label] < 1.0]
        if not cands:
            cands = [(0.0, label, mult) for _s, label, mult in ranked
                     if freq[label] > 0.0][-1:]
        cands.sort()
        _d, label, mult = cands[0]
        freq[label] = min(1.0, max(0.0, freq[label] + resid / mult))
    return freq


def range_string(freq_by_class: dict[str, float],
                 classes_by_label: dict[str, dict]) -> str:
    """Pio-style weighted range string from per-class frequencies: plain
    token at weight 1, ``token:weight`` below it, zero-weight omitted.
    Deterministic order: weight desc, then label."""
    items = [(f, label) for label, f in freq_by_class.items() if f > 0.0005]
    items.sort(key=lambda t: (-t[0], t[1]))
    parts = []
    for f, label in items:
        parts.append(label if f >= 0.9995 else f"{label}:{round(f, 4):g}")
    return ",".join(parts)


def weighted_freq(classes: list[dict], freq: dict[str, float]) -> np.ndarray:
    """Per-combo weights (for sampling an opposing range)."""
    w = np.zeros(len(ALL_COMBOS))
    for ci, cls in enumerate(classes):
        f = freq.get(cls["hand"], 0.0)
        if f > 0:
            w[COMBO_CLASS == ci] = f
    return w


# ---------------------------------------------------------------------------
# Set definitions.
# ---------------------------------------------------------------------------

POS_SLUG = {"BTN": "btn", "CO": "co", "SB": "sb", "BB": "bb"}


def set_id(slug: str) -> str:
    return f"constructed-nlhe-v1-6max-{slug}"


def build_all(cfg: dict) -> tuple[list[dict], list[dict], dict]:
    _selftest()
    classes = enumerate_classes()
    _init_combo_class(classes)
    by_label = {c["hand"]: c for c in classes}
    rng = np.random.default_rng(cfg["seed"])
    mc = cfg["mc"]

    feats = {c["hand"]: features(c, cfg) for c in classes}
    eq_random = class_equities(rng, classes, "random", None,
                               mc["samples_vs_random"])
    # Reference range: top 25% of classes by equity vs random.
    order = sorted(range(169), key=lambda i: (-eq_random[i], classes[i]["hand"]))
    ref_classes = set(order[: int(169 * cfg["reference_range"]["top_fraction_of_classes"])])
    ref_w = np.array([1.0 if COMBO_CLASS[i] in ref_classes else 0.0
                      for i in range(len(ALL_COMBOS))])
    eq_ref = class_equities(rng, classes, "range", ref_w,
                            mc["samples_vs_reference"])
    scores = {c["hand"]: score(eq_random[i], eq_ref[i], feats[c["hand"]], cfg)
              for i, c in enumerate(classes)}

    def ranked_by(score_map: dict[str, float]) -> list[tuple[float, str, int]]:
        rows = [(score_map[c["hand"]], c["hand"], len(c["combos"]))
                for c in classes]
        rows.sort(key=lambda t: (-t[0], t[1]))
        return rows

    ramp = cfg["selection"]["ramp_pp"]
    sets: list[dict] = []
    freq_maps: dict[str, dict[str, float]] = {}

    def emit(slug: str, position: str, context: str, actions_by_class,
             action_names: list[str], note: str, anchor_desc: str) -> dict:
        hands = {}
        totals = {a: 0.0 for a in action_names}
        for c in classes:
            acts = actions_by_class[c["hand"]]
            hands[c["hand"]] = {a: round(acts[a], 6) for a in action_names}
            for a in action_names:
                totals[a] += acts[a] * len(c["combos"])
        totals = {a: round(100.0 * v / 1326.0, 4) for a, v in totals.items()}
        range_strings = {}
        for a in action_names:
            if a == "fold":
                continue
            per_class = {c["hand"]: actions_by_class[c["hand"]][a]
                         for c in classes}
            range_strings[a] = range_string(per_class, by_label)
        doc = {
            "schema_version": 1,
            "id": set_id(slug),
            "game": "nlhe",
            "constructed": True,
            "label": "CONSTRUCTED",
            "table_size": "6max",
            "position": position,
            "context": context,
            "stack_bb": 100,
            "rake": "none",
            "rake_note": ("Constructed ranges: no rake modelled in construction "
                          "(rake-free equities and targets as construction "
                          "assumptions). Anchors are rake-free published totals."),
            "notes": (f"CONSTRUCTED range (method {cfg['method']}) - built by "
                      f"tools/build_nlhe_ranges.py from exact card features and "
                      f"seeded Monte Carlo equities fitted to config targets; "
                      f"NOT solver output, NOT GTO. {note} {anchor_desc}"),
            "provenance": {
                "method": cfg["method"],
                "tool": "tools/build_nlhe_ranges.py",
                "tool_version": "1.0.0",
                "config_version": cfg["version"],
                "config_hash": CONFIG_HASH,
                "sources": cfg["sources"],
            },
            "totals_pct_of_all_combos": totals,
            "range_strings": range_strings,
            "hands": hands,
        }
        sets.append(doc)
        return doc

    # --- RFI sets -----------------------------------------------------------
    rfi_freq: dict[str, dict[str, float]] = {}
    for pos in ("BTN", "CO", "SB"):
        anchor = cfg["anchors"]["rfi"][POS_SLUG[pos]]
        freq = fit_slice(ranked_by(scores), anchor["raise_pct"], ramp)
        rfi_freq[pos] = freq
        actions = {c["hand"]: {"raise": freq[c["hand"]],
                               "fold": 1.0 - freq[c["hand"]]} for c in classes}
        emit(f"{POS_SLUG[pos]}-rfi", pos, "rfi", actions, ["raise", "fold"],
             f"Target (raise {anchor['raise_pct']}) vs achieved: see "
             f"totals_pct_of_all_combos.",
             f"Target kind: {anchor['kind']} (published totals anchor).")

    # --- Equity vs each opener's constructed RFI range ----------------------
    eq_vs: dict[str, list[float]] = {}
    for pos in ("BTN", "CO", "SB"):
        w = weighted_freq(classes, rfi_freq[pos])
        eq_vs[pos] = class_equities(rng, classes, "range", w,
                                    mc["samples_vs_opener"])

    # --- Defense sets -------------------------------------------------------
    defense_slices: dict[str, dict[str, dict[str, float]]] = {}
    for slug, responder, opener, ip_responder in (
        ("bb-vs-btn", "BB", "BTN", False),
        ("bb-vs-co", "BB", "CO", False),
        ("bb-vs-sb", "BB", "SB", True),
        ("sb-vs-btn", "SB", "BTN", False),
    ):
        anchor = cfg["anchors"]["defense"][slug]
        resp_scores = {}
        for i, c in enumerate(classes):
            resp_scores[c["hand"]] = score(eq_random[i], eq_vs[opener][i],
                                           feats[c["hand"]], cfg)
        ranked = ranked_by(resp_scores)
        three = fit_slice(ranked, anchor["three_bet_pct"], ramp)
        real = cfg["realisation"]["in_position" if ip_responder
                                  else "out_of_position"]
        floor = cfg["call_equity_floor"]["floor"]
        step = cfg["call_equity_floor"]["relax_step"]
        while True:
            call_ranked = sorted(
                ((eq_vs[opener][i] * real, c["hand"], len(c["combos"]))
                 for i, c in enumerate(classes)
                 if three[c["hand"]] < 1.0 and eq_vs[opener][i] * real >= floor),
                key=lambda t: (-t[0], t[1]))
            avail = sum(m for _s, _l, m in call_ranked)
            if avail >= anchor["call_pct"] / 100.0 * 1326 or floor <= 0.0:
                break
            floor = round(floor - step, 4)
        # Fit the call slice directly: choose call frequencies outright so
        # the combo-weighted call total hits the target, ranking classes by
        # discounted equity and capping each class at (1 - three_bet freq).
        call = {c["hand"]: 0.0 for c in classes}
        target = anchor["call_pct"] / 100.0 * 1326
        cum = 0.0
        order_labels = [label for _s, label, _m in
                        sorted(call_ranked, key=lambda t: (-t[0], t[1]))]
        mult_of = {c["hand"]: len(c["combos"]) for c in classes}
        for label in order_labels:
            cap = 1.0 - three[label]
            if cap <= 0:
                continue
            room = target - cum
            if room <= 0:
                break
            take = min(cap, room / mult_of[label])
            call[label] = take
            cum += take * mult_of[label]
        actions = {}
        for c in classes:
            tb, cl = three[c["hand"]], call[c["hand"]]
            actions[c["hand"]] = {"three_bet": tb, "call": cl,
                                  "fold": max(0.0, 1.0 - tb - cl)}
        defense_slices[slug] = {"three_bet": three, "call": call}
        emit(slug, responder, "vs_rfi", actions,
             ["three_bet", "call", "fold"],
             f"Targets vs {opener} open (3-bet {anchor['three_bet_pct']}, "
             f"call {anchor['call_pct']}) vs achieved: see "
             f"totals_pct_of_all_combos.",
             f"Target kind: {anchor['kind']} (published totals anchor). "
             f"Call slice ranked by equity vs the opener's constructed RFI "
             f"range x {real} realisation, floor {floor}.")

    # --- Continuation sets (BTN vs a 3-bet) ---------------------------------
    for slug, three_bettor, def_slug in (
        ("btn-vs-bb-3bet", "BB", "bb-vs-btn"),
        ("btn-vs-sb-3bet", "SB", "sb-vs-btn"),
    ):
        anchor = cfg["anchors"]["continuations"][slug]
        w = weighted_freq(classes, defense_slices[def_slug]["three_bet"])
        eq_3b = class_equities(rng, classes, "range", w,
                               mc["samples_vs_three_bettor"])
        real = cfg["realisation"]["in_position"]  # BTN acts after BB/SB postflop
        elig = {c["hand"]: rfi_freq["BTN"][c["hand"]] for c in classes}
        open_mass = sum(elig[c["hand"]] * len(c["combos"]) for c in classes)
        cont_scores = {}
        for i, c in enumerate(classes):
            cont_scores[c["hand"]] = score(eq_random[i], eq_3b[i],
                                           feats[c["hand"]], cfg)
        ranked_elig = sorted(
            ((cont_scores[c["hand"]], c["hand"], len(c["combos"]))
             for c in classes if elig[c["hand"]] > 0),
            key=lambda t: (-t[0], t[1]))
        # Conditional slices over the opening range: fit four_bet first
        # (top band), then call.  out[label] is a CONDITIONAL frequency
        # (share of the class's opening slice); its combo-mass contribution
        # is out * rfi_freq * multiplicity.
        def fit_conditional(ranked, pct_of_open, exclude_cond):
            target = pct_of_open / 100.0 * open_mass
            out = {c["hand"]: 0.0 for c in classes}
            cum = 0.0
            for _s, label, mult in ranked:
                base = elig[label]
                if base <= 0:
                    continue
                room = target - cum
                if room <= 0:
                    break
                cap_cond = 1.0 - exclude_cond.get(label, 0.0)
                take = min(cap_cond, room / (base * mult))
                out[label] = take
                cum += take * base * mult
            return out
        four = fit_conditional(ranked_elig, anchor["four_bet_pct_of_open"], {})
        call = fit_conditional(ranked_elig, anchor["call_pct_of_open"], four)
        actions = {}
        for c in classes:
            base = elig[c["hand"]]
            if base <= 0:
                actions[c["hand"]] = {"four_bet": 0.0, "call": 0.0, "fold": 1.0}
            else:
                fb, cl = four[c["hand"]], call[c["hand"]]
                actions[c["hand"]] = {
                    "four_bet": fb, "call": cl,
                    "fold": max(0.0, 1.0 - fb - cl)}
        emit(slug, "BTN", "vs_three_bet", actions,
             ["four_bet", "call", "fold"],
             f"Frequencies are CONDITIONAL on BTN having opened. Targets "
             f"(call {anchor['call_pct_of_open']}% of opens, 4-bet "
             f"{anchor['four_bet_pct_of_open']}% of opens) are internal "
             f"construction parameters.",
             "Target kind: no-anchor (no published totals anchor; method "
             "disclosed, never presented as externally validated).")

    class_rows = []
    for i, c in enumerate(classes):
        class_rows.append({
            "hand": c["hand"],
            "kind": c["kind"],
            "multiplicity": len(c["combos"]),
            "equity_vs_random": round(eq_random[i], 4),
            "equity_vs_reference": round(eq_ref[i], 4),
            "equity_vs_opener": {POS_SLUG[p]: round(eq_vs[p][i], 4)
                                 for p in ("BTN", "CO", "SB")},
            "score": round(scores[c["hand"]], 6),
            "features": feats[c["hand"]],
        })
    class_table = {
        "method": cfg["method"],
        "tool": "tools/build_nlhe_ranges.py",
        "tool_version": "1.0.0",
        "config_version": cfg["version"],
        "config_hash": CONFIG_HASH,
        "game": "nlhe",
        "total_combos": 1326,
        "class_count": 169,
        "equity_method": ("seeded Monte Carlo (numpy PCG64); hero combos "
                          "sampled uniformly within each class"),
        "mc": {**cfg["mc"], "seed": cfg["seed"]},
        "reference_range": ("top 25% of classes by equity vs random "
                            "(42 classes)"),
        "classes": class_rows,
    }
    return classes, sets, class_table


CONFIG_HASH = ""


def load_config() -> dict:
    raw = (DATA_DIR / "ranges-config-nlhe-v1.json").read_bytes()
    global CONFIG_HASH
    CONFIG_HASH = "fnv1a64:" + format(
        int.from_bytes(hashlib.sha256(raw).digest()[:8], "big"), "x")
    return json.loads(raw)


def write_outputs(sets: list[dict], class_table: dict) -> None:
    (DATA_DIR / "sets").mkdir(parents=True, exist_ok=True)
    (DATA_DIR / "class-table.json").write_text(
        json.dumps(class_table, indent=2, ensure_ascii=False) + "\n")
    index_sets = []
    for doc in sets:
        path = f"sets/{doc['id']}.json"
        (DATA_DIR / path).write_text(
            json.dumps(doc, indent=2, ensure_ascii=False) + "\n")
        index_sets.append({
            "id": doc["id"], "path": path, "game": "nlhe",
            "table_size": doc["table_size"], "position": doc["position"],
            "context": doc["context"], "stack_bb": 100,
            "rake": "none", "constructed": True, "label": "CONSTRUCTED",
            "provenance": {
                "method": doc["provenance"]["method"],
                "config_version": doc["provenance"]["config_version"],
                "config_hash": doc["provenance"]["config_hash"],
            },
        })
    index = {"schema_version": 1, "game": "nlhe", "rangesets": index_sets}
    (DATA_DIR / "index.json").write_text(
        json.dumps(index, indent=2, ensure_ascii=False) + "\n")


def check(cfg: dict) -> dict:
    index = json.loads((DATA_DIR / "index.json").read_text())
    ct = json.loads((DATA_DIR / "class-table.json").read_text())
    mult = {r["hand"]: r["multiplicity"] for r in ct["classes"]}
    report = {}
    for entry in index["rangesets"]:
        doc = json.loads((DATA_DIR / entry["path"]).read_text())
        assert doc["constructed"] is True and doc["label"] == "CONSTRUCTED"
        assert len(doc["hands"]) == 169, doc["id"]
        totals: dict[str, float] = {}
        for label, acts in doc["hands"].items():
            s = sum(acts.values())
            assert abs(s - 1.0) < 1e-5, (doc["id"], label, s)
            for a, f in acts.items():
                totals[a] = totals.get(a, 0.0) + f * mult[label]
        totals = {a: round(100.0 * v / 1326.0, 4) for a, v in totals.items()}
        report[doc["id"]] = totals
        # Anchor checks (1pp) for anchored sets.
        slug = doc["id"].replace("constructed-nlhe-v1-6max-", "")
        if not doc["id"].startswith("constructed-nlhe-v1-6max-"):
            # Sets from sibling builders (e.g. the 9max builder) share
            # this index; their anchors are checked by their own
            # builder's --check.  The totals recomputed above suffice.
            continue
        if doc["context"] == "rfi":
            anchor = cfg["anchors"]["rfi"][slug.replace("-rfi", "")]
            assert abs(totals["raise"] - anchor["raise_pct"]) <= 1.0, (doc["id"], totals)
        elif doc["context"] == "vs_rfi":
            anchor = cfg["anchors"]["defense"][slug]
            assert abs(totals["call"] - anchor["call_pct"]) <= 1.0, (doc["id"], totals)
            assert abs(totals["three_bet"] - anchor["three_bet_pct"]) <= 1.0, (doc["id"], totals)
        elif doc["context"] == "vs_three_bet":
            # Conditional totals: recompute as % of the opening range.
            btn = json.loads((DATA_DIR / "sets" /
                              "constructed-nlhe-v1-6max-btn-rfi.json").read_text())
            open_mass = sum(btn["hands"][l]["raise"] * mult[l] for l in mult)
            cont = {a: 0.0 for a in ("call", "four_bet")}
            for label, acts in doc["hands"].items():
                base = btn["hands"][label]["raise"]
                for a in cont:
                    cont[a] += acts[a] * base * mult[label]
            cont = {a: round(100.0 * v / open_mass, 4) for a, v in cont.items()}
            anchor = cfg["anchors"]["continuations"][slug]
            assert abs(cont["call"] - anchor["call_pct_of_open"]) <= 1.0, (doc["id"], cont)
            assert abs(cont["four_bet"] - anchor["four_bet_pct_of_open"]) <= 1.0, (doc["id"], cont)
            report[doc["id"]] = {**totals, "conditional_pct_of_open": cont}
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true",
                        help="Validate emitted files against the anchors.")
    args = parser.parse_args(argv)
    cfg = load_config()
    if args.check:
        report = check(cfg)
        print(f"CHECK PASS: {json.dumps(report, indent=2, sort_keys=True)}")
        return 0
    _classes, sets, class_table = build_all(cfg)
    write_outputs(sets, class_table)
    report = check(cfg)
    print(f"Wrote {len(sets)} sets + class table under {DATA_DIR}")
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
