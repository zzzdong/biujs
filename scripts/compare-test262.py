#!/usr/bin/env python3
"""按 test ID 比较两份 test262 JSON Lines 制品（P0 §0.6）。

用法：
    python scripts/compare-test262.py OLD.jsonl NEW.jsonl [--json]
    python scripts/compare-test262.py --self-test

退出码：0 = 无回退；1 = 有回退；2 = 输入错误。

聚合通过数会掩盖“修好 A 的同时弄坏 B”：一进一出总数不变，却确实是回退。
本比较器按 test ID 判断状态迁移，禁止互相抵消。
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any


def load_artifact(path: str) -> tuple[dict[str, dict[str, Any]], list[str]]:
    """Read a JSON Lines artifact into (id -> record, duplicate ids)."""
    records: dict[str, dict[str, Any]] = {}
    duplicates: list[str] = []
    with Path(path).open(encoding="utf-8") as f:
        for lineno, line in enumerate(f, 1):
            line = line.strip()
            if not line:
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError as e:
                raise ValueError(f"{path}:{lineno}: invalid JSON: {e}") from e
            test_id = record.get("test_id")
            if not isinstance(test_id, str) or not test_id:
                raise ValueError(f"{path}:{lineno}: missing test_id")
            outcome = record.get("outcome")
            if outcome not in ("passed", "failed", "skipped"):
                raise ValueError(f"{path}:{lineno}: bad outcome {outcome!r}")
            if test_id in records:
                duplicates.append(test_id)
            records[test_id] = record
    return records, duplicates


def compare(
    old: dict[str, dict[str, Any]], new: dict[str, dict[str, Any]]
) -> dict[str, Any]:
    """Classify per-test transitions. A passed->failed transition is a regression."""
    regressions: list[dict[str, str]] = []
    improvements: list[dict[str, str]] = []
    coverage: list[dict[str, str]] = []
    for test_id in old.keys() & new.keys():
        before = old[test_id]["outcome"]
        after = new[test_id]["outcome"]
        if before == after:
            continue
        change = {"test_id": test_id, "from": before, "to": after}
        if before == "passed" and after == "failed":
            regressions.append(change)
        elif before == "failed" and after == "passed":
            improvements.append(change)
        else:
            coverage.append(change)
    removed = sorted(old.keys() - new.keys())
    added = sorted(new.keys() - old.keys())
    return {
        "regressions": sorted(regressions, key=lambda c: c["test_id"]),
        "improvements": sorted(improvements, key=lambda c: c["test_id"]),
        "coverage_changes": sorted(coverage, key=lambda c: c["test_id"]),
        "removed_tests": removed,
        "added_tests": added,
        "counts": {
            "old": {k: sum(r["outcome"] == k for r in old.values()) for k in ("passed", "failed", "skipped")},
            "new": {k: sum(r["outcome"] == k for r in new.values()) for k in ("passed", "failed", "skipped")},
        },
    }


def report(result: dict[str, Any], as_json: bool) -> None:
    if as_json:
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return
    counts = result["counts"]
    for label in ("old", "new"):
        c = counts[label]
        print(f"{label}: passed {c['passed']}  failed {c['failed']}  skipped {c['skipped']}")
    for key, title in (
        ("regressions", "回退（passed -> failed）"),
        ("improvements", "改善（failed -> passed）"),
        ("coverage_changes", "覆盖状态变化（含 passed -> skipped）"),
    ):
        items = result[key]
        if not items:
            continue
        print(f"\n{title}: {len(items)}")
        for item in items[:20]:
            print(f"  {item['test_id']}: {item['from']} -> {item['to']}")
        if len(items) > 20:
            print(f"  … 其余 {len(items) - 20} 条")
    for key, title in (("removed_tests", "测试消失"), ("added_tests", "新测试出现")):
        items = result[key]
        if not items:
            continue
        print(f"\n{title}: {len(items)}")
        for test_id in items[:20]:
            print(f"  {test_id}")
        if len(items) > 20:
            print(f"  … 其余 {len(items) - 20} 条")
    verdict = "有回退" if result["regressions"] else "无回退"
    print(f"\n结论：{verdict}")


def self_test() -> int:
    """钉住核心规则：一通过一失败互相抵消仍必须报回退。"""
    old = {
        "a.js": {"outcome": "passed"},
        "b.js": {"outcome": "failed"},
        "c.js": {"outcome": "passed"},
    }
    new = {
        "a.js": {"outcome": "failed"},
        "b.js": {"outcome": "passed"},
        "c.js": {"outcome": "passed"},
    }
    result = compare(old, new)
    assert [r["test_id"] for r in result["regressions"]] == ["a.js"], result
    assert [i["test_id"] for i in result["improvements"]] == ["b.js"], result
    assert result["counts"]["old"]["passed"] == 2
    assert result["counts"]["new"]["passed"] == 2
    print("self-test ok")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[1] == "--self-test":
        return self_test()
    as_json = "--json" in argv
    paths = [a for a in argv[1:] if a != "--json"]
    if len(paths) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        old, old_dup = load_artifact(paths[0])
        new, new_dup = load_artifact(paths[1])
    except (OSError, ValueError) as e:
        print(f"输入错误：{e}", file=sys.stderr)
        return 2
    if old_dup or new_dup:
        print(f"重复 test ID：old={old_dup[:5]} new={new_dup[:5]}", file=sys.stderr)
        return 2
    if not old or not new:
        print("制品为空 —— 不能据此判定回退", file=sys.stderr)
        return 2
    result = compare(old, new)
    report(result, as_json)
    return 1 if result["regressions"] else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
