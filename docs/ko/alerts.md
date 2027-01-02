<!-- translated from docs/en/alerts.md, git blob 15f57e952162 -->

# 알림 { #alerts }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/alerts/)이 맞습니다.

차트에는 두 가지 질문에 답하는 Prometheus 알림 규칙이 들어 있습니다. 어떤 팀이 써야 할 것보다 많이 쓰고 있는가, 그리고 숫자를 믿을 수 있는가입니다. 규칙은 [`charts/honeybeepf-llm/templates/_alerts.tpl`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/templates/_alerts.tpl)에 있으며, 다음 세 가지 방법 중 하나로 Prometheus에 들어갑니다.

- **Prometheus Operator**(kube-prometheus-stack 등): `alerts.prometheusRule.enabled=true`를 설정하고, 오퍼레이터가 레이블로 규칙을 선택한다면 `alerts.prometheusRule.labels`도 설정합니다(예: `release: kube-prometheus-stack`).
- [install.md](install.md)의 **함께 제공되는 Prometheus**는 기본으로 규칙을 불러옵니다. 에이전트 차트가 `alerts.*` 값을 반영한 규칙을 ConfigMap `honeybeepf-llm-alert-rules`(`alerts.configMap.enabled`)에 쓰고, Prometheus 차트는 자기 네임스페이스에서 그 ConfigMap을 마운트하며 바뀌면 다시 불러옵니다. 다른 네임스페이스의 Prometheus는 오류 없이 규칙을 하나도 받지 못하므로, 두 차트를 한 네임스페이스에 설치하세요. 0.6.0까지의 차트에는 대신 기본값으로 만든 규칙 사본이 들어 있어, 그 차트에서는 `alerts.*`가 아무것도 바꾸지 않습니다. 이 Prometheus의 Alertmanager는 꺼져 있으므로, 발생한 알림은 Prometheus의 `/alerts` 페이지와 Grafana에 나타납니다. 알림은 직접 운영하는 Alertmanager로 라우팅하세요.
- **그 밖의 Prometheus**: 규칙을 렌더링하고 그 파일을 `rule_files`에 추가합니다.

  ```bash
  helm template x oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 --set alerts.prometheusRule.enabled=true \
    --show-only templates/prometheusrule.yaml | yq '{"groups": .spec.groups}' > honeybeepf-llm-rules.yml
  ```

모든 지출 규칙과 호출 규칙은 호출한 파드의 네임스페이스인 `target_namespace`로 묶습니다. 이 시리즈의 `namespace` 레이블은 Collector의 네임스페이스입니다.

## 지출 { #spend }

| 알림 | 발생 조건 | 지속 시간 | 심각도 |
|---|---|---|---|
| `LLMSpendOverBudget` | 네임스페이스의 최근 24시간 지출이 일일 예산을 넘음 | 5m | warning |
| `LLMSpendPaceOverBudget` | 최근 1시간의 속도라면 네임스페이스가 하루에 일일 예산보다 많이 쓰게 됨 | 15m | warning |
| `LLMSpendSpike` | 최근 1시간 지출이 어제 같은 시간의 `alerts.spike.factor`(3)배를 넘고, `alerts.spike.minUSD`($5)도 넘음 | 15m | info |

예산은 호출한 네임스페이스별 하루 USD 금액입니다.

```yaml
alerts:
  budgets:
    team-a: 50
    team-b: 200
  defaultDailyBudgetUSD: 20   # every other namespace that spends anything; 0 (the default) sets none
```

예산은 에이전트 차트에 설정합니다. 예: `helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values --set alerts.budgets.team-a=50`. 예산은 `honeybeepf_llm:namespace_daily_budget_usd{target_namespace="team-a"}` 시리즈가 되고, 두 예산 알림은 이 시리즈와 비교합니다. 따라서 예산을 직접 만든 recording rule에서 가져올 수도 있습니다. 예산이 없으면 두 알림은 발생하지 않습니다. "하루"는 달력의 하루가 아니라 최근 24시간입니다. `LLMSpendPaceOverBudget`은 조기 경고입니다. 예산이 아직 남아 있을 때, 프로바이더의 사용량 데이터에 지출이 나타나기 몇 시간 전에 발생합니다. `LLMSpendSpike`는 어제와 비교하므로, 주말에서 평일로 넘어가는 평범한 변화로도 발생할 수 있습니다. 이 때문에 심각도가 `info`입니다. 그 시간에 아무것도 쓰지 않은 네임스페이스는 $0으로 셉니다. 따라서 새 팀이나 어제 돌지 않은 작업도 `minUSD`를 넘으면 발생합니다. 이 알림은 에이전트를 설치하고 25시간이 지나 비교할 한 시간이 온전히 있을 때부터 동작합니다.

## 숫자를 믿을 수 있는가 { #can-the-numbers-be-trusted }

| 알림 | 발생 조건 | 지속 시간 | 심각도 |
|---|---|---|---|
| `LLMCallsWentSilent` | 어제 같은 시간대에 `alerts.silentMinCalls`(20)번 이상 호출한 네임스페이스가 최근 1시간 동안 한 번도 호출하지 않음 | 30m | warning |
| `LLMCallsNotRecorded` | 15분 동안 한 네임스페이스에서 보인 호출 중 기록되지 못한 호출이 `alerts.notRecordedRatio`(5%)를 넘고 최소 5건임(`agent_session`, `usage_absent`, `usage_unsupported`는 세지 않음) | 15m | warning |
| `LLMTokensUnpriced` | 가격 없이 토큰이 기록되어(새 모델이거나, 마지막 날이 지난 가격) 비용이 실제보다 적게 보고됨 | 30m | info |
| `LLMUsageOverCap` | 응답이 요청에서 허용한 것보다 많은 출력 토큰을 보고했으며, 프로바이더는 이를 청구함([metrics.md](metrics.md#output-over-the-requests-cap)) | — | warning |
| `LLMCaptureEventsDropped` | 노드의 링 버퍼가 가득 차서 캡처한 데이터가 버려짐 | 10m | warning |
| `LLMWorkloadNotHooked` | 워크로드에 프로브가 붙지 않은 libssl을 매핑한 파드가 있음 | 30m | warning |

꼭 유지할 알림은 `LLMCallsWentSilent`입니다. 비용 대시보드에서는 호출이 소리 없이 0으로 떨어진 것과 조용한 하루가 똑같아 보이므로, 이 알림은 사람에게 어느 쪽인지 확인하도록 요청합니다. `LLMCallsNotRecorded`의 원인은 `honeybeepf_llm_responses_unparsed_total`에 있으며, [metrics.md](metrics.md)에 그 이유들이 나와 있습니다.

## 에이전트 { #the-agent }

| 알림 | 발생 조건 | 지속 시간 | 심각도 |
|---|---|---|---|
| `HoneybeepfAgentMissing` | 한 시간 전에는 보고하던 노드의 에이전트가 지금은 보고하지 않음(Collector는 마지막 업데이트 5분 뒤에 시리즈를 버림) | 10m | critical |

`HoneybeepfAgentMissing`은 오토스케일러 등으로 노드가 제거된 뒤에도 약 한 시간 동안 발생합니다.

## 테스트 { #tests }

`ci/test-alerts.sh`는 CI에서 실행됩니다. 이 스크립트는 `promtool`로 규칙과 annotation 템플릿을 검사하고, [`tests/alerts/rules.test.yml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/tests/alerts/rules.test.yml)의 단위 테스트를 실행하며(각 규칙에는 반드시 발생해야 하는 케이스와 발생하면 안 되는 케이스가 하나씩 있음), PrometheusRule이 ConfigMap과 같은 규칙을 담는지 확인하고, 함께 제공되는 Prometheus 차트가 그 ConfigMap을 마운트하고 그 파일을 `rule_files`에 넣지 않으면 실패합니다.
