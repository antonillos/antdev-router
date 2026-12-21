"""Enforce the Rust CRAP warning budget for a cargo-crap JSON report."""

import argparse
import json
import math
from pathlib import Path


def load(path):
    return json.loads(path.read_text(encoding="utf-8"))


def budget(path):
    config = load(path)
    limit = config["max_warnings"]["rust"]
    if config["threshold"] != 8 or type(limit) is not int or limit < 0:
        raise ValueError(f"Invalid CRAP baseline: {path}")
    return limit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--baseline", type=Path, default=Path(__file__).with_name("baseline.json"))
    parser.add_argument("--base-baseline", type=Path)
    args = parser.parse_args()
    try:
        limit = budget(args.baseline)
        if args.base_baseline and limit > budget(args.base_baseline):
            raise ValueError("CRAP warning budget cannot increase")
        entries = load(args.report)["entries"]
        if not isinstance(entries, list) or not entries:
            raise ValueError("Empty or invalid CRAP report")
        warnings = []
        for entry in entries:
            score = entry["crap"]
            if type(score) not in (int, float) or not math.isfinite(score) or score < 0:
                raise ValueError("Missing or invalid CRAP score")
            if score > 8:
                warnings.append(entry)
        for entry in sorted(warnings, key=lambda item: item["crap"], reverse=True):
            print(f'{entry["file"]}:{entry["line"]} {entry["function"]}: CRAP {entry["crap"]}')
        print(f"CRAP warnings: {len(warnings)} (limit {limit}, threshold 8)")
        return int(len(warnings) > limit)
    except (OSError, ValueError, TypeError, KeyError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
