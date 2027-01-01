<!-- translated from docs/en/demo.md, git blob 86ab45948360 -->

# 데모 실행 { #try-the-demo }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/demo/)이 맞습니다.

데모는 클러스터 안의 모의 LLM 프로바이더를 상대로 honeybeepf-llm을 실행하므로, API 키 없이 실제 LLM 호출을 한 번도 하지 않고 Grafana에서 팀별 토큰과 달러 금액을 볼 수 있습니다.

## 설치되는 것 { #what-it-installs }

| 네임스페이스 | 내용 |
|---|---|
| `llm-demo` | OpenAI, Anthropic, Gemini 호출에 고정된 usage로 TLS를 통해 응답하는 모의 프로바이더, 그리고 LLM Cost Observability 대시보드가 있는 Grafana |
| `honeybeepf` | 에이전트, 볼륨 없는 Prometheus(파드가 재시작되면 데이터가 사라짐), OpenTelemetry Collector |
| `team-a`, `team-b`, `team-c` | 표준 라이브러리만 쓰는 LLM 클라이언트: OpenAI와 Anthropic API를 호출하는 Python(캐시 히트와 서버 측 폴백 포함), Gemini를 호출하는 공식 Node.js 이미지 |

클라이언트는 `api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`을 모의 프로바이더로 해석하고, 스크립트가 데모용으로 만든 CA를 신뢰하므로, TLS는 검증되고 클러스터 밖으로 나가는 것은 없습니다. 모델 이름은 실제 이름이며 가격표에 있습니다. 토큰 수는 고정된 데모 값입니다.

## 실행 { #run-it }

Kubernetes 클러스터(kind, k3d, minikube, k3s 또는 클라우드 클러스터), `kubectl`, Helm 3, `openssl`이 필요합니다.

클러스터에 위의 네임스페이스가 이미 있거나, 이름이 `honeybeepf-llm`, `honeybeepf-llm-otel-collector`, `honeybeepf-llm-prometheus`, `grafana`인 Helm 릴리스가 어느 네임스페이스에든 이미 있으면 안 됩니다([빠른 시작](quickstart.md)으로 설치한 것 등). 데모의 것으로 표시되지 않은 것이 하나라도 있으면 `up`은 그 이름을 알려 주고 아무것도 바꾸지 않은 채 멈춥니다. 이때는 로컬 kind나 k3d 클러스터 같은 다른 클러스터를 사용하세요.

```bash
git clone https://github.com/honeybee-studio/honeybeepf-llm.git
cd honeybeepf-llm
examples/demo/demo.sh up
```

에이전트 로그에서 호출을 확인합니다.

```bash
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

대시보드를 엽니다.

```bash
kubectl -n llm-demo port-forward svc/grafana 3000:80
```

그런 다음 <http://localhost:3000>에서 **LLM Cost Observability** 대시보드를 엽니다. 호출은 몇 초 안에 에이전트 로그에 나타나고, Grafana에는 첫 스크레이프 뒤(약 1분) 나타납니다.

![k3s의 에이전트 로그: team-a(OpenAI), team-b(Anthropic), team-c(Gemini) 파드의 LLM 호출. 각 줄에 모델, 에이전트가 기록한 토큰 수, 그 호출의 정가 기준 비용이 나오고, 이어서 Prometheus에서 가져온 팀별 USD 지출이 나옴](../images/demo.svg)

`$0.0225`인 줄의 [`List cost`](guides/logs.md#what-info-logs)에는 먼저 거절된 Claude Opus 시도의 비용도 들어 있고, `Tokens`는 실제로 답한 호출의 토큰만 셉니다.

`team-c`는 공식 Node.js 이미지를 쓰며, 이 이미지의 `node` 바이너리에는 OpenSSL이 내장되어 있으므로, 에이전트는 공유 `libssl`이 아니라 실행 파일에 훅을 겁니다.

## 제거 { #remove-it }

```bash
examples/demo/demo.sh down
```

`up`은 자신이 만드는 각 네임스페이스에 `honeybeepf-llm-demo` 라벨을 붙입니다. `down`은 이 라벨이 있는 네임스페이스만 그 안의 모든 것과 함께 지우고, 남겨 두는 네임스페이스의 이름을 알려 줍니다.

v0.7.0 이하 버전의 스크립트로 시작한 데모에는 라벨이 없으므로 `down`이 그대로 둡니다. 다섯 네임스페이스가 모두 그 데모의 것이면, 라벨을 붙이고 `down`을 다시 실행하세요.

```bash
kubectl label namespace llm-demo honeybeepf team-a team-b team-c honeybeepf-llm-demo=true
```

v0.6.0까지의 데모는 Grafana를 `monitoring` 네임스페이스에도 설치했습니다. `down`은 이 Grafana를 건드리지 않고, `up`은 이것이 있는 동안 멈춥니다. 데모가 설치한 것이면 `helm uninstall grafana -n monitoring`으로 제거하세요.

`HB_DEMO_CHART=local examples/demo/demo.sh up`은 릴리스 차트 대신 체크아웃한 소스의 차트를 `main`에서 빌드한 이미지와 함께 설치합니다.
