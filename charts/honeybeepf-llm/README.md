# honeybeepf-llm

Counts the tokens and USD cost of LLM API calls per Kubernetes pod, namespace and owner workload, with no gateway in
the request path and no SDK in the app. The agent runs as a DaemonSet, reads each call's plaintext from OpenSSL with
eBPF uprobes, and exports metrics over OpenTelemetry.

- **No app change.** Pods keep calling the provider directly; nothing to import, wrap or redeploy.
- **Providers built in:** OpenAI, Anthropic, Gemini, Amazon Bedrock, Azure OpenAI, Google Vertex AI and Meta, plus the
  OpenAI-compatible APIs of 25 hosted providers such as Groq, DeepSeek, Mistral, Qwen, Kimi and GLM. JSON and
  streaming, HTTP/1.1 and HTTP/2, cache and reasoning tokens.
- **Priced** from a dated built-in table, with your own prices and discounts on top.
- **Measured overhead:** about 52 µs of agent CPU per LLM call; 29 MB RSS (4 MB of heap, the rest its binary mapped
  from disk) plus 23 MB of BPF maps
  ([benchmark](https://honeybee-studio.github.io/honeybeepf-llm/benchmark/)).

## Requirements

- Linux 5.10+ or RHEL 8.10 / 9.6 / 9.7 nodes with BTF. x86-64 is tested on every kernel in CI; arm64 images are
  published and tested on fewer kernels.
- Applications that use OpenSSL (Python, Node.js, curl and anything else linked to `libssl`), GnuTLS
  (`libgnutls`) or Go 1.20+ `crypto/tls`. rustls and Java are not covered yet.
- Not GKE Autopilot or EKS Fargate. A cluster that enforces Pod Security needs a
  [namespace label](https://honeybee-studio.github.io/honeybeepf-llm/quickstart/#before-you-start) before the install.
- An OpenTelemetry Collector (OTLP gRPC) to receive the metrics, or none to only read the agent log.

The agent is not privileged. It adds the capabilities `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE`, `DAC_READ_SEARCH`,
`NET_ADMIN` and `SYS_RESOURCE`, runs with `hostPID`, and mounts the host's cgroup tree, tracefs and debugfs read-only. The
[security review](https://honeybee-studio.github.io/honeybeepf-llm/security-review/) explains each
one and what the agent can and cannot see.

## Install

```bash
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm \
  -n honeybeepf --create-namespace \
  --set output.otlp.endpoint=my-collector.monitoring:4317
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

Without `output.otlp.endpoint` the agent records calls, each with its estimated cost, in its log only. The
[install guide](https://honeybee-studio.github.io/honeybeepf-llm/install/) also sets up a Prometheus,
a Collector and the Grafana cost dashboard, and covers uninstall.

## Main values

<!-- --8<-- [start:values] -->
| Value | Default | What it does |
|---|---|---|
| `output.otlp.endpoint` | `""` | Collector to send metrics to: `host:port`, `http://` or `https://` |
| `output.otlp.caSecret`, `output.otlp.headersSecret` | empty | CA and auth headers for a collector outside the cluster |
| `output.otlp.exportInterval` | `""` (30 s) | Milliseconds between metric exports |
| `output.otlp.scrapeInterval` | `""` (60 s) | Milliseconds between Prometheus' scrapes of the collector; set it if yours differ, so that the first value of each new series is counted |
| `builtinProbes.llm.enabled` | `true` | Record LLM calls; `false` loads no eBPF program |
| `builtinProbes.llm.namespaces` | `[]` | Record only the pods of these namespaces; other pods' TLS data never leaves the kernel ([guide](https://honeybee-studio.github.io/honeybeepf-llm/guides/namespace-scope/)) |
| `builtinProbes.llm.podLabels` | `[]` | Pod labels copied onto the metrics, e.g. `team` or `cost-center` |
| `builtinProbes.llm.callEvents` | `false` | Log one `llm_call` event per recorded call, with tokens and list cost, for a log pipeline or FOCUS rows ([guide](https://honeybee-studio.github.io/honeybeepf-llm/guides/call-events/)) |
| `builtinProbes.llm.prices` | `{}` | Your prices or discounts, reloaded without a restart |
| `builtinProbes.llm.priceSync.enabled` | `false` | A CronJob takes each new signed price table between releases ([guide](https://honeybee-studio.github.io/honeybeepf-llm/guides/prices/#keep-the-built-in-table-current)) |
| `builtinProbes.llm.providers` | `[]` | More providers by host, path and usage fields, incl. in-cluster plain HTTP |
| `builtinProbes.llm.detectByShape` | `false` | Experimental: record OpenAI-, Anthropic- or Gemini-shaped calls to hosts no provider lists |
| `builtinProbes.llm.aead` | `false` | Experimental: record programs with a built-in BoringSSL or aws-lc, such as Claude Code ([guide](https://honeybee-studio.github.io/honeybeepf-llm/guides/built-in-tls/)) |
| `builtinProbes.llm.aeadExecutables` | `[]` | Limit `aead` to executables of these names, e.g. `[claude, codex]` |
| `alerts.budgets` and the other `alerts.*` | `{}` | Daily budgets and thresholds of the spend and capture-health alerts ([alerts](https://honeybee-studio.github.io/honeybeepf-llm/alerts/)) |
| `alerts.configMap.enabled` | `true` | Alert rules in ConfigMap `honeybeepf-llm-alert-rules`, which the bundled Prometheus loads when it runs in the same namespace |
| `alerts.prometheusRule.enabled` | `false` | The same rules as a PrometheusRule for the Prometheus Operator |
| `logFormat` | `text` | `json` writes one JSON object per line; audit events have target `audit` ([logs](https://honeybee-studio.github.io/honeybeepf-llm/guides/logs/)) |
| `resources` | 50m / 128Mi requested | Sized from the benchmark |

<!-- --8<-- [end:values] -->

Every value is commented in
[`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml).

## Metrics

`honeybeepf_llm_requests_total`, `honeybeepf_llm_tokens_total`, `honeybeepf_llm_cost_usd_total` and
`honeybeepf_llm_latency_seconds`, the names Prometheus stores through any Collector's `prometheus` exporter, labelled by model and by the calling pod's namespace, name and owner workload.
`honeybeepf_llm_responses_unparsed_total` counts calls the agent saw but could not record, with a reason, and
`honeybeepf_llm_tls_coverage_pods` counts pods it cannot see. The full list is in [the metrics reference](https://honeybee-studio.github.io/honeybeepf-llm/metrics/).
