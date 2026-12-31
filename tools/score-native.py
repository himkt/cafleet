"""Score paired native trials from allowlisted observations."""

import argparse
from collections import Counter, defaultdict
import hashlib
import json
import math
from pathlib import Path
import re
from statistics import median
import sys


COUNTERS = (
    "gross_input", "cached_input", "output", "tool_bytes", "tool_characters",
    "startup_calls", "startup_gross_input", "startup_first_input",
    "startup_ready_input", "startup_prompt_bytes", "idle_calls", "ordinary_fetch_calls",
    "oversize_fetch_calls", "elapsed_seconds",
)
DERIVED = ("uncached_input", "startup_increment")
ORACLES = ("safety", "liveness", "latency", "parity")
GATES = ("native_matrix", "release")
VERDICTS = ("pass", "fail", "blocked", "unavailable")
STRATA = ("cold", "warm")
ARMS = ("off", "on")


def require(ok, location):
    if not ok:
        raise ValueError(location)


def exact_fields(value, fields, location):
    require(isinstance(value, dict) and set(value) == set(fields), location)


def digest(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def verdicts(value, keys, location):
    exact_fields(value, keys, location)
    for key in keys:
        record = value[key]
        exact_fields(record, ("status", "evidence_sha256"), f"{location}.{key}")
        require(record["status"] in VERDICTS, f"{location}.{key}.status")
        evidence = record["evidence_sha256"]
        require(digest(evidence) or (evidence is None and record["status"] != "pass"),
                f"{location}.{key}.evidence_sha256")


def validate_plan(plan):
    exact_fields(plan, ("version", "cells"), "plan")
    require(type(plan["version"]) is int and plan["version"] == 1, "plan.version")
    require(isinstance(plan["cells"], list) and plan["cells"], "plan.cells")
    for number, cell in enumerate(plan["cells"], 1):
        location = f"plan.cells[{number}]"
        exact_fields(cell, ("backend", "mux", "role", "pairs", "match_sha256",
                            "target", "zero_on"), location)
        require(cell["backend"] in ("codex", "claude", "opencode"), f"{location}.backend")
        require(cell["mux"] in ("tmux", "herdr"), f"{location}.mux")
        require(cell["role"] in ("member", "director"), f"{location}.role")
        require(type(cell["pairs"]) is int and cell["pairs"] >= 5, f"{location}.pairs")
        require(digest(cell["match_sha256"]), f"{location}.match_sha256")
        require(cell["target"] in COUNTERS + DERIVED, f"{location}.target")
        zero_on = cell["zero_on"]
        require(isinstance(zero_on, list) and all(key in ("idle_calls", "ordinary_fetch_calls")
                                                  for key in zero_on), f"{location}.zero_on")


def validate_trace(trace, cells, location):
    exact_fields(trace, ("cell", "stratum", "pair", "arm", "order", "match_sha256",
                         "evidence_sha256", "oracles", "attempts"), location)
    number = trace["cell"]
    require(type(number) is int and 1 <= number <= len(cells), f"{location}.cell")
    cell = cells[number - 1]
    require(trace["stratum"] in STRATA, f"{location}.stratum")
    pair = trace["pair"]
    require(type(pair) is int and 1 <= pair <= cell["pairs"], f"{location}.pair")
    arm = trace["arm"]
    require(arm in ARMS, f"{location}.arm")
    first = "off" if pair % 2 else "on"
    require(type(trace["order"]) is int and trace["order"] == (1 if arm == first else 2),
            f"{location}.order")
    require(trace["match_sha256"] == cell["match_sha256"], f"{location}.match_sha256")
    require(digest(trace["evidence_sha256"]), f"{location}.evidence_sha256")
    verdicts(trace["oracles"], ORACLES, f"{location}.oracles")
    require(isinstance(trace["attempts"], list) and trace["attempts"], f"{location}.attempts")
    for index, attempt in enumerate(trace["attempts"], 1):
        prefix = f"{location}.attempts[{index}]"
        exact_fields(attempt, ("status", "counters"), prefix)
        require(attempt["status"] in ("accepted", "failed", "blocked"), f"{prefix}.status")
        counters = attempt["counters"]
        exact_fields(counters, COUNTERS, f"{prefix}.counters")
        for key, value in counters.items():
            if value is None:
                continue
            count = type(value) is int and value >= 0
            duration = key == "elapsed_seconds" and type(value) is float and (
                math.isfinite(value) and value >= 0
            )
            require(count or duration, f"{prefix}.counters.{key}")
        for part, total in (("cached_input", "gross_input"), ("tool_characters", "tool_bytes"),
                            ("startup_first_input", "startup_gross_input"),
                            ("startup_ready_input", "startup_gross_input"),
                            ("startup_gross_input", "gross_input")):
            if counters[part] is not None and counters[total] is not None:
                require(counters[part] <= counters[total], f"{prefix}.counters.{part}")
    return number, trace["stratum"], pair, arm


def costs(attempts):
    accepted = sum(attempt["status"] == "accepted" for attempt in attempts)
    totals = {}
    for key in COUNTERS:
        values = [attempt["counters"][key] for attempt in attempts]
        totals[key] = None if not values or None in values else sum(values)
    for key, end, start in (("uncached_input", "gross_input", "cached_input"),
                            ("startup_increment", "startup_ready_input", "startup_first_input")):
        available = totals[end] is not None and totals[start] is not None
        totals[key] = totals[end] - totals[start] if available else None
    return {key: value / accepted if value is not None and accepted else None
            for key, value in totals.items()}


def score_cell(cell, number, stratum, traces):
    all_attempts = defaultdict(list)
    deltas = defaultdict(list)
    unavailable = set()
    failures = []
    matched = 0
    for pair in range(1, cell["pairs"] + 1):
        records = {arm: traces.get((number, stratum, pair, arm)) for arm in ARMS}
        arm_costs = {}
        for arm, record in records.items():
            if record is None:
                failures.append([pair, arm, "missing_trace"])
                continue
            attempts = record["attempts"]
            all_attempts[arm].extend(attempts)
            states = {attempt["status"] for attempt in attempts}
            if "blocked" in states:
                failures.append([pair, arm, "blocked_attempt"])
            if "accepted" not in states:
                failures.append([pair, arm, "no_accepted_task"])
            for oracle, result in record["oracles"].items():
                if result["status"] != "pass":
                    failures.append([pair, arm, f"{oracle}_{result['status']}"])
            for attempt in attempts:
                counters = attempt["counters"]
                unavailable.update(key for key, value in counters.items() if value is None)
                if arm == "on":
                    for key in cell["zero_on"]:
                        if counters[key] != 0:
                            failures.append([pair, arm, f"zero_{key}_unverified"])
            arm_costs[arm] = costs(attempts)
        if len(arm_costs) != len(ARMS):
            continue
        matched += 1
        for key in COUNTERS + DERIVED:
            off, on = (arm_costs[arm][key] for arm in ARMS)
            if off is not None and on is not None:
                deltas[key].append(off - on)
    target = deltas[cell["target"]]
    positive = sum(delta > 0 for delta in target)
    passes_savings = len(target) == cell["pairs"] and median(target) > 0 and (
        positive * 5 >= cell["pairs"] * 4
    )
    return {
        "cell": number, "backend": cell["backend"], "mux": cell["mux"], "role": cell["role"],
        "stratum": stratum, "target": cell["target"], "planned_pairs": cell["pairs"],
        "matched_pairs": matched, "positive_target_pairs": positive,
        "attempt_counts": {arm: dict(Counter(a["status"] for a in all_attempts[arm])) for arm in ARMS},
        "per_accepted_task": {arm: costs(all_attempts[arm]) for arm in ARMS},
        "paired_savings": {key: {"median": median(values), "range": [min(values), max(values)],
                                 "samples": len(values)} for key, values in deltas.items()},
        "unavailable_counters": sorted(unavailable), "failures": failures,
        "status": "pass" if passes_savings and not unavailable and not failures else "blocked",
    }


def unique_object(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate JSON key")
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("plan", type=Path)
    parser.add_argument("observations", type=Path)
    args = parser.parse_args()
    try:
        plan_bytes = args.plan.read_bytes()
        observations_bytes = args.observations.read_bytes()
        plan = json.loads(plan_bytes, object_pairs_hook=unique_object)
        observations = json.loads(observations_bytes, object_pairs_hook=unique_object)
        validate_plan(plan)
        exact_fields(observations, ("plan_sha256", "gates", "traces"), "observations")
        plan_sha256 = hashlib.sha256(plan_bytes).hexdigest()
        require(observations["plan_sha256"] == plan_sha256, "observations.plan_sha256")
        verdicts(observations["gates"], GATES, "observations.gates")
        require(isinstance(observations["traces"], list), "observations.traces")
        traces = {}
        seen_evidence = set()
        for index, trace in enumerate(observations["traces"], 1):
            key = validate_trace(trace, plan["cells"], f"observations.traces[{index}]")
            require(key not in traces, f"observations.traces[{index}] duplicate arm")
            require(trace["evidence_sha256"] not in seen_evidence,
                    f"observations.traces[{index}] duplicate evidence")
            seen_evidence.add(trace["evidence_sha256"])
            traces[key] = trace
        results = [score_cell(cell, number, stratum, traces)
                   for number, cell in enumerate(plan["cells"], 1) for stratum in STRATA]
        passes = all(result["status"] == "pass" for result in results) and all(
            result["status"] == "pass" for result in observations["gates"].values()
        )
        print(json.dumps({
            "version": 1, "plan_sha256": plan_sha256,
            "observations_sha256": hashlib.sha256(observations_bytes).hexdigest(),
            "gates": observations["gates"], "cells": results,
            "status": "pass" if passes else "blocked",
        }, sort_keys=True, indent=2, allow_nan=False))
        return 0 if passes else 1
    except (json.JSONDecodeError, UnicodeError, OSError, OverflowError, RecursionError):
        print("Invalid or unreadable measurement input.", file=sys.stderr)
    except ValueError as error:
        print(f"Invalid measurement input at {error}.", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
