<!-- translated from docs/en/providers.md, git blob d8a1f52d04b7 -->

# 지원 범위 { #what-is-supported }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/providers/)이 맞습니다.

호출이 기록되는지는 네 가지로 정해집니다. 호출이 어느 **프로바이더**로 가는지, 어느 **런타임**이 호출하는지, 어느 **프로토콜**로 전달되는지, 노드가 어느 **커널**을 실행하는지입니다.

!!! info "✅의 의미"
    Linux 7.0에서 curl과 공식 Python, Node.js SDK로 프로바이더 API의 로컬 TLS 목(mock)을 호출하고 녹화한 실제 응답도 재생했을 때, 에이전트가 예상한 토큰 수를 정확히 기록했다는 뜻입니다. [정확도 검사](accuracy.md)는 이 녹화한 응답을 CI에서 [아래](#kernels)의 모든 x86-64 커널에 대해 재생합니다. 빈 칸은 확인하지 않은 항목입니다.

## 프로바이더 { #providers }

설정 없이 내장되어 있습니다.

| 프로바이더 / API | JSON | 스트리밍 | 캐시 토큰 |
|---|:-:|:-:|:-:|
| OpenAI Chat Completions | ✅ | ✅ | ✅ 읽기 |
| OpenAI Responses API | ✅ | ✅ | |
| Anthropic Messages | ✅ | ✅ | ✅ 읽기/쓰기 |
| Google Gemini (`generateContent`, `streamGenerateContent`) | ✅ | ✅ | ✅ 읽기 |
| Google Gemini Interactions API (Gemini API와 Vertex AI) | ✅ | ✅ | ✅ 읽기 |
| Google Gemini Decisions API (Gemini API와 Vertex AI; `gemini-decision-1`, `gemini-decision-2`)¹ | ✅ | | |
| Azure OpenAI | ✅ Chat Completions | ✅ Responses API | |
| Google Vertex AI (Gemini) | ✅ | ✅ | |
| Vertex AI, Google Cloud, Microsoft Foundry의 Claude | ✅ | ✅ | ✅ 읽기/쓰기 |
| Amazon Bedrock Converse | ✅ | ✅ ConverseStream | ✅ 읽기/쓰기 |
| Amazon Bedrock InvokeModel (Claude 모델) | ✅ | ✅ 모든 모델 | ✅ 읽기/쓰기 |
| Amazon Bedrock Messages (Claude 모델, `/anthropic/v1/messages`)² | ✅ | ✅ | ✅ 읽기/쓰기 |
| Meta Model API, Muse Spark (`api.meta.ai`) | ✅ | ✅ | |
| [OpenAI 호환 프로바이더](#openai-compatible-providers) | Chat Completions | | |

¹ 입력 토큰만 기록합니다. 응답에 모델 이름이 없어 요청 본문의 모델을 씁니다. 본문이 4 KB를 넘으면 앞 4 KB만 읽으므로, 모델이 그 뒤에 적힌 호출에는 가격이 매겨지지 않습니다.

² 캐시 토큰을 포함해 Anthropic Messages와 같은 방식으로 기록하지만, 녹화한 Bedrock 응답으로는 아직 확인하지 않았습니다.

압축된 응답(`gzip`, `br`, `zstd`, `deflate`)은 스트림을 포함해 압축을 풀어 읽습니다.

### OpenAI 호환 프로바이더 { #openai-compatible-providers }

이 프로바이더들의 Chat Completions 호출은 OpenAI와 같은 방식으로 읽습니다.

| | | |
|---|---|---|
| Groq | DeepSeek | Together |
| Fireworks | OpenRouter | Mistral |
| Cerebras | Alibaba Qwen (Model Studio, DashScope) | Moonshot (Kimi) |
| Zhipu / Z.ai (GLM) | MiniMax | SiliconFlow |
| Volcengine Ark, BytePlus ModelArk | DeepInfra | Nebius Token Factory |
| SambaNova | Novita | Hyperbolic |
| Baseten | NVIDIA API Catalog | Hugging Face 라우터 |
| Cloudflare Workers AI | Vercel AI Gateway | Upstage |
| AI21 | | |

- **호스트**는 리전 호스트와 워크스페이스 호스트를 포함해 각 프로바이더의 API 레퍼런스에서 가져왔습니다. 전체 목록은 [내장 목록](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/honeybeepf-llm/honeybeepf-llm-core/src/providers/default_providers.json)의 `openai-compatible` 항목입니다.
- **Chat Completions만** 읽으며, 이 프로바이더들의 Responses나 임베딩 엔드포인트는 읽지 않습니다.
- **기본적으로 비용이 없습니다.** 이 프로바이더들의 모델은 가격표에 없으므로, [가격을 추가](guides/prices.md)하기 전까지 호출은 토큰만 기록됩니다.
- **라우터**(Hugging Face, Vercel, OpenRouter)는 앱 호출 하나당 기록을 하나 남기며, 라우팅된 프로바이더가 보고한 usage를 담습니다.

??? note "당분간 제외한 프로바이더와 이유"
    | 프로바이더 | 이유 |
    |---|---|
    | xAI | `completion_tokens`에서 추론 토큰이 빠지므로, 지원하면 실제보다 적게 집계됨 |
    | Databricks | 추론 토큰 수와 캐시 토큰 수가 `usage`의 최상위에 있음 |
    | Cohere | 호환 API 문서에 usage가 나와 있지 않음 |
    | Cloudflare AI Gateway | 캐시 적중 시 프로바이더가 청구하지 않은 usage를 반환함 |
    | Gemini의 OpenAI 호환 API: Gemini API `/v1beta/openai/chat/completions`, Vertex AI `…/endpoints/openapi/chat/completions` | `completion_tokens`에서 사고(thinking) 토큰이 빠지므로, 출력과 비용이 실제보다 적게 집계됨. 대신 내장 `gemini-openai` 항목이 각 호출을 토큰과 비용 없이 `honeybeepf_llm_responses_unparsed_total{reason="usage_unsupported"}`에 집계함 |
    | Gemini의 OpenAI 호환 API: 임베딩, 이미지 생성 | 감지하지 않음 |

!!! tip "usage 없는 스트리밍"
    일부 프로바이더는 OpenAI처럼 요청에 `stream_options.include_usage`가 설정된 경우에만 스트리밍 usage를 보냅니다. 이 설정 없는 스트림은 `honeybeepf_llm_responses_unparsed_total{reason="usage_absent"}`에 집계됩니다.

### 목록에 없나요? { #not-listed }

- 호스트, 경로, usage 필드로 [프로바이더를 추가](guides/custom-providers.md)하세요.
- 클러스터 안의 모델 서버는 [평문 HTTP 프로바이더](guides/plaintext.md)로 추가하세요.
- 목록에 없는 호스트로 가는 호출은 [형태](guides/detect-by-shape.md)로 기록하세요.

## 런타임 { #runtimes }

k3s의 파드에서도 `python:3.12-slim`, `python:3.13-alpine`, `node:24-slim`으로 확인했습니다.

| 런타임 | TLS 라이브러리 | 보임 |
|---|---|:-:|
| Python (CPython: slim, Alpine, 배포판) | 공유 `libssl` | ✅ |
| uv가 설치한 Python (python-build-standalone) | `python` 실행 파일 안의 OpenSSL, 심볼 테이블에 있음 | ✅ |
| Node.js 공식 바이너리와 `node:` 이미지 | `node` 실행 파일에 내장된 OpenSSL | ✅ |
| 배포판 패키지의 Node.js | 공유 `libssl` | ✅ |
| curl과 그 밖에 `libssl`에 링크된 프로그램 | 공유 `libssl` | ✅ |
| .NET, Ruby, PHP (curl), native-tls를 쓰는 Rust (`native-tls` 기능을 켠 Anthropic Rust SDK 포함) | 공유 `libssl` | ✅ |
| Go 1.20+, 스트립 여부 무관, amd64와 arm64 (arm64에서는 실행 파일 파싱만 테스트) | 실행 파일 안의 `crypto/tls` | ✅ |
| GnuTLS에 링크된 프로그램 | 공유 `libgnutls` | ✅ |
| netty-tcnative를 쓰는 Netty 기반 Java (Azure SDK, gRPC-Java) | netty-tcnative 안의 BoringSSL, 심볼 테이블에 있음 | ✅ |
| aws-lc를 쓰는 rustls 기반 Rust (기본 기능으로 빌드한 공식 Anthropic Rust SDK 등) | 실행 파일 안의 aws-lc | 기본 설정에서는 ❌, 실험 기능인 [내장 TLS 프로브](guides/built-in-tls.md#anthropic-rust-sdk)를 켜면 빌드 이미지에 따라 보임 |
| 1.20 이전 Go, `crypto/tls` 포크(uTLS), aws-lc를 쓰지 않는 rustls, Java (JSSE), NSS | 프로브 없음 | ❌ |

클러스터에서 보이지 않는 워크로드를 나열하려면 [보이지 않는 워크로드 찾기](guides/coverage.md)를 참고하세요.

## 프로토콜 { #protocols }

| 프로토콜 | 보임 |
|---|:-:|
| HTTP/1.1 (keep-alive, chunked) | ✅ |
| HTTP/2 | ✅ |
| WebSocket: OpenAI Realtime, WebSocket을 통한 Responses (OpenAI와 Azure) | ✅ |
| WebSocket: Gemini Live (Gemini API와 Vertex AI) | ✅ |
| WebSocket: 다른 API | ❌ |
| HTTP/3 (QUIC) | ❌ |

- **WebSocket** 호출은 서버가 보낸 메시지에서 읽습니다. `response.done`(Realtime), `response.completed`(Responses), Gemini Live의 `turnComplete` 하나가 각각 호출 하나이며, 오디오 토큰은 따로 나눕니다. 압축된 메시지도 읽습니다. 클라이언트가 보낸 메시지 중에서는 Gemini Live 설정 메시지만, 거기 적힌 모델을 알기 위해 읽습니다. 스트리밍된 오디오는 보관하지 않습니다. Gemini Live 모델 중 캐시된 입력 가격이 나와 있는 것은 `gemini-live-1`뿐이므로, 나머지 모델에서 캐시된 토큰이 있는 턴은 가격을 [추가](guides/prices.md)하기 전까지 가격 없음으로 집계됩니다.
- **HTTP/2**는 연결이 시작될 때부터 기록합니다. 에이전트가 스트림 도중에 합류한 연결도 기록하지만, 프로바이더 호스트는 알 수 없습니다. 캡처 공백으로 요청 헤드를 잃으면 `honeybeepf_llm_responses_unparsed_total{reason="headers_lost"}`에 집계됩니다.
- **HTTP/2 프레임 크기:** 에이전트가 SETTINGS 교환 뒤에 합류한 연결은 클라이언트가 늘린 프레임 상한(Go 클라이언트는 1 MiB)을 알지 못하므로, 서버가 16,384바이트보다 큰 프레임을 보내면 그때부터 그 연결은 기록되지 않습니다. 에이전트가 실행 중일 때 새로 연 연결은 정상적으로 기록됩니다.
- **백그라운드 Responses 호출**(`"background": true`)은 HTTP/1.1과 HTTP/2 모두에서, 나중에 usage를 담아 오는 폴링 요청과 연결합니다.
- **Node.js 26**은 내장 `fetch`에서 기본으로 HTTP/2를 쓰며, 공식 OpenAI와 Anthropic Node SDK는 아무것도 바꾸지 않아도 기록됩니다(Node.js 26.13.0, `openai` 7.39.0, `@anthropic-ai/sdk` 0.135.0으로 확인).

## 커널 { #kernels }

CI는 아래 각 커널에서 프로브를 로드해 붙이고, 로컬 목을 상대로 호출 네 건의 토큰 수가 정확한지 확인합니다.

| 아키텍처 | 커널 |
|---|---|
| x86-64 | 5.10, 5.15, 6.1, 6.6, 6.12, 6.18, 7.2 |
| x86-64, RHEL | 8.10 (4.18), 9.6 및 9.7 (5.14) |
| arm64 | 5.15, 6.1 |

다른 RHEL 마이너 릴리스는 테스트하지 않습니다. 위의 프로바이더 표와 런타임 표 전체는 Linux 7.0에서 확인합니다. 각 레인은 [커널 매트릭스](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/.github/workflows/kernel-matrix.yml)에 있습니다.

부하 상황의 CPU, 메모리, 지연 시간, 정확도는 [오버헤드 벤치마크](benchmark.md)에 있습니다.
