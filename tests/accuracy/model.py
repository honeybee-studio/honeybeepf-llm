"""Cases, the tokens a case expects, and what the agent recorded for it."""
from dataclasses import dataclass, field
from enum import Enum


class Verdict(Enum):
    """How the agent's record compares with the provider's own usage."""

    OK = "ok"
    WRONG = "wrong"  # recorded, with other counts
    MISSED = "missed"  # no record
    UNPARSED = "unparsed"  # counted as unparsed


@dataclass(frozen=True)
class Tokens:
    """Prompt and completion tokens, cache read and write tokens."""

    prompt: int
    completion: int
    cache_read: int = 0
    cache_write: int = 0


@dataclass(frozen=True)
class Case:
    """One recorded request and response, and the usage the provider reported in it (None: no usage)."""

    id: str
    provider: str
    kind: str
    source: str
    url: str
    request_type: str
    request: bytes
    expect: Tokens | None
    gap: str


@dataclass(frozen=True)
class Record:
    """What the agent logged for one case."""

    tokens: list[Tokens] = field(default_factory=list)
    unparsed: bool = False


@dataclass(frozen=True)
class Result:
    """A case, its record and verdict; a known gap fails only if it starts to pass."""

    case: Case
    protocol: str  # "HTTP/1.1" or "HTTP/2"
    record: Record
    verdict: Verdict

    @property
    def failed(self) -> bool:
        return (self.verdict is Verdict.OK) == bool(self.case.gap)
