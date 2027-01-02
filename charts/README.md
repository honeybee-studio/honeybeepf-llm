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

How to install them, in which order and with which values: [Install](https://honeybee-studio.github.io/honeybeepf-llm/install/). How to upgrade them: [Upgrade](https://honeybee-studio.github.io/honeybeepf-llm/install/#upgrade). Every agent value: [chart values](https://honeybee-studio.github.io/honeybeepf-llm/reference-values/). Running the agent without Kubernetes: [Run the binary](https://honeybee-studio.github.io/honeybeepf-llm/run-binary/).

## Changing the collector's configuration

Charts after 0.7.0 keep it under `opentelemetry-collector.alternateConfig`, for example `--set opentelemetry-collector.alternateConfig.exporters.prometheus.metric_expiration=10m`. If you set your own values on 0.7.0 or earlier, change them when you upgrade:

- Move values under `opentelemetry-collector.config` to the same keys under `alternateConfig`. Left there, they are ignored without an error; `helm` prints a warning only if exporters are among them. A `null` under `alternateConfig` does not remove a key this chart sets.
- Define every component your pipelines name, such as `batch`: the subchart's defaults are no longer merged in. Keep `health_check` in `service.extensions`, or the pod does not become Ready.
- `internalTelemetryViaOTLP` and `telemetry.resourceAttributes` are ignored too. Write those settings, and `metrics.readers` if you turn on the collector's own metrics, under `alternateConfig.service.telemetry`.

## Upgrading the collector chart from 0.6.0

Charts after 0.6.0 run Collector 0.167.0, whose `prometheus` exporter no longer accepts `resource_to_telemetry_conversion`. If your own values set `opentelemetry-collector.config.exporters.prometheus.resource_to_telemetry_conversion`, replace it with `resource_constant_labels: {included: ["*"]}` (after 0.7.0, under `alternateConfig` as above), or the collector does not start. The same applies if you pin `opentelemetry-collector.image.tag` to a release older than 0.160.0, which does not know `resource_constant_labels`: leave the tag unset or pick 0.160.0 or later.
