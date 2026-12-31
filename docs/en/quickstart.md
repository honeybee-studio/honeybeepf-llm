# Quickstart

See the LLM calls of every pod on your cluster in a few minutes. This installs the agent only and reads the calls from its log; [Install](install.md) adds Prometheus, an OpenTelemetry Collector and the Grafana cost dashboard.

## Before you start

- A Kubernetes cluster whose nodes run Linux 5.10 or later, or a RHEL 8.10, 9.6 or 9.7 kernel.
- `kubectl` and Helm 3.
- Pods that call an LLM provider over HTTPS from Python, Node.js, Go, curl or anything else that uses OpenSSL. No LLM traffic yet? Run the [demo](demo.md) instead.
- GKE Autopilot and EKS Fargate are not supported: Autopilot blocks the host access the agent needs, and Fargate does not run DaemonSets.
- If your cluster enforces Pod Security, the agent's namespace needs the `privileged` level. Label it after creating it: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`.

## 1. Install the agent

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm -n honeybeepf
```

The chart runs one agent pod per node as a DaemonSet. Your apps, their SDKs and their API keys stay as they are.

## 2. Watch the calls

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

Each LLM call is one line, with the model, the token counts and the pod that made it:

```
LLM SUCCESS | PID: 1686847 | Model: claude-test | Transport: tls | Latency: 0.00s | Tokens: 140 (Prompt: 125, Compl: 15, Cache read: 100, Cache write: 0) | Pod: team-b/support-bot-589db898dd-rv9ts
```

The command follows the agent on every node, up to 50 nodes. On a larger cluster `kubectl` stops with an error that says so; raise `--max-log-requests`.

`LLM FAILED/ERROR` is a call that returned no tokens, with its HTTP status. `LLM UNPARSED` is a call the agent saw but could not record, with the [reason](troubleshooting.md#calls-are-seen-but-not-recorded). `attach_failed` names a library or program the agent could not probe. No lines at all? See [Troubleshooting](troubleshooting.md).

## 3. Next

- [Send the metrics to Prometheus and open the cost dashboard](install.md).
- [Check which of your workloads are seen](guides/coverage.md).
- [See how calls are priced](cost.md), and [add your own prices](guides/prices.md).

To remove it:

```bash
helm uninstall honeybeepf-llm -n honeybeepf
kubectl delete namespace honeybeepf
```
