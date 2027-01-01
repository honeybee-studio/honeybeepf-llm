#!/usr/bin/env bash
# Per-kernel BPF compatibility test. /etc/hosts redirects the LLM provider
# domains to a local TLS mock so we never hit real APIs from CI; curl still
# sends the real Host header, which is what the agent's parser matches on.
set -euo pipefail

cd /host

uname -r
if ! mount | grep -q ' on /sys/fs/bpf type bpf'; then
  echo "::error::bpffs not mounted at /sys/fs/bpf — BPF probe load will fail"
  exit 1
fi

apt-get install -y --no-install-recommends curl ca-certificates openssl python3 >/dev/null 2>&1 || true

openssl req -x509 -newkey rsa:2048 -keyout /tmp/key.pem -out /tmp/cert.pem \
  -days 1 -nodes -subj "/CN=mock" 2>/dev/null

cat > /tmp/mock.py <<'PY'
# Answers like the providers with known token counts: OpenAI JSON, OpenAI SSE, gzip-encoded OpenAI JSON
# (X-Smoke-Gzip) and Anthropic Messages with a cache read.
import gzip, http.server, json, ssl, socketserver
OPENAI = {"id": "c1", "object": "chat.completion", "model": "gpt-4o",
          "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
          "usage": {"prompt_tokens": 11, "completion_tokens": 4, "total_tokens": 15}}
ANTHROPIC = {"id": "m1", "type": "message", "role": "assistant", "model": "claude-test",
             "content": [{"type": "text", "text": "hi"}], "stop_reason": "end_turn",
             "usage": {"input_tokens": 25, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 0,
                       "output_tokens": 15}}
def sse(events):
    return b"".join(b"data: " + json.dumps(e).encode() + b"\n\n" for e in events) + b"data: [DONE]\n\n"
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        ctype, enc = "application/json", None
        if self.path.endswith("/messages"):
            data = json.dumps(ANTHROPIC).encode()
        elif body.get("stream"):
            ctype = "text/event-stream"
            chunk = {"id": "c1", "object": "chat.completion.chunk", "model": "gpt-4o"}
            data = sse([dict(chunk, choices=[{"index": 0, "delta": {"content": "hi"}}]),
                        dict(chunk, choices=[], usage=OPENAI["usage"])])
        else:
            data = json.dumps(OPENAI).encode()
        if self.headers.get("X-Smoke-Gzip"):
            data, enc = gzip.compress(data), "gzip"
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        if enc:
            self.send_header("Content-Encoding", enc)
        self.end_headers()
        self.wfile.write(data)
    def log_message(self, *_): pass
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain('/tmp/cert.pem', '/tmp/key.pem')
# Its closed connections wait 60 s in TIME_WAIT; with reuse they do not keep the next server off port 443.
socketserver.TCPServer.allow_reuse_address = True
srv = socketserver.TCPServer(('127.0.0.1', 443), H)
srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
srv.serve_forever()
PY

python3 /tmp/mock.py >/dev/null 2>&1 &
MOCK_PID=$!

# wait until mock accepts TLS (max ~10s)
for _ in $(seq 1 20); do
  curl -sk --connect-timeout 1 -o /dev/null https://127.0.0.1 2>/dev/null && break
  sleep 0.5
done
curl -sk --connect-timeout 1 -o /dev/null https://127.0.0.1 || {
  echo "::error::mock TLS server failed to start"
  exit 1
}

cat >> /etc/hosts <<EOF
127.0.0.1 api.openai.com
127.0.0.1 api.anthropic.com
127.0.0.1 generativelanguage.googleapis.com
EOF

export BUILTIN_PROBES__LLM=true
export BUILTIN_PROBES__INTERVAL=2
export RUST_LOG=info

# Configure one plaintext provider so the sockops/sk_msg/sk_skb programs load and the cgroup-v2 gate
# runs. A throwaway kubeconfig lets the client build (no cluster in CI); 127.0.0.1 resolves via DNS.
cat > /tmp/kubeconfig.yaml <<'EOF'
apiVersion: v1
kind: Config
clusters: [{name: x, cluster: {server: "https://127.0.0.1:1"}}]
users: [{name: x, user: {}}]
contexts: [{name: x, context: {cluster: x, user: x}}]
current-context: x
EOF
export KUBECONFIG=/tmp/kubeconfig.yaml
export LLM_PROVIDERS_CONFIG='{"providers":[{"name":"vllm","hosts":["127.0.0.1"],"plaintext":{"port":18080}}]}'

# A non-root program that started before the agent and whose libssl file is gone, as netty-tcnative deletes its own
# and a package upgrade replaces one in use: only a capability of the chart lets the agent open that library.
mkdir -m 755 /tmp/deleted-lib
cp "$(python3 -c 'import ssl; print(next(l.split()[-1] for l in open("/proc/self/maps") if "/libssl.so" in l))')" /tmp/deleted-lib/
cat > /tmp/deleted_lib.py <<'PY'
import http.client, os, ssl, time
print("loaded", flush=True)
while not os.path.exists("/tmp/deleted-lib-call"):
    time.sleep(0.1)
c = http.client.HTTPSConnection("api.openai.com", context=ssl._create_unverified_context(), timeout=5)
c.request("POST", "/v1/chat/completions", '{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}',
          {"Authorization": "Bearer fake-test-key", "Content-Type": "application/json"})
response = c.getresponse()
response.read()  # the token counts are in the body
print("client of a deleted libssl ->", response.status)
PY
# As that user from its start: the kernel gives root the /proc files of a program that changes its user while it runs.
LD_LIBRARY_PATH=/tmp/deleted-lib setpriv --reuid=65534 --regid=65534 --clear-groups \
  python3 /tmp/deleted_lib.py > /tmp/deleted_lib.log 2>&1 &
DELETED_LIB_PID=$!
for _ in $(seq 1 50); do
  grep -q loaded /tmp/deleted_lib.log && break
  sleep 0.1
done
rm -r /tmp/deleted-lib
grep -q '/tmp/deleted-lib/libssl.* (deleted)' "/proc/$DELETED_LIB_PID/maps" || {
  cat /tmp/deleted_lib.log
  echo "::error::the client does not use the deleted libssl"
  exit 1
}

# Run the agent with only the chart's capabilities in its bounding set, as the DaemonSet does, so a capability the
# agent needs but the chart does not grant fails here instead of on a user's node (CI itself runs as root).
CHART_CAPS=$(sed -n '/^securityContext:/,/^resources:/p' charts/honeybeepf-llm/values.yaml | tr -d '\r' \
  | sed -n 's/^ *- \([A-Z_]*\).*/\1/p' | grep -vx ALL)
echo "agent capabilities: ${CHART_CAPS//$'\n'/ }"
cat > /tmp/capexec.py <<'PY'
import ctypes, os, sys
# Capability numbers from linux/capability.h; a name the chart adds must be listed here.
NUMBERS = {"DAC_READ_SEARCH": 2, "NET_ADMIN": 12, "SYS_PTRACE": 19, "SYS_ADMIN": 21, "SYS_RESOURCE": 24, "PERFMON": 38, "BPF": 39}
PR_CAPBSET_DROP = 24
split = sys.argv.index("--")
keep = {NUMBERS[name] for name in sys.argv[1:split]}
last = int(open("/proc/sys/kernel/cap_last_cap").read())
prctl = ctypes.CDLL(None, use_errno=True).prctl
for cap in range(last + 1):
    if cap not in keep and prctl(PR_CAPBSET_DROP, cap, 0, 0, 0) != 0:
        sys.exit(f"drop capability {cap}: {os.strerror(ctypes.get_errno())}")
os.execv(sys.argv[split + 1], sys.argv[split + 1:])
PY
# shellcheck disable=SC2086 # one argument per capability
python3 /tmp/capexec.py $CHART_CAPS -- ./bin/honeybeepf-llm --verbose > /tmp/boot.log 2>&1 &
AGENT_PID=$!
# ~5s for BPF program load + verifier, ~3s for libssl scan / uprobe attach
sleep 8

# One call per case the token check below expects: OpenAI JSON, SSE and gzip, Anthropic with a cache read, then
# OpenAI JSON from the client of the deleted libssl.
call() {
  curl -sk --http1.1 --max-time 5 -X POST "$1" \
    -H 'Authorization: Bearer fake-test-key' \
    -H 'Content-Type: application/json' \
    "${@:3}" -d "$2" \
    -o /dev/null -w 'curl %{url_effective} -> %{http_code}\n' || true
}
CHAT='{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}'
call https://api.openai.com/v1/chat/completions "$CHAT"
call https://api.openai.com/v1/chat/completions '{"model":"gpt-4o","stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}'
call https://api.openai.com/v1/chat/completions "$CHAT" -H 'X-Smoke-Gzip: 1'
call https://api.anthropic.com/v1/messages '{"model":"claude-test","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}'
touch /tmp/deleted-lib-call
wait "$DELETED_LIB_PID" || true
cat /tmp/deleted_lib.log

sleep 3

# graceful then forceful — agent occasionally ignores SIGINT, don't hang `wait`
kill -INT "$AGENT_PID" 2>/dev/null || true
for _ in $(seq 1 10); do
  kill -0 "$AGENT_PID" 2>/dev/null || break
  sleep 0.3
done
kill -KILL "$AGENT_PID" 2>/dev/null || true
wait "$AGENT_PID" 2>/dev/null || true

kill "$MOCK_PID" 2>/dev/null || true
wait "$MOCK_PID" 2>/dev/null || true

cat /tmp/boot.log
sed -i -E 's/\x1b\[[0-9;]*m//g' /tmp/boot.log

# A working kprobe fallback logs the fentry error it replaced; that line is not a failure.
if grep -v 'libssl open watch: kprobe' /tmp/boot.log | grep -qiE 'panicked|FATAL|verifier|failed to attach|event="attach_failed"|failed to load|failed to create map|drop capability'; then
  echo "::error::BPF load/attach failure on $(uname -r)"
  exit 1
fi

grep -qE 'event="attach" kind="libssl"' /tmp/boot.log
grep -qE 'Active probe registered: llm' /tmp/boot.log

# Tokens, not only detection: each call above must be recorded with the mock's exact counts, and with its cost
# although no OTLP endpoint is set (the mock's Anthropic model has no price).
plain=$(sed -E 's/\x1b\[[0-9;]*m//g' /tmp/boot.log)
openai=$(grep -c 'LLM SUCCESS .*Model: gpt-4o .*Tokens: 15 (Prompt: 11, Compl: 4).* List cost: [<$]' <<<"$plain" || true)
anthropic=$(grep -c 'LLM SUCCESS .*Model: claude-test .*Tokens: 140 (Prompt: 125, Compl: 15, Cache read: 100, Cache write: 0).* List cost: no price known (unknown_model)' <<<"$plain" || true)
echo "token check: openai $openai/4 (json, sse, gzip, deleted libssl), anthropic $anthropic/1"
if [ "$openai" -ne 4 ] || [ "$anthropic" -ne 1 ]; then
  echo "::error::token counts or list cost not recorded as expected on $(uname -r)"
  exit 1
fi

# Plaintext capture must either enable (cgroup v2 + kernel 5.10+) or disable with a gate reason,
# never silently; a verifier rejection of its programs is already caught by the failure grep above.
grep -qE 'Plaintext capture (enabled|disabled)' /tmp/boot.log
if grep -qE 'Plaintext capture disabled' /tmp/boot.log; then
  grep -qE 'Plaintext capture disabled .*reason="(kernel older than 5\.10|no cgroup v2)' /tmp/boot.log
fi
