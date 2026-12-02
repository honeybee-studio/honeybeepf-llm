"""The results as a Markdown table per provider and API, the failures, and a JSON file."""
import json
from collections import defaultdict
from dataclasses import asdict
from pathlib import Path

from .model import Result, Verdict


def table(results: list[Result]) -> str:
    """Recorded exactly / cases, per provider and response kind; known gaps counted apart."""
    rows: dict[tuple[str, str], list[Result]] = defaultdict(list)
    for r in results:
        rows[(r.case.provider, r.case.kind)].append(r)
    lines = ["| Provider / API | Response | Recorded exactly | Known gaps |", "|---|---|---|---|"]
    for (provider, kind), rs in sorted(rows.items()):
        checked = [r for r in rs if not r.case.gap]
        ok = sum(r.verdict is Verdict.OK for r in checked)
        lines.append(f"| {provider} | {kind} | {ok} / {len(checked)} | {len(rs) - len(checked) or ''} |")
    total = [r for r in results if not r.case.gap]
    lines.append(f"| **all** | | **{sum(r.verdict is Verdict.OK for r in total)} / {len(total)}** | "
                 f"{len(results) - len(total)} |")
    return "\n".join(lines)


def failures(results: list[Result]) -> list[str]:
    """One line per failed case: a wrong or missing record, or a known gap that now passes."""
    out = []
    for r in results:
        if not r.failed:
            continue
        want = "now passes: remove its gap" if r.case.gap else f"expected {r.case.expect}"
        out.append(f"{r.case.id}: {r.verdict.value}, recorded {r.record.tokens or '-'}, {want} ({r.case.source})")
    return out


def write_json(results: list[Result], path: Path) -> None:
    """Every case with its verdict, for CI artifacts."""
    rows = [{"id": r.case.id, "verdict": r.verdict.value, "failed": r.failed, "gap": r.case.gap,
             "expect": asdict(r.case.expect) if r.case.expect else None,
             "recorded": [asdict(t) for t in r.record.tokens]} for r in results]
    path.write_text(json.dumps(rows, indent=1) + "\n")
