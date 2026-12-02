"""Reads the agent's log lines for a case and compares them with the case's usage. No I/O."""
import re

from .model import Case, Record, Tokens, Verdict

SUCCESS = re.compile(r"LLM SUCCESS .*\(Prompt: (\d+), Compl: (\d+)(?:, Thoughts: \d+)?(?:, Cache read: (\d+), Cache write: (\d+))?\)")
ANSI = re.compile(r"\x1b\[[0-9;]*m")


def record(lines: list[str]) -> Record:
    """The records in a case's log lines."""
    tokens, unparsed = [], False
    for line in (ANSI.sub("", raw) for raw in lines):
        if m := SUCCESS.search(line):
            prompt, completion, read, write = (int(g or 0) for g in m.groups())
            tokens.append(Tokens(prompt, completion, read, write))
        elif "LLM UNPARSED" in line:
            unparsed = True
    return Record(tokens, unparsed)


def verdict(case: Case, rec: Record) -> Verdict:
    """OK when the agent recorded exactly the provider's usage once, or nothing for a response without usage."""
    if case.expect is None:
        return Verdict.WRONG if rec.tokens else Verdict.OK
    if not rec.tokens:
        return Verdict.UNPARSED if rec.unparsed else Verdict.MISSED
    if len(rec.tokens) != 1:
        return Verdict.WRONG
    got, want = rec.tokens[0], case.expect
    if (got.prompt, got.completion) != (want.prompt, want.completion):
        return Verdict.WRONG
    # The cache counts are compared when the recording used the cache; otherwise a nonzero one is wrong.
    cache = (got.cache_read, got.cache_write)
    return Verdict.OK if cache == (want.cache_read, want.cache_write) else Verdict.WRONG
