"""The results as a Markdown table per provider and API, the failures, and a JSON file."""
import json
from collections import defaultdict
from dataclasses import asdict
from pathlib import Path

from .model import Result, Verdict


def recorded(results: list[Result], protocol: str) -> str:
    """'ok / checked' over the cases that are not known gaps, for one HTTP version."""
    checked = [r for r in results if r.protocol == protocol and not r.case.gap]
    return f"{sum(r.verdict is Verdict.OK for r in checked)} / {len(checked)}" if checked else ""


def table(results: list[Result]) -> str:
    """Recorded exactly / cases, per provider and response kind and per HTTP version; known gaps apart."""
    protocols = list(dict.fromkeys(r.protocol for r in results))
    rows: dict[tuple[str, str], list[Result]] = defaultdict(list)
    for r in results:
        rows[(r.case.provider, r.case.kind)].append(r)
    lines = ["| Provider / API | Response | " + " | ".join(protocols) + " | Known gaps |",
             "|---|---|" + "---|" * len(protocols) + "---|"]
    for (provider, kind), rs in sorted(rows.items()):
        gaps = len({r.case.id for r in rs if r.case.gap})
        cells = " | ".join(recorded(rs, p) for p in protocols)
        lines.append(f"| {provider} | {kind} | {cells} | {gaps or ''} |")
    gaps = len({r.case.id for r in results if r.case.gap})
    cells = " | ".join(f"**{recorded(results, p)}**" for p in protocols)
    lines.append(f"| **all** | | {cells} | {gaps} |")
    return "\n".join(lines)


def failures(results: list[Result]) -> list[str]:
    """One line per failed case: a wrong or missing record, or a known gap that now passes."""
    out = []
    for r in results:
        if not r.failed:
            continue
        want = "now passes: remove its gap" if r.case.gap else f"expected {r.case.expect}"
        out.append(f"{r.case.id} over {r.protocol}: {r.verdict.value}, recorded {r.record.tokens or '-'}, {want} ({r.case.source})")
    return out


def write_json(results: list[Result], path: Path) -> None:
    """Every case with its verdict, for CI artifacts."""
    rows = [{"id": r.case.id, "protocol": r.protocol, "verdict": r.verdict.value, "failed": r.failed, "gap": r.case.gap,
             "expect": asdict(r.case.expect) if r.case.expect else None,
             "recorded": [asdict(t) for t in r.record.tokens]} for r in results]
    path.write_text(json.dumps(rows, indent=1) + "\n")
