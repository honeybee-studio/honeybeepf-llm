<!-- translated from docs/en/faq.md, git blob a8f18dd83a6c -->

# 常见问题 { #faq }

!!! note ""
    本页译自英文原文。如有出入，以[英文原文](https://honeybee-studio.github.io/honeybeepf-llm/faq/)为准。

## 我需要修改应用吗？ { #do-i-have-to-change-my-apps }

不需要。应用继续用自己的 SDK 和密钥直接调用服务商。没有要修改的 base URL，没有要导入的库，也无需重新部署。参见[工作原理](how-it-works.md)。

## 它会进入请求路径或拖慢调用吗？ { #does-it-sit-in-the-request-path-or-slow-my-calls-down }

不会。agent 在节点上读取 TLS 缓冲区的副本；请求与以前完全一样发往服务商，没有任何环节等待 agent。不过 TLS 探针会在每次 TLS 读写时运行在发起调用的线程中，节点上每次打开文件、进程启动和退出时也会运行一些小钩子；两者都会在那里增加少量 CPU 开销和延迟。这部分开销、agent 自身占用的 CPU 和内存，以及在负载下对吞吐量的影响，见[开销基准测试](benchmark.md)中的测量结果；它能运行的内核见[节点需要满足什么条件？](#what-does-it-need-on-the-nodes)

## 它会读取我的提示词和 API 密钥吗？ { #does-it-read-my-prompts-and-api-keys }

探针会把每次调用解密后的字节复制到节点上 agent 的内存中，任何读取 TLS 的工具都必须这样做。agent 从中解析出用量字段后即将其丢弃：提示词、响应、API 密钥以及除主机名以外的请求头绝不会被导出，也不会写入日志。[安全评审](security-review.md#3-data-handling)逐个字段说明了哪些内容会被导出和记录。

## 在每个节点上读取明文的 agent 有风险吗？ { #is-an-agent-that-reads-plaintext-on-every-node-a-risk }

这是一个信任决定，和任何节点级监控或安全 agent 一样：凭它的权限，它可以读取所在节点上任何进程的内存。它用这些权限做的事很有限：只导出指标，不在日志中记录任何正文、密钥或除主机名以外的请求头，也不打开任何监听端口。它的镜像和 chart（自 0.3.1 起）以及发布的二进制文件（自 0.4.0 起）都用 keyless cosign 签名，镜像还附带 SBOM 和构建来源证明（provenance），因此你可以核验自己运行的内容（[校验](verify.md)）。[安全评审](security-review.md)列出了每个钩子、每项权限和已知缺口。

## 数据有多准确？ { #how-accurate-are-the-numbers }

token 数取自服务商自己的统计：agent 读取每个响应的用量字段，包括缓存 token 和推理 token，agent 的每次改动都会用录制的服务商响应进行检查（[准确性检查](accuracy.md)）。成本是估算值：这些 token 乘以带日期的价格表，你可以用合同价格覆盖它（[成本与价格](cost.md)）。如果没有填入你自己的价格，它就是扣除赠金和折扣之前的标价，因此并不等于账单金额：[与账单对比](cost.md#comparing-with-your-bill)说明了应当拿它和什么比较，而与真实账单数据的核对尚未完成（[#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94)）。agent 看到但无法解析的调用会连同原因一起计数，而不是被静默丢弃。

## 它支持哪些服务商、语言和协议？ { #which-providers-languages-and-protocols-does-it-cover }

OpenAI、Anthropic、Gemini、Bedrock、Azure OpenAI、Vertex AI、Meta 以及许多兼容 OpenAI 的 API；支持 Python、Node.js、Go、curl 以及其他任何使用 OpenSSL 或 GnuTLS 的程序；支持 HTTP/1.1 和 HTTP/2（包括流式传输），以及基于 WebSocket 的 OpenAI Realtime、Responses 和 Gemini Live。暂不支持：Java、NSS、1.20 之前的 Go、其他 WebSocket API 和 HTTP/3；rustls 以及程序内置的 BoringSSL 或 aws-lc（Claude Code、Codex）仅能通过实验性的[内置 TLS 探针](guides/built-in-tls.md)观测。完整矩阵见[支持范围](providers.md)，[一个指标](guides/coverage.md)会列出集群中未被观测到的工作负载。

## 它看不到什么？ { #what-does-it-not-see }

凡是不在装有 agent 的节点上运行的，都看不到：用同一密钥从笔记本电脑、集群外的 CI runner 或其他集群发出的调用，以及在厂商服务器上运行的托管式编码 agent。Claude Managed Agents 会话在 Anthropic 一侧执行模型调用；只有当会话的累计用量到达节点上的某个 Pod 时，也就是出现在创建会话的响应和会话事件流中时，agent 才会记录它们增长的部分（[Managed Agents 会话](metrics.md#managed-agents-sessions)）。在节点内部，使用尚未探测的 TLS 栈的程序也看不到（见上面的回答），[一个指标](guides/coverage.md)会标出可能属于这类情况的工作负载。

## 我们已经在运行 LiteLLM 之类的 LLM 网关，还需要这个吗？ { #we-already-run-an-llm-gateway-such-as-litellm-do-we-need-this }

对于调用路径上要做的事，网关是更合适的工具：拒绝超出预算的调用、路由与故障转移、缓存，以及保管服务商密钥，让应用根本接触不到密钥。agent 只在调用路径之外做记录，因此无法阻止调用；但它也能看到绕过网关的调用，例如直接用 SDK 发出的调用，以及开启实验性[内置 TLS 探针](guides/built-in-tls.md)时 Claude Code 这类编码 agent 的调用，并在无需修改应用的情况下为每次调用标注发起它的 Pod。两者可以配合使用：把集群内的网关以 `gateway: true` 登记为[服务商](guides/custom-providers.md)（如果应用通过明文 HTTP 访问它，再加上 `plaintext`）后，应用发往网关的调用会记在应用的 Pod 下并带上 `hop="gateway"`，仪表盘的汇总会排除这部分，使每次调用只计一次（[经过网关的调用](cost.md#calls-through-a-gateway)）。

## 为什么不直接用服务商的用量仪表盘？ { #why-not-use-the-providers-usage-dashboards }

它们按项目、工作区、API 密钥或用户拆分支出，也就是按发起调用的身份，而不是按工作负载；要在那里按工作负载拆分，就得为每个工作负载单独准备密钥或项目，或者给每次调用打标签。当多个服务共用一个密钥，或 CI 中的 agent 都以同一个服务账号运行时，它们无法说明是哪个命名空间或 Pod 花的钱。agent 会为每次调用标注其命名空间、Pod 和所属工作负载；用来核对的账单仍然是服务商自己的数据。

## 它能阻止失控的支出吗？ { #can-it-stop-runaway-spend }

单靠它不能：它不在调用路径上，所以只能记录调用，无法拒绝调用。chart 附带了基于你为每个命名空间设定的每日 USD 预算的 Prometheus 告警规则：`LLMSpendPaceOverBudget` 在按过去一小时的速度一天内会超出预算时触发，`LLMSpendOverBudget` 在过去 24 小时已超出时触发，`LLMSpendSpike` 在某一小时的花费达到昨天同一小时的数倍时触发（[告警](alerts.md)）。把这些告警接入你的 Alertmanager；要拒绝调用，请使用服务商的支出上限或网关。

## 应该用 token 数给团队排名吗？ { #should-we-use-token-counts-to-rank-teams }

我们不建议这样做。agent 是为成本分摊而设计的：看清是哪个命名空间、工作负载和模型在花钱，用于成本展示（showback）、预算，以及发现浪费，例如没有命中的提示词缓存。它按 Pod 和工作负载而不是按人来标注调用，而且 token 用量几乎反映不了工作的价值：按 token 排名等于奖励多花钱。

## 节点需要满足什么条件？ { #what-does-it-need-on-the-nodes }

Linux 5.10 或更高版本，或 RHEL 8.10、9.6 或 9.7 内核，需启用 BTF，架构为 x86-64 或 arm64。agent 不是特权容器，但其权限覆盖整个节点：它共享主机的 PID 命名空间（`hostPID`），并添加 `BPF`、`PERFMON`、`SYS_ADMIN`、`SYS_PTRACE` 和 `DAC_READ_SEARCH`（旧内核上还有 `NET_ADMIN` 和 `SYS_RESOURCE`），因此可以读取节点上任何进程的内存和任何文件。各项说明见[安装](install.md#permissions-and-resources)和[安全评审](security-review.md#2-privileges)。它只在 Linux 节点上运行，在 EKS Fargate、GKE Autopilot 等拒绝带有这些设置的 DaemonSet 的环境中无法运行。

## 没有 Kubernetes 能用吗？ { #does-it-work-without-kubernetes }

可以，以二进制文件形式直接在 Linux 主机上运行，构建时不启用 `k8s` 特性；此时指标不带命名空间、Pod 或工作负载标签。参见[不使用 Kubernetes 运行](run-binary.md)。

## 在哪里报告 bug 或申请支持某个服务商？ { #where-do-i-report-a-bug-or-ask-for-a-provider }

请在 [GitHub Issues](https://github.com/honeybee-studio/honeybeepf-llm/issues) 中提出。
