# Call events and FOCUS

With call events on, the agent logs one machine-readable `llm_call` event for each call it records, so a log pipeline can build cost rows per call. They are off by default: a busy node writes one line per call.

```yaml
logFormat: json
builtinProbes:
  llm:
    callEvents: true
```

Outside Kubernetes, set `BUILTIN_PROBES__LLM_CALL_EVENTS=true` and `LOG_FORMAT=json`.

The events have target `llm_call`. Once on, they stay on at any `RUST_LOG` level, unless `RUST_LOG` names `llm_call` itself: `info,llm_call=off` turns them off. The `LLM SUCCESS` lines do not change.

!!! note
    The cost is an estimate at list price, like the [cost metrics](../cost.md), not a billed amount. A log line can be lost when the node rotates logs or the pipeline drops it, so use the events to split and explain spend, not as a billing record.

## When an event is logged

- One for each recorded call, failed calls included.
- One for a streamed answer cut before its final usage, with `attempt="interrupted"`, when the provider had reported tokens by then.
- One more for each attempt the top-level usage of the answer leaves out: `declined`, `advisor` and `compaction` ([what they mean](../cost.md#attempt-served-or-declined)). It has the model and tokens of that attempt and no latency.

A call the agent saw but could not record has no event; it is counted in [`honeybeepf_llm_responses_unparsed_total`](../metrics.md#calls-seen-but-not-recorded). Managed Agents sessions have none either: they report running totals, not calls.

## Fields

Names and values are those of the [metrics](../metrics.md) where a metric has them. A field with no value is left out.

| Field | Value |
|---|---|
| `event` | always `llm_call` |
| `provider` | name of the [provider entry](../providers.md) the call matched, such as `openai`. It names the API, not who bills: Azure OpenAI is `openai` too. Left out for a call matched by its shape or whose request was not seen |
| `model` | the model, or `unknown` |
| `status` | `success` or `error` |
| `attempt` | `served`, `declined`, `advisor`, `compaction` or `interrupted` |
| `hop` | `gateway` on a call to a [gateway](../cost.md#calls-through-a-gateway) |
| `match` | `shape` on a call to a host no provider lists |
| `operation`, `transport` | as on the metrics |
| `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` | the calling pod |
| `latency_seconds` | latency of a `served` call |
| `prompt_tokens` | all input tokens, those read from and written to the cache included |
| `cache_read_tokens`, `cache_write_tokens` | the part of `prompt_tokens` read from and written to the cache |
| `completion_tokens` | all output tokens, reasoning included |
| `reasoning_tokens` | the part of `completion_tokens` spent on reasoning |
| `cost_usd_input`, `cost_usd_cache_read`, `cost_usd_cache_write`, `cost_usd_output` | list cost in USD, split by [`cost_type`](../cost.md#cost_type-how-the-cost-is-split). A priced attempt has all four, 0 included |
| `unpriced_reason` | why an attempt has no price ([reasons](../cost.md#unpriced-tokens)). It then has its tokens and no cost |
| `price_table_version` | the price table used |

The JSON line also has `timestamp`, the time the call was recorded. An error, and a declined attempt the provider does not bill, has no cost and no `unpriced_reason`.

An event never holds a request or response body, a header, a key or a host name. [Pod labels](pod-labels.md) are on the metrics only.

## Map an event to FOCUS

[FOCUS](https://focus.finops.org/) is the FinOps Foundation's common format for billing data. In FOCUS 1.5 a token row says what was metered in `SkuPriceDetails`, so one event becomes up to four rows, one for each kind of token it used:

| Row | `ConsumedQuantity` | `ListCost` | `TokenDirection` | `TokenCacheAction` |
|---|---|---|---|---|
| uncached input | `prompt_tokens` − `cache_read_tokens` − `cache_write_tokens` | `cost_usd_input` | `Input` | `Uncached` |
| cache read | `cache_read_tokens` | `cost_usd_cache_read` | `Input` | `Read` |
| cache write | `cache_write_tokens` | `cost_usd_cache_write` | `Input` | `Write` |
| output | `completion_tokens` | `cost_usd_output` | `Output` | left out |

The other columns are the same on each row:

| FOCUS column | From |
|---|---|
| `SkuPriceDetails`, property `ModelId` | `model` |
| `ConsumedUnit`, `PricingUnit` | `Tokens` |
| `PricingQuantity` | the row's `ConsumedQuantity` |
| `ChargePeriodStart`, `ChargePeriodEnd` | the hour that holds `timestamp`: its start, and the start of the next one |
| `ChargeCategory` | `Usage` |
| `BillingCurrency` | `USD` |
| `Tags` | `target_namespace`, `target_workload_kind`, `target_workload_name`, `target_pod_name` |

Any other field you keep needs a custom column, whose name starts with `x_` in FOCUS, such as `x_PriceTableVersion`.

Before you add rows up:

- Leave out events with `hop="gateway"` from a total, or a call through a gateway counts twice.
- Leave out events with no cost: `ListCost` cannot be null in FOCUS. Count the tokens of those with an `unpriced_reason` apart.
- A model with no cache-write price bills those tokens as plain input: `cost_usd_cache_write` is 0 and `cost_usd_input` includes them. Add `cache_write_tokens` to the uncached input row and drop the cache write row.

!!! warning "These rows are not a complete FOCUS dataset"
    The node does not know `BilledCost`, `EffectiveCost`, `ContractedCost`, `InvoiceIssuerName`, `BillingAccountId` or the provider's SKU IDs, and FOCUS requires most of them. Take them from the provider's bill. Do not copy `ListCost` into `BilledCost`.

## Example

A Claude call that read 8,000 of its 10,000 input tokens from the cache and wrote 1,000 to it:

```json
{"timestamp":"2027-01-01T09:12:31.204518Z","level":"INFO","fields":{"message":"call recorded","event":"llm_call","provider":"anthropic","model":"claude-sonnet-4-5","status":"success","attempt":"served","operation":"chat","transport":"tls","target_namespace":"team-a","target_pod_name":"support-bot-7d9c5b6f4-x2x8q","target_workload_kind":"Deployment","target_workload_name":"support-bot","latency_seconds":1.84,"prompt_tokens":10000,"cache_read_tokens":8000,"cache_write_tokens":1000,"completion_tokens":100,"cost_usd_input":0.003,"cost_usd_cache_read":0.0024,"cost_usd_cache_write":0.00375,"cost_usd_output":0.0015,"price_table_version":"2026-12-31.4933ee8f"},"target":"llm_call"}
```

Its four rows, which add up to $0.01065:

| `ConsumedQuantity` | `ListCost` | `SkuPriceDetails` |
|---|---|---|
| 1000 | 0.003 | `{"ModelId":"claude-sonnet-4-5","TokenDirection":"Input","TokenCacheAction":"Uncached"}` |
| 8000 | 0.0024 | `{"ModelId":"claude-sonnet-4-5","TokenDirection":"Input","TokenCacheAction":"Read"}` |
| 1000 | 0.00375 | `{"ModelId":"claude-sonnet-4-5","TokenDirection":"Input","TokenCacheAction":"Write"}` |
| 100 | 0.0015 | `{"ModelId":"claude-sonnet-4-5","TokenDirection":"Output"}` |

Each row also has:

| Column | Value |
|---|---|
| `ConsumedUnit`, `PricingUnit` | `Tokens` |
| `ChargePeriodStart` | `2027-01-01T09:00:00Z` |
| `ChargePeriodEnd` | `2027-01-01T10:00:00Z` |
| `ChargeCategory` | `Usage` |
| `BillingCurrency` | `USD` |
| `Tags` | `{"target_namespace":"team-a","target_workload_kind":"Deployment","target_workload_name":"support-bot","target_pod_name":"support-bot-7d9c5b6f4-x2x8q"}` |
