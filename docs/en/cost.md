# Cost and prices

Every recorded call gets an estimated cost in USD: its token counts times the model's prices.

## Where prices come from

- A dated **built-in price table**, matched by the model name in the response. A dated name such as `claude-sonnet-4-5@20250929` matches its model. An OpenAI fine-tuned model such as `ft:gpt-4.1-mini-2025-04-14:acme::id` gets the fine-tuning prices of its base snapshot.
- **[Your own prices](guides/prices.md)** on top: models the table lacks, or a contract discount.
- A model with no price is **never recorded as $0**: its tokens go to `honeybeepf_llm_unpriced_tokens_total` instead.

**How a price is chosen**

| | |
|---|---|
| By | the model name, not the host: Azure OpenAI, Bedrock, Vertex AI and regional endpoints are priced as the provider's own API, so a regional surcharge such as OpenAI data residency (+10%) is not added |
| Prices | the providers' published list prices; each provider entry names its pricing page and the date it was checked |
| Not included | per-request tool fees, such as web search |

Compare the cost with `honeybeepf_llm_unpriced_tokens_total` before trusting a total.

!!! note
    Cost metrics appear only when a price table loaded. A rejected built-in table only logs a warning, and the agent then runs without them.

## Comparing with your bill

The cost is list price times tokens, before anything your account takes off: credits, committed-use or volume discounts and free tiers. Compare it with the bill's amount before credits and discounts, or put your contract prices in [your own prices](guides/prices.md). Calls the agent does not see, such as those made from outside the cluster with the same key, are on the bill but not in the metrics.

From 2027-01-12, Gemini 4 models bill cache writes at 1.25 times the input price. Their responses report the tokens read from the cache but not the tokens written to it, so each written token is counted at the plain input price instead of 1.25 times it, and the metrics come out below the bill. A request that turns cache writes off pays the plain input price, and then the two match.

Spend per namespace over a billing period, to compare with the bill (on the cost dashboard, pick Grafana's "This month" range for its range panels):

```promql
sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[30d]))
```

It covers only the data Prometheus still keeps: 35 days on the bundled install, see [how long it keeps data](install.md#how-long-the-bundled-prometheus-keeps-data).

## Spend per workload

```promql
sum by (target_namespace, target_workload_name) (rate(honeybeepf_llm_cost_usd_total[5m])) * 60
```

USD per minute, by namespace and workload.

## Calls through a gateway

A call that goes through a gateway inside the cluster (LiteLLM, a company proxy) is made twice: by the app to the gateway, and by the gateway to the provider. When the agent records both, list the gateway as a [provider](guides/custom-providers.md) with `gateway: true`, so the two records can be told apart:

| Record | Labels | Use it for |
|---|---|---|
| app → gateway | the app's pod, `hop="gateway"` | spend per team or workload |
| gateway → provider | the gateway's pod, no `hop` | total spend: the provider's own model and usage |

Each workload's series are its own calls, so spend per namespace or workload needs no filter, and the gateway shows as one more workload. A sum over all workloads counts each call once without the gateway hop:

```promql
sum(increase(honeybeepf_llm_cost_usd_total{hop!="gateway"}[1d]))
```

The bundled cost dashboard does this in its totals and its per-model, per-modality and per-operation panels.

!!! warning
    Set `gateway: true` only for a gateway whose calls to the providers this agent records: one that runs on the cluster's nodes and calls the providers over TLS or a `plaintext` entry. For a gateway outside the cluster, its record is the only one, and the filter above would drop it.

## The cost metrics

| Metric | What it counts | Extra labels |
|---|---|---|
| `honeybeepf_llm_cost_usd_total` | the cost of each call, in USD | `cost_type`, `price_table_version` |
| `honeybeepf_llm_cache_savings_ceiling_usd_total` | at most how much prompt caching could have saved | `cache_price`, `price_table_version` |
| `honeybeepf_llm_unpriced_tokens_total` | tokens of calls that could not be priced | `reason`, `price_table_version` |

All three carry the per-call labels (`model`, `status`, `attempt`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name`), but not `transport` or `operation`. The USD counters carry no unit, so the exporter does not append one to the name.

A new series starts at 0, so that `increase()` counts its first call too. The cost of that call shows about 3 minutes later; see [A new series starts at 0](metrics.md#a-new-series-starts-at-0).

### `cost_type`: how the cost is split

Like a provider's bill. A part that is zero is not added, so a call only has the series it used.

| `cost_type` | Billed for |
|---|---|
| `input` | prompt tokens neither read from nor written to the cache |
| `cache_read` | prompt tokens served from the provider cache |
| `cache_write` | prompt tokens written to the provider cache; for a model with no cache-write price they are part of `input` |
| `output` | all completion tokens, reasoning tokens included |
| `agent_session` | what a [Managed Agents session's](metrics.md#managed-agents-sessions) list cost grew by: its model tokens, runtime and server tools at Anthropic's list prices, as the session reports it. These rows carry no `price_table_version` |

### `attempt`: served or declined

| `attempt` | The call |
|---|---|
| `served` | the provider served it |
| `declined` | an earlier server-side fallback attempt the provider billed but routed away from: tokens and cost only, no request count or latency |
| `advisor` | an Anthropic advisor tool call inside the served call, under the advisor model and billed at its prices: tokens and cost only, no request count or latency |
| `compaction` | a summary of the conversation that Claude wrote on the server (compaction), under the served call's model and billed at its prices: tokens and cost only, no request count or latency. A request for the summary alone is one `served` call with 0 tokens |
| `interrupted` | a streamed answer cut before its final usage, such as a cancelled request: the tokens the provider had reported by then and their cost, no request count or latency; the call itself is counted as [not recorded](metrics.md#calls-seen-but-not-recorded) |

An `interrupted` row holds only numbers the provider sent before the cut. Claude sends input and cache tokens first and the final output count last, so most of a cancelled answer's output is missing (the first event holds only a small starting count). Gemini sends counts with its chunks. OpenAI sends usage only at the end, so such a call has no row. Anthropic [charges](https://support.claude.com/en/articles/8977456-how-do-i-pay-for-my-claude-api-usage) for a request that was on track to succeed when its client disconnected, and Google [may charge](https://aistudio.google.com/docs/billing) for a stream cancelled after its first chunk, so these rows are part of the totals; neither page makes the recorded amount the billed one. Over HTTP/2, a call that finished can also show as `interrupted` when the end of its answer was lost in capture. `{attempt!="interrupted"}` leaves these rows out, but not the `declined`, `advisor` and `compaction` rows the same calls may have.

Calls recorded as an error record no cost.

### `price_table_version`

The built-in table's `version`, with `+custom-<hash>` appended when your prices are merged over it. A price change shows as a new series.

### Cache savings ceiling

The call's uncached input tokens priced at the model's cache-read price instead of its input price, each modality (text, audio, image, video) at its own prices: an upper bound on what prompt caching could save. Emitted only for priced calls that are not embeddings, and only when above zero.

| `cache_price` | Meaning |
|---|---|
| `known` | the model has a cache-read price |
| `assumed_free` | it has none, so the bound is the full input cost |

### Unpriced tokens

| `reason` | The call could not be priced because |
|---|---|
| `unknown_model` | the model name was absent or not in the table |
| `missing_price` | a price the call needs is absent or past its last day |
| `unsupported_modifier` | the call's service tier, speed or geo modifier has no price |
| `inconsistent_usage` | the tokens reported as read from the cache exceed the prompt total they are part of |
