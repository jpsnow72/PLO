#!/usr/bin/env python3
"""Build the 9max (full-ring) constructed NLHE preflop range sets, the
9max half of method ``constructed-equity-nlhe-v1``.  This is a sibling of
``tools/build_nlhe_ranges.py`` (the 6max builder): it imports that
module's evaluator, features, scoring, selection and Monte Carlo
machinery unchanged and re-runs the same construction with the 9max
position set and the full-ring anchors in
``data/preflop-nlhe/ranges-config-nlhe-9max-v1.json``.

Sets emitted (alongside the 6max ones, ids ``constructed-nlhe-v1-9max-*``):
UTG / MP / BTN / SB RFI and BB defence vs UTG / MP / BTN / SB.  Every set
is CONSTRUCTED — never solver output, never GTO — and says so.

Determinism: the config seed and the first two Monte Carlo pass shapes
match the 6max config, so ``equity_vs_random`` / ``equity_vs_reference``
reproduce ``class-table.json`` exactly (asserted at build time); the
vs-opener passes then run in UTG, MP, BTN, SB order and are recorded in
``class-table-9max.json`` (the 6max class table is owned by the 6max
builder and is not modified; the 169 classes and multiplicities are the
same, which is all the catalog builder reads from it).

Outputs (under ``data/preflop-nlhe/``):
  * ``sets/constructed-nlhe-v1-9max-*.json`` — per-class action maps.
  * ``class-table-9max.json`` — 9max equity passes per class.
  * ``index.json`` — the 9max sets are MERGED into the shared index
    (existing entries keep their order and content).  Run order matters:
    if the 6max builder is ever re-run it rewrites ``index.json`` from
    its own sets alone, so re-run this builder afterwards.

``--check`` re-reads the emitted files, recomputes every 9max set's
totals from its emitted hands, and asserts they match the 9max config
anchors (within 1pp; fitted sets match to rounding).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_nlhe_ranges as R  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
DATA_DIR = ROOT / "data" / "preflop-nlhe"
CONFIG_PATH = DATA_DIR / "ranges-config-nlhe-9max-v1.json"

POS_SLUG9 = {"UTG": "utg", "MP": "mp", "BTN": "btn", "SB": "sb"}
RFI_POSITIONS = ("UTG", "MP", "BTN", "SB")
# (set slug, responder, opener, responder is in position postflop)
DEFENSE = (
    ("bb-vs-utg", "BB", "UTG", False),
    ("bb-vs-mp", "BB", "MP", False),
    ("bb-vs-btn", "BB", "BTN", False),
    ("bb-vs-sb", "BB", "SB", True),
)

CONFIG_HASH = ""


def set_id9(slug: str) -> str:
    return f"constructed-nlhe-v1-9max-{slug}"


def load_config() -> dict:
    raw = CONFIG_PATH.read_bytes()
    global CONFIG_HASH
    CONFIG_HASH = "fnv1a64:" + format(
        int.from_bytes(hashlib.sha256(raw).digest()[:8], "big"), "x")
    return json.loads(raw)


def build_all(cfg: dict) -> tuple[list[dict], dict]:
    R._selftest()
    classes = R.enumerate_classes()
    R._init_combo_class(classes)
    by_label = {c["hand"]: c for c in classes}
    rng = np.random.default_rng(cfg["seed"])
    mc = cfg["mc"]

    feats = {c["hand"]: R.features(c, cfg) for c in classes}
    eq_random = R.class_equities(rng, classes, "random", None,
                                 mc["samples_vs_random"])
    order = sorted(range(169), key=lambda i: (-eq_random[i], classes[i]["hand"]))
    ref_classes = set(order[: int(169 * cfg["reference_range"]["top_fraction_of_classes"])])
    ref_w = np.array([1.0 if R.COMBO_CLASS[i] in ref_classes else 0.0
                      for i in range(len(R.ALL_COMBOS))])
    eq_ref = R.class_equities(rng, classes, "range", ref_w,
                              mc["samples_vs_reference"])
    # The seed and pass shapes match the 6max run, so these two passes
    # must reproduce the shipped 6max class table exactly.
    ct6 = json.loads((DATA_DIR / "class-table.json").read_text())
    rows6 = {r["hand"]: r for r in ct6["classes"]}
    for i, c in enumerate(classes):
        assert round(eq_random[i], 4) == rows6[c["hand"]]["equity_vs_random"], c["hand"]
        assert round(eq_ref[i], 4) == rows6[c["hand"]]["equity_vs_reference"], c["hand"]
    scores = {c["hand"]: R.score(eq_random[i], eq_ref[i], feats[c["hand"]], cfg)
              for i, c in enumerate(classes)}

    def ranked_by(score_map: dict[str, float]) -> list[tuple[float, str, int]]:
        rows = [(score_map[c["hand"]], c["hand"], len(c["combos"]))
                for c in classes]
        rows.sort(key=lambda t: (-t[0], t[1]))
        return rows

    ramp = cfg["selection"]["ramp_pp"]
    sets: list[dict] = []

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
            range_strings[a] = R.range_string(per_class, by_label)
        doc = {
            "schema_version": 1,
            "id": set_id9(slug),
            "game": "nlhe",
            "constructed": True,
            "label": "CONSTRUCTED",
            "table_size": "9max",
            "position": position,
            "context": context,
            "stack_bb": 100,
            "rake": "none",
            "rake_note": ("Constructed ranges: no rake modelled in construction "
                          "(rake-free equities and targets as construction "
                          "assumptions). Anchors are rake-free published totals."),
            "notes": (f"CONSTRUCTED range (method {cfg['method']}) - built by "
                      f"tools/build_nlhe_ranges_9max.py from exact card features "
                      f"and seeded Monte Carlo equities fitted to config "
                      f"targets; NOT solver output, NOT GTO. {note} {anchor_desc}"),
            "provenance": {
                "method": cfg["method"],
                "tool": "tools/build_nlhe_ranges_9max.py",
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
    for pos in RFI_POSITIONS:
        anchor = cfg["anchors"]["rfi"][POS_SLUG9[pos]]
        freq = R.fit_slice(ranked_by(scores), anchor["raise_pct"], ramp)
        rfi_freq[pos] = freq
        actions = {c["hand"]: {"raise": freq[c["hand"]],
                               "fold": 1.0 - freq[c["hand"]]} for c in classes}
        emit(f"{POS_SLUG9[pos]}-rfi", pos, "rfi", actions, ["raise", "fold"],
             f"Target (raise {anchor['raise_pct']}) vs achieved: see "
             f"totals_pct_of_all_combos.",
             f"Target kind: {anchor['kind']} (published totals anchor).")

    # --- Equity vs each opener's constructed RFI range ----------------------
    eq_vs: dict[str, list[float]] = {}
    for pos in RFI_POSITIONS:
        w = R.weighted_freq(classes, rfi_freq[pos])
        eq_vs[pos] = R.class_equities(rng, classes, "range", w,
                                      mc["samples_vs_opener"])

    # --- Defense sets (same construction as the 6max builder) ---------------
    for slug, responder, opener, ip_responder in DEFENSE:
        anchor = cfg["anchors"]["defense"][slug]
        resp_scores = {}
        for i, c in enumerate(classes):
            resp_scores[c["hand"]] = R.score(eq_random[i], eq_vs[opener][i],
                                             feats[c["hand"]], cfg)
        ranked = ranked_by(resp_scores)
        three = R.fit_slice(ranked, anchor["three_bet_pct"], ramp)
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
        emit(slug, responder, "vs_rfi", actions,
             ["three_bet", "call", "fold"],
             f"Targets vs {opener} open (3-bet {anchor['three_bet_pct']}, "
             f"call {anchor['call_pct']}) vs achieved: see "
             f"totals_pct_of_all_combos.",
             f"Target kind: {anchor['kind']} (published totals anchor). "
             f"Call slice ranked by equity vs the opener's constructed RFI "
             f"range x {real} realisation, floor {floor}.")

    class_rows = []
    for i, c in enumerate(classes):
        class_rows.append({
            "hand": c["hand"],
            "kind": c["kind"],
            "multiplicity": len(c["combos"]),
            "equity_vs_random": round(eq_random[i], 4),
            "equity_vs_reference": round(eq_ref[i], 4),
            "equity_vs_opener": {POS_SLUG9[p]: round(eq_vs[p][i], 4)
                                 for p in RFI_POSITIONS},
            "score": round(scores[c["hand"]], 6),
            "features": feats[c["hand"]],
        })
    class_table = {
        "method": cfg["method"],
        "tool": "tools/build_nlhe_ranges_9max.py",
        "tool_version": "1.0.0",
        "config_version": cfg["version"],
        "config_hash": CONFIG_HASH,
        "game": "nlhe",
        "table_size": "9max",
        "total_combos": 1326,
        "class_count": 169,
        "equity_method": ("seeded Monte Carlo (numpy PCG64); hero combos "
                          "sampled uniformly within each class. The vs-random "
                          "and vs-reference passes reproduce class-table.json "
                          "(same seed and pass shapes); vs-opener passes are "
                          "against the 9max constructed RFI ranges."),
        "mc": {**cfg["mc"], "seed": cfg["seed"]},
        "reference_range": ("top 25% of classes by equity vs random "
                            "(42 classes)"),
        "classes": class_rows,
    }
    return sets, class_table


def write_outputs(sets: list[dict], class_table: dict) -> None:
    (DATA_DIR / "sets").mkdir(parents=True, exist_ok=True)
    (DATA_DIR / "class-table-9max.json").write_text(
        json.dumps(class_table, indent=2, ensure_ascii=False) + "\n")
    new_entries = []
    for doc in sets:
        path = f"sets/{doc['id']}.json"
        (DATA_DIR / path).write_text(
            json.dumps(doc, indent=2, ensure_ascii=False) + "\n")
        new_entries.append({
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
    # Merge into the shared index: existing entries keep order/content,
    # same-id entries are replaced, new ones appended in build order.
    index_path = DATA_DIR / "index.json"
    index = json.loads(index_path.read_text())
    new_ids = {e["id"] for e in new_entries}
    merged = [e for e in index["rangesets"] if e["id"] not in new_ids]
    merged.extend(new_entries)
    index["rangesets"] = merged
    index_path.write_text(json.dumps(index, indent=2, ensure_ascii=False) + "\n")


def check(cfg: dict) -> dict:
    index = json.loads((DATA_DIR / "index.json").read_text())
    ct = json.loads((DATA_DIR / "class-table-9max.json").read_text())
    mult = {r["hand"]: r["multiplicity"] for r in ct["classes"]}
    assert ct["class_count"] == 169 and ct["total_combos"] == 1326
    report = {}
    seen = set()
    for entry in index["rangesets"]:
        if not entry["id"].startswith("constructed-nlhe-v1-9max-"):
            continue
        seen.add(entry["id"])
        doc = json.loads((DATA_DIR / entry["path"]).read_text())
        assert doc["constructed"] is True and doc["label"] == "CONSTRUCTED"
        assert doc["table_size"] == "9max", doc["id"]
        assert len(doc["hands"]) == 169, doc["id"]
        totals: dict[str, float] = {}
        for label, acts in doc["hands"].items():
            s = sum(acts.values())
            assert abs(s - 1.0) < 1e-5, (doc["id"], label, s)
            for a, f in acts.items():
                totals[a] = totals.get(a, 0.0) + f * mult[label]
        totals = {a: round(100.0 * v / 1326.0, 4) for a, v in totals.items()}
        report[doc["id"]] = totals
        slug = doc["id"].replace("constructed-nlhe-v1-9max-", "")
        if doc["context"] == "rfi":
            anchor = cfg["anchors"]["rfi"][slug.replace("-rfi", "")]
            assert abs(totals["raise"] - anchor["raise_pct"]) <= 1.0, (doc["id"], totals)
        elif doc["context"] == "vs_rfi":
            anchor = cfg["anchors"]["defense"][slug]
            assert abs(totals["call"] - anchor["call_pct"]) <= 1.0, (doc["id"], totals)
            assert abs(totals["three_bet"] - anchor["three_bet_pct"]) <= 1.0, (doc["id"], totals)
    assert seen == {set_id9(s) for s in
                    ("utg-rfi", "mp-rfi", "btn-rfi", "sb-rfi",
                     "bb-vs-utg", "bb-vs-mp", "bb-vs-btn", "bb-vs-sb")}, seen
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true",
                        help="Validate emitted 9max files against the anchors.")
    args = parser.parse_args(argv)
    cfg = load_config()
    if args.check:
        report = check(cfg)
        print(f"CHECK PASS: {json.dumps(report, indent=2, sort_keys=True)}")
        return 0
    sets, class_table = build_all(cfg)
    write_outputs(sets, class_table)
    report = check(cfg)
    print(f"Wrote {len(sets)} 9max sets + class-table-9max.json under {DATA_DIR}")
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
