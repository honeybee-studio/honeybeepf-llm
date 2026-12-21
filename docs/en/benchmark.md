# Overhead benchmark

What the agent costs on a node, measured by a script anyone can rerun: [`tests/benchmark/overhead/overhead.py`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/tests/benchmark/overhead/overhead.py). Results from each release are added below and old ones are kept, so changes over time stay visible.

## Method

The script runs on one Linux host or VM as root and needs only `python3` and the `openssl` CLI (no Docker, no cluster). It starts a local HTTPS mock of the OpenAI Chat Completions API, then runs every case twice per round, once without the agent and once with a freshly started agent, alternating which goes first, after one discarded 5 s pass. Each cell is the median of three rounds; token accuracy is summed over them.

| Metric | How it is measured |
|---|---|
| Agent CPU | user + system CPU time of the agent process (`/proc/<pid>/stat`) from the start of the load until its log is quiet for 2 s, per 1,000 requests. Uprobe time is spent in the traced processes, so it shows in the application columns instead |
| Agent memory | at the end of the load: `RssAnon` and `RssFile` from `/proc/<pid>/status`, `Pss` from `smaps_rollup`, and the `memlock` of every BPF map the agent holds (the figure `bpftool map` shows) |
| Application impact | requests/s and p50/p99 latency of the client processes, with and without the agent |
| Non-LLM TLS traffic | the `non-llm` case: 95% of requests go to a host no provider serves (GET and POST), 5% are LLM calls |
| Startup | agent start until `Active probe registered: llm` (libraries found and attached; the exec and open watchers load just after), with 1,000 idle processes on the node, 50 of them with `libssl` loaded |
| Accuracy under load | the sum of `Tokens:` in the agent's `LLM SUCCESS` lines over the sum of `prompt_tokens + completion_tokens` the mock returned; for a run below 100%, its `LLM UNPARSED` count and kernel counters (`[LLM stats]`) are listed |

Cases (4 client processes, each with one keep-alive connection per host):

| Case | Load | Requests |
|---|---|---|
| `llm` | fixed rate, 200 requests/s for 30 s | all LLM calls, half JSON and half SSE (chunked, one write per event) |
| `non-llm` | fixed rate, 200 requests/s for 30 s | 95% non-LLM, 5% LLM |
| `max` | as fast as the clients can go for 30 s | all LLM calls |

Every LLM call asks for a random `max_tokens` (1–512) from a seeded generator; the mock returns exactly that many completion tokens and 13 prompt tokens, a fresh response id, and the response headers api.openai.com sends (`openai-version`, `openai-organization`, `openai-processing-ms`, `x-request-id`). The tokens a tool should record are the ones in the responses the clients received. The seed, rate, duration, rounds, process count and a delay before the clients start (`--client-delay`, 0 by default) are flags; the defaults are the numbers above.

The agent runs as the Helm chart runs it: `BUILTIN_PROBES__LLM=true`, `RUST_LOG=info`. No OTLP endpoint is set, so export cost is not included.

Things this does not show:

- Agent CPU has a fixed part that does not grow with the request count: periodic timers and the ring-buffer readers' per-wake cost. The readers drain in batches (drain, then sleep 10 ms, so one wake covers more events as the rate rises) and otherwise block on the ring fd, so per request the CPU is lower at higher rates; compare `llm` with `max`.
- The mock answers at once, so the latency columns show the agent's added cost per call in the worst case. Real provider calls take seconds, which hides it. A fixed-rate client counts latency from each request's scheduled start, so a stall is not hidden; its own wake-up delay is included on both sides.
- Client, mock and agent share the host's CPUs. The mock also uses OpenSSL, so its SSL calls pay the uprobe cost too (the kernel filter only keeps them from the agent): `max` loses more throughput than a client of a remote API.
- In `non-llm` each client keeps one connection per host, which the kernel filter drops as a whole after its first request. Non-LLM traffic that opens a new TLS connection per request is not measured.
- The clients are CPython (`http.client`, shared `libssl`). Other runtimes and HTTP/2 are not covered.

## Running it

Build the agent (see the README), then on the node to measure: `sudo python3 tests/benchmark/overhead/overhead.py --agent ./honeybeepf-llm --out results.md`

It takes about 10 minutes with the defaults. Use an otherwise idle host: the agent counts every LLM call on it, and on a VM a busy host shows as CPU steal in the report. Without `--agent` only the baseline runs, which checks the harness without root. `--cases` runs a subset; `--help` lists the flags.

The comparisons below use the same mock, clients and load:

- `overhead.py --agent ./obi --obi`, `--agent ./beyla --beyla` and `--agent ./agentsight --agentsight` measure the other eBPF agents the same way.
- `gateway.py --gateway litellm|litellm-no-callback|bifrost|agent-router --binary <path>` sends the calls through a gateway (as root: a CA made for the run joins the system certificate store while it lasts, so each gateway verifies the mock).
- Token counts are read from each tool's own metrics. For the OpenTelemetry GenAI histograms, the scripts take the `gen_ai.client.inference.operation.{input,output}_tokens` names of semantic-conventions-genai v0.1.0 and the `gen_ai.client.token.usage` name they replace, and sum only the first one found.
- `sdk.py --python <env> --instrument otel|openllmetry|openlit` makes the calls with the official `openai` SDK, with and without an instrumentation library turned on in the same environment.

## Compared with other tools

Measured on 2026-12-21 on the same VM as the v0.5.0 results, now on kernel 7.0.0-48-generic (7.0.0-44 on 2026-11-28), with the same load and five rounds per cell (AgentSight three, to fit the one-hour limit the VM harness puts on one run). Every tool was measured the same day, honeybeepf-llm v0.7.0 included, as a comparison run rather than a release result (those are under Results); each table names the versions. The VM was slower at `max` than on 2026-11-28 (about 9,600 calls/s straight to the mock instead of 11,000), so compare `max` numbers only within one date. Each tool runs as its docs say to run it, with the least it needs to count tokens; every setting is in the scripts. If one is not how a tool should be run, please [open an issue](https://github.com/honeybee-studio/honeybeepf-llm/issues): it will be measured again.

The tools count tokens in three ways, which cost in different places: an **agent** on the node (its own process), a **gateway** every call passes through (its own processes, and a hop on every call), or a **library** in the app (CPU in the app's own processes). The table puts the cost each way adds side by side; the sections below give the settings and the full numbers.

| `llm` case, 200 calls/s (2026-12-21) | Way | Added CPU s / 1,000 calls | Added memory | App p99 ms, without → with | Tokens recorded (`llm` · `max`) |
|---|---|---|---|---|---|
| honeybeepf-llm v0.7.0 | agent | 0.050 | 22 MB | 2.62 → 2.28 | 100% · 100% |
| OBI v1.0.0 | agent | 0.350 | 90 MB | 2.23 → 3.46 | 99.29% · 99.98% |
| Grafana Beyla 3.47.0 | agent | 0.631 | 158 MB | 3.16 → 3.74 | 99.53% · 96.02% |
| OBI v1.0.1 | agent | 0.696 | 136 MB | 2.45 → 3.32 | 99.25% · 94.20% |
| AgentSight v1.0.36 | agent | 1.169 | 201 MB | 2.80 → 2.77 | 100% · 0.01% |
| Bifrost v2.9.2 | gateway | 1.752 | 628 MB | 2.83 → 3.27 | 100% · 100% |
| Agent Router v1.3.0 (formerly Envoy AI Gateway) | gateway | 1.862 | 296 MB | 1.17 → 6.59 | 100% · 100% |
| LiteLLM 1.114.2, Prometheus callback off | gateway | 14.55 | 3,005 MB | 2.45 → 1,602 (fell behind) | none (no metrics) |
| LiteLLM 1.114.2, Prometheus callback on | gateway | 15.87 | 3,036 MB | 2.77 → 3,603 (fell behind) | 100% · 100% |
| OpenTelemetry openai-v2 2.4b0 | library | 0.493 | 10 MB per app process | 9.00 → 8.81 | 100% · 100% |
| OpenLIT 1.45.0 | library | 1.150 | 56 MB per app process | 14.13 → 11.96 | 100% · 100% |
| OpenLLMetry 0.64.1 | library | 1.356 | 28 MB per app process | 6.66 → 10.54 | 100% · 100% |

- Every row is what counting adds, and nothing the app spends anyway: for an agent or a gateway, its own processes (CPU, and PSS of all of them); for a library, the app's CPU and each app process's maximum RSS with the library on, minus the same with it off. With many app processes on a node, a library's memory adds up per process.
- The library rows on their own: the app's CPU with the `openai` SDK alone was 2.51, 2.55 and 2.47 s per 1,000 calls (openai-v2, OpenLIT, OpenLLMetry), and 3.00, 3.70 and 3.82 s with the library on; max RSS per app process went from 82, 100 and 83 MB to 93, 155 and 111 MB. Their p99 moves more between runs than the library adds.
- Each row is its own run, so the p99 without the tool differs between rows (1.2 to 3.2 ms for the same load): compare a row's two values, not one row's with another's.
- A gateway does more than count: keys, routing, retries, budgets and caching. A library also builds traces. The agents only record.

### Agents on the node

All of them read TLS with eBPF uprobes on the shared `libssl`; the agent runs as a separate process. Measured 2026-12-21.

| | honeybeepf-llm v0.7.0 | OBI v1.0.0 | Grafana Beyla 3.47.0 | OBI v1.0.1 | AgentSight v1.0.36 |
|---|---|---|---|---|---|
| CPU s / 1k calls: `llm` · `non-llm` · `max` | 0.050 · 0.017 · 0.007 | 0.350 · 0.187 · 0.138 | 0.631 · 0.525 · 0.211 | 0.696 · 0.202 · 0.211 | 1.169 · 0.538 · 0.135 |
| PSS MB · BPF maps MB (`llm`) | 21.8 · 22.5 | 89.7 · 180.9 | 157.7 · 334.5 | 136.5 · 322.6 | 201.4 · 40.2 |
| `max` calls/s, without → with | 9,621 → 9,458 (−1.7%) | 9,677 → 5,379 (−44.4%) | 9,608 → 5,001 (−47.9%) | 9,654 → 5,045 (−47.7%) | 9,595 → 7,843 (−18.3%) |
| `max` p99 ms, without → with | 0.88 → 1.15 | 0.88 → 3.35 | 0.88 → 3.07 | 0.88 → 3.15 | 0.88 → 1.08 |
| Tokens recorded: `llm` · `non-llm` · `max` | 100% · 100% · 100% | 99.29% · 98.11% · 99.98% | 99.53% · 97.15% · 96.02% | 99.25% · 98.21% · 94.20% | 100% · 100% · 0.01% |
| Start, 1,000 idle processes | 0.17 s | 4.06 s | 3.91 s | 5.49 s | 0.28 s |

- **OBI and Beyla** run with the same config file, which Beyla takes because its `ebpf` and `prometheus_export` sections are OBI's (Beyla's `pkg/beyla/config.go`); both `OTEL_EBPF_*` and `BEYLA_*` discovery variables are set, and which of the two Beyla read was not checked. The config turns on the OpenAI GenAI capture on the `python3` processes, a 64 KB HTTP buffer (as in OBI's own GenAI tests) and only the `genai` metrics, kept for Prometheus and not scraped during a run. Tokens come from the `gen_ai_client_token_usage` sums, the name all three versions still export. Each instruments a process only once it has found it, so the clients of every agent start 5 s after the agent. Neither keeps a count of the calls it could not read. Both build an HTTP span for every request they see: the table is what counting LLM tokens with them costs, not a measure of OBI or Beyla as a whole.
- OBI recognizes an OpenAI call over HTTP/1.1 by the response headers api.openai.com sends or, since [OBI #4208](https://github.com/open-telemetry/opentelemetry-ebpf-instrumentation/pull/4208) (merged 2026-12-07), also without them: by the exact path (`/v1/chat/completions` and four others) and, in OBI's code, a model name starting with `gpt`; a path prefix such as `/openai/v1/...` is not covered. Beyla 3.47.0's release notes list #4208; OBI v1.0.1's do not, and whether it has it was not checked. The mock sends the headers, so this run does not show the fallback on its own.
- Beyla 3.47.0 publishes no binary on its GitHub release; the `beyla` binary comes from the `grafana/beyla:3.47.0` image (linux/amd64 manifest `sha256:341384d5…`), with each layer's digest checked. OBI v1.0.1 is its release tarball; OBI v1.0.0 is the binary measured on 2026-11-28, run again on the same day as the others. Its CPU and memory in `llm` were within 7% of 2026-11-28 (0.350 against 0.376 s per 1,000 calls, 90 against 84 MB), so the higher CPU, memory and BPF maps of v1.0.1 and Beyla 3.47.0 in the `llm` and `max` cases are not an effect of the kernel or the VM; which change in them adds it was not examined. In `non-llm`, v1.0.1's CPU and BPF maps are close to v1.0.0's.
- **AgentSight** runs `record -c python3 --no-server`; tokens come from `report token`, and CPU and memory include the two loaders it starts (`sslsniff`, `process`). The mock runs under another name so AgentSight does not trace it, which spares it the mock's half of the work that the other agents do. At `max` it recorded 0.01% of the tokens. Its `capture_loss` counter could not be read in the measured run; in a 5 s check run the same day it showed 524,263 events dropped at `max` (0 in the other cases). For v1.0.35 on 2026-11-28 the cause was that each SSL call reserves a 256 KB slot in a 16 MB ring buffer, so 64 calls in flight fill it; v1.0.36 was not examined further.
- honeybeepf-llm keeps every call it cannot read in `honeybeepf_llm_responses_unparsed_total` with a reason; none were lost.

### Gateways

`gateway.py` runs the `llm` and `max` cases straight to the mock and through the gateway, which the clients call over plain HTTP on the node, as an in-cluster app would. Each gateway verifies the mock's certificate and starts after 5 s of warm-up calls from 8 threads, so its workers have loaded their code. Measured 2026-12-21.

| | Bifrost v2.9.2 | Agent Router v1.3.0 (formerly Envoy AI Gateway) | LiteLLM 1.114.2, callback off | LiteLLM 1.114.2, callback on |
|---|---|---|---|---|
| Settings | its 4-vCPU profile: pool 15,000, buffer 20,000, concurrency 5,000, `GOGC=200`; no inference auth (it needs virtual keys) | `aigw run` with its generated OpenAI config (its docs present it for local use; production runs the Kubernetes controller) | its production guide for one VM: a worker per vCPU (4), production mode, a master key, error logs only, no database (`--gateway litellm-no-callback`) | the same, plus its Prometheus callback (`--gateway litellm`) |
| CPU s / 1k calls: `llm` · `max` | 1.75 · 0.67 | 1.86 · 0.71 | 14.55 · 14.53 | 15.87 · 15.81 |
| PSS MB (processes) | 628 (1) | 296 (2) | 3,005 (6) | 3,036 (6) |
| `llm` calls/s and p99 ms through it (target 200/s) | 200 · 3.27 | 200 · 6.59 | 195 · 1,602 | 181 · 3,603 |
| `max` calls/s through it (about 9,600 straight) | 2,715 | 2,484 | 198 | 183 |
| Tokens counted by its metrics | 100% (`bifrost_{input,output}_tokens_total`) | 100% (`gen_ai_client_token_usage`) | none (no metrics) | 100% (`litellm_{input,output}_tokens_metric_total`) |
| USD counted by its metrics, against list price | 100% (`bifrost_cost_total`) | not read | none (no metrics) | 100% (`litellm_spend_metric_total`) |
| Start to its health check | 0.6 s | 1.4 s | 8.3 s | 8.3 s |

- List price: OpenAI's for gpt-4o-mini ($0.15 input and $0.60 output per 1M tokens), on the usage the clients received. The script reads no cost metric from Agent Router.
- `max` through a gateway is bound by its CPU and by the clients, each with one call in flight. The clients, the mock and the gateway share 4 vCPU. A gateway's CPU includes the one read of its `/metrics` at the end of each run.
- LiteLLM's Prometheus callback is not marked as an enterprise feature in its [Prometheus docs](https://docs.litellm.ai/docs/proxy/prometheus), and the 1.114.2 code checks no license for it. Both LiteLLM columns set `PROMETHEUS_MULTIPROC_DIR`, so with the callback on `/metrics` sums the four workers, as those docs say. The 2026-11-28 run left the callback off, so its row read "not exported": that was this benchmark's setting, not a LiteLLM limit. The callback adds about 9% CPU (14.55 to 15.87 s per 1,000 calls) and 32 MB.
- Either way LiteLLM used close to 3 cores, more than this VM leaves it next to the clients and the mock, and fell behind at 200 calls/s: 169 to 197 calls/s per round with the callback off (p99 0.9 to 9.1 s), 163 to 182 with it on (p99 3.4 to 10.7 s). On 2026-11-28 (1.110.0), an earlier run on the same VM with certificate verification off kept up (200 calls/s, p99 22 ms); that was not repeated. LiteLLM's own benchmark advises planning for about 100 calls/s per four-worker pod on an 8-vCPU c7a.2xlarge, with 651 ms p99 overhead at 200 calls/s ([v1.110.0](https://docs.litellm.ai/docs/benchmarks)). Options its tuning guide lists as optional, such as the Granian server or admission control, were not tried and may change these numbers.
- Agent Router v1.3.0 still exports `gen_ai.client.token.usage`, not the semantic-conventions-genai v0.1.0 names. Bifrost's profile preallocates 15,000 objects (`initial_pool_size`), which its docs describe as more memory for more speed.
- A real provider call takes seconds, which hides the milliseconds a gateway adds.

### Libraries in the app

`sdk.py` makes the same calls with the official `openai` SDK (sync client, JSON and `stream=True` with usage) and compares the app's CPU, memory and latency with the library off and on in the same Python 3.14 environment. Each library runs with its defaults, its data kept in memory (an OpenTelemetry in-memory span exporter and metric reader), so nothing is exported; tokens come from the `gen_ai.usage.*` attributes on its spans. Measured 2026-12-21.

| | OpenTelemetry openai-v2 2.4b0 | OpenLLMetry 0.64.1 | OpenLIT 1.45.0 |
|---|---|---|---|
| Records prompts and completions by default | no | yes | yes |
| App CPU s / 1k calls, off → on (`llm`) | 2.51 → 3.00 (+0.49) | 2.47 → 3.82 (+1.36) | 2.55 → 3.70 (+1.15) |
| Max RSS per app process MB, off → on | 82 → 93 | 83 → 111 | 100 → 155 |
| `max` calls/s, off → on | 1,388 → 1,255 (−9.6%) | 1,396 → 974 (−30.2%) | 1,418 → 1,025 (−27.7%) |
| Tokens recorded: `llm` · `max` | 100% · 100% | 100% · 100% | 100% · 100% |

- openai-v2 2.4b0 and OpenLIT 1.45.0 are still their latest releases. openai-v2 is installed with `opentelemetry-util-genai==0.4b0`: later releases of that package rename the module 2.4b0 imports. By its code, it records the tokens of a streamed call on its span only, not in its token metric. OpenLLMetry's tests cover Python up to 3.13; it ran on 3.14 here. OpenLIT 1.45.0 requires `openai` below 3, so its environment has `openai` 2.54.0 (3.51.0 in the others), and it also instruments `httpx` by default; it is given a local copy of its price file, which it downloads at start otherwise.

<details markdown>
<summary>Comparison of 2026-11-28 (kernel 7.0.0-44)</summary>

| `llm` case, 200 calls/s | Way | Added CPU s / 1,000 calls | Added memory | App p99 ms, without → with | Tokens recorded (`llm` · `max`) |
|---|---|---|---|---|---|
| honeybeepf-llm v0.5.0 | agent | 0.055 | 18 MB | 2.32 → 2.68 | 100% · 100% |
| OBI v1.0.0 | agent | 0.376 | 84 MB | 2.24 → 3.04 | 99.3% · 99.98% |
| AgentSight v1.0.35 | agent | 1.171 | 198 MB | 2.12 → 2.62 | 100% · 0.02% |
| Envoy AI Gateway v1.2.1 (now Agent Router) | gateway | 1.711 | 284 MB | 2.90 → 6.44 | 100% · 100% |
| Bifrost v2.5.1 | gateway | 2.537 | 491 MB | 2.40 → 8.04 | 100% · 100% |
| LiteLLM 1.110.0, Prometheus callback off | gateway | 12.56 | 2,365 MB | 2.26 → 4,000 (fell behind) | not exported |
| OpenTelemetry openai-v2 2.4b0 | library | 0.246 | 10 MB per app process | 10.76 → 8.84 | 100% · 100% |
| OpenLIT 1.45.0 | library | 0.993 | 56 MB per app process | 11.99 → 10.60 | 100% · 100% |
| OpenLLMetry 0.63.0 | library | 1.445 | 28 MB per app process | 9.25 → 11.26 | 100% · 100% |

`max` straight to the mock was about 11,000 calls/s that day. LiteLLM's "not exported" came from this benchmark leaving its Prometheus callback off.

</details>

### Not compared

| Tool | Why |
|---|---|
| Coroot node agent | its eBPF LLM support counts requests and latency, not tokens |
| Pixie | no LLM token parsing, and it needs Kubernetes |
| Aurva AIOStack | the repository holds Helm charts only; the agent is a prebuilt image that needs an account and sends its data to the vendor's service, where the token counts are shown |
| Portkey Gateway | its released open-source version (1.15.2) counts no tokens; analytics are in its hosted product |
| Helicone AI Gateway | it exports no token metric, and its repository has had no code change since July 2025 |
| TensorZero | archived and no longer maintained |
| Langfuse | it records nothing without a Langfuse server and keys |
| groundcover, New Relic, Sysdig AI Defense, Netskope | commercial products that need an account; some licenses limit publishing benchmarks |

## Results

The newest release comes first; earlier runs are folded below it.

### v0.5.0 (cf4b737), measured 2026-11-28

- Kernel 7.0.0-44-generic (Ubuntu 26.04.1 LTS), multipass VM: 4 vCPU of an Intel Core Ultra 5 225H, 7.7 GiB memory; CPU steal 0.0%; Python 3.14.4, OpenSSL 3.5.5; release build of tag v0.5.0, defaults as above except 5 rounds and `--client-delay 5` (as in the comparison with OBI)

| Case | req/s off | req/s on | p50 ms off | p50 ms on | p99 ms off | p99 ms on |
|---|---|---|---|---|---|---|
| `llm` | 200.12 | 200.13 | 0.77 | 0.85 | 1.70 | 2.55 |
| `non-llm` | 200.12 | 200.12 | 0.76 | 0.68 | 2.04 | 2.05 |
| `max` | 11,440 | 10,703 (−6.4%) | 0.32 | 0.35 | 0.78 | 0.89 |

| Case | CPU s / 1k req | RSS anon MB | RSS file MB | PSS MB | BPF maps MB | Tokens recorded |
|---|---|---|---|---|---|---|
| `llm` | 0.052 | 4.3 | 25.0 | 18.9 | 22.5 | 100% |
| `non-llm` | 0.022 | 4.3 | 25.3 | 19.1 | 22.5 | 100% |
| `max` | 0.006 | 4.3 | 25.2 | 19.0 | 22.5 | 100% |

Startup with 1,000 idle processes took 0.14 s. Against v0.3.2, CPU and the `max` throughput loss are the same within the noise (0.052 vs 0.055 s per 1,000 `llm` calls, −6.4% vs −6.6%); the BPF maps grew from 18.8 to 22.5 MB with the maps added since for Go `crypto/tls` reads, namespace scope and the AEAD probes. Every token was recorded in all runs.

### Earlier releases

<details markdown>
<summary>v0.3.2 (65d194e), measured 2026-11-17</summary>

- Kernel 7.0.0-43-generic (Ubuntu 26.04.1 LTS), multipass VM: 4 vCPU of an Intel Core Ultra 5 225H, 7.7 GiB memory; CPU steal 0.0%; Python 3.14.4, OpenSSL 3.5.5; release build of tag v0.3.2, defaults as above except 5 rounds

| Case | req/s off | req/s on | p50 ms off | p50 ms on | p99 ms off | p99 ms on |
|---|---|---|---|---|---|---|
| `llm` | 200.12 | 200.13 | 0.89 | 0.81 | 2.12 | 2.24 |
| `non-llm` | 200.12 | 200.12 | 0.78 | 0.81 | 1.80 | 2.18 |
| `max` | 11,601 | 10,840 (−6.6%) | 0.32 | 0.34 | 0.78 | 0.90 |

| Case | CPU s / 1k req | RSS anon MB | RSS file MB | PSS MB | BPF maps MB | Tokens recorded |
|---|---|---|---|---|---|---|
| `llm` | 0.055 | 4.4 | 27.3 | 21.4 | 18.8 | 100% |
| `non-llm` | 0.020 | 4.4 | 27.3 | 21.3 | 18.8 | 100% |
| `max` | 0.006 | 4.4 | 27.3 | 21.3 | 18.8 | 100% |

Startup with 1,000 idle processes took 0.14 s. v0.3.1 and v0.3.2 change no code on the measured path (release signing, more OpenAI-compatible hosts, chart defaults), and the numbers match v0.3.0 within the noise: 0.055 vs 0.053 s per 1,000 `llm` calls, the same memory, and −6.6% vs −6.7% at `max`. Every token was recorded in all five runs.

</details>

<details markdown>
<summary>v0.3.0 (9018cd7), measured 2026-11-14</summary>

- Kernel 7.0.0-43-generic (Ubuntu 26.04.1 LTS), multipass VM: 4 vCPU of an Intel Core Ultra 5 225H, 7.7 GiB memory; CPU steal 0.0%; Python 3.14.4, OpenSSL 3.5.5; release build of `main` at 9018cd7 with the version set to 0.3.0, defaults as above except 5 rounds

| Case | req/s off | req/s on | p50 ms off | p50 ms on | p99 ms off | p99 ms on |
|---|---|---|---|---|---|---|
| `llm` | 200.12 | 200.12 | 1.00 | 0.86 | 1.91 | 2.37 |
| `non-llm` | 200.13 | 200.13 | 0.73 | 0.81 | 1.84 | 2.06 |
| `max` | 11,707 | 10,918 (−6.7%) | 0.31 | 0.34 | 0.77 | 0.90 |

| Case | CPU s / 1k req | RSS anon MB | RSS file MB | PSS MB | BPF maps MB | Tokens recorded |
|---|---|---|---|---|---|---|
| `llm` | 0.053 | 4.4 | 27.2 | 21.2 | 18.8 | 100% |
| `non-llm` | 0.020 | 4.4 | 27.3 | 21.3 | 18.8 | 100% |
| `max` | 0.006 | 4.4 | 27.2 | 21.2 | 18.8 | 100% |

Startup with 1,000 idle processes took 0.16 s. Against v0.2.0, CPU per call is lower (0.053 vs 0.067 s per 1,000 `llm` calls), memory is 0.2 MB higher, and the `max` throughput cost is about the same (−6.7% vs −6.5%). Every token was recorded in all five runs.

</details>

<details markdown>
<summary>v0.2.0 (f8970f3), measured 2026-10-30</summary>

- Kernel 7.0.0-38-generic (Ubuntu 26.04.1 LTS), multipass VM: 4 vCPU of an Intel Core Ultra 5 225H, 7.7 GiB memory; CPU steal 0.0%; Python 3.14.4, OpenSSL 3.5.5; release build of tag v0.2.0, defaults as above except 5 rounds

| Case | req/s off | req/s on | p50 ms off | p50 ms on | p99 ms off | p99 ms on |
|---|---|---|---|---|---|---|
| `llm` | 200.12 | 200.13 | 0.81 | 0.89 | 1.90 | 2.47 |
| `non-llm` | 200.13 | 200.12 | 0.80 | 0.77 | 1.92 | 2.06 |
| `max` | 11,612 | 10,861 (−6.5%) | 0.32 | 0.34 | 0.76 | 0.99 |

| Case | CPU s / 1k req | RSS anon MB | RSS file MB | PSS MB | BPF maps MB | Tokens recorded |
|---|---|---|---|---|---|---|
| `llm` | 0.067 | 4.2 | 26.8 | 20.6 | 18.8 | 100% |
| `non-llm` | 0.048 | 4.2 | 26.7 | 20.6 | 18.8 | 100% |
| `max` | 0.008 | 4.2 | 26.7 | 20.5 | 18.8 | 100% |

Startup with 1,000 idle processes took 0.12 s. At 200 requests/s the latency differences are a few tenths of a millisecond and go both ways (the run with the agent is sometimes faster), so they are noise at this resolution. In `max` (about 10,900 LLM calls/s) every token was recorded in all five runs.

</details>
