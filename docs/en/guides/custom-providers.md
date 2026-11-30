# Add a provider

The built-in list covers the major providers and many OpenAI-compatible ones ([What is supported](../providers.md)). To record another API, for example a self-hosted Ollama or a company gateway, describe it in the chart values by host, path and the fields of its usage.

```yaml
builtinProbes:
  llm:
    providers:
      - name: "ollama"
        hosts: ["ollama.internal"]           # substring match; one "*" must cover the whole host ("llm.*.internal")
        paths: ["/api/generate", "/api/chat"] # substring match; a trailing "$" anchors the end
        response:
          usage_path: "usage"                # JSON path to the usage object
          prompt_tokens: "prompt_eval_count"  # field for input tokens
          completion_tokens: "eval_count"     # field for output tokens
          model_path: "model"
        request_extractor: "messages"        # how to read the prompt: messages, contents, prompt or input
```

A gateway in the cluster, such as LiteLLM, is listed the same way with `gateway: true`. Its calls then carry `hop="gateway"`, so totals do not count them a second time next to the gateway's own calls to the providers; see [Calls through a gateway](../cost.md#calls-through-a-gateway).

```yaml
      - name: "litellm"
        hosts: ["litellm.ai-platform.svc"]
        paths: ["/chat/completions", "/v1/messages"]
        gateway: true
```

An OpenAI-compatible API needs no `response` block. If the server is reached over plain HTTP inside the cluster, add `plaintext` as well; see [Self-hosted models over plain HTTP](plaintext.md). To cost its calls, add the model's [prices](prices.md).

## How entries combine

- **Added, not replacing.** Your entries are added to the built-in ones, in the format of the [built-in list](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/honeybeepf-llm/honeybeepf-llm-core/src/providers/default_providers.json).
- **Except built-in names.** An entry with a built-in name (`openai`, `anthropic`, `gemini`, `bedrock`, `meta`, `openai-compatible`, `anthropic-agents`) replaces every built-in entry of that name, so an `openai` entry must also cover the Responses API, and an `anthropic` entry Claude on Vertex AI.
- **Narrow entries only.** An entry is ignored, with a warning in the agent's log, when it has no `hosts`, a host pattern that matches any host (`*`, `.`, `""`) or is under 3 characters, or a `model_path` whose last field does not name a model (`model`, `modelVersion` and `model_id` do): it would read nearly every TLS response on the node, or copy any string from it into the `model` label.
- **Usage is read by shape.** The response's fields decide how usage is read, with the built-in entries tried first: a gateway that returns an OpenAI-, Anthropic- or Gemini-shaped body is read with the built-in fields.
