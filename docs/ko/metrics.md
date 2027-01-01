<!-- translated from docs/en/metrics.md, git blob 9c2defc64a84 -->

# 메트릭 { #metrics }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/metrics/)이 맞습니다.

에이전트는 OpenTelemetry 메트릭을 아래 이름으로 내보내며, Collector의 `prometheus` exporter를 거치면 Prometheus는 이 이름을 그대로 저장합니다. 비용 메트릭은 [비용과 가격](cost.md)에 있습니다.

## 메트릭 목록 { #the-metrics }

| 메트릭 | 유형 | 레이블 |
|---|---|---|
| `honeybeepf_llm_requests_total` | 카운터 | `model`, `status`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` |
| `honeybeepf_llm_tokens_total` | 카운터 | 위와 같고 `token_type`(`prompt` / `completion`) 추가 |
| `honeybeepf_llm_cache_read_tokens_total` | 카운터 | 요청 메트릭과 같음(프롬프트 토큰의 일부) |
| `honeybeepf_llm_cache_write_tokens_total` | 카운터 | 요청 메트릭과 같음(프롬프트 토큰의 일부) |
| `honeybeepf_llm_reasoning_tokens_total` | 카운터 | 요청 메트릭과 같음(출력 토큰의 일부) |
| `honeybeepf_llm_latency_seconds` | 히스토그램 | 요청 메트릭과 같음 |
| `honeybeepf_llm_responses_unparsed_total` | 카운터 | `reason`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` |
| `honeybeepf_llm_usage_over_cap_total` | 카운터 | `model`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` |
| `honeybeepf_llm_agent_session_active_seconds_total` | 카운터 | `model`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name` ([Managed Agents 세션](#managed-agents-sessions)) |
| `honeybeepf_llm_agent_session_tool_requests_total` | 카운터 | 위와 같고 `tool`(`web_search` / `web_fetch`)이 더 붙음 |
| `honeybeepf_llm_agent_session_baselines_total` | 카운터 | active seconds와 같음 |
| `honeybeepf_llm_agent_session_reports_dropped_total` | 카운터 | active seconds와 같고 `reason`(`gap` / `line_too_long` / `stream_stopped`)이 더 붙음 |

## 에이전트 자체 메트릭 { #the-agents-own-metrics }

| 메트릭 | 유형 | 레이블 | 나타내는 것 |
|---|---|---|---|
| `honeybeepf_active_probes` | 게이지 | `probe`, `k8s_node_name` | 노드에 붙은 프로브. 에이전트가 조용해졌을 때의 [알림](alerts.md)은 이 메트릭의 시리즈 수를 셈 |
| `honeybeepf_llm_events_total` | 카운터 | `stage`, `k8s_node_name` | 커널 안의 TLS·평문 HTTP 이벤트를 단계별로 셈: `enter`, `submit`, `reserve_fail`(링 버퍼 가득 참), `discard`, `empty`, `truncated`(4 KB를 넘는 쓰기), `read_truncated`(16 KB를 넘는 읽기), `handshake`, `fragment`, `filtered`, `plain_recv_truncated`, `out_of_scope` |
| `honeybeepf_llm_h2_resynced_total` | 카운터 | 파드 레이블 | 캡처 공백 뒤 다시 동기화한 HTTP/2 방향 |
| `honeybeepf_llm_h2_midjoin_recorded_total` | 카운터 | 파드 레이블 | 에이전트가 스트림 도중에 합류한 HTTP/2 연결에서 기록한 호출. 호스트는 알 수 없음 |
| `honeybeepf_llm_provider_config_info` | 게이지, 항상 1 | `config_hash`, `providers`, `provider_count`, `replaced_builtins` | 에이전트가 호출을 매칭할 때 쓰는 프로바이더 집합 |
| `honeybeepf_llm_tls_coverage_pods` | 게이지 | [TLS 커버리지](guides/coverage.md) 참고 | TLS 프로브가 호출을 읽을 수 있는지 여부별 파드 수 |

## 레이블 { #labels }

**누가 호출했는가**

| 레이블 | 값 |
|---|---|
| `target_namespace`, `target_pod_name` | 호출한 파드 |
| `target_workload_kind`, `target_workload_name` | 파드의 소유자: Deployment 또는 Argo Rollout(ReplicaSet을 거쳐 찾음), CronJob(Job을 거쳐 찾으며, 차트의 `jobs get` 권한이 필요함), StatefulSet 또는 DaemonSet. 소유자가 없는 파드는 `Pod`와 파드 이름. 소유자를 알아낼 수 없으면 `unattributed` |
| `target_pod_label_<name>` | 직접 고른 파드 레이블. [파드 레이블](guides/pod-labels.md) 참고 |

**어떤 호출이었는가**

| 레이블 | 값 |
|---|---|
| `model` | 응답에 적힌 모델. 응답에 없으면(Gemini Decisions, Bedrock Converse) 요청 최상위의 `model`(본문이 4 KB를 넘으면 앞 4 KB 안에 있을 때) 또는 Bedrock `/model/{id}/...` 경로의 모델 ID(추론 프로필 ARN은 제외). 둘 다 없으면 `unknown`. 값은 공백 없는 출력 가능한 ASCII 문자 1~128자일 때만 사용함 |
| `transport` | `tls`, 또는 소켓에서 캡처한 호출([평문 HTTP](guides/plaintext.md))이면 `plain`. 요청, 토큰, 지연 시간 메트릭에만 있음 |
| `operation` | `chat`, `embeddings`, 또는 [Managed Agents 세션](#managed-agents-sessions)의 토큰이면 `agent_session`. 요청, 토큰, 지연 시간 메트릭에 있음 |
| `modality` | `text`, `image`, `audio`, `video` 중 하나로, 토큰 메트릭에 있음. text는 나머지를 뺀 값 |
| `status` | `success`. 실패한 호출이면 `error`: HTTP 상태가 400 이상이거나 본문에 오류가 있는 경우. 실패한 호출에는 토큰이 없음 |
| `attempt` | `served`. 프로바이더가 요금은 청구했지만 다른 곳으로 라우팅한 앞선 폴백 시도면 `declined`, Anthropic advisor 도구 호출이면 advisor 모델 이름으로 `advisor`, Claude가 서버에서 쓴 대화 요약이면 처리된 호출의 모델 이름으로 `compaction`, 최종 usage가 오기 전에 끊긴 스트리밍 응답이 그때까지 알려 준 값이면 `interrupted`(넷 다 토큰과 비용만 있고 요청 수는 없음). [비용과 가격](cost.md#attempt-served-or-declined) 참고 |
| `match` | 목록에 없는 호스트로 가는 호출을 [형태](guides/detect-by-shape.md)로 매칭했으면 `shape`. 호스트로 매칭한 호출에는 없으므로, `{match!="shape"}`는 호스트로 매칭한 호출만 남김 |
| `hop` | `gateway: true`인 프로바이더 항목으로 가는 호출이면 `gateway`. 그 외에는 없으므로, `{hop!="gateway"}`는 클러스터 안의 게이트웨이를 거치는 호출을 한 번만 셈([게이트웨이를 거치는 호출](cost.md#calls-through-a-gateway)) |

함께 제공되는 Collector와 Prometheus는 `k8s_pod_name`, `k8s_node_name`, `namespace` 같은 자체 레이블을 붙입니다. 이 레이블은 호출한 쪽이 아니라 에이전트의 파드와 노드, Collector의 네임스페이스를 가리킵니다. `instance`와 `service_instance_id`는 에이전트의 OpenTelemetry `service.instance.id`입니다. Kubernetes에서는 노드 이름(`K8S_NODE_NAME`)이고, 바이너리 설치에서는 호스트 이름이며 `OTEL_RESOURCE_ATTRIBUTES`로 다른 값을 정할 수 있습니다. 한 Collector를 함께 쓰는 에이전트들의 시리즈를 서로 구분해 주며, 에이전트를 다시 시작해도 바뀌지 않습니다. 다만 함께 제공되는 Collector가 붙이는 `k8s_pod_name`은 이때 바뀝니다.

## 새 시리즈는 0에서 시작 { #a-new-series-starts-at-0 }

`increase()`와 `rate()`는 두 번의 수집 사이에 시리즈가 늘어난 만큼을 세므로, 첫 샘플에 이미 들어 있는 값은 세지 않습니다. 호출을 한 번만 한 Job의 비용이 $0으로 나오는 셈입니다. 그래서 에이전트는 새 카운터 시리즈를 90초 동안 0으로 내보낸 뒤, 그동안 기록한 것을 모두 더합니다.

- 첫 값은 호출 2~3분 뒤에 Prometheus에 도달합니다. 같은 시리즈의 이후 호출은 늦추지 않습니다.
- 호출, 토큰, 비용과 기록하지 못한 것을 세는 모든 카운터에 적용됩니다. 대시보드, 알림, 예제가 모두 `increase()`나 `rate()`로 읽기 때문입니다. `honeybeepf_llm_latency_seconds`에는 적용되지 않아 첫 관측값이 여전히 빠지며, 에이전트와 함께 시작하는 `honeybeepf_llm_events_total`에도 적용되지 않습니다.
- 90초는 Prometheus 수집 한 번(60초)과 내보내기 한 번(30초)을 더한 값입니다. Prometheus의 수집 간격이 다르면 차트의 `output.otlp.scrapeInterval`을, [바이너리 설치](run-binary.md)에서는 `METRICS_SCRAPE_INTERVAL`을 밀리초로 설정하세요. 합은 최대 10분입니다.
- 종료 요청을 받은 에이전트(파드 삭제, `systemctl stop`)는 아직 내보내지 않은 값을 먼저 내보냅니다. Prometheus가 0을 이미 수집했을 때만 `increase()`가 그 값을 셉니다. 강제로 종료된 에이전트는 그 값을 잃습니다.

## Managed Agents 세션 { #managed-agents-sessions }

Claude Managed Agents 세션은 모델 호출을 Anthropic 쪽에서 실행하므로, 그 호출은 노드를 지나가지 않습니다. 노드를 지나가는 것은 세션의 누적 합계이고, 세션을 만드는 응답(`POST /v1/sessions`)과, 세션이 쉬는 상태가 될 때 이벤트 스트림(`GET /v1/sessions/{id}/events/stream`)으로 오는 각 `session.usage` 이벤트에 들어 있습니다. 에이전트는 세션마다 마지막 합계를 기억해 두고, 늘어난 만큼만 스트림을 읽는 파드 아래에 기록합니다.

| 기록되는 것 | 세션의 어떤 값에서 |
|---|---|
| `operation="agent_session"`이 붙은 `honeybeepf_llm_tokens_total`, `honeybeepf_llm_cache_read_tokens_total`, `honeybeepf_llm_cache_write_tokens_total` | 입력, 출력, 캐시 읽기, 캐시 쓰기 토큰 |
| `honeybeepf_llm_cost_usd_total{cost_type="agent_session"}` | 정가 기준 비용: 모델 토큰, 런타임, 서버 도구를 Anthropic 정가로 계산([비용과 가격](cost.md#cost_type-how-the-cost-is-split)) |
| `honeybeepf_llm_agent_session_active_seconds_total` | 스레드가 하나 이상 실행 중이던 초. 런타임 과금의 기준 시간 |
| `honeybeepf_llm_agent_session_tool_requests_total` | 서버가 실행한 웹 검색과 가져오기 |

- `model`은 세션 생성 응답이나 `session.updated` 이벤트에 나온 에이전트의 모델이고, 에이전트가 둘 다 보지 못했으면 `unknown`입니다. 멀티 에이전트 세션의 토큰은 모두 메인 에이전트의 모델 아래에 들어갑니다.
- 에이전트가 생성을 보지 못한 세션(재시작 전에 만들어졌거나, 다른 노드의 파드가 만든 세션)은 기준값부터 시작합니다. 첫 보고는 세지 않으므로, 이전 사용량은 두 번 세는 대신 빠집니다. 한 노드의 세션이 4,096개를 넘으면 가장 오래 보고가 없던 세션을 지우고, 그 세션이 다시 보고하면 기준값부터 다시 시작합니다.
- `honeybeepf_llm_agent_session_baselines_total`은 기준값부터 시작할 때마다 한 번씩 세므로, 에이전트가 기록하지 못한 사용량이 있을 수 있는 세션이 몇 개인지 보여 줍니다. 금액은 주지 않습니다. 에이전트는 재시작(사용량이 이미 기록됨)과 보지 못한 생성을 구분할 수 없기 때문입니다. 에이전트가 아직 그 세션의 모델을 보지 못했으므로 `model`은 `unknown`입니다. 네임스페이스별 하루치: `sum by (target_namespace) (increase(honeybeepf_llm_agent_session_baselines_total[1d]))`.
- 보고는 누적 합계이므로, 보고 하나를 잃어도 다음 보고가 메웁니다. 앱이 스트림을 닫아 둔 동안 보낸 보고는 노드를 지나가지 않으며, 앱이 다시 연결한 뒤의 다음 보고가 이를 메웁니다. 세션의 마지막 보고를 스트림에서 잃으면 그 보고에서 늘어난 만큼은 끝내 기록되지 않습니다. `honeybeepf_llm_agent_session_reports_dropped_total`이 그런 일이 있었을 수 있음을 보여 줍니다.
- `honeybeepf_llm_agent_session_reports_dropped_total`은 에이전트가 읽지 못하고 버린 이벤트 스트림 줄을 `reason`별로 셉니다: `gap`(연결에서 바이트를 잃어 읽던 줄을 버림. HTTP/2에서는 그 연결의 세션 스트림마다 한 줄씩 버림), `line_too_long`(1 MiB를 넘는 줄), `stream_stopped`(스트림의 나머지를 포기함: 압축된 스트림은 바이트를 잃은 뒤로 읽을 수 없고, HTTP/2 스트림은 연결의 버퍼 예산을 넘으면 포기함. 한 번으로 셈). 버린 줄이 `session.usage` 보고였는지는 알 수 없으므로, 잃은 보고가 아니라 줄을 셉니다. 이 값은 하한입니다: 공백 안에서 통째로 잃은 줄, 첫 이벤트 전에 포기했거나 압축이 깨져 포기한 스트림은 세지 않습니다. `model`은 본 적이 있으면 그 세션의 모델이고, 아니면 `unknown`입니다.
- 한 노드에서 한 세션의 스트림 두 개가 같은 보고를 두 번 보내도 아무것도 더하지 않습니다. 서로 다른 두 노드의 파드가 같은 세션을 읽으면 각자 기록합니다.
- 보고는 호출이 아니므로 `honeybeepf_llm_requests_total`이나 지연 시간을 더하지 않습니다.
- 생성 응답과 이벤트 스트림 모두 HTTP/1.1과 HTTP/2에서 읽습니다.

## 보았지만 기록하지 못한 호출 { #calls-seen-but-not-recorded }

`honeybeepf_llm_responses_unparsed_total`은 에이전트가 보았지만 기록하지 못한 LLM 호출을 셉니다. 그래서 기록된 호출이 줄었을 때 트래픽이 줄어든 것과 구분할 수 있습니다.

| `reason` | 호출을 포기한 이유 |
|---|---|
| `capture_lost` | 응답 읽기의 일부를 캡처 중에 잃음(첫 4 KB 이후 링 버퍼가 가득 찼거나, 한 번의 읽기가 16 KB를 넘음) |
| `next_request` | 다음 요청이 시작되었을 때 완전한 HTTP/1.1 응답이 최종 usage를 알려 주지 않은 상태였음. 스트림이 이미 알려 준 토큰은 [`attempt="interrupted"`](cost.md#attempt-served-or-declined)로 기록됨 |
| `connection_closed` | 최종 usage를 찾기 전에 연결이 닫혔거나, 유휴 상태로 남아 에이전트가 정리했거나, 서버가 HTTP/2 스트림을 리셋함. 예를 들어 취소된 요청. 스트림이 이미 알려 준 토큰은 [`attempt="interrupted"`](cost.md#attempt-served-or-declined)로 기록됨 |
| `request_too_large` | 캡처한 요청 바이트(각 쓰기의 처음 4 KB)가 8 MB 버퍼 한도를 넘음 |
| `response_too_large` | 응답이 16 MB 버퍼 한도를 넘었고, 처음 또는 마지막 64 KB에 usage가 있는(JSON 배열이면 마지막 요소에 있는) 압축되지 않은 JSON 본문도, 압축되지 않은 SSE 스트림도 아님(압축된 응답은 항상 여기에 집계됨), 또는 HTTP/1.1 응답의 처음 64 KB(중간 응답(1xx) 포함) 안에 완전한 최종 헤드가 없었음 |
| `background_unfinished` | `"background": true`로 한 OpenAI Responses 호출이, 노드가 본 어느 폴링에서도 usage가 없었음. 1시간 동안 폴링되지 않았거나, 이런 호출이 4096개 넘게 대기 중이었거나, usage 없이 끝남 |
| `headers_lost` | 캡처 공백으로 HTTP/2 요청 헤드를 잃어서, 호출을 프로바이더에 매칭할 수 없었음 |
| `usage_absent` | 완전한 2xx 응답(Content-Length로 길이가 정해진 HTTP/1.1 본문, 끝까지 읽은 HTTP/1.1 SSE 스트림, 끝난 HTTP/2 스트림)에 최종 usage가 없었음. 예를 들어 usage를 반환하지 않는 `gemini-embedding-001` 임베딩, `stream_options.include_usage` 없이 보낸 채팅 스트림. HTTP/2 스트림이 마지막 이벤트 없이 끝났다면 그 전에 알려 준 토큰은 [`attempt="interrupted"`](cost.md#attempt-served-or-declined)로 기록됨 |
| `stream_error` | 응답 스트림이 마지막 usage 대신 프로바이더의 `event: error` 프레임으로 끝나서(Gemini Interactions, Anthropic Messages, OpenAI Responses에서, 상태 코드는 200인 응답) 정확한 토큰 수가 전송되지 않았음 |
| `too_many_websockets` | 노드에서 다른 WebSocket 1024개를 읽고 있을 때 Realtime, Responses, Gemini Live WebSocket이 열림. 연결마다 한 번 집계하며, 그 연결의 호출은 읽지 않음 |
| `parser_failed` | 연결의 데이터에서 파서가 실패함(에이전트의 버그). 그 연결은 버리고 더 이상 읽지 않지만, 노드의 다른 모든 연결은 계속 기록함 |
| `agent_session` | Claude Managed Agents 세션 호출(`POST /v1/sessions`, `/v1/sessions/{id}/events`). 보이기는 하지만 usage가 세션의 누적 합계이므로, 호출은 일부러 여기에 집계하고 합계는 [늘어난 만큼](#managed-agents-sessions) 기록함. 버려진 호출이 아님 |
| `usage_unsupported` | 읽으면 토큰 수가 틀리게 나오므로 에이전트가 usage를 읽지 않는 엔드포인트로 간 호출. `completion_tokens`에서 사고(thinking) 토큰이 빠지는 Gemini의 OpenAI 호환 Chat Completions(Gemini API와 Vertex AI)가 해당함([프로바이더](providers.md#openai-compatible-providers)). 토큰과 비용 없이 일부러 집계함. 버려진 호출이 아님 |

링 버퍼가 가득 차서 통째로 잃은 읽기는 여기에 집계되지 않습니다(`honeybeepf_llm_events_total{stage="reserve_fail"}` 참고). 닫히지 않은 채 300초 동안 유휴 상태인 연결(예: 강제 종료된 프로세스)은 버리며, 그 연결에서 아직 usage를 기다리던 호출은 `connection_closed`로 집계됩니다. WebSocket은 1시간, 응답이 아직 시작되지 않은 호출은 65분 동안 유지합니다. 스트리밍이 아닌 호출은 그만큼 걸릴 수 있기 때문입니다.

TLS 읽기는 16 KB까지, 쓰기는 4 KB까지 캡처합니다. 그보다 긴 읽기는 `honeybeepf_llm_events_total{stage="read_truncated"}`에 집계됩니다. 응답 바이트를 잃은 것이며, 그 안에 usage가 있었을 수 있습니다. 그보다 긴 쓰기는 `stage="truncated"`에 집계되며, usage는 응답에서 읽으므로 잃지 않습니다. 긴 프롬프트와 노드에 있는 HTTP/2 서버의 큰 쓰기가 여기에 집계됩니다. `truncated`는 16 KB 이하의 읽기에서 뒷부분을 잃은 경우(예: 링 버퍼가 가득 참)도 셉니다.

평문 HTTP 수신은 64 KB까지 통째로 캡처합니다. 루프백이나 GRO 이후 skb 하나가 담을 수 있는 최대 크기입니다. 그보다 큰 수신은 호출이 여전히 기록되는지와 관계없이 `honeybeepf_llm_events_total{stage="plain_recv_truncated"}`에 집계되며, 그 usage는 처음 64 KB 안에 있을 때만 읽습니다.

알림용으로는 `agent_session`과 `usage_unsupported`(일부러 집계함), `usage_absent`(일부 프로바이더는 모든 호출에서 발생함)를 뺀, 이유별 분당 읽지 못한 호출 수를 씁니다. 차트의 [알림 규칙](alerts.md)은 이 카운터를 사용합니다.

```promql
sum by (target_namespace, reason) (rate(honeybeepf_llm_responses_unparsed_total{reason!~"agent_session|usage_absent|usage_unsupported"}[5m])) * 60
```

패널용으로는 응답에 usage가 없었던 호출 수입니다.

```promql
sum by (target_namespace) (rate(honeybeepf_llm_responses_unparsed_total{reason="usage_absent"}[5m])) * 60
```

## 요청 한도를 넘은 출력 { #output-over-the-requests-cap }

`honeybeepf_llm_usage_over_cap_total`은 요청이 허용한 것보다 많은 출력 토큰을 보고한 응답을 셉니다. 프로바이더가 그만큼 생성했을 리 없지만, 요금은 청구됩니다. 2026년 7월 GPT-5.6은 한도가 16,384인 요청에 출력 토큰 273,250개를 보고했습니다([보고](https://community.openai.com/t/gpt-5-6-usage-output-tokens-is-9x-actual-generation-re-summed-once-per-reasoning-item-exceeds-max-output-tokens-and-is-what-gets-billed/1386467)). 이런 응답마다 프로바이더에 제시할 수치를 담은 경고도 로그에 남깁니다.

```text
LLM USAGE OVER CAP | PID: 4242 | Model: gpt-5.6 | Output: 273250 | Cap: 16384 | Over by: 256866 | Pod: team-a/agent-7f9c
```

한도는 `max_completion_tokens` 또는 `max_output_tokens`(OpenAI. 추론 토큰도 한도에 포함됨), 또는 `max_tokens`, `generationConfig.maxOutputTokens`, `inferenceConfig.maxTokens`입니다. 뒤의 세 가지는 추론을 포함하는지가 프로바이더마다 다르므로 보이는 출력만 비교합니다. 요청이 여러 선택지를 요구하면 한도에 `n`, `best_of`, `candidateCount`를 곱하고, 텍스트가 아닌 출력(오디오, 이미지)은 제외합니다. 한도가 모든 출력을 제한하지 않을 수 있으므로 다음은 확인하지 않습니다.

- 서버 측 도구(웹 검색, 코드 실행, MCP 서버), Predicted Outputs, Anthropic 컨텍스트 관리를 쓰는 요청(한도 하나로 생성 여러 번을 청구할 수 있음)과 서버 측 폴백
- 현재로서는 HTTP/2 요청과 WebSocket 세션. 한도는 HTTP/1.1 요청 본문에서만 읽습니다.

## 예제 { #example }

[함께 제공되는 Prometheus](install.md)(`honeybeepf` 네임스페이스의 `honeybeepf-llm-prometheus-server` 서비스, 포트 80)에서 본 네임스페이스별 분당 토큰 수입니다.

```promql
sum by (target_namespace, token_type) (rate(honeybeepf_llm_tokens_total[5m])) * 60
```

[데모](demo.md) 클러스터에서의 결과입니다.

```
{target_namespace="team-a", token_type="prompt"}       371
{target_namespace="team-a", token_type="completion"}   121
{target_namespace="team-b", token_type="prompt"}      1021
{target_namespace="team-b", token_type="completion"}   123
{target_namespace="team-c", token_type="prompt"}        50
{target_namespace="team-c", token_type="completion"}    21
```

## 더 보기 { #more }

- [비용과 가격](cost.md): 비용 메트릭과 호출에 가격을 매기는 방식.
- [보이지 않는 워크로드 찾기](guides/coverage.md): TLS 커버리지 메트릭.
- [Grafana 대시보드](grafana/README.md): 비용 대시보드.
