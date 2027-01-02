<!-- translated from docs/en/install.md, git blob d5c2cdf15cce -->

# 安装 { #install }

!!! note ""
    本页译自英文原文。如有出入，以[英文原文](https://honeybee-studio.github.io/honeybeepf-llm/install/)为准。

[快速开始](quickstart.md)只单独安装 agent，并从它的日志中读取调用。本页会同时安装指标管道：agent 将 OpenTelemetry 指标发送到 Collector，Prometheus 抓取 Collector，[Grafana 仪表板](grafana/README.md)再从 Prometheus 读取数据。

## Agent、Collector 和 Prometheus { #agent-collector-and-prometheus }

需要一个节点运行 Linux 5.10+ 或 RHEL 8.10 / 9.6 / 9.7 内核的 Kubernetes 集群、`kubectl` 和 Helm 3。以下步骤安装最新版本 v0.7.0，并附带 Prometheus 和 OpenTelemetry Collector。每次发布都会把这三个 chart 以该发布的版本号发布到 `oci://ghcr.io/honeybee-studio/charts`，因此请为它们指定相同的 `--version`。

不支持 GKE Autopilot 和 EKS Fargate：Autopilot 会阻止 agent 所需的主机访问，Fargate 不运行 DaemonSet。如果集群强制执行 Pod Security，agent 所在的命名空间需要 `privileged` 级别。创建命名空间后为它加上标签：`kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`。

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317
```

实时查看 LLM 调用：

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

该命令会跟踪每个节点上的 agent，最多 50 个节点（节点更多时请调大 `--max-log-requests`）。各类日志行的含义见[快速开始](quickstart.md#2-watch-the-calls)。

```
[pod/honeybeepf-llm-9xpjt/honeybeepf-llm] 2026-12-31T09:09:35.286973Z  INFO honeybeepf_llm::probes::builtin::llm::processor::background: LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

随附的 Prometheus 是 `honeybeepf` 命名空间中的 `honeybeepf-llm-prometheus-server` Service（端口 80）；[指标参考](metrics.md)中有示例查询，[Grafana 仪表板](grafana/README.md)介绍了如何加载成本仪表板。

它从 agent chart 的 ConfigMap `honeybeepf-llm-alert-rules` 加载[告警规则](alerts.md)，因此在 agent chart 上设置的预算和其他 `alerts.*` 值会在这里生效，但仅限两个 chart 位于同一命名空间时（0.6.0 之后的 chart）。

### 查看每个命名空间的成本 { #see-the-cost-per-namespace }

首次调用约 3 分钟后（每个新序列在前 90 秒内[从 0 开始](metrics.md#a-new-series-starts-at-0)，agent 每 30 秒导出一次，Prometheus 每分钟抓取一次），向随附的 Prometheus 查询每个调用方命名空间最近一小时的估算 USD 成本。先转发它的端口，并让该命令保持运行：

```bash
kubectl -n honeybeepf port-forward svc/honeybeepf-llm-prometheus-server 9090:80
```

看到 `Forwarding from` 后，在第二个终端中运行查询（需要 `jq`）：

```bash
curl -sS localhost:9090/api/v1/query --data-urlencode \
  'query=sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[1h]))' \
  | jq -r '.data.result[] | "\(.metric.target_namespace)\t$\(.value[1])"'
```

每行是一个命名空间及其按[价格表](cost.md)标价计算的 USD 支出，例如：

```
team-b  $0.7763023104070405
team-a  $0.3274003639177544
team-c  $0.06609820396581687
```

没有输出表示还没有带价格的调用到达 Prometheus，请一分钟后再试。调用无价格模型的 token 改为计入 `honeybeepf_llm_unpriced_tokens_total`。

### 随附的 Prometheus 保留数据的时间 { #how-long-the-bundled-prometheus-keeps-data }

随附的 Prometheus 将指标保留 35 天，最多 7 GB，存放在集群默认 StorageClass 提供的 8Gi 卷上，因此一个自然月的支出在 Prometheus 重启后仍然保留。按每分钟一次的抓取，一个序列 35 天约占 100 KB，因此 10,000 个序列约需 1 GB；`target_pod_name` 会让序列数随 Pod 的创建和删除而增长。

在没有默认 StorageClass 的集群中，卷会停留在 `Pending`，Prometheus 不会启动。请指定一个存储类；在测试集群中，也可以只把数据保留到 Pod 重启为止。无论是首次安装，还是已安装但卷处于 `Pending`，都可以使用这条命令：

```bash
helm upgrade --install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf \
  --set prometheus.server.persistentVolume.storageClass=<class>
# 或者，Pod 重启时数据会丢失：
#   --set prometheus.server.persistentVolume.enabled=false
```

如果命令因 `spec is immutable` 失败，说明该卷是用另一个存储类创建的。请运行 `helm uninstall honeybeepf-llm-prometheus -n honeybeepf`（会删除该卷及其中的所有数据），然后重新运行上面的命令。

要保留超过一个月，请同时调大 `prometheus.server.retention`、`prometheus.server.retentionSize` 和 `prometheus.server.persistentVolume.size`，或者用 Prometheus 的 `remote_write` 把指标发送到长期存储（Thanos、Mimir、VictoriaMetrics）。

### 将随附的 Prometheus 升级到 Prometheus 3 { #upgrading-the-bundled-prometheus-to-prometheus-3 }

0.6.0 之后的 chart 随附 Prometheus 3，而不是 Prometheus 2.48。`helm upgrade` 会保留卷及其中的数据，告警规则和仪表板也照常工作。请先检查以下几点：

- 回退到 0.6.0 chart 可能会丢失数据：Prometheus 3 写入的数据块只有 Prometheus 2.55 或更高版本才能读取，而 0.6.0 chart 运行的是 2.48。如果你可能回滚，请在升级前为卷创建快照。
- 跨越升级时刻的时间窗口内的延迟百分位数可能有误，因为 Prometheus 3 将直方图桶标签 `le="1"` 存储为 `le="1.0"`；一旦窗口不再覆盖升级时刻，结果就会恢复正确。
- 你自己的查询和规则：在 Prometheus 3 中，正则表达式里的 `.` 也会匹配换行符，`[5m]` 这样的范围不再包含恰好位于其起点的样本，而 `holt_winters` 现在是 `double_exponential_smoothing`，且只有启用 `--enable-feature=promql-experimental-functions` 才可用。参见 [Prometheus 3 迁移指南](https://prometheus.io/docs/prometheus/latest/migration/)。
- 你自己的抓取任务：`prometheus.serverFiles."prometheus.yml".scrape_configs` 下的列表现在会追加在 chart 的默认任务之后，而不是替换它们。请将你的任务移到 `prometheus.scrapeConfigs` 映射中，或设置 `prometheus.scrapeConfigs: null` 以只保留你的列表。
- 你自己的 relabel 规则：用于带注解 Service 的任务和用于 API 服务器的任务现在通过 EndpointSlice 发现目标，因此读取 `__meta_kubernetes_endpoint_*` 或 `__meta_kubernetes_endpoints_*` 标签的 relabel 规则必须改为读取 `__meta_kubernetes_endpointslice_*` 标签（例如 `__meta_kubernetes_endpointslice_port_name`）。响应时不带有效 `Content-Type` 头的目标现在会抓取失败。

## 集群外部的收集器 { #a-collector-outside-the-cluster }

要将指标发送到集群外部的收集器，请使用 TLS；如果收集器要求认证，还需加上认证头：

```bash
kubectl -n honeybeepf create secret generic otel-ca --from-file=ca.crt=./collector-ca.crt   # only for a private CA
kubectl -n honeybeepf create secret generic otel-auth --from-literal=headers='authorization=Bearer <token>'
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set output.otlp.endpoint=https://otel.example.com:4317 \
  --set output.otlp.caSecret=otel-ca \
  --set output.otlp.headersSecret.name=otel-auth --set output.otlp.headersSecret.key=headers
```

`--reset-then-reuse-values`（Helm 3.14 或更高版本）保留你之前设置的值，其余取自这次安装的 chart，因此新 chart 运行它自己的镜像；`--reuse-values` 会保留上一个 chart 的镜像摘要。

设置了 `caSecret` 时，`https://` 端点用其中的 CA 校验，否则用系统根证书；`host:port` 和 `http://` 形式则保持明文。

## kube-prometheus-stack { #kube-prometheus-stack }

Prometheus Operator 抓取 ServiceMonitor 指定的目标，并从 PrometheusRule 加载规则，二者都按你的 kube-prometheus-stack 发布的 `release` 标签选取。不要安装随附的 Prometheus，并开启这两项（0.6.0 之后的 chart）：

```bash
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf \
  --set opentelemetry-collector.serviceMonitor.enabled=true \
  --set opentelemetry-collector.serviceMonitor.extraLabels.release=kube-prometheus-stack
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317 \
  --set alerts.prometheusRule.enabled=true \
  --set alerts.prometheusRule.labels.release=kube-prometheus-stack
```

ServiceMonitor 抓取 Collector 的 `prometheus` 端口，即 8889。若要改用你已在运行的 Collector，请将 `output.otlp.endpoint` 指向它：只要不设置该 exporter 的 `namespace`，它的 `prometheus` exporter 就会原样存储 agent 的指标名称。

## 权限与资源 { #permissions-and-resources }

agent 需要 `hostPID` 以及 `BPF`、`PERFMON`、`SYS_ADMIN`、`SYS_PTRACE`、`DAC_READ_SEARCH`、`NET_ADMIN` 和 `SYS_RESOURCE` 权能，每个节点请求 50m CPU / 128Mi（限制为 1 CPU / 1Gi）；参见 [`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml)。

其中两项权能只在较旧的内核上需要。chart 默认授予这两项，这样一次安装就能适用于所有节点；如果所有节点都运行较新的内核，可以移除它们：

| 权能 | 节点运行以下内核时需要 | 原因 | 所有节点都运行以下内核时可移除 |
|---|---|---|---|
| `NET_ADMIN` | 6.9 之前的内核 | agent 在启动时会创建一个 socket map（即使关闭了明文捕获也是如此），而在这些内核上创建它需要 `NET_ADMIN` | 6.9 或更高版本 |
| `SYS_RESOURCE` | 5.11 之前的内核 | 这些内核将 BPF map 内存计入 memlock 限制，agent 会在启动时提高该限制 | 5.11 或更高版本 |

设置该列表会整体替换默认值，因此要保留另外五项。例如，所有节点都运行 6.9 或更高版本时：

```yaml
securityContext:
  capabilities:
    add: [BPF, PERFMON, SYS_ADMIN, SYS_PTRACE, DAC_READ_SEARCH]
```

如果缺少节点内核所需的某项权能，agent 会在启动、创建 map 时报 `Operation not permitted` 并退出。缺少 `DAC_READ_SEARCH` 时 agent 可以启动，但不会记录以非 root 用户运行且 TLS 库文件已被删除的程序：例如使用 netty-tcnative 的 Java（加载后即删除该库），或软件包升级替换了库文件后仍在运行的程序。

## 升级 { #upgrade }

以下步骤升级上文安装的三个 chart。这些步骤已在从 0.7.0 升级时测试过；如果从 0.6.0 或更早版本升级，还请阅读[将随附的 Prometheus 升级到 Prometheus 3](#upgrading-the-bundled-prometheus-to-prometheus-3)。

从 0.7.0 升级之前，请检查以下几点：

- 你在 `opentelemetry-collector.config` 下自行设置的值必须移到 `opentelemetry-collector.alternateConfig`，否则会被忽略且不报错。参见[更改收集器的配置（英文）](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/README.md#changing-the-collectors-configuration)。
- agent 需要一项新权能 `DAC_READ_SEARCH`（[用途](#permissions-and-resources)）。如果有策略以允许列表限制权能，请将它加入该策略；如果你自行设置了 `securityContext.capabilities.add`，也请加入该列表。
- 强制执行 Pod Security 级别 `baseline` 或 `restricted` 的命名空间必须先改为 `privileged`，否则旧 agent 会被移除，而新 agent 无法启动。请运行[上文](#agent-collector-and-prometheus)的标签命令，并加上 `--overwrite`。

然后使用 Helm 3.14 或更高版本升级这些 chart。没有安装的 chart 请略过：

```bash
helm upgrade honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values
```

`--reset-then-reuse-values` 保留你设置的值，其余取自新 chart。不要使用 `--reuse-values`：它会保留旧 chart 的镜像摘要，这会让旧 agent 继续运行。0.7.0 之后的 agent chart 会中止这样的升级，并在错误信息中指出正确的参数。

检查正在运行的版本：

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix --tail=-1 | grep 'honeybeepf-llm starting'
```

每个 agent 的第一行日志都有 `version=`，它必须是你安装的版本。`helm list` 无法说明这一点：它显示的是 chart 的版本，而不是正在运行的 agent 的版本。

升级会漏掉一些调用。以下是在一个 k3s 节点上测得的结果：

- 替换节点上的 agent 大约需要 10 秒，期间发出的 LLM 调用不会被记录。如果拉取镜像较慢，这段时间会更长。
- 替换收集器 Pod 时，仪表板会缺少大约一分钟的调用和成本：计数器仍在继续增长，但 `increase()` 看不到这一段增量。

要回退，请运行 `helm rollback honeybeepf-llm -n honeybeepf`；如果还要将其他 chart 恢复到之前的版本，请用各自的名称运行同样的命令。

## 卸载 { #uninstall }

```bash
helm uninstall honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus -n honeybeepf
kubectl delete namespace honeybeepf
```

安装某个版本之前，你可以[验证其签名](verify.md)；要运行基于本地检出代码构建的镜像，参见[从源码构建](build.md)。
