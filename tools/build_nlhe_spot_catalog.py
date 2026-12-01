#!/usr/bin/env python3
"""Build the NLHE library spot catalog (``data/library/spot-catalog-nlhe.json``)
from the constructed NLHE preflop ranges, mirroring
``tools/build_spot_catalog.py`` conventions (wrapper object with an
``entries`` array, group/street taxonomy, standard lines for turn/river
roots, deep-dive group).

Unlike the PLO catalog — whose entries reference preflop sets that the API
expands — every NLHE entry is a complete ``nlhe-gen`` spot document: the
adapter (``engine/crates/nlhe-gen/src/spot.rs``) takes inline
``oop_range``/``ip_range`` strings, so entries carry them, resolved from
the range sets in ``data/preflop-nlhe/``.  ``oop_range_set`` /
``ip_range_set`` ride along as metadata exactly as the adapter expects.

Geometry (0.1bb chip units, 100bb stacks; see NLHE-CATALOG-NOTES.md):
SRP roots follow the proven fixture (BTN/CO open 2.5bb: pot 55, stack
972; SB open 3bb: pot 60, stack 972); 3-bet roots use exact arithmetic
(BTN open 2.5bb, BB 3-bet 11bb -> pot 220/stack 890; SB 3-bet 10bb ->
pot 200/stack 900).  Turn/river roots apply the PLO standard lines with
integer-rounded bets (flop 33% bet/call for primary roots; deep-dive
rivers add a 50% turn bet/call after a checked flop).

Extras (the ``nlhe-deep9`` extension): 400 further entries appended after
the original 2,249 (which are never modified) — 9max matchups (UTG/MP/BTN/
SB vs BB from the ``constructed-nlhe-v1-9max-*`` sets) and 200bb matchups
(BTN/CO/SB vs BB SRP and the BTN vs BB 3-bet pot, reusing the 6max sets at
the deeper stack), 40 spread textures per flop matchup plus seed-board
turn/river roots.  Extra entries — and only extra entries — carry
``stack_bb`` and ``table_max`` fields; their absence on the original
entries means 100bb / 6max.  ``data/library/nlhe-priority-extras.json``
lists the extras' ids in recommended solve order.

All output is ASCII-only and written with ``ensure_ascii=False`` (the
house JSON parser has no \\u escape support).

``--verify`` rebuilds the catalog in memory, asserts byte-level JSON
equality with the file on disk, and validates every entry against the
adapter's spot schema rules.
"""

from __future__ import annotations

import argparse
import itertools
import json
import math
import re
import sys
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from build_nlhe_ranges import range_string  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
PREFLOP_DIR = ROOT / "data" / "preflop-nlhe"
OUT = ROOT / "data" / "library" / "spot-catalog-nlhe.json"
PRIORITY_OUT = ROOT / "data" / "library" / "nlhe-priority-extras.json"
TOTAL_COMBOS = 1326

_RANK_VALUE = {r: i + 2 for i, r in enumerate("23456789TJQKA")}
_RANKS_DESC = "AKQJT98765432"
_SUITS = ["s", "h", "d", "c"]

TARGETS = {"flop": 0.5, "turn": 0.3, "river": 0.1}
MENUS = {
    "flop": {"bet": [33, 75], "raise": [100], "all_in": False},
    "turn": {"bet": [50, 100], "raise": [100], "all_in": True},
    "river": {"bet": [50, 100], "raise": [100], "all_in": True},
}

GROUP_BTN_BB = "SRP BTN vs BB"
GROUP_CO_BB = "SRP CO vs BB"
GROUP_SB_BB = "SRP SB vs BB"
GROUP_BTN_SB = "SRP BTN vs SB"
GROUP_3BET = "3-bet pots"
GROUP_DEEP = "Turn/river deep-dives on canonical boards"
GROUP_UTG_BB_9 = "SRP UTG vs BB (9max)"
GROUP_MP_BB_9 = "SRP MP vs BB (9max)"
GROUP_BTN_BB_9 = "SRP BTN vs BB (9max)"
GROUP_SB_BB_9 = "SRP SB vs BB (9max)"
GROUP_BTN_BB_200 = "SRP BTN vs BB (200bb)"
GROUP_CO_BB_200 = "SRP CO vs BB (200bb)"
GROUP_SB_BB_200 = "SRP SB vs BB (200bb)"
GROUP_3BET_200 = "3-bet pots (200bb)"

# Representative texture seeds (the PLO catalog's BOARD_SEEDS, minus the
# double-paired family which has no three-card flop).
SEEDS = [
    ("dry A-high rainbow", ("As", "Kd", "7c")),
    ("dry A-high rainbow", ("Ah", "Qd", "4c")),
    ("broadway connected", ("Qs", "Jd", "Tc")),
    ("broadway connected", ("Ks", "Qh", "Jd")),
    ("middle connected", ("9s", "8d", "7c")),
    ("middle connected", ("Ts", "9h", "8d")),
    ("low connected", ("6s", "5d", "4c")),
    ("low connected", ("5s", "4h", "3d")),
    ("paired high", ("As", "Ad", "Kc")),
    ("paired high", ("Ks", "Kh", "Qd")),
    ("paired low", ("7s", "7d", "2c")),
    ("paired low", ("5s", "5h", "3d")),
    ("trips", ("As", "Ad", "Ac")),
    ("trips", ("8s", "8d", "8c")),
    ("monotone", ("As", "Ks", "7s")),
    ("monotone", ("Qh", "Jh", "4h")),
    ("two-tone flush-draw", ("As", "Ks", "7d")),
    ("two-tone flush-draw", ("Qh", "Jh", "4d")),
    ("wet draw-heavy", ("Js", "Ts", "8d")),
    ("wet draw-heavy", ("9h", "8h", "6d")),
    ("dry K/Q-high", ("Ks", "8d", "3c")),
    ("dry K/Q-high", ("Qs", "9d", "4c")),
    ("low dry", ("8s", "5d", "2c")),
    ("low dry", ("7s", "4d", "2c")),
    ("wheel-heavy", ("As", "4d", "3c")),
    ("wheel-heavy", ("Ah", "5d", "2c")),
]


# ---------------------------------------------------------------------------
# Flop texture space: all suit-isomorphism classes of 3-card flops.
# ---------------------------------------------------------------------------


_CANON_FLOPS = None


def _canon_flops() -> list[tuple[str, str, str]]:
    """Every strategically distinct flop, as a canonical board tuple
    (ranks descending; suits relabelled by first occurrence to s,h,d,c —
    the house convention).  Must number exactly 1,755."""
    global _CANON_FLOPS
    if _CANON_FLOPS is not None:
        return _CANON_FLOPS
    deck = [(r, s) for r in _RANKS_DESC for s in range(4)]
    seen: dict[tuple, tuple[str, str, str]] = {}
    for combo in itertools.combinations(deck, 3):
        cards = sorted(combo, key=lambda c: (-_RANK_VALUE[c[0]], c[1]))
        best = None
        for perm in itertools.permutations(range(4)):
            mapped = tuple(sorted(
                ((r, perm[s]) for r, s in cards),
                key=lambda c: (-_RANK_VALUE[c[0]], c[1])))
            if best is None or mapped < best:
                best = mapped
        if best in seen:
            continue
        # Relabel suits by first occurrence (rank-desc order) -> s,h,d,c.
        relabel: dict[int, str] = {}
        board = []
        for r, s in best:
            if s not in relabel:
                relabel[s] = _SUITS[len(relabel)]
            board.append(f"{r}{relabel[s]}")
        seen[best] = tuple(board)
    boards = sorted(seen.values(),
                    key=lambda b: (family_of(b), b))
    assert len(boards) == 1755, f"expected 1755 distinct flops, got {len(boards)}"
    _CANON_FLOPS = boards
    return boards


def spread_textures(count: int) -> list[tuple[str, str, str]]:
    """``count`` canonical flops spread across every texture family:
    families in sorted order, boards in canonical order inside each
    family, taken round-robin so no family is exhausted before the
    others are represented.  Deterministic; used for the extras so each
    new matchup covers monotone / two-tone / rainbow x paired / trips x
    height x connected / dry classes."""
    by_family: dict[str, list] = {}
    for b in _canon_flops():
        by_family.setdefault(family_of(b), []).append(b)
    families = sorted(by_family)
    picked: list = []
    idx = {f: 0 for f in families}
    while len(picked) < count:
        for f in families:
            if idx[f] < len(by_family[f]):
                picked.append(by_family[f][idx[f]])
                idx[f] += 1
                if len(picked) == count:
                    break
    return picked


def family_of(board) -> str:
    ranks = [c[0] for c in board]
    suits = [c[1] for c in board]
    n_suits = len(set(suits))
    suit_pat = {1: "monotone", 2: "two-tone", 3: "rainbow"}[n_suits]
    vals = sorted((_RANK_VALUE[r] for r in ranks), reverse=True)
    if vals[0] == vals[2]:
        return f"{suit_pat} trips"
    if vals[0] == vals[1] or vals[1] == vals[2]:
        return f"{suit_pat} paired"
    span = vals[0] - vals[2]
    if vals[0] == 14:
        span = min(span, vals[1] - 1)  # ace-low span
    connected = span <= 4
    height = "high" if vals[0] >= 12 else ("middle" if vals[0] >= 9 else "low")
    texture = "connected" if connected else "dry"
    return f"{suit_pat} {height} {texture}"


# ---------------------------------------------------------------------------
# Standard runouts (the PLO catalog's blank-card rule).
# ---------------------------------------------------------------------------


def _ranks_adjacent(a: str, b: str) -> bool:
    av, bv = _RANK_VALUE[a], _RANK_VALUE[b]
    return abs(av - bv) == 1 or {av, bv} == {2, 14}


def _blank_cards(board, count: int) -> list[str]:
    board = tuple(board)
    board_ranks = {card[0] for card in board}
    out: list[str] = []
    for rank in "23456789TJQKA":
        if rank in board_ranks:
            continue
        if any(_ranks_adjacent(rank, br) for br in board_ranks):
            continue
        for suit in _SUITS:
            card = f"{rank}{suit}"
            if card not in board:
                out.append(card)
                break
        if len(out) == count:
            return out
    raise ValueError(f"Could not choose {count} blank runouts for {board}")


def board_for(flop: tuple, street: str) -> tuple:
    if street == "flop":
        return flop
    turn = _blank_cards(flop, 1)[0]
    if street == "turn":
        return flop + (turn,)
    river = _blank_cards(flop + (turn,), 1)[0]
    return flop + (turn, river)


# ---------------------------------------------------------------------------
# Matchups and geometry.
# ---------------------------------------------------------------------------


class Pair:
    def __init__(self, slug, group, matchup, oop_pos, ip_pos,
                 oop_set, oop_action, ip_set, ip_action,
                 pot_type, pot, stack, ip_base=None,
                 table_prefix="6max", table_size="6max",
                 stack_bb=100, table_max=6, extra=False, name_suffix=""):
        self.slug, self.group, self.matchup = slug, group, matchup
        self.oop_pos, self.ip_pos = oop_pos, ip_pos
        self.oop_set, self.oop_action = oop_set, oop_action
        self.ip_set, self.ip_action = ip_set, ip_action
        self.pot_type, self.pot, self.stack = pot_type, pot, stack
        self.ip_base = ip_base  # (set_id, action) for continuation products
        # Extras (nlhe-deep9): id prefix / entry table_size, the
        # stack_bb + table_max entry fields, and a name suffix.  The
        # defaults reproduce the original entries exactly.
        self.table_prefix, self.table_size = table_prefix, table_size
        self.stack_bb, self.table_max = stack_bb, table_max
        self.extra, self.name_suffix = extra, name_suffix


def _set(slug: str) -> str:
    return f"constructed-nlhe-v1-6max-{slug}"


def _set9(slug: str) -> str:
    return f"constructed-nlhe-v1-9max-{slug}"


PAIRS = {
    "btn-vs-bb": Pair(
        "btn-vs-bb", GROUP_BTN_BB, "BTN opens, BB calls", "BB", "BTN",
        _set("bb-vs-btn"), "call", _set("btn-rfi"), "raise", "srp", 55, 972),
    "co-vs-bb": Pair(
        "co-vs-bb", GROUP_CO_BB, "CO opens, BB calls", "BB", "CO",
        _set("bb-vs-co"), "call", _set("co-rfi"), "raise", "srp", 55, 972),
    "sb-vs-bb": Pair(
        "sb-vs-bb", GROUP_SB_BB, "SB opens, BB calls", "SB", "BB",
        _set("sb-rfi"), "raise", _set("bb-vs-sb"), "call", "srp", 60, 972),
    "btn-vs-sb": Pair(
        "btn-vs-sb", GROUP_BTN_SB, "BTN opens, SB calls", "SB", "BTN",
        _set("sb-vs-btn"), "call", _set("btn-rfi"), "raise", "srp", 55, 972),
    "btn-vs-bb-3bet": Pair(
        "btn-vs-bb-3bet", GROUP_3BET, "BTN opens, BB 3-bets, BTN calls",
        "BB", "BTN",
        _set("bb-vs-btn"), "three_bet", _set("btn-vs-bb-3bet"), "call",
        "3bet", 220, 890, ip_base=(_set("btn-rfi"), "raise")),
    "btn-vs-sb-3bet": Pair(
        "btn-vs-sb-3bet", GROUP_3BET, "BTN opens, SB 3-bets, BTN calls",
        "SB", "BTN",
        _set("sb-vs-btn"), "three_bet", _set("btn-vs-sb-3bet"), "call",
        "3bet", 200, 900, ip_base=(_set("btn-rfi"), "raise")),
    # --- Extras: 9max (100bb geometry, 9max constructed sets) ---------------
    # Early-position opens use the same 2.5bb sizing convention as BTN/CO.
    "utg-vs-bb-9max": Pair(
        "utg-vs-bb", GROUP_UTG_BB_9, "UTG opens, BB calls", "BB", "UTG",
        _set9("bb-vs-utg"), "call", _set9("utg-rfi"), "raise", "srp", 55, 972,
        table_prefix="9max", table_size="9max", table_max=9, extra=True,
        name_suffix=" (9max)"),
    "mp-vs-bb-9max": Pair(
        "mp-vs-bb", GROUP_MP_BB_9, "MP opens, BB calls", "BB", "MP",
        _set9("bb-vs-mp"), "call", _set9("mp-rfi"), "raise", "srp", 55, 972,
        table_prefix="9max", table_size="9max", table_max=9, extra=True,
        name_suffix=" (9max)"),
    "btn-vs-bb-9max": Pair(
        "btn-vs-bb", GROUP_BTN_BB_9, "BTN opens, BB calls (9max)",
        "BB", "BTN",
        _set9("bb-vs-btn"), "call", _set9("btn-rfi"), "raise", "srp", 55, 972,
        table_prefix="9max", table_size="9max", table_max=9, extra=True,
        name_suffix=" (9max)"),
    "sb-vs-bb-9max": Pair(
        "sb-vs-bb", GROUP_SB_BB_9, "SB opens, BB calls (9max)", "SB", "BB",
        _set9("sb-rfi"), "raise", _set9("bb-vs-sb"), "call", "srp", 60, 972,
        table_prefix="9max", table_size="9max", table_max=9, extra=True,
        name_suffix=" (9max)"),
    # --- Extras: 200bb (6max constructed sets, deeper stack) ----------------
    # Same pots as 100bb (open/3-bet sizes are bb-denominated and do not
    # scale); only the behind stack grows: SRP 972 -> 1972, and the 3-bet
    # pot's behind stack is 2000 - 110 = 1890 by the 100bb arithmetic.
    "btn-vs-bb-200bb": Pair(
        "btn-vs-bb-200bb", GROUP_BTN_BB_200, "BTN opens, BB calls (200bb)",
        "BB", "BTN",
        _set("bb-vs-btn"), "call", _set("btn-rfi"), "raise", "srp", 55, 1972,
        stack_bb=200, extra=True, name_suffix=" (200bb)"),
    "co-vs-bb-200bb": Pair(
        "co-vs-bb-200bb", GROUP_CO_BB_200, "CO opens, BB calls (200bb)",
        "BB", "CO",
        _set("bb-vs-co"), "call", _set("co-rfi"), "raise", "srp", 55, 1972,
        stack_bb=200, extra=True, name_suffix=" (200bb)"),
    "sb-vs-bb-200bb": Pair(
        "sb-vs-bb-200bb", GROUP_SB_BB_200, "SB opens, BB calls (200bb)",
        "SB", "BB",
        _set("sb-rfi"), "raise", _set("bb-vs-sb"), "call", "srp", 60, 1972,
        stack_bb=200, extra=True, name_suffix=" (200bb)"),
    "btn-vs-bb-3bet-200bb": Pair(
        "btn-vs-bb-3bet-200bb", GROUP_3BET_200,
        "BTN opens, BB 3-bets, BTN calls (200bb)", "BB", "BTN",
        _set("bb-vs-btn"), "three_bet", _set("btn-vs-bb-3bet"), "call",
        "3bet", 220, 1890, ip_base=(_set("btn-rfi"), "raise"),
        stack_bb=200, extra=True, name_suffix=" (200bb)"),
}

EXTRA_PAIR_KEYS = (
    "utg-vs-bb-9max", "mp-vs-bb-9max", "btn-vs-bb-9max", "sb-vs-bb-9max",
    "btn-vs-bb-200bb", "co-vs-bb-200bb", "sb-vs-bb-200bb",
    "btn-vs-bb-3bet-200bb",
)
# Per extra pair: 10 seed-board turn/river roots — primary-line turns and
# rivers plus deep-dive turns and rivers, over disjoint seed slices.
EXTRA_ROOTS = (
    ("turn", False, range(0, 4)),
    ("turn", True, range(4, 6)),
    ("river", False, range(6, 8)),
    ("river", True, range(8, 10)),
)
EXTRA_FLOP_TEXTURES = 40
EXTRA_COUNT = 400  # 8 pairs x (40 flops + 10 turn/river roots)


def root_state(pair: Pair, street: str, deep: bool) -> tuple[int, int]:
    pot, stack = pair.pot, pair.stack
    if street == "flop":
        return pot, stack
    if not deep:
        bet = round(0.33 * pot)
        return pot + 2 * bet, stack - bet
    if street == "turn":
        return pot, stack
    bet = round(0.5 * pot)
    return pot + 2 * bet, stack - bet


def standard_line(board: tuple, street: str, deep: bool):
    if street == "flop":
        return None
    turn_card = board[3]
    if deep:
        if street == "turn":
            return f"flop: OOP check; IP check; turn: {turn_card}"
        return (f"flop: OOP check; IP check; turn: {turn_card}; "
                f"turn: OOP check; IP bet 50% of pot; OOP call; "
                f"river: {board[4]}")
    if street == "turn":
        return f"flop: OOP check; IP bet 33% of pot; OOP call; turn: {turn_card}"
    return (f"flop: OOP check; IP bet 33% of pot; OOP call; turn: {turn_card}; "
            f"turn: OOP check; IP check; river: {board[4]}")


# ---------------------------------------------------------------------------
# Range data.
# ---------------------------------------------------------------------------


class RangeData:
    def __init__(self):
        self.index = json.loads((PREFLOP_DIR / "index.json").read_text())
        ct = json.loads((PREFLOP_DIR / "class-table.json").read_text())
        assert ct["class_count"] == 169 and ct["total_combos"] == TOTAL_COMBOS
        self.mult = {r["hand"]: r["multiplicity"] for r in ct["classes"]}
        self.sets = {}
        for entry in self.index["rangesets"]:
            doc = json.loads((PREFLOP_DIR / entry["path"]).read_text())
            assert doc["id"] == entry["id"]
            self.sets[doc["id"]] = doc

    def side(self, set_id: str, action: str, base=None):
        """(range_string, coverage_pct) for a set action; base=(set,action)
        multiplies frequencies (continuation sets are conditional)."""
        doc = self.sets[set_id]
        base_doc = self.sets[base[0]] if base else None
        freq = {}
        for label, acts in doc["hands"].items():
            f = float(acts.get(action, 0.0))
            if base_doc is not None:
                f *= float(base_doc["hands"][label].get(base[1], 0.0))
            freq[label] = f
        coverage = round(
            100.0 * sum(f * self.mult[l] for l, f in freq.items()) / TOTAL_COMBOS, 4)
        return range_string(freq, None), coverage


# ---------------------------------------------------------------------------
# Entry construction.
# ---------------------------------------------------------------------------


def _slug_cards(board) -> str:
    return "-".join(c.lower() for c in board)


def make_entry(data: RangeData, pair: Pair, street: str, flop: tuple,
               family: str, deep: bool = False) -> dict:
    board = board_for(flop, street)
    pot, stack = root_state(pair, street, deep)
    oop_str, oop_cov = data.side(pair.oop_set, pair.oop_action)
    ip_str, ip_cov = data.side(pair.ip_set, pair.ip_action, pair.ip_base)
    menus = {}
    for s in ("flop", "turn", "river"):
        if ("flop", "turn", "river").index(s) >= ("flop", "turn", "river").index(street):
            menus[s] = dict(MENUS[s])
    prefix = "deep-dive-" if deep else ""
    entry_id = (f"{prefix}{pair.table_prefix}-{pair.slug}-"
                f"{_slug_cards(board)}-{street}")
    tag = "SRP" if pair.pot_type == "srp" else "3BET"
    entry = {
        "id": entry_id,
        "spot_id": entry_id,
        "game": "nlhe",
        "name": (f"{pair.ip_pos} vs {pair.oop_pos} {tag} - "
                 f"{' '.join(board)}{pair.name_suffix}"),
        "group": GROUP_DEEP if deep else pair.group,
        "table_size": pair.table_size,
        "matchup": pair.matchup,
        "oop_position": pair.oop_pos,
        "ip_position": pair.ip_pos,
        "oop_set": pair.oop_set,
        "ip_set": pair.ip_set,
        "range_action_oop": pair.oop_action,
        "range_action_ip": pair.ip_action,
        "board": " ".join(board),
        "board_family": family,
        "board_seed": " ".join(flop),
        "street": street,
        "line": standard_line(board, street, deep),
        "pot_type": pair.pot_type,
        "spr": round(stack / pot, 4),
        "starting_pot": pot,
        "effective_stack": stack,
        "oop_range": oop_str,
        "ip_range": ip_str,
        "oop_range_set": pair.oop_set,
        "ip_range_set": pair.ip_set,
        "bet_sizes": menus,
        "target_exploitability_pct": TARGETS[street],
        "max_iterations": 100000,
        "check_every": 10,
        "compressed": True,
        "coverage_oop_pct": oop_cov,
        "coverage_ip_pct": ip_cov,
        "tier": "precise" if street == "river" else "balanced",
        "status": "ready",
        "status_reason": None,
    }
    if pair.extra:
        # Extras only: absence on the original entries means 100bb / 6max.
        entry["stack_bb"] = pair.stack_bb
        entry["table_max"] = pair.table_max
    return entry


def build_extras(data: RangeData) -> list[dict]:
    """The 400 nlhe-deep9 extras, appended after the original entries:
    per new pair, 40 spread textures at the flop plus 10 seed-board
    turn/river roots (primary + deep-dive lines)."""
    entries: list[dict] = []
    textures = spread_textures(EXTRA_FLOP_TEXTURES)
    for key in EXTRA_PAIR_KEYS:
        pair = PAIRS[key]
        for flop in textures:
            entries.append(make_entry(data, pair, "flop", flop,
                                      family_of(flop)))
        for street, deep, seed_idx in EXTRA_ROOTS:
            for i in seed_idx:
                family, flop = SEEDS[i]
                entries.append(make_entry(data, pair, street, flop, family,
                                          deep=deep))
    assert len(entries) == EXTRA_COUNT, len(entries)
    return entries


def build_priority(extras: list[dict]) -> dict:
    """Recommended solve order for the extras: cheap turn/river roots,
    3-bet flops and 9max SRP flops interleaved round-robin; then the
    200bb SRP flops vs BB; the SB-vs-BB 200bb flops last (widest ranges
    at the deepest stack — the heaviest trees in the extras)."""
    turn_river = [e for e in extras if e["street"] in ("turn", "river")]
    bet3 = [e for e in extras
            if e["pot_type"] == "3bet" and e["street"] == "flop"]
    nine = [e for e in extras
            if e.get("table_max") == 9 and e["street"] == "flop"]
    deep200 = [e for e in extras
               if e.get("stack_bb") == 200 and e["pot_type"] == "srp"
               and e["street"] == "flop" and e["oop_position"] != "SB"]
    sb200 = [e for e in extras
             if e.get("stack_bb") == 200 and e["pot_type"] == "srp"
             and e["street"] == "flop" and e["oop_position"] == "SB"]
    assert (len(turn_river) + len(bet3) + len(nine) + len(deep200)
            + len(sb200)) == len(extras)
    mixed: list[dict] = []
    pools = [turn_river, bet3, nine]
    idx = [0, 0, 0]
    while len(mixed) < sum(len(p) for p in pools):
        for k, pool in enumerate(pools):
            if idx[k] < len(pool):
                mixed.append(pool[idx[k]])
                idx[k] += 1
    ordered = mixed + deep200 + sb200
    return {
        "schema_version": 1,
        "name": "NLHE priority extras (9max + 200bb) - recommended solve order",
        "game": "nlhe",
        "generated_by": "tools/build_nlhe_spot_catalog.py",
        "source_catalog": "data/library/spot-catalog-nlhe.json",
        "order_basis": (
            "Turn/river roots, 3-bet flops and 9max SRP flops interleaved "
            "round-robin (cheapest trees first, variety throughout); then "
            "200bb SRP flops vs BB; SB-vs-BB 200bb flops last (widest "
            "ranges at the deepest stack)."),
        "count": len(ordered),
        "spot_ids": [e["id"] for e in ordered],
    }


def build_catalog(data: RangeData) -> dict:
    entries: list[dict] = []
    flops = _canon_flops()
    btn_bb = PAIRS["btn-vs-bb"]
    for flop in flops:
        entries.append(make_entry(data, btn_bb, "flop", flop, family_of(flop)))
    # BTN vs BB turn/river: primary line + deep dives over the seed cycle.
    for street in ("turn", "river"):
        for family, flop in SEEDS:
            entries.append(make_entry(data, btn_bb, street, flop, family))
        for family, flop in SEEDS:
            entries.append(make_entry(data, btn_bb, street, flop, family,
                                      deep=True))
    # Other matchups: representative texture subsets.
    for key in ("co-vs-bb", "sb-vs-bb", "btn-vs-sb",
                "btn-vs-bb-3bet", "btn-vs-sb-3bet"):
        pair = PAIRS[key]
        for family, flop in SEEDS:
            entries.append(make_entry(data, pair, "flop", flop, family))
        for street in ("turn", "river"):
            for family, flop in SEEDS[:13]:
                entries.append(make_entry(data, pair, street, flop, family))
            for family, flop in SEEDS[13:]:
                entries.append(make_entry(data, pair, street, flop, family,
                                          deep=True))
    entries.extend(build_extras(data))
    ids = [e["id"] for e in entries]
    assert len(ids) == len(set(ids)), "duplicate catalog ids"
    catalog = {
        "schema_version": 1,
        "name": "NLHE library spot catalog",
        "game": "nlhe",
        "generated_by": "tools/build_nlhe_spot_catalog.py",
        "source_data": {
            "preflop_index": "data/preflop-nlhe/index.json",
            "preflop_sets": "data/preflop-nlhe/sets/*.json",
            "class_table": "data/preflop-nlhe/class-table.json",
        },
        "coverage_method": (
            "NLHE ranges are solved whole (no combo cap): coverage is the "
            "adapter's range_coverage_pct definition - the side's total "
            "range weight as a percent of the full 1,326 combos. For "
            "continuation sides the weight is the product of the opener's "
            "RFI frequency and the conditional continuation frequency."
        ),
        "summary": {
            "entry_count": len(entries),
            "group_counts": dict(Counter(e["group"] for e in entries)),
            "street_counts": dict(Counter(e["street"] for e in entries)),
            "matchup_counts": dict(Counter(e["matchup"] for e in entries)),
        },
        "entries": entries,
    }
    return catalog


# ---------------------------------------------------------------------------
# Verification: adapter schema rules (mirroring spot.rs) + rebuild equality.
# ---------------------------------------------------------------------------

_TOKEN = re.compile(r"^([2-9TJQKA]{2}[so]?)(?::(0?\.\d+|1(?:\.0+)?))?$")


def _validate_spot(e: dict) -> None:
    assert e["game"] == "nlhe", e["id"]
    cards = e["board"].split()
    assert len(cards) == {"flop": 3, "turn": 4, "river": 5}[e["street"]], e["id"]
    assert len(set(cards)) == len(cards), e["id"]
    for c in cards:
        assert re.fullmatch(r"[2-9TJQKA][cdhs]", c), (e["id"], c)
    for key in ("starting_pot", "effective_stack"):
        v = e[key]
        assert isinstance(v, int) and v > 0, (e["id"], key, v)
    for key in ("oop_range", "ip_range"):
        s = e[key]
        assert isinstance(s, str) and s.strip(), (e["id"], key)
        for tok in s.split(","):
            m = _TOKEN.match(tok)
            assert m, (e["id"], key, tok)
            label = m.group(1)
            if label[0] == label[1]:
                assert len(label) == 2, (e["id"], tok)
            else:
                assert len(label) == 3 and label[2] in "so", (e["id"], tok)
    for street, menu in e["bet_sizes"].items():
        assert street in MENUS, e["id"]
        for k in ("bet", "raise"):
            assert isinstance(menu[k], list) and menu[k], (e["id"], street, k)
            assert all(isinstance(x, (int, float)) and 0 < x <= 1000
                       for x in menu[k]), (e["id"], street, k)
        assert isinstance(menu["all_in"], bool), e["id"]
    assert e["target_exploitability_pct"] >= 0, e["id"]
    assert isinstance(e["max_iterations"], int) and e["max_iterations"] >= 1
    e["name"].encode("ascii")  # names must be ASCII (no \u escapes anywhere)


def verify_catalog(catalog: dict, data: RangeData) -> dict:
    raw = OUT.read_bytes()
    raw.decode("ascii")  # the whole file must be escape-free ASCII
    assert b"\\u" not in raw, "catalog contains a \\u escape"
    rebuilt = build_catalog(data)
    assert rebuilt == catalog, "catalog on disk != generator output"
    entries = catalog["entries"]
    ids = [e["id"] for e in entries]
    assert len(ids) == len(set(ids))
    pair_by_matchup = {p.matchup: p for p in PAIRS.values()}
    assert len(pair_by_matchup) == len(PAIRS)  # matchup strings are unique
    for e in entries:
        _validate_spot(e)
        pair = pair_by_matchup[e["matchup"]]
        pot, stack = root_state(pair, e["street"],
                                e["id"].startswith("deep-dive-"))
        assert (e["starting_pot"], e["effective_stack"]) == (pot, stack), e["id"]
        assert math.isclose(e["spr"], round(stack / pot, 4), abs_tol=1e-9)
        oop_str, oop_cov = data.side(e["oop_set"], e["range_action_oop"])
        ip_str, ip_cov = data.side(e["ip_set"], e["range_action_ip"],
                                   pair.ip_base)
        assert e["oop_range"] == oop_str and e["ip_range"] == ip_str, e["id"]
        assert e["coverage_oop_pct"] == oop_cov, e["id"]
        assert e["coverage_ip_pct"] == ip_cov, e["id"]
        assert e["target_exploitability_pct"] == TARGETS[e["street"]], e["id"]
    btn_flops = [e for e in entries
                 if e["group"] == GROUP_BTN_BB and e["street"] == "flop"]
    assert len(btn_flops) == 1755, len(btn_flops)
    # Extras: exactly EXTRA_COUNT, all carrying stack_bb + table_max, and
    # none of the original entries carrying them (absence = 100bb / 6max).
    extras = [e for e in entries if "stack_bb" in e]
    assert len(extras) == EXTRA_COUNT, len(extras)
    assert all("table_max" in e for e in extras)
    assert not any("table_max" in e for e in entries
                   if "stack_bb" not in e)
    assert extras == entries[len(entries) - EXTRA_COUNT:]
    for e in extras:
        pair = pair_by_matchup[e["matchup"]]
        assert pair.extra, e["id"]
        assert e["stack_bb"] == pair.stack_bb, e["id"]
        assert e["table_max"] == pair.table_max, e["id"]
        assert e["table_size"] == pair.table_size, e["id"]
    # Priority file: exactly the extras' ids, SB-vs-BB 200bb flops last.
    priority = json.loads(PRIORITY_OUT.read_text())
    assert priority["count"] == EXTRA_COUNT
    assert set(priority["spot_ids"]) == {e["id"] for e in extras}
    assert len(priority["spot_ids"]) == EXTRA_COUNT
    by_id = {e["id"]: e for e in extras}
    for sid in priority["spot_ids"][-40:]:
        e = by_id[sid]
        assert (e["stack_bb"] == 200 and e["oop_position"] == "SB"
                and e["street"] == "flop"), sid
    return {
        "entries": len(entries),
        "group_counts": dict(Counter(e["group"] for e in entries)),
        "street_counts": dict(Counter(e["street"] for e in entries)),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args(argv)
    data = RangeData()
    if args.verify:
        catalog = json.loads(OUT.read_text())
        result = verify_catalog(catalog, data)
        print(f"VERIFY PASS: {json.dumps(result, indent=2, sort_keys=True)}")
        return 0
    catalog = build_catalog(data)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(catalog, indent=2, ensure_ascii=False) + "\n")
    extras = catalog["entries"][len(catalog["entries"]) - EXTRA_COUNT:]
    PRIORITY_OUT.write_text(
        json.dumps(build_priority(extras), indent=2, ensure_ascii=False) + "\n")
    # Verify what we just wrote (schema + internal consistency).
    result = verify_catalog(json.loads(OUT.read_text()), data)
    print(f"Wrote {OUT} with {len(catalog['entries'])} entries")
    print(f"Wrote {PRIORITY_OUT} with {EXTRA_COUNT} priority ids")
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
