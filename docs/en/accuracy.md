# Accuracy check (recorded responses)

Every change to the agent is checked against **recorded provider responses**: 108 responses that OpenAI, Anthropic, Azure OpenAI, AWS Bedrock, Google Vertex AI and Gemini, Mistral, Groq, DeepSeek and Cohere sent to real API calls, replayed by a local mock server. The agent has to record exactly the usage the provider reported in each response, once. The check is in the repository (`tests/accuracy`), runs in CI on every x86-64 kernel of the kernel matrix, and you can run it yourself.

The provider is a mock here; everything on the client side is real: the agent binary, its eBPF probes, `curl`, the system TLS library and the provider's host name.

## What it does

1. A local TLS server stands in for the provider. For each case it answers with the response recorded from the real API, byte for byte, streaming one event per chunk as the provider did.
2. `curl` sends the case's recorded request to the provider's real host name, resolved to the local server, so the agent sees the same host, path, headers and body as in production. Every case is sent twice, over HTTP/1.1 and over HTTP/2 (one DATA frame per event for a stream).
3. The agent's log line for the call is compared with the `usage` the provider put in the response: prompt and completion tokens, and cache read and write tokens. A case passes only if the agent recorded those exact numbers, once; a response without usage passes only if nothing is recorded.

The responses come from the test cassettes of [OpenLLMetry](https://github.com/traceloop/openllmetry) and [OpenTelemetry Python Contrib](https://github.com/open-telemetry/opentelemetry-python-contrib), which recorded them from the real APIs (Apache License 2.0). Each case in `tests/accuracy/cases.json` names its cassette.

## Results

Linux 7.0, every case over HTTP/1.1 and over HTTP/2:

| Provider / API | Response | HTTP/1.1 | HTTP/2 | Known gaps |
|---|---|---|---|---|
| Anthropic | JSON | 8 / 8 | 8 / 8 | |
| Anthropic | stream | 8 / 8 | 8 / 8 | |
| Azure OpenAI | JSON | 8 / 8 | 8 / 8 | |
| Azure OpenAI | stream | 2 / 2 | 2 / 2 | |
| Bedrock Converse | JSON | 5 / 5 | 5 / 5 | |
| Bedrock Converse | stream | 5 / 5 | 5 / 5 | |
| Bedrock InvokeModel | JSON | 4 / 4 | 4 / 4 | 4 |
| Bedrock InvokeModel | stream | 3 / 3 | 3 / 3 | 1 |
| Cohere | JSON | | | 3 |
| Cohere | stream | | | 3 |
| DeepSeek | stream | 3 / 3 | 3 / 3 | |
| Gemini | JSON | 2 / 2 | 2 / 2 | |
| Groq | JSON | 2 / 2 | 2 / 2 | |
| Groq | stream | 1 / 1 | 1 / 1 | |
| Mistral | JSON | 3 / 3 | 3 / 3 | |
| Mistral | stream | 3 / 3 | 3 / 3 | |
| OpenAI Chat Completions | JSON | 8 / 8 | 8 / 8 | |
| OpenAI Chat Completions | stream | 8 / 8 | 8 / 8 | |
| OpenAI Responses | JSON | 8 / 8 | 8 / 8 | |
| OpenAI Responses | stream | 8 / 8 | 8 / 8 | |
| Vertex AI | JSON | 8 / 8 | 8 / 8 | |
| **All** | | **97 / 97** | **97 / 97** | **11** |

CI runs the same check on every x86-64 kernel in the [kernel matrix](https://github.com/honeybee-studio/honeybeepf-llm/actions/workflows/kernel-matrix.yml) (5.10 to 7.2, RHEL 8.10, 9.6 and 9.7) and shows this table in each job's summary. A case that stops matching fails the build. On arm64 (5.15 and 6.1) CI checks the exact token counts of four calls instead: three to OpenAI and one to Anthropic.

**Known gaps** are listed, not hidden: the build also fails when one starts to pass, so the list stays true.

- **Bedrock InvokeModel of legacy text models** (Titan, AI21, Claude v2 text completion): their usage is only in the `x-amzn-bedrock-*-token-count` response headers, which the agent does not read. InvokeModel of current Claude models and Bedrock Converse are recorded.
- **Cohere**: not a built-in provider.

## What it does not cover

- **Today's live APIs.** The responses were recorded when those projects wrote their tests; some are a year or more old (`claude-instant-1.2`). A provider that has changed its response format since is not caught here.
- **How real servers send.** The mock replays the recorded bytes one event per chunk or DATA frame. How a provider compresses or splits a response is not reproduced.
- **The bill.** A case passes when the agent matches the usage in the response. Whether that usage matches what the provider charges is a separate check against an account's billing data ([#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94)).
- **Other clients.** Each request is sent with `curl`. The official Python and Node.js SDKs, WebSocket and the agent's behaviour under load are checked on a test VM before each change, not yet in this public check.

## Run it yourself

On Linux 5.10 or later, as root, with `curl`, `openssl`, Python 3.10 or later and its `h2` package (`python3-h2`), from a checkout of the repository:

```bash
sudo python3 -m tests.accuracy --agent ./honeybeepf-llm
```

It serves the cases on port 443 of 127.0.0.1, so stop anything listening there first. It prints the table, writes `accuracy-results/results.json` with each case's recorded and expected counts, and exits non-zero if a case fails. `--only <text>` runs the cases whose id contains the text, and `--http 1.1` or `--http 2` only one HTTP version.
