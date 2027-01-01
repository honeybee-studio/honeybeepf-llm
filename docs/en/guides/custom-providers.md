# Add a provider

The built-in list covers the major providers and many OpenAI-compatible ones ([What is supported](../providers.md)). To record another API, for example a self-hosted Ollama or a company gateway, describe it in the chart values by host and path, and by the fields of its usage if it is not OpenAI-compatible.

```yaml
builtinProbes:
  llm:
    providers:
      - name: "ollama"
        hosts: ["ollama.ai-platform.svc"]    # part of the host in the app's URL; one "*" must cover the whole host ("llm.*.internal")
        paths: ["/v1/chat/completions"]      # substring match; a trailing "$" anchors the end
        plaintext: { port: 11434 }           # Ollama serves plain HTTP; leave out for an HTTPS API
```

!!! warning "Ollama: the native API is not read"
    Calls to Ollama's native API (`/api/chat`, `/api/generate`) are not recorded, and no setting changes that: it returns its token counts outside a usage object and streams plain JSON lines. Point the app at the OpenAI-compatible API, `http://ollama.ai-platform.svc:11434/v1`, and send `stream_options: {"include_usage": true}` when streaming. If the app calls `/v1/responses` or `/v1/messages`, add them to `paths`.

A gateway in the cluster, such as LiteLLM, is listed the same way with `gateway: true`. Its calls then carry `hop="gateway"`, so totals do not count them a second time next to the gateway's own calls to the providers; see [Calls through a gateway](../cost.md#calls-through-a-gateway).

```yaml
      - name: "litellm"
        hosts: ["litellm.ai-platform.svc"]
        paths: ["/chat/completions", "/v1/messages"]
        gateway: true
```

An OpenAI-compatible API needs no `response` block. If the server is reached over plain HTTP inside the cluster, add `plaintext` as well; see [Self-hosted models over plain HTTP](plaintext.md). To cost its calls, add the model's [prices](prices.md).

An API with its own field names needs a `response` block. Its token counts must sit together in one object of a JSON response; a streamed (SSE) response is read if that object is at the top level of an event under the name `usage` and the stream ends with `data: [DONE]`:

```yaml
      - name: "my-llm"
        hosts: ["llm.example.com"]
        paths: ["/generate"]
        response:
          usage_path: "usage"              # JSON path to the object with the token counts
          prompt_tokens: "tokens_in"       # its field for input tokens
          completion_tokens: "tokens_out"  # its field for output tokens
          model_path: "model"              # JSON path to the model name
```

## Find the hosts to add

A call to a host no provider lists is not recorded. When it looks like an LLM call, a `POST` to a built-in path such as `/chat/completions` or `/v1/messages`, the agent's log names the host once per workload:

```text
LLM UNLISTED HOST | Host: llm.corp.example | Workload: team-a/Deployment/chat | Path: /chat/completions | looks like an LLM call, not recorded: no provider lists this host | Add it as a provider or turn on detectByShape, see …
```

The path alone does not prove an LLM call: another service can use the same one. If it is one, add the host as above, or turn on [detection by shape](detect-by-shape.md) to record such calls to any host. `Path` is the built-in pattern that matched, never the path the app sent.

- At most 10 lines a minute, then one line with the number left out; those are named when they call again. After 1,024 hosts and workloads, new ones are only counted until the agent restarts.
- Nothing is logged with detection by shape on, or for a pod outside [`namespaces`](namespace-scope.md) when that is set.
- Not named: an API on a path of its own, a WebSocket, a Managed Agents session, and a plain-HTTP call to an address that no [`plaintext`](plaintext.md) provider covers.

## How entries combine

- **Added, not replacing.** Your entries are added to the built-in ones, in the format of the [built-in list](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/honeybeepf-llm/honeybeepf-llm-core/src/providers/default_providers.json).
- **Except built-in names.** An entry with a built-in name (`openai`, `anthropic`, `gemini`, `bedrock`, `meta`, `openai-compatible`, `anthropic-agents`, `gemini-openai`) replaces every built-in entry of that name, so an `openai` entry must also cover the Responses API, and an `anthropic` entry Claude on Vertex AI.
- **Narrow entries only.** An entry is ignored, with a warning in the agent's log, when it has no `hosts`, a host pattern that matches any host (`*`, `.`, `""`) or is under 3 characters, or a `model_path` whose last field does not name a model (`model`, `modelVersion` and `model_id` do): it would read nearly every TLS response on the node, or copy any string from it into the `model` label.
- **Usage is read by shape.** The response's fields decide how usage is read, with the built-in entries tried first: a gateway that returns an OpenAI-, Anthropic- or Gemini-shaped body is read with the built-in fields.
