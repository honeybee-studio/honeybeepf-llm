# Try the demo

The demo runs honeybeepf-llm against a mock LLM provider inside your cluster, so you can see tokens and dollars per team in Grafana without an API key or a single real LLM call.

## What it installs

| Namespace | What |
|---|---|
| `llm-demo` | a mock provider that answers OpenAI, Anthropic and Gemini calls over TLS with fixed usage, and Grafana with the LLM Cost Observability dashboard |
| `honeybeepf` | the agent, a Prometheus without a volume (its data is lost when the pod restarts) and an OpenTelemetry Collector |
| `team-a`, `team-b`, `team-c` | LLM clients that use only the standard library: Python calling the OpenAI and Anthropic APIs (cache hits and a server-side fallback included) and the official Node.js image calling Gemini |

The clients resolve `api.openai.com`, `api.anthropic.com` and `generativelanguage.googleapis.com` to the mock and trust a CA the script creates for the demo, so TLS is verified and nothing leaves the cluster. The model names are real and priced; the token counts are fixed demo values.

## Run it

Requires a Kubernetes cluster (kind, k3d, minikube, k3s or a cloud cluster), `kubectl`, Helm 3 and `openssl`.

The cluster must not already have the namespaces above, or a Helm release named `honeybeepf-llm`, `honeybeepf-llm-otel-collector`, `honeybeepf-llm-prometheus` or `grafana` in any namespace, such as from the [Quickstart](quickstart.md). If it has one that is not marked as the demo's, `up` names it and stops without changing anything; use another cluster, such as a local kind or k3d one.

```bash
git clone https://github.com/honeybee-studio/honeybeepf-llm.git
cd honeybeepf-llm
examples/demo/demo.sh up
```

Watch the calls in the agent log:

```bash
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

Open the dashboard:

```bash
kubectl -n llm-demo port-forward svc/grafana 3000:80
```

Then open <http://localhost:3000> and the **LLM Cost Observability** dashboard. Calls show in the agent log within seconds, and in Grafana after the first scrape, about a minute.

![Agent log on k3s: LLM calls from pods in team-a (OpenAI), team-b (Anthropic) and team-c (Gemini), each line showing the model, the token counts the agent recorded and the call's list cost, then the USD spent per team from Prometheus](../images/demo.svg)

On the `$0.0225` lines, [`List cost` also covers](guides/logs.md#what-info-logs) a Claude Opus attempt that was declined first, while `Tokens` counts the served answer only.

`team-c` uses the official Node.js image, whose `node` binary has OpenSSL built in, so the agent hooks the executable rather than a shared `libssl`.

## Remove it

```bash
examples/demo/demo.sh down
```

`up` puts the label `honeybeepf-llm-demo` on each namespace it creates. `down` deletes only the namespaces with that label, with everything in them, and names the ones it leaves alone.

A demo started by the script of v0.7.0 or earlier has no label, so `down` leaves it alone. If all five namespaces are from that demo, label them and run `down` again:

```bash
kubectl label namespace llm-demo honeybeepf team-a team-b team-c honeybeepf-llm-demo=true
```

Up to v0.6.0 the demo also installed Grafana in the `monitoring` namespace. `down` does not touch it, and `up` stops while it is there; if it is the demo's, remove it with `helm uninstall grafana -n monitoring`.

`HB_DEMO_CHART=local examples/demo/demo.sh up` installs the chart from your checkout with the image built from `main` instead of the release chart.
