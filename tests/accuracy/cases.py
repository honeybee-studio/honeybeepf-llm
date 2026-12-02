"""Loads cases.json, the recorded responses and the usage each one reports."""
import base64
import json
from pathlib import Path

from .model import Case, Tokens

CASES = Path(__file__).with_name("cases.json")
READ_SIZE = 64 << 10


def read_json(path: Path = CASES) -> list[dict]:
    """The cases file as JSON, read in 64 KiB pieces: the host folder a CI kernel VM mounts returned corrupt
    bytes for a single large read on RHEL 9 kernels."""
    with path.open("rb") as f:
        return json.loads(b"".join(iter(lambda: f.read(READ_SIZE), b"")))


def parse_tokens(counts: str, cache: str) -> Tokens | None:
    """'prompt/completion' and 'read/write' as Tokens; 'none' is a response with no usage."""
    if counts == "none":
        return None
    prompt, completion = (int(n) for n in counts.split("/"))
    read, write = (int(n) for n in cache.split("/"))
    return Tokens(prompt, completion, read, write)


def load(path: Path = CASES) -> list[Case]:
    """Every case in the file, in file order."""
    return [
        Case(
            id=c["id"],
            provider=c["provider"],
            kind=c["kind"],
            source=c["source"],
            url=c["url"],
            request_type=c["request_type"],
            request=base64.b64decode(c["request"]),
            expect=parse_tokens(c["expect"], c["expect_cache"]),
            gap=c["gap"],
        )
        for c in read_json(path)
    ]
