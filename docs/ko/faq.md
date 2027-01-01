<!-- translated from docs/en/faq.md, git blob a8f18dd83a6c -->

# 자주 묻는 질문 { #faq }

!!! note ""
    영어 원문을 옮긴 페이지입니다. 내용이 다르면 [영어 원문](https://honeybee-studio.github.io/honeybeepf-llm/faq/)이 맞습니다.

## 앱을 바꿔야 하나요? { #do-i-have-to-change-my-apps }

아니요. 앱은 자신의 SDK와 키로 계속 프로바이더를 직접 호출합니다. 바꿀 base URL도, 가져올 라이브러리도, 다시 배포할 것도 없습니다. [동작 원리](how-it-works.md)를 참고하세요.

## 요청 경로에 끼어들거나 호출을 느리게 하나요? { #does-it-sit-in-the-request-path-or-slow-my-calls-down }

아니요. 에이전트는 노드에서 TLS 버퍼의 사본을 읽습니다. 요청은 이전과 똑같이 프로바이더로 가고, 에이전트를 기다리는 것은 없습니다. 다만 TLS 프로브는 TLS 읽기와 쓰기마다 호출하는 스레드에서 실행되고, 노드의 모든 파일 열기, 프로세스 시작과 종료에도 작은 훅이 실행됩니다. 둘 다 그곳에 CPU와 지연을 조금 더합니다. 이 비용과 에이전트 자신이 쓰는 CPU와 메모리, 부하 상황에서 처리량에 미치는 영향은 [오버헤드 벤치마크](benchmark.md)에서 측정했습니다. 실행되는 커널은 [노드에는 무엇이 필요한가요?](#what-does-it-need-on-the-nodes)에 있습니다.

## 프롬프트와 API 키를 읽나요? { #does-it-read-my-prompts-and-api-keys }

TLS를 읽는 모든 도구가 그렇듯, 프로브는 각 호출의 복호화된 바이트를 노드에 있는 에이전트 메모리로 복사합니다. 에이전트는 이 바이트에서 usage 필드를 파싱한 뒤 버립니다. 프롬프트, 응답, API 키와 호스트 이름을 뺀 헤더는 내보내거나 로그에 남기지 않습니다. 무엇을 내보내고 로그에 남기는지는 [보안 검토](security-review.md#3-data-handling)에 필드별로 나와 있습니다.

## 모든 노드에서 평문을 읽는 에이전트는 위험하지 않나요? { #is-an-agent-that-reads-plaintext-on-every-node-a-risk }

노드 수준의 모니터링이나 보안 에이전트와 마찬가지로 신뢰의 문제입니다. 이 권한이면 에이전트는 노드의 어느 프로세스 메모리든 읽을 수 있습니다. 그 권한으로 하는 일은 좁습니다. 메트릭만 내보내고, 본문과 키, 호스트 이름을 뺀 헤더는 로그에 남기지 않으며, 수신 포트를 열지 않습니다. 이미지와 차트(0.3.1부터), 릴리스 바이너리(0.4.0부터)는 keyless cosign으로 서명되고 이미지에는 SBOM과 빌드 provenance가 붙어 있어, 실행하는 것을 직접 확인할 수 있습니다([검증](verify.md)). [보안 검토](security-review.md)에 모든 훅과 권한, 알려진 한계가 나와 있습니다.

## 숫자는 얼마나 정확한가요? { #how-accurate-are-the-numbers }

토큰 수는 프로바이더가 보고한 값 그대로입니다. 에이전트는 캐시 토큰과 추론 토큰을 포함해 각 응답의 usage 필드를 읽고, 에이전트의 모든 변경은 기록해 둔 프로바이더 응답으로 검사합니다([정확도 검사](accuracy.md)). 비용은 추정치입니다. 이 토큰 수에 날짜가 붙은 가격표를 곱한 값이며, 가격표 위에 계약 가격을 덮어쓸 수 있습니다([비용과 가격](cost.md)). 직접 넣은 가격이 없으면 크레딧과 할인 전의 정가이므로 청구서 금액과 같지 않습니다. 무엇과 비교할지는 [청구서와 비교하기](cost.md#comparing-with-your-bill)에 있고, 실제 청구 데이터와의 대조는 아직 끝나지 않았습니다([#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94)). 에이전트가 보았지만 읽지 못한 호출은 조용히 버리지 않고 이유와 함께 집계합니다.

## 어떤 프로바이더, 언어, 프로토콜을 지원하나요? { #which-providers-languages-and-protocols-does-it-cover }

OpenAI, Anthropic, Gemini, Bedrock, Azure OpenAI, Vertex AI, Meta와 여러 OpenAI 호환 API를 지원합니다. Python, Node.js, Go, curl 등 OpenSSL이나 GnuTLS를 쓰는 모든 프로그램에서, 스트리밍을 포함한 HTTP/1.1과 HTTP/2, 그리고 WebSocket을 통한 OpenAI Realtime, Responses, Gemini Live를 다룹니다. Java, NSS, 1.20 미만의 Go, 다른 WebSocket API, HTTP/3은 아직 지원하지 않습니다. rustls와 프로그램에 내장된 BoringSSL·aws-lc(Claude Code, Codex)는 실험 기능인 [내장 TLS 프로브](guides/built-in-tls.md)로만 봅니다. 전체 지원 표는 [지원 범위](providers.md)에 있으며, [메트릭 하나](guides/coverage.md)로 클러스터에서 보이지 않는 워크로드를 나열할 수 있습니다.

## 무엇을 보지 못하나요? { #what-does-it-not-see }

에이전트가 있는 노드에서 실행되지 않는 것은 모두 보지 못합니다. 같은 키로 노트북, 클러스터 밖의 CI 러너, 다른 클러스터에서 한 호출과, 벤더 서버에서 실행되는 호스팅형 코딩 에이전트가 그렇습니다. Claude Managed Agents 세션은 모델 호출을 Anthropic 쪽에서 실행합니다. 에이전트는 세션의 누적 합계가 늘어난 만큼을, 그 합계가 노드의 파드에 도착할 때만, 즉 세션 생성 응답과 세션 이벤트 스트림에서만 기록합니다([Managed Agents 세션](metrics.md#managed-agents-sessions)). 노드 안에서는 아직 프로브하지 않는 TLS 스택을 쓰는 프로그램을 보지 못하며(위 답변 참고), [메트릭 하나](guides/coverage.md)가 그런 워크로드일 수 있는 것을 표시합니다.

## 이미 LiteLLM 같은 LLM 게이트웨이를 운영하고 있습니다. 이것도 필요한가요? { #we-already-run-an-llm-gateway-such-as-litellm-do-we-need-this }

호출 경로 안에서 일어나는 일에는 게이트웨이가 더 나은 도구입니다. 예산을 넘는 호출을 거부하고, 라우팅과 페일오버, 캐싱을 하고, 프로바이더 키를 보관해 앱이 키를 보지 않게 합니다. 에이전트는 호출 경로 밖에서 기록만 하므로 호출을 막을 수 없습니다. 대신 직접 SDK 호출, 그리고 실험 기능인 [내장 TLS 프로브](guides/built-in-tls.md)를 켠 Claude Code 같은 코딩 에이전트처럼 게이트웨이를 우회하는 호출도 보고, 앱을 바꾸지 않고 각 호출에 그 호출을 만든 파드를 붙입니다. 둘은 함께 쓸 수 있습니다. 클러스터 안의 게이트웨이를 `gateway: true`로(앱이 평문 HTTP로 부른다면 `plaintext`도 함께) [프로바이더](guides/custom-providers.md)에 등록하면, 앱이 게이트웨이로 보낸 호출은 앱의 파드 아래 `hop="gateway"`로 기록되고, 대시보드의 합계에서는 이를 빼서 호출마다 한 번만 셉니다([게이트웨이를 거치는 호출](cost.md#calls-through-a-gateway)).

## 프로바이더의 사용량 대시보드를 쓰면 되지 않나요? { #why-not-use-the-providers-usage-dashboards }

프로바이더 대시보드는 지출을 프로젝트, 워크스페이스, API 키, 사용자 단위로 나눕니다. 호출한 신원 단위이지 워크로드 단위가 아닙니다. 거기서 워크로드별로 나누려면 워크로드마다 키나 프로젝트를 따로 두거나 모든 호출에 태그를 붙여야 합니다. 여러 서비스가 키 하나를 같이 쓰거나 CI의 에이전트가 서비스 계정 하나로 돌면, 어느 네임스페이스나 파드가 썼는지 알 수 없습니다. 에이전트는 각 호출에 네임스페이스, 파드, 소유 워크로드를 붙입니다. 대조할 청구서는 여전히 프로바이더 자신의 데이터입니다.

## 지출 폭주를 막을 수 있나요? { #can-it-stop-runaway-spend }

에이전트만으로는 막지 못합니다. 호출 경로에 있지 않으므로 호출을 기록할 뿐 거부할 수는 없습니다. 차트에는 직접 정한 네임스페이스별 일일 USD 예산에 대한 Prometheus 알림 규칙이 들어 있습니다. `LLMSpendPaceOverBudget`은 지난 한 시간의 속도로 하루 안에 예산을 넘길 때, `LLMSpendOverBudget`은 지난 24시간이 예산을 넘었을 때, `LLMSpendSpike`는 한 시간의 비용이 어제 같은 시간의 몇 배가 되면 울립니다([알림](alerts.md)). 이 알림을 Alertmanager로 보내고, 호출을 거부하려면 프로바이더의 지출 한도나 게이트웨이를 쓰세요.

## 토큰 수로 팀 순위를 매겨도 되나요? { #should-we-use-token-counts-to-rank-teams }

권하지 않습니다. 에이전트는 비용 배분을 위해 만들었습니다. 어느 네임스페이스, 워크로드, 모델이 쓰는지 보여 주어 쇼백, 예산, 프롬프트 캐시를 놓친 경우 같은 낭비 찾기에 씁니다. 호출에는 사람이 아니라 파드와 워크로드를 붙이며, 토큰 양은 작업의 가치를 거의 말해 주지 않습니다. 토큰으로 순위를 매기면 더 많이 쓰는 쪽이 보상받습니다.

## 노드에는 무엇이 필요한가요? { #what-does-it-need-on-the-nodes }

x86-64 또는 arm64에서 BTF를 갖춘 Linux 5.10 이상 또는 RHEL 8.10, 9.6, 9.7 커널이 필요합니다. 에이전트는 특권 컨테이너가 아니지만 노드 전체에 미치는 권한을 가집니다. 호스트의 PID 네임스페이스를 공유하고(`hostPID`) `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE`, `DAC_READ_SEARCH`(오래된 커널에서는 `NET_ADMIN`, `SYS_RESOURCE`도)를 더하므로, 노드의 어느 프로세스 메모리든, 어느 파일이든 읽을 수 있습니다. 각각은 [설치](install.md#permissions-and-resources)와 [보안 검토](security-review.md#2-privileges)에서 설명합니다. Linux 노드에서만 실행되며, EKS Fargate나 GKE Autopilot처럼 이런 설정의 DaemonSet을 거부하는 환경에서는 실행되지 않습니다.

## Kubernetes 없이도 동작하나요? { #does-it-work-without-kubernetes }

네. `k8s` feature 없이 빌드한 바이너리로 Linux 호스트에서 실행할 수 있습니다. 이 경우 메트릭에는 네임스페이스, 파드, 워크로드 레이블이 붙지 않습니다. [Kubernetes 없이 실행](run-binary.md)을 참고하세요.

## 버그 신고나 프로바이더 요청은 어디에 하나요? { #where-do-i-report-a-bug-or-ask-for-a-provider }

[GitHub Issues](https://github.com/honeybee-studio/honeybeepf-llm/issues)에 남겨 주세요.
