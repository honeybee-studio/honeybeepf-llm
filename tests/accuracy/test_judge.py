"""Unit tests for the judge: no agent, no network."""
import unittest

from .judge import record, verdict
from .model import Case, Record, Tokens, Verdict


def case(expect: Tokens | None) -> Case:
    return Case("c", "openai", "json", "src", "api.openai.com/v1/chat/completions", "application/json", b"{}", expect, "")


LINE = "INFO LLM SUCCESS | PID: 1 | Model: gpt-4o | Transport: tls | Latency: 0.01s | Tokens: 15 (Prompt: 11, Compl: 4{}) | x"


class JudgeTest(unittest.TestCase):
    def test_reads_tokens_cache_and_unparsed_lines(self) -> None:
        rec = record([LINE.format(", Thoughts: 2, Cache read: 5, Cache write: 1"), "\x1b[2mLLM UNPARSED | PID: 1"])
        self.assertEqual(rec, Record([Tokens(11, 4, 5, 1)], unparsed=True))

    def test_exact_usage_once_is_ok_and_anything_else_is_not(self) -> None:
        want = case(Tokens(11, 4))
        self.assertIs(verdict(want, record([LINE.format("")])), Verdict.OK)
        self.assertIs(verdict(want, record([LINE.format("")] * 2)), Verdict.WRONG)
        self.assertIs(verdict(want, record([LINE.format(", Cache read: 3, Cache write: 0")])), Verdict.WRONG)
        self.assertIs(verdict(want, Record()), Verdict.MISSED)
        self.assertIs(verdict(want, Record(unparsed=True)), Verdict.UNPARSED)

    def test_a_response_without_usage_must_not_be_recorded(self) -> None:
        self.assertIs(verdict(case(None), Record()), Verdict.OK)
        self.assertIs(verdict(case(None), record([LINE.format("")])), Verdict.WRONG)


class ReportTest(unittest.TestCase):
    def test_each_http_version_gets_a_column_and_gaps_count_once(self) -> None:
        from .model import Result
        from .report import table

        ok, gap = case(Tokens(11, 4)), Case("g", "cohere", "json", "src", "api.cohere.com/v1/chat", "", b"", None, "gap")
        results = [
            Result(ok, "HTTP/1.1", Record([Tokens(11, 4)]), Verdict.OK),
            Result(ok, "HTTP/2", Record(), Verdict.MISSED),
            Result(gap, "HTTP/1.1", Record(), Verdict.MISSED),
            Result(gap, "HTTP/2", Record(), Verdict.MISSED),
        ]
        lines = table(results).splitlines()
        self.assertEqual(lines[0], "| Provider / API | Response | HTTP/1.1 | HTTP/2 | Known gaps |")
        self.assertIn("| openai | json | 1 / 1 | 0 / 1 |  |", lines)
        self.assertEqual(lines[-1], "| **all** | | **1 / 1** | **0 / 1** | 1 |")


if __name__ == "__main__":
    unittest.main()
