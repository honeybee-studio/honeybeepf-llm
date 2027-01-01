<!-- translated from docs/en/quickstart.md, git blob a0e565dee7f5 -->

# 快速开始 { #quickstart }

!!! note ""
    本页译自英文原文。如有出入，以[英文原文](https://honeybee-studio.github.io/honeybeepf-llm/quickstart/)为准。

几分钟内即可看到集群中每个 Pod 的 LLM 调用。本页只安装 agent，并从它的日志中读取调用；[安装](install.md)一页还会加上 Prometheus、OpenTelemetry Collector 和 Grafana 成本仪表板。

## 准备工作 { #before-you-start }

- 一个 Kubernetes 集群，节点运行 Linux 5.10 或更高版本，或 RHEL 8.10、9.6、9.7 内核。
- `kubectl` 和 Helm 3。
- 通过 HTTPS 调用 LLM 服务商的 Pod，调用方可以是 Python、Node.js、Go、curl 或任何使用 OpenSSL 的程序。还没有 LLM 流量？请改为运行[演示](demo.md)。
- 不支持 GKE Autopilot 和 EKS Fargate：Autopilot 会阻止 agent 所需的主机访问，Fargate 不运行 DaemonSet。
- 如果集群强制执行 Pod Security，agent 所在的命名空间需要 `privileged` 级别。创建命名空间后为它加上标签：`kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`。

## 1. 安装 agent { #1-install-the-agent }

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm -n honeybeepf
```

该 chart 以 DaemonSet 形式在每个节点上运行一个 agent Pod。你的应用及其 SDK 和 API 密钥保持不变。

## 2. 查看调用 { #2-watch-the-calls }

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

每次 LLM 调用占一行，包含模型、token 数、发起调用的 Pod 以及按标价计算的成本：

```
LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

`List cost` 是按服务商标价计算的估算值，如果设置了[自定义价格](guides/prices.md)则按该价格计算，[并不是账单上的金额](cost.md#comparing-with-your-bill)。`no price known` 表示 agent 没有该调用的价格，而不是说它免费。

该命令会跟踪每个节点上的 agent，最多 50 个节点。在更大的集群上，`kubectl` 会报错说明这一点并停止；请调大 `--max-log-requests`。

`LLM FAILED/ERROR` 表示没有返回 token 的调用，并附带其 HTTP 状态。`LLM UNPARSED` 表示 agent 看到但无法记录的调用，并附带[原因](troubleshooting.md#calls-are-seen-but-not-recorded)。`attach_failed` 指出 agent 无法挂载探针的库或程序。完全没有输出？参见[故障排查](troubleshooting.md)。

## 3. 下一步 { #3-next }

- [将指标发送到 Prometheus 并打开成本仪表板](install.md)。
- [查看哪些工作负载能被观测到](guides/coverage.md)。
- [了解调用如何计价](cost.md)，以及[添加自定义价格](guides/prices.md)。

卸载方法：

```bash
helm uninstall honeybeepf-llm -n honeybeepf
kubectl delete namespace honeybeepf
```
