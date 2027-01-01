<!-- translated from docs/en/cost.md, git blob 68eb8acec654 -->

# 비용과 가격 { #cost-and-prices }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/cost/)이 맞습니다.

기록된 모든 호출에는 USD 단위의 예상 비용이 붙습니다. 토큰 수에 모델 가격을 곱한 값입니다.

## 가격의 출처 { #where-prices-come-from }

- 날짜가 붙은 **내장 가격표**로, 응답의 모델 이름으로 매칭합니다. `claude-sonnet-4-5@20250929`처럼 날짜가 붙은 이름도 해당 모델에 매칭됩니다. `ft:gpt-4.1-mini-2025-04-14:acme::id` 같은 OpenAI 미세조정 모델에는 베이스 스냅샷의 미세조정 가격이 적용됩니다.
- 그 위에 적용하는 **[직접 정한 가격](guides/prices.md)**: 가격표에 없는 모델이나 계약 할인.
- 가격이 없는 모델은 **$0으로 기록되지 않습니다**. 대신 그 토큰은 `honeybeepf_llm_unpriced_tokens_total`로 갑니다.

**가격을 고르는 방식**

| | |
|---|---|
| 기준 | 호스트가 아니라 모델 이름. Azure OpenAI, Bedrock, Vertex AI, 리전 엔드포인트도 프로바이더 자체 API 가격으로 계산하므로, OpenAI 데이터 레지던시(+10%) 같은 리전 할증은 더하지 않음 |
| 가격 | 프로바이더가 공개한 정가. 프로바이더 항목마다 가격 페이지와 확인한 날짜가 적혀 있음 |
| 포함하지 않음 | 웹 검색 같은 요청당 도구 요금 |

합계를 믿기 전에 비용을 `honeybeepf_llm_unpriced_tokens_total`과 비교하세요.

!!! note
    비용 메트릭은 가격표가 로드되었을 때만 나타납니다. 내장 가격표가 거부되면 경고만 로그에 남기고, 에이전트는 비용 메트릭 없이 실행됩니다.

## 청구서와 비교하기 { #comparing-with-your-bill }

비용은 정가 × 토큰 수로, 계정에서 빠지는 것(크레딧, 약정·볼륨 할인, 무료 사용량)을 빼기 전 금액입니다. 청구서에서 크레딧과 할인을 빼기 전 금액과 비교하거나, 계약 가격을 [직접 정한 가격](guides/prices.md)으로 넣으세요. 에이전트가 보지 못하는 호출(같은 키로 클러스터 밖에서 한 호출 등)은 청구서에는 있지만 메트릭에는 없습니다.

2027-01-12부터 Gemini 4 모델은 캐시 쓰기를 입력 단가의 1.25배로 과금합니다. 응답에는 캐시에서 읽은 토큰 수는 있지만 캐시에 쓴 토큰 수는 없어서, 쓴 토큰은 1.25배가 아니라 보통 입력 단가로 계산되고 메트릭이 청구서보다 낮게 나옵니다. 캐시 쓰기를 끈 요청은 보통 입력 단가를 내므로 이때는 둘이 맞습니다.

청구서와 비교할 수 있도록 청구 기간 동안의 네임스페이스별 지출을 구합니다(비용 대시보드에서는 기간 패널에 Grafana의 "This month" 범위를 고르세요):

```promql
sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[30d]))
```

Prometheus가 아직 보관 중인 데이터만 포함합니다. 함께 제공되는 설치에서는 35일이며, [데이터 보관 기간](install.md#how-long-the-bundled-prometheus-keeps-data)을 참고하세요.

## 워크로드별 지출 { #spend-per-workload }

```promql
sum by (target_namespace, target_workload_name) (rate(honeybeepf_llm_cost_usd_total[5m])) * 60
```

네임스페이스와 워크로드별 분당 USD입니다.

## 게이트웨이를 거치는 호출 { #calls-through-a-gateway }

클러스터 안의 게이트웨이(LiteLLM, 사내 프록시)를 거치는 호출은 두 번 일어납니다. 앱이 게이트웨이를 호출하고, 게이트웨이가 프로바이더를 호출합니다. 에이전트가 둘 다 기록한다면, 두 기록을 구분할 수 있도록 게이트웨이를 [프로바이더](guides/custom-providers.md)로 등록하고 `gateway: true`를 지정합니다.

| 기록 | 레이블 | 용도 |
|---|---|---|
| 앱 → 게이트웨이 | 앱의 파드, `hop="gateway"` | 팀별 또는 워크로드별 지출 |
| 게이트웨이 → 프로바이더 | 게이트웨이의 파드, `hop` 없음 | 총 지출: 프로바이더 자체의 모델과 사용량 |

각 워크로드의 시리즈는 그 워크로드 자신의 호출이므로, 네임스페이스별이나 워크로드별 지출에는 필터가 필요 없고, 게이트웨이는 워크로드 하나로 더 나타납니다. 모든 워크로드에 걸친 합계는 게이트웨이 홉을 빼면 각 호출을 한 번씩만 셉니다.

```promql
sum(increase(honeybeepf_llm_cost_usd_total{hop!="gateway"}[1d]))
```

함께 제공되는 비용 대시보드는 합계 패널과 모델별, 모달리티별, 작업별 패널에서 이렇게 계산합니다.

!!! warning
    `gateway: true`는 이 에이전트가 프로바이더 호출을 기록하는 게이트웨이에만 설정하세요. 즉 클러스터 노드에서 실행되고, TLS 또는 `plaintext` 항목으로 프로바이더를 호출하는 게이트웨이입니다. 클러스터 밖의 게이트웨이라면 그 기록이 유일한 기록이므로, 위 필터가 그 기록을 빼 버립니다.

## 비용 메트릭 { #the-cost-metrics }

| 메트릭 | 세는 대상 | 추가 레이블 |
|---|---|---|
| `honeybeepf_llm_cost_usd_total` | 각 호출의 비용(USD) | `cost_type`, `price_table_version` |
| `honeybeepf_llm_cache_savings_ceiling_usd_total` | 프롬프트 캐싱으로 절약할 수 있었던 최대 금액 | `cache_price`, `price_table_version` |
| `honeybeepf_llm_unpriced_tokens_total` | 가격을 매길 수 없었던 호출의 토큰 | `reason`, `price_table_version` |

세 메트릭 모두 호출별 레이블(`model`, `status`, `attempt`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name`)을 갖지만, `transport`와 `operation`은 갖지 않습니다. USD 카운터에는 단위가 없으므로 익스포터가 이름에 단위를 덧붙이지 않습니다.

새 시리즈는 0에서 시작하므로 `increase()`가 첫 호출도 셉니다. 그 호출의 비용은 약 3분 뒤에 나타납니다. [새 시리즈는 0에서 시작](metrics.md#a-new-series-starts-at-0) 참고.

### `cost_type`: 비용을 나누는 방식 { #cost_type-how-the-cost-is-split }

프로바이더 청구서와 같은 방식입니다. 0인 항목은 추가하지 않으므로, 호출에는 실제로 쓴 시리즈만 있습니다.

| `cost_type` | 청구 대상 |
|---|---|
| `input` | 캐시에서 읽지도, 캐시에 쓰지도 않은 프롬프트 토큰 |
| `cache_read` | 프로바이더 캐시에서 제공된 프롬프트 토큰 |
| `cache_write` | 프로바이더 캐시에 쓴 프롬프트 토큰. 캐시 쓰기 가격이 없는 모델에서는 `input`에 포함됨 |
| `output` | 추론 토큰을 포함한 모든 출력(completion) 토큰 |
| `agent_session` | [Managed Agents 세션](metrics.md#managed-agents-sessions)의 정가 비용이 늘어난 만큼: 세션이 보고하는, 모델 토큰·실행 시간·서버 도구를 Anthropic 정가로 계산한 값. 이 행에는 `price_table_version`이 없습니다 |

### `attempt`: 처리됨 또는 거절됨 { #attempt-served-or-declined }

| `attempt` | 호출 |
|---|---|
| `served` | 프로바이더가 처리함 |
| `declined` | 프로바이더가 요금은 청구했지만 다른 곳으로 라우팅한, 앞선 서버 측 폴백 시도. 토큰과 비용만 있고 요청 수나 지연 시간은 없음 |
| `advisor` | 처리된 호출 안에서 일어난 Anthropic advisor 도구 호출. advisor 모델 이름으로 기록되고 그 모델의 가격으로 청구됨. 토큰과 비용만 있고 요청 수나 지연 시간은 없음 |
| `compaction` | Claude가 서버에서 쓴 대화 요약(컴팩션). 처리된 호출의 모델 이름으로 기록되고 그 모델의 가격으로 청구됨. 토큰과 비용만 있고 요청 수나 지연 시간은 없음. 요약만 요청한 호출은 토큰이 0인 `served` 호출 하나로 셈 |
| `interrupted` | 취소된 요청처럼 최종 usage가 오기 전에 끊긴 스트리밍 응답. 그때까지 프로바이더가 알려 준 토큰과 그 비용만 있고 요청 수나 지연 시간은 없음. 호출 자체는 [기록되지 않은 호출](metrics.md#calls-seen-but-not-recorded)로 집계됨 |

`interrupted` 행에는 끊기기 전에 프로바이더가 보낸 숫자만 들어갑니다. Claude는 입력과 캐시 토큰을 먼저, 최종 출력 토큰 수를 마지막에 보내므로 취소된 응답의 출력은 대부분 빠집니다(첫 이벤트에는 작은 시작값만 있습니다). Gemini는 청크와 함께 토큰 수를 보냅니다. OpenAI는 usage를 끝에만 보내므로 그런 호출에는 행이 없습니다. Anthropic은 성공할 요청이었는데 클라이언트가 연결을 끊은 경우에도 [요금을 청구하고](https://support.claude.com/en/articles/8977456-how-do-i-pay-for-my-claude-api-usage), Google은 첫 청크 뒤에 취소된 스트림에 [요금을 청구할 수 있으므로](https://aistudio.google.com/docs/billing) 이 행은 합계에 포함됩니다. 다만 두 페이지 모두 기록된 금액이 곧 청구액이라고 하지는 않습니다. HTTP/2에서는 정상적으로 끝난 호출도 응답의 끝부분을 캡처에서 잃으면 `interrupted`로 보일 수 있습니다. `{attempt!="interrupted"}`로 이 행을 뺄 수 있지만, 같은 호출에 있을 수 있는 `declined`, `advisor`, `compaction` 행은 빠지지 않습니다.

오류로 기록된 호출에는 비용을 기록하지 않습니다.

### `price_table_version` { #price_table_version }

내장 가격표의 `version`이며, 직접 정한 가격을 그 위에 병합하면 `+custom-<hash>`가 붙습니다. 가격이 바뀌면 새 시리즈로 나타납니다.

### 캐시 절감 상한 { #cache-savings-ceiling }

호출의 캐시되지 않은 입력 토큰을 입력 가격 대신 모델의 캐시 읽기 가격으로, 모달리티(텍스트·오디오·이미지·비디오)마다 각자의 가격으로 계산한 값으로, 프롬프트 캐싱으로 절약할 수 있는 금액의 상한입니다. 임베딩이 아니면서 가격이 매겨진 호출에 대해서만, 그리고 0보다 클 때만 내보냅니다.

| `cache_price` | 의미 |
|---|---|
| `known` | 모델에 캐시 읽기 가격이 있음 |
| `assumed_free` | 캐시 읽기 가격이 없으므로 상한은 입력 비용 전체 |

### 가격 없는 토큰 { #unpriced-tokens }

| `reason` | 호출에 가격을 매길 수 없었던 이유 |
|---|---|
| `unknown_model` | 모델 이름이 없거나 가격표에 없음 |
| `missing_price` | 호출에 필요한 가격이 없거나 적용 마지막 날이 지남 |
| `unsupported_modifier` | 호출의 서비스 티어, 속도, 지역 수정자에 가격이 없음 |
| `inconsistent_usage` | 캐시에서 읽었다고 보고된 토큰 수가 그 수를 포함하는 프롬프트 합계보다 큼 |
