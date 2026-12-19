# Helm charts

| Chart | What it installs |
|---|---|
| [`honeybeepf-llm`](honeybeepf-llm/) | the agent, a DaemonSet on every node |
| [`honeybeepf-llm-otel-collector`](honeybeepf-llm-otel-collector/) | an OpenTelemetry Collector that turns the agent's OTLP metrics into Prometheus metrics |
| [`honeybeepf-llm-prometheus`](honeybeepf-llm-prometheus/) | a Prometheus that scrapes the collector and loads the agent chart's alert rules from the same namespace |

How to install them, in which order and with which values: [Install](https://honeybee-studio.github.io/honeybeepf-llm/install/). Every agent value: [chart values](https://honeybee-studio.github.io/honeybeepf-llm/reference-values/). Running the agent without Kubernetes: [Run the binary](https://honeybee-studio.github.io/honeybeepf-llm/run-binary/).
