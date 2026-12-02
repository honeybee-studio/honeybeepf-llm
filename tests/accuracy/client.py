"""Sends a case's recorded request with curl, through the real provider host name, to the local mock."""
import subprocess
from pathlib import Path

from .mock import CASE_HEADER
from .model import Case


def send(case: Case, workdir: Path) -> str:
    """The HTTP status curl got. curl links the system libssl, which the agent probes."""
    host = case.url.split("/", 1)[0]
    body = workdir / "request"
    body.write_bytes(case.request)
    out = subprocess.run(
        ["curl", "-sk", "--http1.1", "--max-time", "10", "--resolve", f"{host}:443:127.0.0.1",
         "-X", "POST", f"https://{case.url}", "-H", f"{CASE_HEADER}: {case.id}",
         "-H", f"Content-Type: {case.request_type}", "-H", "Authorization: Bearer accuracy-test",
         "--data-binary", f"@{body}", "-o", "/dev/null", "-w", "%{http_code}"],
        capture_output=True, text=True, check=False,
    )
    return out.stdout or "000"
