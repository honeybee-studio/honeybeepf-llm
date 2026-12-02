"""Runs the agent under test and reads the log lines it writes for each case."""
import os
import subprocess
import time
from pathlib import Path

READY = "Active probe registered: llm"
RECORD_LINE = ("LLM SUCCESS", "LLM FAILED", "LLM UNPARSED")
KUBECONFIG = """apiVersion: v1
kind: Config
clusters: [{name: x, cluster: {server: "https://127.0.0.1:1"}}]
users: [{name: x, user: {}}]
contexts: [{name: x, context: {cluster: x, user: x}}]
current-context: x
"""


class Agent:
    """The agent process and its log file; `lines_since` reads what it logged after a mark."""

    def __init__(self, binary: Path, workdir: Path) -> None:
        self.log = workdir / "agent.log"
        env = dict(os.environ, BUILTIN_PROBES__LLM="true", BUILTIN_PROBES__INTERVAL="2", RUST_LOG="info")
        if "KUBECONFIG" not in env:  # a build with the k8s feature needs a client config, not a cluster
            (workdir / "kubeconfig.yaml").write_text(KUBECONFIG)
            env["KUBECONFIG"] = str(workdir / "kubeconfig.yaml")
        with self.log.open("wb") as out:
            self.process = subprocess.Popen([str(binary), "--verbose"], stdout=out, stderr=subprocess.STDOUT, env=env)

    def wait_ready(self, timeout: float = 60) -> bool:
        """True once the LLM probe is attached; libssl uprobes then need a few more seconds."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and self.process.poll() is None:
            if READY in self.log.read_text(errors="replace"):
                time.sleep(3)
                return True
            time.sleep(0.5)
        return False

    def mark(self) -> int:
        return self.log.stat().st_size

    def lines_since(self, mark: int, wait: float = 2.0) -> list[str]:
        """Log lines after `mark`, waiting up to `wait` seconds for a record line (a response without usage has none)."""
        deadline = time.monotonic() + wait
        while True:
            with self.log.open("rb") as f:
                f.seek(mark)
                lines = f.read().decode(errors="replace").splitlines()
            if any(t in line for line in lines for t in RECORD_LINE) or time.monotonic() >= deadline:
                time.sleep(0.3)  # a second record for the same call would show up now
                with self.log.open("rb") as f:
                    f.seek(mark)
                    return f.read().decode(errors="replace").splitlines()
            time.sleep(0.2)

    def stop(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(5)
        except subprocess.TimeoutExpired:
            self.process.kill()
