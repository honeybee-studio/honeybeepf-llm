# Helm charts

| Chart | What it installs |
|---|---|
| [`honeybeepf-llm`](honeybeepf-llm/) | the agent, a DaemonSet on every node |
| [`honeybeepf-llm-otel-collector`](honeybeepf-llm-otel-collector/) | an OpenTelemetry Collector that turns the agent's OTLP metrics into Prometheus metrics |
| [`honeybeepf-llm-prometheus`](honeybeepf-llm-prometheus/) | a Prometheus 3 that scrapes the collector and loads the agent chart's alert rules from the same namespace |

From 0.7.0 each release publishes all three to `oci://ghcr.io/honeybee-studio/charts` at the release's version, signed with keyless cosign by the release workflow; before 0.7.0 only `honeybeepf-llm` is published there. To check one, set `V` to the release and `CHART` to its name:

```bash
cosign verify ghcr.io/honeybee-studio/charts/$CHART:$V \
  --certificate-identity "https://github.com/honeybee-studio/honeybeepf-llm/.github/workflows/release.yml@refs/tags/v$V" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

[Verify](https://honeybee-studio.github.io/honeybeepf-llm/verify/) covers the image and binaries too.

How to install them, in which order and with which values: [Install](https://honeybee-studio.github.io/honeybeepf-llm/install/). Every agent value: [chart values](https://honeybee-studio.github.io/honeybeepf-llm/reference-values/). Running the agent without Kubernetes: [Run the binary](https://honeybee-studio.github.io/honeybeepf-llm/run-binary/).

## Upgrading the collector chart from 0.6.0

Charts after 0.6.0 run Collector 0.167.0, whose `prometheus` exporter no longer accepts `resource_to_telemetry_conversion`. If your own values set `opentelemetry-collector.config.exporters.prometheus.resource_to_telemetry_conversion`, replace it with `resource_constant_labels: {included: ["*"]}`, or the collector does not start. The same applies if you pin `opentelemetry-collector.image.tag` to a release older than 0.160.0, which does not know `resource_constant_labels`: leave the tag unset or pick 0.160.0 or later.
