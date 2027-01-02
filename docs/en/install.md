# Install

The [Quickstart](quickstart.md) installs the agent alone and reads calls from its log. This page installs it with the metrics pipeline: the agent sends OpenTelemetry metrics to a Collector, which Prometheus scrapes, and the [Grafana dashboards](grafana/README.md) read from Prometheus.

## Agent, Collector and Prometheus

Requires a Kubernetes cluster whose nodes run a Linux 5.10+ or RHEL 8.10 / 9.6 / 9.7 kernel, `kubectl` and Helm 3. These steps install the latest release, v0.7.0, with a bundled Prometheus and OpenTelemetry Collector. Each release publishes the three charts to `oci://ghcr.io/honeybee-studio/charts` at its own version, so give all of them the same `--version`.

GKE Autopilot and EKS Fargate are not supported: Autopilot blocks the host access the agent needs, and Fargate does not run DaemonSets. If your cluster enforces Pod Security, the agent's namespace needs the `privileged` level. Label it after creating it: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`.

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317
```

Watch LLM calls as they happen:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

The command follows the agent on every node, up to 50 nodes (raise `--max-log-requests` for more). The [Quickstart](quickstart.md#2-watch-the-calls) says what each kind of line means.

```
[pod/honeybeepf-llm-9xpjt/honeybeepf-llm] 2026-12-31T09:09:35.286973Z  INFO honeybeepf_llm::probes::builtin::llm::processor::background: LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

The bundled Prometheus is the `honeybeepf-llm-prometheus-server` service (port 80) in the `honeybeepf` namespace; the [metrics reference](metrics.md) has example queries, and [Grafana dashboards](grafana/README.md) shows how to load the cost dashboard.

It loads the [alert rules](alerts.md) from the agent chart's ConfigMap `honeybeepf-llm-alert-rules`, so budgets and other `alerts.*` values set on the agent chart reach it, but only while both charts are in the same namespace (charts after 0.6.0).

### See the cost per namespace

About 3 minutes after the first calls (each new series [starts at 0](metrics.md#a-new-series-starts-at-0) for 90 seconds, the agent exports every 30 seconds and Prometheus scrapes every minute), ask the bundled Prometheus for the estimated USD per calling namespace over the last hour. Forward its port and leave this running:

```bash
kubectl -n honeybeepf port-forward svc/honeybeepf-llm-prometheus-server 9090:80
```

When it prints `Forwarding from`, run the query in a second terminal (it uses `jq`):

```bash
curl -sS localhost:9090/api/v1/query --data-urlencode \
  'query=sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[1h]))' \
  | jq -r '.data.result[] | "\(.metric.target_namespace)\t$\(.value[1])"'
```

Each line is a namespace and its spend in USD at the list prices of the [price table](cost.md), for example:

```
team-b  $0.7763023104070405
team-a  $0.3274003639177544
team-c  $0.06609820396581687
```

No output means no priced call has reached Prometheus yet; try again in a minute. Calls to models with no price are counted in `honeybeepf_llm_unpriced_tokens_total` instead.

### How long the bundled Prometheus keeps data

The bundled Prometheus keeps 35 days of metrics, at most 7 GB, on an 8Gi volume from the cluster's default StorageClass, so a calendar month of spend survives a Prometheus restart. At its 1-minute scrape a series takes about 100 KB over 35 days, so 10,000 series need about 1 GB; `target_pod_name` makes the count grow as pods come and go.

On a cluster with no default StorageClass the volume stays `Pending` and Prometheus does not start. Name a class, or, on a test cluster, keep the data only until the pod restarts. The command works for a first install and for one whose volume is already `Pending`:

```bash
helm upgrade --install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf \
  --set prometheus.server.persistentVolume.storageClass=<class>
# or, data lost when the pod restarts:
#   --set prometheus.server.persistentVolume.enabled=false
```

If it fails with `spec is immutable`, the volume was created with another class. Run `helm uninstall honeybeepf-llm-prometheus -n honeybeepf`, which deletes that volume and any data on it, then run the command again.

To keep more than a month, raise `prometheus.server.retention`, `prometheus.server.retentionSize` and `prometheus.server.persistentVolume.size` together, or send the metrics to a long-term store (Thanos, Mimir, VictoriaMetrics) with Prometheus `remote_write`.

### Upgrading the bundled Prometheus to Prometheus 3

Charts after 0.6.0 bundle Prometheus 3 instead of Prometheus 2.48. `helm upgrade` keeps the volume and the data on it, and the alert rules and dashboards work as before. Check these first:

- Going back to the 0.6.0 chart can lose data: Prometheus 3 writes data blocks that only Prometheus 2.55 or later can read, and the 0.6.0 chart runs 2.48. Snapshot the volume before upgrading if you might roll back.
- Latency percentiles over a window that spans the upgrade can be wrong, because Prometheus 3 stores the histogram bucket label `le="1"` as `le="1.0"`; they are right again once the window no longer covers the upgrade.
- Your own queries and rules: in Prometheus 3, `.` in a regex also matches a newline, a range such as `[5m]` no longer includes a sample exactly at its start, and `holt_winters` is now `double_exponential_smoothing`, available only with `--enable-feature=promql-experimental-functions`. See the [Prometheus 3 migration guide](https://prometheus.io/docs/prometheus/latest/migration/).
- Your own scrape jobs: a list under `prometheus.serverFiles."prometheus.yml".scrape_configs` is now added after the chart's default jobs instead of replacing them. Move your jobs into the `prometheus.scrapeConfigs` map, or set `prometheus.scrapeConfigs: null` to keep only your list.
- Your own relabelings: the jobs for annotated services and for the API server now discover targets through EndpointSlices, so a relabeling that reads `__meta_kubernetes_endpoint_*` or `__meta_kubernetes_endpoints_*` labels has to read the `__meta_kubernetes_endpointslice_*` ones instead (for example `__meta_kubernetes_endpointslice_port_name`). A target that answers without a valid `Content-Type` header now fails to scrape.

## A collector outside the cluster

To send metrics to a collector outside the cluster, use TLS and, if the collector requires it, an auth header:

```bash
kubectl -n honeybeepf create secret generic otel-ca --from-file=ca.crt=./collector-ca.crt   # only for a private CA
kubectl -n honeybeepf create secret generic otel-auth --from-literal=headers='authorization=Bearer <token>'
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set output.otlp.endpoint=https://otel.example.com:4317 \
  --set output.otlp.caSecret=otel-ca \
  --set output.otlp.headersSecret.name=otel-auth --set output.otlp.headersSecret.key=headers
```

`--reset-then-reuse-values` (Helm 3.14 or later) keeps the values you set before and takes everything else from the chart you install now, so a newer chart runs its own image; `--reuse-values` would keep the previous chart's image digest.

An `https://` endpoint is verified against the CA in `caSecret` if set, else the system roots; `host:port` and `http://` stay plaintext.

## kube-prometheus-stack

The Prometheus Operator scrapes what a ServiceMonitor names and loads rules from a PrometheusRule, each selected by the `release` label of your kube-prometheus-stack release. Leave out the bundled Prometheus and turn both on (charts after 0.6.0):

```bash
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf \
  --set opentelemetry-collector.serviceMonitor.enabled=true \
  --set opentelemetry-collector.serviceMonitor.extraLabels.release=kube-prometheus-stack
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317 \
  --set alerts.prometheusRule.enabled=true \
  --set alerts.prometheusRule.labels.release=kube-prometheus-stack
```

The ServiceMonitor scrapes the Collector's `prometheus` port, 8889. To use a Collector you already run instead, point `output.otlp.endpoint` at it: its `prometheus` exporter stores the agent's metric names as they are, as long as the exporter's `namespace` is left unset.

## Permissions and resources

The agent needs `hostPID` and the `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE`, `DAC_READ_SEARCH`, `NET_ADMIN` and `SYS_RESOURCE` capabilities, and requests 50m CPU / 128Mi per node (limits 1 CPU / 1Gi); see [`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml).

Two of those capabilities are only needed on older kernels. The chart grants them so one install works on every node; if all your nodes run a newer kernel, you can remove them:

| Capability | Needed when a node runs | Why | Can be removed when every node runs |
|---|---|---|---|
| `NET_ADMIN` | a kernel before 6.9 | the agent creates a socket map at startup, even with plaintext capture off, and those kernels require `NET_ADMIN` for it | 6.9 or later |
| `SYS_RESOURCE` | a kernel before 5.11 | those kernels count BPF map memory against the memlock limit, which the agent raises at startup | 5.11 or later |

Setting the list replaces it, so keep the other five, for example on nodes that all run 6.9 or later:

```yaml
securityContext:
  capabilities:
    add: [BPF, PERFMON, SYS_ADMIN, SYS_PTRACE, DAC_READ_SEARCH]
```

If a capability the node's kernel needs is missing, the agent exits at startup with `Operation not permitted` while creating a map. Without `DAC_READ_SEARCH` it starts, but does not record a program that runs as a non-root user and whose TLS library file was deleted: Java with netty-tcnative, which deletes the library once it is loaded, or a program still running after a package upgrade replaced its library.

## Upgrade

These steps upgrade the three charts installed above. They were tested from 0.7.0; from 0.6.0 or earlier, also read [Upgrading the bundled Prometheus to Prometheus 3](#upgrading-the-bundled-prometheus-to-prometheus-3).

Before upgrading from 0.7.0, check these:

- Your own values under `opentelemetry-collector.config` have to move to `opentelemetry-collector.alternateConfig`, otherwise they are ignored without an error. See [Changing the collector's configuration](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/README.md#changing-the-collectors-configuration).
- The agent needs a new capability, `DAC_READ_SEARCH` ([what it is for](#permissions-and-resources)). Add it to a policy that allow-lists capabilities, and to your own `securityContext.capabilities.add` if you set that list.
- A namespace that enforces the Pod Security level `baseline` or `restricted` needs `privileged` first, or the old agent is removed and the new one cannot start. Run the label command [above](#agent-collector-and-prometheus) with `--overwrite`.

Then upgrade the charts with Helm 3.14 or later. Leave out a chart you did not install:

```bash
helm upgrade honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values
```

`--reset-then-reuse-values` keeps the values you set and takes the rest from the new chart. Do not use `--reuse-values`: it keeps the old chart's image digest, which would leave the old agent running. Agent charts after 0.7.0 stop such an upgrade with an error that names the right flag.

Check which version runs:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix --tail=-1 | grep 'honeybeepf-llm starting'
```

The first log line of each agent has `version=`, which must be the version you installed. `helm list` does not tell: it shows the version of the chart, not of the agent that runs.

An upgrade misses some calls. Measured on one k3s node:

- LLM calls made while a node's agent is replaced, about 10 seconds, are not recorded. A slow image pull makes this longer.
- When the collector pod is replaced, about a minute of calls and cost is missing from the dashboards: the counters go on, but `increase()` does not see that step.

To go back, run `helm rollback honeybeepf-llm -n honeybeepf`, and the same with the name of each other chart you want to return to its previous version.

## Uninstall

```bash
helm uninstall honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus -n honeybeepf
kubectl delete namespace honeybeepf
```

Before installing a release you can [verify its signatures](verify.md); to run an image built from your own checkout, see [Build from source](build.md).
