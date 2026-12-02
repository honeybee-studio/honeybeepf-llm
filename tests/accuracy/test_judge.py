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


if __name__ == "__main__":
    unittest.main()
