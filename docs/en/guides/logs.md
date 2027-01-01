# Logs and audit events

The agent writes its log to stdout. `RUST_LOG` sets the levels (the chart's `rustLog`, `info` by default) and `LOG_FORMAT` the format (the chart's `logFormat`). A `RUST_LOG` that does not parse is replaced by `warn`, with a warning that names the error; an empty one counts as unset.

| `LOG_FORMAT` | Each line |
|---|---|
| `text` (default) | time, level, target, message, then any fields as `name=value` |
| `json` | one JSON object: `timestamp`, `level`, `target` and `fields` with the message and the event's fields |

## What `info` logs

- One `LLM SUCCESS` line per recorded call: process, model, tokens, pod and list cost.
- `LLM UNPARSED` for a call the agent saw but could not record, with the reason.
- `LLM INTERRUPTED`, after `LLM UNPARSED`, with the tokens a streamed answer had reported when it was cut and their list cost.
- `LLM COVERAGE`, once per workload whose TLS the agent cannot read, with the reason, and one line per scan for all new workloads without a TLS library it can read; see [Find the workloads that are not seen](coverage.md#in-the-log).
- `LLM UNLISTED HOST`, once per host and workload, for a call that looks like an LLM call but goes to a host no provider lists, so it is not recorded; see [Find the hosts to add](custom-providers.md#find-the-hosts-to-add).
- Kernel event counters and open streams, once a minute when they changed.
- Audit events, below.
- With `builtinProbes.llm.callEvents` on, one [`llm_call` event](call-events.md) per recorded call, with its tokens and list cost as fields.

`List cost` is an estimate from the [price table](../cost.md), with [your own prices](prices.md) where you set them, and the same amount the call adds to `honeybeepf_llm_cost_usd_total`. It covers every attempt billed for the call, such as a declined fallback attempt, an advisor call or a compaction, while `Tokens` counts the served answer only. On an `LLM INTERRUPTED` line it covers what was reported before the cut, which [may not be the billed amount](../cost.md#attempt-served-or-declined).

| `List cost` | Meaning |
|---|---|
| `$0.0110` | USD, rounded to four decimals |
| `<$0.0001` | above zero, but too small for four decimals |
| `no price known (unknown_model)` | the price table cannot price the call, with the [reason](../cost.md#unpriced-tokens) the metrics give; it does not mean $0 |
| `$0.0110 + no price known (unknown_model)` | one attempt of the call has a price and another has none |

Per-connection lines (`[LLM] Detected …`) and HTTP/2 streams whose request was never seen are at `debug`.

## Audit events

Audit events say what the agent did on the node. They have target `audit`, a fixed `event` name and their details as fields, and they stay on at `info` unless `RUST_LOG` names `audit` itself.

| `event` | When | Fields |
|---|---|---|
| `startup` | the agent starts | `version`, `kernel` |
| `attach` | LLM probes attached to a library or executable | `kind` (`libssl`, `libgnutls`, `exe_openssl`, `exe_go`, `exe_aead` with the experimental AEAD probes), `path`, `ino`, `detail` |
| `attach_failed` | a library or executable with TLS code could not be probed (warn) | `path`, `error` |
| `plaintext_capture` | plaintext capture turned on, or configured but off (warn) | `enabled`, `cgroup`, `endpoints` or `reason` |
| `providers_loaded` | the provider set the probe runs with | `providers`, `entries`, `config_hash` |
| `prices_loaded`, `prices_reloaded` | the price table used for cost, when the agent starts and when your price file or the synced table changes | `version` (or `from`, `to`), `replaced`, `added` |

A JSON audit event:

```json
{"timestamp":"2026-11-17T15:19:54.437691Z","level":"INFO","fields":{"message":"LLM probes attached","event":"attach","kind":"libssl","path":"/usr/lib/x86_64-linux-gnu/libssl.so.3","ino":102273,"detail":""},"target":"audit"}
```

To keep only warnings and audit events:

```bash
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set rustLog=warn --set logFormat=json
```

Field values are escaped, so a path or provider name with a newline in it cannot start a line of its own.
