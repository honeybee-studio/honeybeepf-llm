# Add your own prices

The built-in price table covers OpenAI, Anthropic and Gemini models. Add prices for other models, such as a self-hosted one or an OpenAI-compatible provider, or a discount from your contract, in the chart values. Prices are in USD per million tokens, in the format of the [built-in table](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/honeybeepf-llm/honeybeepf-llm-core/src/prices.json), and are merged over it per model.

```yaml
builtinProbes:
  llm:
    prices:
      version: "acme-2026-10"
      providers:
        - name: "openai"
          source: "our contract"
          checked: "2026-10-01"
          price_multiplier: 0.8        # pay 80% of the built-in OpenAI prices
          models:
            gpt-5: {input: 1.0, output: 8.0, cache_read: 0.1}
        - name: "vllm"
          source: "internal"
          checked: "2026-10-01"
          models:
            my-vllm-llama: {input: 0.1, output: 0.2}
```

## How your table combines with the built-in one

| You write | Effect |
|---|---|
| a model the built-in table has | replaces its whole entry: list its tiers, speed and geo prices too, or they are gone |
| a model it does not have | adds it |
| `price_multiplier` on a provider | scales that provider's built-in prices (`0.8` = pay 80%), not the models you list; a provider with only a multiplier still needs `source`, `checked` and `models: {}` |

A model without a `cache_write` price pays its `input` price for the tokens written to the cache. Claude models, and OpenAI models from GPT-5.6 on, charge more than that, so list `cache_write` for them, in their tiers and `above` prices too: once a model has it, a call that needs it in a tier or `above` and does not find it counts as unpriced (`missing_price`). Tokens written for the longer lifetime (1 hour on Claude, 12 hours on OpenAI) always need `cache_write_long`.

With the built-in table, the example above gives (USD per million tokens, input / output / cache read):

| Model | Built-in | After | Why |
|---|---|---|---|
| `gpt-4o` | 2.50 / 10.00 / 1.25 | 2.00 / 8.00 / 1.00 | × 0.8 |
| `gpt-5-mini` | 0.25 / 2.00 / 0.025 | 0.20 / 1.60 / 0.02 | × 0.8, flex and priority tiers too |
| `gpt-5` | 1.25 / 10.00 / 0.125 | 1.00 / 8.00 / 0.10 | set in the file: no multiplier, and no flex or priority price unless listed |
| `my-vllm-llama` | none (`unknown_model`) | 0.10 / 0.20 / none | added |
| `claude-sonnet-4-5` | 3.00 / 15.00 / 0.30 | unchanged | another provider |

## Audio, image and video tokens

A model that bills a modality apart from text lists it under `modalities`; text is what remains of each count:

```yaml
gpt-realtime-mini: {input: 0.6, cache_read: 0.06, output: 2.4,
                    modalities: {audio: {input: 10, cache_read: 0.3, output: 20}, image: {input: 0.8}}}
```

A modality without its own price pays the base `input`, `cache_read` or `output`. The modality split comes from the response's usage (OpenAI `*_tokens_details`, Realtime `input_token_details.cached_tokens_details` for cache reads, Gemini `*TokensDetails` with `cacheTokensDetails` for cache reads, Gemini Interactions `*_tokens_by_modality`).

## When it applies

- The chart mounts the table as a file (`LLM_PRICES_CONFIG_FILE`) that the agent rereads every 10 seconds: after a `helm upgrade`, new prices apply without a restart once the kubelet refreshes the volume, in about a minute.
- Turning `prices` on or off changes the DaemonSet, so that one upgrade restarts the pods.
- Your table goes through the same checks as the built-in one. A rejected table is logged and the previous prices stay.
- Outside the chart, point `LLM_PRICES_CONFIG_FILE` at the file. An inline `LLM_PRICES_CONFIG` is read at startup only.
- `LLM_PRICES_SYNCED_FILE` can name a copy of the [published price table](../verify.md#price-table). When it passes the checks and is no older than the built-in table, it replaces the built-in table, and your prices still go over it; it is reread when it changes, like your file. Your prices still apply over it: a model you list keeps your price when the published one changes, and a `price_multiplier` scales the synced prices, so a model added later gets your discount too. If a newer table no longer has a provider you set a `price_multiplier` for, your file is rejected against it: at startup the agent prices with that table without your file, and while running it keeps the table it had; the log says which.

## Keep the built-in table current

Prices change between agent releases. With `priceSync` on, a CronJob takes each new [published price table](../verify.md#price-table) without an agent upgrade (names below are for the release `honeybeepf-llm` in the namespace `honeybeepf`, as in [Install](../install.md)):

```yaml
builtinProbes:
  llm:
    priceSync:
      enabled: true
```

- Every 6 hours (`schedule`), the CronJob pulls `ghcr.io/honeybee-studio/prices:latest`, checks the file's signature from the project's prices workflow on `main`, and writes it to the ConfigMap `honeybeepf-llm-prices-synced`. A failed pull or signature check leaves the last copy, and so does a table whose newest `checked` date is older than the copy's: moving the tag back to an earlier signed table cannot roll prices back. To go back on purpose, clear the copy first (`kubectl -n honeybeepf patch configmap honeybeepf-llm-prices-synced --type=json -p '[{"op":"remove","path":"/binaryData"}]'`).
- The agent reads that file as `LLM_PRICES_SYNCED_FILE` and takes it only if it passes the table checks and is no older than the built-in table. Your `prices` still apply over it, as above.
- The CronJob's pods run as non-root with no capabilities, and their Role can get and patch only that ConfigMap. They need egress to `ghcr.io` and the Sigstore servers; the agent itself makes no request for prices.
- The first copy arrives at the first scheduled run. To take it now: `kubectl -n honeybeepf create job --from=cronjob/honeybeepf-llm-prices-synced price-sync-now`.
- `table` can point at a mirror of the artifact, since the signature travels with the file; `images` pins the oras, cosign and kubectl images by digest.
- To take new prices only when you choose, set `table` to one version tag, such as `ghcr.io/honeybee-studio/prices:2026-12-14.949ca187`. The CronJob still checks its signature, and `latest` can no longer move the table forward or back.
- Turning `priceSync` on or off changes the DaemonSet, so that one upgrade restarts the pods.

## Check it

- The agent log names what changed, in the `prices_loaded` audit event: `replaced="gpt-5" added="my-vllm-llama"` ([logs](logs.md)).
- `price_table_version` on the cost metrics becomes `<built-in version>+custom-<hash>`, so a price change shows as a new series. The built-in version is the newest `checked` date in the built-in table and a hash of its contents (`2026-12-14.3f9a1c2e`), so two tables of the same day still differ; `version` in a table file is optional.
- Models that had no price should stop counting as unpriced:

```promql
sum by (model, price_table_version) (increase(honeybeepf_llm_unpriced_tokens_total{reason="unknown_model"}[1h]))
```

Tokens that still have no price are counted in `honeybeepf_llm_unpriced_tokens_total` with a `reason`; see [Cost and prices](../cost.md).
