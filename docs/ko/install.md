<!-- translated from docs/en/install.md, git blob d5c2cdf15cce -->

# 설치 { #install }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/install/)이 맞습니다.

[빠른 시작](quickstart.md)은 에이전트만 설치하고 호출을 로그에서 읽습니다. 이 페이지는 메트릭 파이프라인과 함께 설치합니다. 에이전트가 OpenTelemetry 메트릭을 Collector로 보내고, Prometheus가 Collector를 스크레이프하며, [Grafana 대시보드](grafana/README.md)는 Prometheus에서 데이터를 읽습니다.

## 에이전트, Collector, Prometheus { #agent-collector-and-prometheus }

노드가 Linux 5.10+ 또는 RHEL 8.10 / 9.6 / 9.7 커널을 실행하는 Kubernetes 클러스터, `kubectl`, Helm 3이 필요합니다. 아래 단계는 최신 릴리스인 v0.7.0을 함께 제공되는 Prometheus, OpenTelemetry Collector와 같이 설치합니다. 릴리스마다 차트 세 개를 그 릴리스의 버전으로 `oci://ghcr.io/honeybee-studio/charts`에 게시하므로, 세 차트 모두에 같은 `--version`을 지정하세요.

GKE Autopilot과 EKS Fargate는 지원하지 않습니다. Autopilot은 에이전트에 필요한 호스트 접근을 막고, Fargate는 DaemonSet을 실행하지 않습니다. 클러스터가 Pod Security를 강제하면 에이전트의 네임스페이스에 `privileged` 수준이 필요합니다. 네임스페이스를 만든 뒤 라벨을 붙이세요: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`.

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317
```

LLM 호출을 실시간으로 확인합니다.

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

이 명령은 노드 50개까지 모든 노드의 에이전트를 따라갑니다(더 많으면 `--max-log-requests`를 늘리세요). 줄의 종류별 의미는 [빠른 시작](quickstart.md#2-watch-the-calls)에 있습니다.

```
[pod/honeybeepf-llm-9xpjt/honeybeepf-llm] 2026-12-31T09:09:35.286973Z  INFO honeybeepf_llm::probes::builtin::llm::processor::background: LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

함께 제공되는 Prometheus는 `honeybeepf` 네임스페이스의 `honeybeepf-llm-prometheus-server` 서비스(포트 80)입니다. [메트릭 레퍼런스](metrics.md)에 예제 쿼리가 있고, [Grafana 대시보드](grafana/README.md)에서 비용 대시보드를 불러오는 방법을 설명합니다.

이 Prometheus는 에이전트 차트의 ConfigMap `honeybeepf-llm-alert-rules`에서 [알림 규칙](alerts.md)을 불러오므로, 에이전트 차트에 설정한 예산과 그 밖의 `alerts.*` 값이 여기에 반영됩니다. 단, 두 차트가 같은 네임스페이스에 있을 때만 그렇습니다(0.6.0보다 새 차트).

### 네임스페이스별 비용 보기 { #see-the-cost-per-namespace }

첫 호출 약 3분 뒤(새 시리즈는 90초 동안 [0으로 시작하고](metrics.md#a-new-series-starts-at-0), 에이전트는 30초마다 내보내며, Prometheus는 1분마다 수집합니다), 함께 제공되는 Prometheus에 호출한 네임스페이스별 최근 1시간 추정 비용(USD)을 물어봅니다. 포트를 포워딩하고 실행한 채로 둡니다.

```bash
kubectl -n honeybeepf port-forward svc/honeybeepf-llm-prometheus-server 9090:80
```

`Forwarding from`이 출력되면 두 번째 터미널에서 쿼리를 실행합니다(`jq`를 사용합니다).

```bash
curl -sS localhost:9090/api/v1/query --data-urlencode \
  'query=sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[1h]))' \
  | jq -r '.data.result[] | "\(.metric.target_namespace)\t$\(.value[1])"'
```

각 줄은 네임스페이스와 [가격표](cost.md)의 정가로 계산한 USD 지출입니다. 예:

```
team-b  $0.7763023104070405
team-a  $0.3274003639177544
team-c  $0.06609820396581687
```

아무것도 출력되지 않으면 가격이 있는 호출이 아직 Prometheus에 도달하지 않은 것입니다. 1분 뒤에 다시 실행하세요. 가격이 없는 모델 호출은 대신 `honeybeepf_llm_unpriced_tokens_total`에 집계됩니다.

### 함께 제공되는 Prometheus의 보관 기간 { #how-long-the-bundled-prometheus-keeps-data }

함께 제공되는 Prometheus는 메트릭을 35일 동안, 최대 7 GB까지 클러스터 기본 StorageClass의 8Gi 볼륨에 보관하므로, 한 달치 지출이 Prometheus가 재시작돼도 남습니다. 1분마다 수집하면 시계열 하나가 35일 동안 약 100 KB를 차지하므로 시계열 10,000개에 약 1 GB가 필요합니다. `target_pod_name` 때문에 pod가 생기고 사라질수록 시계열 수가 늘어납니다.

기본 StorageClass가 없는 클러스터에서는 볼륨이 `Pending`에 머물고 Prometheus가 시작되지 않습니다. 클래스를 지정하거나, 테스트 클러스터라면 pod가 재시작될 때까지만 데이터를 보관하세요. 이 명령은 처음 설치할 때도, 이미 설치했는데 볼륨이 `Pending`일 때도 동작합니다:

```bash
helm upgrade --install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf \
  --set prometheus.server.persistentVolume.storageClass=<class>
# 또는, pod가 재시작되면 데이터가 사라짐:
#   --set prometheus.server.persistentVolume.enabled=false
```

`spec is immutable` 오류로 실패하면 볼륨이 다른 클래스로 만들어진 것입니다. `helm uninstall honeybeepf-llm-prometheus -n honeybeepf`를 실행해 그 볼륨과 거기에 있는 데이터를 모두 삭제한 다음, 위 명령을 다시 실행하세요.

한 달보다 길게 보관하려면 `prometheus.server.retention`, `prometheus.server.retentionSize`, `prometheus.server.persistentVolume.size`를 함께 늘리거나, Prometheus `remote_write`로 장기 저장소(Thanos, Mimir, VictoriaMetrics)에 메트릭을 보내세요.

### 함께 제공되는 Prometheus를 Prometheus 3으로 업그레이드하기 { #upgrading-the-bundled-prometheus-to-prometheus-3 }

0.6.0보다 새 차트는 Prometheus 2.48 대신 Prometheus 3을 함께 제공합니다. `helm upgrade`는 볼륨과 그 안의 데이터를 유지하며, 알림 규칙과 대시보드는 이전처럼 동작합니다. 먼저 다음을 확인하세요:

- 0.6.0 차트로 되돌아가면 데이터를 잃을 수 있습니다. Prometheus 3이 기록하는 데이터 블록은 Prometheus 2.55 이상만 읽을 수 있는데, 0.6.0 차트는 2.48을 실행합니다. 롤백할 가능성이 있다면 업그레이드하기 전에 볼륨의 스냅샷을 만들어 두세요.
- 업그레이드 시점에 걸친 구간의 지연 시간 백분위수는 틀릴 수 있습니다. Prometheus 3은 히스토그램 버킷 레이블 `le="1"`을 `le="1.0"`으로 저장하기 때문입니다. 구간이 더 이상 업그레이드 시점을 포함하지 않게 되면 다시 올바르게 나옵니다.
- 직접 작성한 쿼리와 규칙: Prometheus 3에서는 정규식의 `.`이 줄바꿈에도 일치하고, `[5m]` 같은 범위가 정확히 시작 시점에 있는 샘플을 더 이상 포함하지 않으며, `holt_winters`는 이제 `double_exponential_smoothing`이 되었고 `--enable-feature=promql-experimental-functions`를 켰을 때만 사용할 수 있습니다. [Prometheus 3 마이그레이션 가이드](https://prometheus.io/docs/prometheus/latest/migration/)를 참고하세요.
- 직접 추가한 스크레이프 작업: `prometheus.serverFiles."prometheus.yml".scrape_configs` 아래의 목록은 이제 차트의 기본 작업을 대체하는 대신 그 뒤에 추가됩니다. 작업을 `prometheus.scrapeConfigs` 맵으로 옮기거나, 직접 작성한 목록만 남기려면 `prometheus.scrapeConfigs: null`을 설정하세요.
- 직접 작성한 relabeling: 어노테이션이 달린 서비스용 작업과 API 서버용 작업은 이제 EndpointSlice로 대상을 찾으므로, `__meta_kubernetes_endpoint_*` 또는 `__meta_kubernetes_endpoints_*` 레이블을 읽는 relabeling은 대신 `__meta_kubernetes_endpointslice_*` 레이블을 읽어야 합니다(예: `__meta_kubernetes_endpointslice_port_name`). 유효한 `Content-Type` 헤더 없이 응답하는 대상은 이제 스크레이프에 실패합니다.

## 클러스터 외부의 Collector { #a-collector-outside-the-cluster }

클러스터 외부의 Collector로 메트릭을 보내려면 TLS를 쓰고, Collector가 요구하면 인증 헤더도 지정합니다.

```bash
kubectl -n honeybeepf create secret generic otel-ca --from-file=ca.crt=./collector-ca.crt   # only for a private CA
kubectl -n honeybeepf create secret generic otel-auth --from-literal=headers='authorization=Bearer <token>'
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set output.otlp.endpoint=https://otel.example.com:4317 \
  --set output.otlp.caSecret=otel-ca \
  --set output.otlp.headersSecret.name=otel-auth --set output.otlp.headersSecret.key=headers
```

`--reset-then-reuse-values`(Helm 3.14 이상)는 전에 설정한 값은 유지하고 나머지는 지금 설치하는 차트에서 가져오므로, 새 차트는 자기 이미지를 실행합니다. `--reuse-values`를 쓰면 이전 차트의 이미지 다이제스트가 그대로 남습니다.

`https://` 엔드포인트는 `caSecret`이 설정되어 있으면 그 CA로, 아니면 시스템 루트 인증서로 검증합니다. `host:port`와 `http://`는 평문으로 유지됩니다.

## kube-prometheus-stack { #kube-prometheus-stack }

Prometheus Operator는 ServiceMonitor가 가리키는 대상을 스크레이프하고 PrometheusRule에서 규칙을 불러오며, 둘 다 kube-prometheus-stack 릴리스의 `release` 레이블로 고릅니다. 함께 제공되는 Prometheus는 설치하지 않고 둘을 켭니다(0.6.0보다 새 차트).

```bash
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf \
  --set opentelemetry-collector.serviceMonitor.enabled=true \
  --set opentelemetry-collector.serviceMonitor.extraLabels.release=kube-prometheus-stack
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317 \
  --set alerts.prometheusRule.enabled=true \
  --set alerts.prometheusRule.labels.release=kube-prometheus-stack
```

ServiceMonitor는 Collector의 `prometheus` 포트인 8889를 스크레이프합니다. 대신 이미 운영 중인 Collector를 쓰려면 `output.otlp.endpoint`를 그 Collector로 지정하세요. 그 `prometheus` exporter는 exporter의 `namespace`를 설정하지 않은 한 에이전트의 메트릭 이름을 그대로 저장합니다.

## 권한과 리소스 { #permissions-and-resources }

에이전트에는 `hostPID`와 `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE`, `DAC_READ_SEARCH`, `NET_ADMIN`, `SYS_RESOURCE` capability가 필요하며, 노드마다 50m CPU / 128Mi를 요청합니다(제한 1 CPU / 1Gi). [`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml)을 참고하세요.

이 중 두 기능은 오래된 커널에서만 필요합니다. 차트는 한 번 설치로 모든 노드에서 동작하도록 이 기능을 부여합니다. 모든 노드가 더 새로운 커널을 실행한다면 제거해도 됩니다.

| 기능 | 노드가 다음 커널을 실행할 때 필요 | 이유 | 모든 노드가 다음 커널을 실행하면 제거 가능 |
|---|---|---|---|
| `NET_ADMIN` | 6.9 이전 커널 | 에이전트는 평문 캡처를 꺼도 시작할 때 소켓 맵을 만들며, 이 커널은 여기에 `NET_ADMIN`을 요구합니다 | 6.9 이상 |
| `SYS_RESOURCE` | 5.11 이전 커널 | 이 커널은 BPF 맵 메모리를 memlock 제한에 포함하며, 에이전트는 시작할 때 이 제한을 올립니다 | 5.11 이상 |

목록을 설정하면 기존 목록을 대체하므로 나머지 다섯 개는 남겨 둡니다. 예를 들어 모든 노드가 6.9 이상을 실행한다면 다음과 같습니다.

```yaml
securityContext:
  capabilities:
    add: [BPF, PERFMON, SYS_ADMIN, SYS_PTRACE, DAC_READ_SEARCH]
```

노드의 커널이 요구하는 기능이 빠져 있으면, 에이전트는 시작할 때 맵을 만들다가 `Operation not permitted`로 종료됩니다. `DAC_READ_SEARCH`가 없으면 시작은 되지만, root가 아닌 사용자로 실행되고 TLS 라이브러리 파일이 이미 삭제된 프로그램은 기록하지 못합니다. 라이브러리를 읽어 들인 뒤 파일을 지우는 netty-tcnative를 쓰는 Java나, 패키지 업그레이드로 라이브러리가 바뀐 뒤에도 계속 실행 중인 프로그램이 그렇습니다.

## 업그레이드 { #upgrade }

위에서 설치한 차트 세 개를 업그레이드하는 방법입니다. 0.7.0에서 올리는 것을 시험했습니다. 0.6.0 이하에서 올린다면 [함께 제공되는 Prometheus를 Prometheus 3으로 업그레이드하기](#upgrading-the-bundled-prometheus-to-prometheus-3)도 읽으세요.

0.7.0에서 업그레이드하기 전에 다음을 확인하세요.

- `opentelemetry-collector.config` 아래에 직접 설정한 값은 `opentelemetry-collector.alternateConfig`로 옮겨야 합니다. 옮기지 않으면 오류 없이 무시됩니다. [Collector 설정 바꾸기(영어)](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/README.md#changing-the-collectors-configuration)를 참고하세요.
- 에이전트에 새 capability `DAC_READ_SEARCH`가 필요합니다([쓰이는 곳](#permissions-and-resources)). 허용할 capability를 목록으로 정해 둔 정책이 있으면 거기에 추가하고, `securityContext.capabilities.add`를 직접 설정했다면 그 목록에도 추가하세요.
- Pod Security 수준 `baseline`이나 `restricted`를 강제하는 네임스페이스는 먼저 `privileged`로 바꿔야 합니다. 그러지 않으면 이전 에이전트는 제거되고 새 에이전트는 시작하지 못합니다. [위](#agent-collector-and-prometheus)의 라벨 명령에 `--overwrite`를 붙여 실행하세요.

그다음 Helm 3.14 이상으로 차트를 업그레이드합니다. 설치하지 않은 차트는 빼세요.

```bash
helm upgrade honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values
```

`--reset-then-reuse-values`는 직접 설정한 값은 유지하고 나머지는 새 차트에서 가져옵니다. `--reuse-values`는 쓰지 마세요. 이전 차트의 이미지 다이제스트가 그대로 남아 이전 에이전트가 계속 실행되게 됩니다. 0.7.0보다 새 에이전트 차트는 이런 업그레이드를 멈추고, 올바른 플래그를 알려 주는 오류를 냅니다.

어떤 버전이 실행 중인지 확인합니다.

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix --tail=-1 | grep 'honeybeepf-llm starting'
```

각 에이전트의 첫 로그 줄에 `version=`이 있으며, 설치한 버전과 같아야 합니다. `helm list`로는 알 수 없습니다. 실행 중인 에이전트가 아니라 차트의 버전을 보여 주기 때문입니다.

업그레이드하는 동안 일부 호출이 빠집니다. k3s 노드 하나에서 측정한 결과입니다.

- 노드의 에이전트가 교체되는 약 10초 동안 일어난 LLM 호출은 기록되지 않습니다. 이미지를 받는 속도가 느리면 더 길어집니다.
- Collector pod가 교체될 때 약 1분치 호출과 비용이 대시보드에서 빠집니다. 카운터는 계속 올라가지만 `increase()`가 그 증가분을 보지 못합니다.

되돌리려면 `helm rollback honeybeepf-llm -n honeybeepf`를 실행하고, 이전 버전으로 되돌릴 다른 차트가 있으면 그 이름으로도 똑같이 실행하세요.

## 제거 { #uninstall }

```bash
helm uninstall honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus -n honeybeepf
kubectl delete namespace honeybeepf
```

릴리스를 설치하기 전에 [서명을 검증](verify.md)할 수 있습니다. 직접 체크아웃한 소스로 빌드한 이미지를 실행하려면 [소스에서 빌드](build.md)를 참고하세요.
