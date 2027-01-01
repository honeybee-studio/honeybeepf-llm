# Metrics

The agent exports OpenTelemetry metrics under the names below, which Prometheus stores unchanged through a Collector's `prometheus` exporter. Cost metrics are on [Cost and prices](cost.md).

## The metrics

| Metric | Type | Labels |
|---|---|---|
| `honeybeepf_llm_requests_total` | counter | `model`, `status`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` |
| `honeybeepf_llm_tokens_total` | counter | same, plus `token_type` (`prompt` / `completion`) |
| `honeybeepf_llm_cache_read_tokens_total` | counter | same as requests (subset of prompt tokens) |
| `honeybeepf_llm_cache_write_tokens_total` | counter | same as requests (subset of prompt tokens) |
| `honeybeepf_llm_reasoning_tokens_total` | counter | same as requests (subset of completion tokens) |
| `honeybeepf_llm_latency_seconds` | histogram | same as requests |
| `honeybeepf_llm_responses_unparsed_total` | counter | `reason`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` |
| `honeybeepf_llm_usage_over_cap_total` | counter | `model`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` |
| `honeybeepf_llm_agent_session_active_seconds_total` | counter | `model`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` ([Managed Agents sessions](#managed-agents-sessions)) |
| `honeybeepf_llm_agent_session_tool_requests_total` | counter | same, plus `tool` (`web_search` / `web_fetch`) |
| `honeybeepf_llm_agent_session_baselines_total` | counter | same as active seconds |
| `honeybeepf_llm_agent_session_reports_dropped_total` | counter | same as active seconds, plus `reason` (`gap` / `line_too_long` / `stream_stopped`) |

## The agent's own metrics

| Metric | Type | Labels | What it shows |
|---|---|---|---|
| `honeybeepf_active_probes` | gauge | `probe`, `k8s_node_name` | probes attached on the node; the [alert](alerts.md) for an agent gone silent counts its series |
| `honeybeepf_llm_events_total` | counter | `stage`, `k8s_node_name` | TLS and plain-HTTP events in the kernel by stage: `enter`, `submit`, `reserve_fail` (ring buffer full), `discard`, `empty`, `truncated` (a write over 4 KB), `read_truncated` (a read over 16 KB), `handshake`, `fragment`, `filtered`, `plain_recv_truncated`, `out_of_scope` |
| `honeybeepf_llm_h2_resynced_total` | counter | the pod labels | HTTP/2 directions re-anchored after a capture gap |
| `honeybeepf_llm_h2_midjoin_recorded_total` | counter | the pod labels | calls recorded on an HTTP/2 connection the agent joined mid-stream, its host unknown |
| `honeybeepf_llm_provider_config_info` | gauge, always 1 | `config_hash`, `providers`, `provider_count`, `replaced_builtins` | the provider set the agent matches calls with |
| `honeybeepf_llm_tls_coverage_pods` | gauge | see [TLS coverage](guides/coverage.md) | pods by whether the TLS probes can read their calls |

## Labels

**Who made the call**

| Label | Value |
|---|---|
| `target_namespace`, `target_pod_name` | the pod that made the call |
| `target_workload_kind`, `target_workload_name` | its owner: a Deployment or Argo Rollout (through its ReplicaSet), a CronJob (through its Job, which needs the chart's `jobs get` permission), a StatefulSet or DaemonSet; `Pod` and the pod name for a pod without an owner; `unattributed` if the owner cannot be named |
| `target_pod_label_<name>` | a pod label you chose, see [pod labels](guides/pod-labels.md) |

**What the call was**

| Label | Value |
|---|---|
| `model` | the model the response names; if none (Gemini Decisions, Bedrock Converse), the request's top-level `model` (of a body over 4 KB, if it comes within the first 4 KB) or the model ID in a Bedrock `/model/{id}/...` path (an inference profile ARN is left out); with neither, `unknown`. A value is taken only if it is 1 to 128 printable ASCII characters (no spaces) |
| `transport` | `tls`, or `plain` for a call captured at the socket ([plain HTTP](guides/plaintext.md)); on requests, tokens and latency only |
| `operation` | `chat`, `embeddings`, or `agent_session` for the tokens of a [Managed Agents session](#managed-agents-sessions); on requests, tokens and latency |
| `modality` | `text`, `image`, `audio` or `video`, on tokens; text is what remains after the others |
| `status` | `success`, or `error` for a call that failed: an HTTP status of 400 or above, or an error in the body. A failed call has no tokens |
| `attempt` | `served`; `declined` for an earlier fallback attempt the provider billed but routed away from; `advisor` for an Anthropic advisor tool call, under the advisor model; `compaction` for a conversation summary Claude wrote on the server, under the served call's model; `interrupted` for what a streamed answer had reported when it was cut before its final usage (all four: tokens and cost, no request count); see [Cost and prices](cost.md#attempt-served-or-declined) |
| `match` | `shape` for a call to an unlisted host matched by its [shape](guides/detect-by-shape.md); absent for a call matched by its host, so `{match!="shape"}` keeps only those |
| `hop` | `gateway` for a call to a provider entry with `gateway: true`; absent otherwise, so `{hop!="gateway"}` counts a call through an in-cluster gateway once ([Calls through a gateway](cost.md#calls-through-a-gateway)) |

The bundled collector and Prometheus add labels of their own, such as `k8s_pod_name`, `k8s_node_name` and `namespace`: those name the agent's pod and node and the collector's namespace, not the caller. `instance` and `service_instance_id` are the agent's OpenTelemetry `service.instance.id`: the node name in Kubernetes (from `K8S_NODE_NAME`), or the host name in a binary install, where `OTEL_RESOURCE_ATTRIBUTES` can set another. It keeps the series of agents that share a Collector apart, and stays the same when the agent restarts; the bundled collector's `k8s_pod_name` still changes then.

## A new series starts at 0

`increase()` and `rate()` count how much a series grows between two scrapes, so a value that is already in its first sample is not counted: a Job that made one call would cost $0. The agent therefore exports each new counter series at 0 for 90 seconds, then adds everything it recorded meanwhile.

- The first value reaches Prometheus 2 to 3 minutes after the call. Later calls of the same series are not held back.
- It applies to every counter of calls, tokens and cost, and of what could not be recorded, since the dashboards, alerts and examples read all of them with `increase()` or `rate()`. It does not apply to `honeybeepf_llm_latency_seconds`, whose first observation is still missed, or to `honeybeepf_llm_events_total`, which starts with the agent.
- 90 seconds is one Prometheus scrape (60 s) plus one export (30 s). If your Prometheus scrapes at another interval, set the chart's `output.otlp.scrapeInterval`, or `METRICS_SCRAPE_INTERVAL` in a [binary install](run-binary.md), in milliseconds. The sum is capped at 10 minutes.
- An agent told to stop (a deleted pod, `systemctl stop`) first exports what it still holds back. `increase()` counts that only if Prometheus has already scraped the 0. An agent that is killed loses it.

## Managed Agents sessions

A Claude Managed Agents session runs its model calls on Anthropic's side, so they never cross the node. What crosses it is the session's running totals: in the response that creates the session (`POST /v1/sessions`) and in each `session.usage` event on its event stream (`GET /v1/sessions/{id}/events/stream`), sent when the session goes idle. The agent keeps each session's last totals and records only what they grew by, under the pod that reads the stream.

| Recorded | From the session's |
|---|---|
| `honeybeepf_llm_tokens_total`, `honeybeepf_llm_cache_read_tokens_total` and `honeybeepf_llm_cache_write_tokens_total`, with `operation="agent_session"` | input, output, cache read and cache write tokens |
| `honeybeepf_llm_cost_usd_total{cost_type="agent_session"}` | list cost: model tokens, runtime and server tools at Anthropic's list prices ([Cost and prices](cost.md#cost_type-how-the-cost-is-split)) |
| `honeybeepf_llm_agent_session_active_seconds_total` | seconds with at least one thread running, the duration its runtime is billed on |
| `honeybeepf_llm_agent_session_tool_requests_total` | web searches and fetches run by the server |

- `model` is the agent's model as the create response or a `session.updated` event names it, and `unknown` if the agent saw neither. A multi-agent session's tokens all go under its main agent's model.
- A session the agent did not see created (before a restart, or created by a pod on another node) starts from a baseline: its first report is not counted, so earlier usage is missed rather than counted twice. With more than 4,096 sessions on a node, the one reported least recently is dropped and starts over from a baseline if it reports again.
- `honeybeepf_llm_agent_session_baselines_total` counts each start from a baseline once, so it shows how many sessions may have usage the agent did not record. It gives no amount: the agent cannot tell a restart (usage already recorded) from a create it never saw. Its `model` is `unknown`, since the agent has not yet seen the session's model. Per namespace over a day: `sum by (target_namespace) (increase(honeybeepf_llm_agent_session_baselines_total[1d]))`.
- Reports are running totals, so the next report makes up for a lost one. Reports sent while the app has the stream closed never cross the node, and the next report after it reconnects makes them up. If the last report of a session is lost on the stream, what it grew by is never recorded; `honeybeepf_llm_agent_session_reports_dropped_total` shows that this can have happened.
- `honeybeepf_llm_agent_session_reports_dropped_total` counts event-stream lines the agent dropped unread, by `reason`: `gap` (bytes were lost on the connection, so the line being read is dropped; over HTTP/2 every session stream on that connection drops one), `line_too_long` (a line over 1 MiB) or `stream_stopped` (the rest of the stream is given up: a compressed stream cannot be read past lost bytes, and an HTTP/2 stream is given up past its connection's buffer budget; counted once). Whether a dropped line was a `session.usage` report cannot be known, so it counts lines, not lost reports. It is a lower bound: lines lost whole inside a gap, and a stream given up before its first event or on corrupt compression, are not counted. Its `model` is the session's model if seen, else `unknown`.
- A report seen twice, by two streams of one session on a node, adds nothing. Pods on two nodes reading the same session each record it.
- A report is not a call: it adds no `honeybeepf_llm_requests_total` or latency.
- The create response and the event stream are read over HTTP/1.1 and HTTP/2.

## Calls seen but not recorded

`honeybeepf_llm_responses_unparsed_total` counts LLM calls the agent saw but could not record, so a drop in recorded calls can be told apart from a drop in traffic.

| `reason` | The call was given up because |
|---|---|
| `capture_lost` | part of a response read was lost in capture (ring buffer full after its first 4 KB, or one read over 16 KB) |
| `next_request` | a complete HTTP/1.1 response had not given its final usage when the next request started. Tokens a stream had already reported are recorded with [`attempt="interrupted"`](cost.md#attempt-served-or-declined) |
| `connection_closed` | the connection closed before the final usage was found, or was left idle until the agent dropped it, or the server reset the HTTP/2 stream; for example a cancelled request. Tokens a stream had already reported are recorded with [`attempt="interrupted"`](cost.md#attempt-served-or-declined) |
| `request_too_large` | the captured request bytes (the first 4 KB of each write) passed the 8 MB buffer limit |
| `response_too_large` | the response passed the 16 MB buffer limit and is neither an uncompressed JSON body with usage in its first or last 64 KB (for a JSON array, in its last element) nor an uncompressed SSE stream (compressed responses always count here), or the first 64 KB of an HTTP/1.1 response, interim (1xx) responses included, held no complete final head |
| `background_unfinished` | an OpenAI Responses call made with `"background": true` had no usage in any poll the node saw: not polled for an hour, more than 4096 such calls waiting, or ended without usage |
| `headers_lost` | an HTTP/2 request head was lost to a capture gap, so the call could not be matched to its provider |
| `usage_absent` | a complete 2xx response (an HTTP/1.1 body framed by Content-Length, an HTTP/1.1 SSE stream read to its end, or a finished HTTP/2 stream) carried no final usage, for example a `gemini-embedding-001` embedding, which returns none, or a chat stream sent without `stream_options.include_usage`. Tokens an HTTP/2 stream had reported before it finished without its last event are recorded with [`attempt="interrupted"`](cost.md#attempt-served-or-declined) |
| `stream_error` | a response stream ended on a provider `event: error` frame (Gemini Interactions, Anthropic Messages or OpenAI Responses, on an otherwise 200 response) instead of its final usage, so no exact token count reached the wire |
| `too_many_websockets` | a Realtime, Responses or Gemini Live WebSocket opened while 1024 others were being read on the node; counted once per connection, whose calls are then not read |
| `parser_failed` | the parser failed on a connection's data (a bug in the agent): that connection is dropped and no longer read, while every other connection on the node goes on being recorded |
| `agent_session` | a Claude Managed Agents session call (`POST /v1/sessions`, `/v1/sessions/{id}/events`): seen, but its usage is a running session total, so the call is counted here on purpose and the totals are recorded as [what they grew by](#managed-agents-sessions) — not a dropped call |
| `usage_unsupported` | a call to an endpoint whose usage the agent does not read because it would give wrong token counts: Gemini's OpenAI-compatible Chat Completions (Gemini API and Vertex AI), whose `completion_tokens` leave out thinking tokens ([providers](providers.md#openai-compatible-providers)). Counted on purpose, with no tokens or cost — not a dropped call |

Not counted here: a read lost whole because the ring buffer was full (see `honeybeepf_llm_events_total{stage="reserve_fail"}`). A connection left idle for 300 s without being closed (for example a killed process) is dropped, and a call on it still waiting for usage is counted as `connection_closed`. A WebSocket is kept for an hour, and a call whose answer has not begun for 65 minutes, since a non-streaming call can take that long.

A TLS read is captured up to 16 KB and a write up to 4 KB. A longer read is counted under `honeybeepf_llm_events_total{stage="read_truncated"}`: response bytes were lost, and usage may have been among them. A longer write is counted under `stage="truncated"` and loses no usage, which is read from the response; long prompts and the large writes of an HTTP/2 server on the node are counted there. `truncated` also counts a read of up to 16 KB whose later part was lost, for example to a full ring buffer.

A plain-HTTP receive is captured whole up to 64 KB, the most one skb carries on loopback or after GRO. A larger one is counted under `honeybeepf_llm_events_total{stage="plain_recv_truncated"}`, whether or not the call is still recorded; its usage is read only when it falls in the first 64 KB.

For an alert, unparsed calls per minute by reason, leaving out `agent_session` and `usage_unsupported` (counted on purpose) and `usage_absent` (some providers cause it on every call). The chart's [alert rules](alerts.md) use these counters.

```promql
sum by (target_namespace, reason) (rate(honeybeepf_llm_responses_unparsed_total{reason!~"agent_session|usage_absent|usage_unsupported"}[5m])) * 60
```

For a panel, calls whose response had no usage:

```promql
sum by (target_namespace) (rate(honeybeepf_llm_responses_unparsed_total{reason="usage_absent"}[5m])) * 60
```

## Output over the request's cap

`honeybeepf_llm_usage_over_cap_total` counts responses that report more output tokens than their request allowed. The provider could not have generated them, but bills them: in July 2026 GPT-5.6 reported 273,250 output tokens for a request capped at 16,384 ([report](https://community.openai.com/t/gpt-5-6-usage-output-tokens-is-9x-actual-generation-re-summed-once-per-reasoning-item-exceeds-max-output-tokens-and-is-what-gets-billed/1386467)). Each one also logs a warning with the numbers to take to the provider:

```text
LLM USAGE OVER CAP | PID: 4242 | Model: gpt-5.6 | Output: 273250 | Cap: 16384 | Over by: 256866 | Pod: team-a/agent-7f9c
```

The cap is `max_completion_tokens` or `max_output_tokens` (OpenAI; reasoning counts toward it), or `max_tokens`, `generationConfig.maxOutputTokens` or `inferenceConfig.maxTokens`, where only the visible output is compared because providers differ on whether reasoning counts. It is times `n`, `best_of` or `candidateCount` when the request asks for several choices, and non-text output (audio, images) is left out. Not checked, as the cap may not bound all the output:

- a request with server-side tools (web search, code execution, an MCP server), Predicted Outputs or Anthropic context management, which can bill more than one generation under one cap, and a server-side fallback;
- HTTP/2 requests and WebSocket sessions, for now: the cap is read only from HTTP/1.1 request bodies.

## Example

Tokens per minute by namespace, from the [bundled Prometheus](install.md) (the `honeybeepf-llm-prometheus-server` service, port 80, in the `honeybeepf` namespace):

```promql
sum by (target_namespace, token_type) (rate(honeybeepf_llm_tokens_total[5m])) * 60
```

On the [demo](demo.md) cluster:

```
{target_namespace="team-a", token_type="prompt"}       371
{target_namespace="team-a", token_type="completion"}   121
{target_namespace="team-b", token_type="prompt"}      1021
{target_namespace="team-b", token_type="completion"}   123
{target_namespace="team-c", token_type="prompt"}        50
{target_namespace="team-c", token_type="completion"}    21
```

## More

- [Cost and prices](cost.md): the cost metrics and how calls are priced.
- [Find the workloads that are not seen](guides/coverage.md): the TLS coverage metric.
- [Grafana dashboards](grafana/README.md): the cost dashboard.
