"""Runs every case through the agent: python3 -m tests.accuracy --agent <binary> (as root, on Linux)."""
import argparse
import importlib.util
import os
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path

from . import cases, judge, mock, report
from .agent import Agent
from .client import send
from .model import Result


@dataclass(frozen=True)
class Config:
    agent: Path
    cases: Path
    out: Path
    only: str
    protocols: tuple[str, ...]


def parse(argv: list[str] | None) -> Config:
    p = argparse.ArgumentParser(prog="python3 -m tests.accuracy", description=__doc__)
    p.add_argument("--agent", type=Path, required=True, help="honeybeepf-llm binary to check")
    p.add_argument("--cases", type=Path, default=cases.CASES)
    p.add_argument("--out", type=Path, default=Path("accuracy-results"), help="directory for results.json and report.md")
    p.add_argument("--only", default="", help="run only the cases whose id contains this")
    p.add_argument("--http", choices=["1.1", "2", "both"], default="both", help="HTTP version curl uses")
    a = p.parse_args(argv)
    protocols = {"1.1": ("HTTP/1.1",), "2": ("HTTP/2",), "both": ("HTTP/1.1", "HTTP/2")}[a.http]
    return Config(a.agent.resolve(), a.cases, a.out, a.only, protocols)


def self_signed(workdir: Path) -> tuple[Path, Path]:
    cert, key = workdir / "cert.pem", workdir / "key.pem"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=accuracy",
                    "-keyout", str(key), "-out", str(cert)], check=True, capture_output=True)
    return cert, key


def run(config: Config, workdir: Path) -> list[Result]:
    """Starts the mock and the agent, sends each case once, and judges the agent's log lines for it."""
    server = mock.start(config.cases, *self_signed(workdir), 443)
    agent = Agent(config.agent, workdir)
    try:
        if not agent.wait_ready():
            raise SystemExit(f"the agent did not attach its LLM probe; see {agent.log}")
        results = []
        for protocol in config.protocols:
            for case in (c for c in cases.load(config.cases) if config.only in c.id):
                mark = agent.mark()
                send(case, workdir, http2=protocol == "HTTP/2")
                rec = judge.record(agent.lines_since(mark))
                results.append(Result(case, protocol, rec, judge.verdict(case, rec)))
        return results
    finally:
        agent.stop()
        server.shutdown()


def main(argv: list[str] | None = None) -> int:
    config = parse(argv)
    if os.geteuid() != 0:
        raise SystemExit("run as root: the agent loads eBPF programs")
    if "HTTP/2" in config.protocols and importlib.util.find_spec("h2") is None:
        raise SystemExit("HTTP/2 cases need the h2 package (python3-h2); or pass --http 1.1")
    with tempfile.TemporaryDirectory(prefix="hb-accuracy-") as tmp:
        results = run(config, Path(tmp))
    config.out.mkdir(parents=True, exist_ok=True)
    report.write_json(results, config.out / "results.json")
    summary = report.table(results)
    failed = report.failures(results)
    (config.out / "report.md").write_text(summary + "\n")
    print(summary)
    print("\n".join(["", "Failed:", *failed]) if failed else "\nEvery case matches the provider's usage.")
    return 1 if failed else 0
