<!-- translated from docs/en/troubleshooting.md, git blob 8e972d7fb570 -->

# 문제 해결 { #troubleshooting }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/troubleshooting/)이 맞습니다.

## 에이전트가 시작되지 않음 { #the-agent-does-not-start }

**맵을 만들다가 `Operation not permitted`로 종료됩니다.** 노드의 커널이 파드에 없는 capability를 요구하는 경우입니다. Linux 6.9 이전에는 `NET_ADMIN`이, 5.11 이전에는 `SYS_RESOURCE`가 필요합니다. values에서 capability 목록을 줄였다면 다시 추가하세요. [권한과 리소스](install.md#permissions-and-resources)를 참고하세요.

**파드가 pending 상태이거나 일부 노드에 스케줄되지 않습니다.** DaemonSet은 Linux 노드에서만 실행되며(`nodeSelector: kubernetes.io/os: linux`), 기본으로는 toleration이 없습니다. taint가 있는 노드에서 실행하려면 values에 `tolerations`를 설정하세요. 조건에 맞는 노드가 하나도 없으면 `kubectl get ds -n honeybeepf`에 `DESIRED 0`이 나오며, 이때도 `kubectl rollout status`는 성공했다고 출력합니다.

**`kubectl rollout status`가 계속 기다리고, `kubectl get ds -n honeybeepf`에 `DESIRED`는 1 이상인데 `CURRENT 0`이 나옵니다.** 대부분 네임스페이스가 에이전트를 거부하는 Pod Security 수준을 강제하는 경우입니다. `kubectl describe ds honeybeepf-llm -n honeybeepf`에 이벤트가 나옵니다(여기서는 줄였습니다).

```
Error creating: pods "honeybeepf-llm-w2vch" is forbidden: violates PodSecurity "baseline:latest": … host namespaces (hostPID=true), hostPath volumes (volumes "tracefs", "debugfs", "host-cgroup")
```

네임스페이스를 `privileged` 수준으로 바꾸세요. 그러면 다시 설치하지 않아도 파드가 시작됩니다.

```bash
kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged --overwrite
```

## `LLM SUCCESS` 줄이 나오지 않음 { #no-llm-success-lines }

아래 목록을 차례로 확인하세요. 대부분은 처음 세 가지 중 하나입니다.

1. **모든 노드와 다른 종류의 줄도 봅니다.** 어떤 파드의 호출은 같은 노드에 있는 에이전트의 로그에 있는데, `kubectl logs ds/honeybeepf-llm`은 에이전트 파드 하나만 따라갑니다. [빠른 시작의 명령](quickstart.md#2-watch-the-calls)은 모든 에이전트를 따라가며, `LLM UNPARSED`([호출이 보이지만 기록되지 않음](#calls-are-seen-but-not-recorded) 참고)와 `attach_failed`도 보여 줍니다. `attach_failed`의 `error`에는 라이브러리나 프로그램에 프로브를 붙이지 못한 이유가 있습니다. 어떤 파드와 같은 노드에 있는 에이전트를 찾으려면 다음을 실행합니다.

    ```bash
    kubectl get pod -n <namespace> <pod> -o wide        # the NODE column
    kubectl get pod -n honeybeepf -o wide --field-selector spec.nodeName=<node>
    ```

2. **워크로드가 보이는지 확인합니다.** 약 2분 안에 에이전트 로그의 `LLM COVERAGE` 줄이 에이전트가 읽을 수 있는 TLS를 찾지 못한 워크로드의 이름을 알려 줍니다. `TLS: other`로 표시된 워크로드는 한 줄에 함께 나오며, 이 줄은 이름을 10개까지 적고 나머지는 개수로 적습니다. 메트릭을 켜면 커버리지 메트릭도 같은 내용을 알려 줍니다. [보이지 않는 워크로드 찾기](guides/coverage.md)를 참고하세요.

    ```promql
    sum by (target_namespace, target_workload_name, tls) (honeybeepf_llm_tls_coverage_pods{tls!="hooked"}) > 0
    ```

3. **에이전트가 아는 프로바이더인지 확인합니다.** 에이전트는 자신이 아는 호스트로 가는 호출을 기록합니다. [지원 범위](providers.md)를 참고하세요. 자체 호스팅 서버, 사내 게이트웨이, 목록에 없는 프로바이더는 항목을 추가해야 합니다. 그런 호스트로 가는 호출이 LLM 호출처럼 보이면 에이전트 로그의 `LLM UNLISTED HOST` 줄이 [그 호스트의 이름](guides/custom-providers.md#find-the-hosts-to-add)을 알려 줍니다. [프로바이더 추가](guides/custom-providers.md)를 보거나, TLS 없이 호출하는 서버라면 [평문 HTTP 프로바이더](guides/plaintext.md)를 보세요.
4. **프로토콜을 확인합니다.** HTTP/3은 아직 읽지 않으며, WebSocket은 OpenAI Realtime, Responses, Gemini Live 경로에서만 읽습니다.
5. **Ubuntu 노드에서는 AppArmor 설정을 그대로 둡니다.** Ubuntu의 containerd AppArmor 프로필은 에이전트가 다른 컨테이너의 `libssl`에 접근하는 것을 막으며, 그러면 에이전트 이미지와 같은 `libssl`을 공유하는 파드만 기록됩니다. 차트는 이 때문에 `securityContext.appArmorProfile: Unconfined`를 설정합니다. `securityContext`를 덮어쓴다면 이 설정을 유지하세요.

## 호출이 보이지만 기록되지 않음 { #calls-are-seen-but-not-recorded }

`honeybeepf_llm_responses_unparsed_total`은 에이전트가 보았지만 읽지 못한 호출을 `reason`별로 집계합니다. 모든 이유는 [메트릭 레퍼런스](metrics.md)에 있습니다. 흔한 이유는 다음과 같습니다.

| `reason` | 흔한 원인 | 조치 |
|---|---|---|
| `usage_absent` | `stream_options.include_usage` 없는 스트리밍 호출, 또는 usage를 반환하지 않는 API(일부 임베딩) | OpenAI 호환 스트림에서는 `stream_options: {"include_usage": true}`를 보냄 |
| `capture_lost` | 에이전트가 처리를 따라가지 못해 노드의 링 버퍼가 가득 찼거나, 한 번의 읽기가 16 KB를 넘음 | `honeybeepf_llm_events_total`을 확인: 링 버퍼가 가득 찼으면 `stage="reserve_fail"`, 읽기가 16 KB를 넘었으면 `stage="read_truncated"`. 주어진 호출 빈도에서 필요한 CPU는 [벤치마크](benchmark.md)에 나와 있음 |
| `connection_closed`, `next_request` | 취소된 요청처럼, 최종 usage가 오기 전에 응답이 끝남 | 보통 정상적인 결과. 갑자기 늘어날 때만 알림을 보냄. 끊기기 전에 알려진 토큰은 `attempt="interrupted"`에 있음 |
| `usage_unsupported` | usage에서 사고(thinking) 토큰이 빠지는 Gemini의 OpenAI 호환 엔드포인트로 간 호출 | 토큰과 비용을 기록하려면 Gemini의 네이티브 API(`generateContent`)로 호출함 |

이런 호출의 비율이 임계값을 넘으면 차트의 `LLMCallsNotRecorded` [알림](alerts.md)이 발생합니다.

## 호출이 기록되지만 비용이 0임 { #calls-are-recorded-but-cost-nothing }

가격표에 없는 모델은 $0으로 계산되지 않습니다. 그 토큰은 `reason="unknown_model"`과 함께 `honeybeepf_llm_unpriced_tokens_total`에 집계됩니다. values에 그 모델의 가격을 추가하세요. [직접 정한 가격 추가](guides/prices.md)를 참고하세요.

```promql
sum by (model, reason) (increase(honeybeepf_llm_unpriced_tokens_total[1d]))
```

## Prometheus에 메트릭이 없음 { #no-metrics-in-prometheus }

- `output.otlp.endpoint`는 기본값이 비어 있으며, 이때 에이전트는 호출을 로그에만 기록합니다. [설치](install.md)에서처럼 Collector 주소로 설정하세요.
- `https://` 엔드포인트는 `output.otlp.caSecret`의 CA로, 없으면 시스템 루트 인증서로 검증합니다. 사설 CA라면 [클러스터 외부의 Collector](install.md#a-collector-outside-the-cluster)에서처럼 Secret을 만드세요. `host:port`나 `http://` 엔드포인트에 `caSecret`을 주면 차트가 설치를 거부합니다. 그대로 두면 CA는 쓰이지 않고 평문으로 보내기 때문입니다.
- 에이전트는 `honeybeepf_llm_tokens_total`처럼 Prometheus가 저장하는 이름 그대로 보내므로, 어떤 Collector의 `prometheus` exporter를 거쳐도 알림 규칙과 대시보드가 맞습니다. 그 exporter의 `namespace`는 설정하지 마세요. 설정하면 이름 앞에 접두사가 한 번 더 붙습니다.

## 지출이 두 번 집계됨 { #spend-is-counted-twice }

[형태 기반 감지](guides/detect-by-shape.md)를 켜면, 클러스터 안에서 TLS로 접근하는 게이트웨이(LiteLLM, 사내 프록시)를 거친 호출이 두 번 기록됩니다. 앱이 게이트웨이를 호출한 것과 게이트웨이가 프로바이더를 호출한 것입니다. 예를 들어 `{match!="shape"}`로 한쪽을 합계에서 빼세요.

## `cosign verify`가 `no signatures found`를 출력함 { #cosign-verify-says-no-signatures-found }

서명은 cosign 3의 번들 형식을 씁니다. cosign 3 이상을 쓰세요. 0.3.1 이전 릴리스는 서명이 완전하지 않습니다. [이미지, 차트, 바이너리 검증](verify.md)을 참고하세요.

## 그래도 해결되지 않나요? { #still-stuck }

해당 노드의 에이전트 로그, 커널 버전(`uname -r`), 앱의 언어와 TLS 라이브러리, 앱이 호출하는 프로바이더를 적어 [이슈](https://github.com/honeybee-studio/honeybeepf-llm/issues)를 열어 주세요. API 키와 프롬프트는 빼 주세요.
