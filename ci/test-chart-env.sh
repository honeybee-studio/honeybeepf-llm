#!/usr/bin/env bash
# Fails when a key the chart's ConfigMap can hold is not passed to the agent by name: the DaemonSet takes
# only listed keys (no envFrom), so a new key left out of its list would be silently ignored.
# Usage: ci/test-chart-env.sh   (needs helm)
set -euo pipefail

root=$(git rev-parse --show-toplevel)
cd "$root"
# The chart templates are CRLF.
render() { helm template env charts/honeybeepf-llm -f tests/chart/all-options.yaml --show-only "templates/$1" | tr -d "\r"; }

daemonset=$(render daemonset.yaml)
config=$(render configmap.yaml | awk '/^data:/ {d = 1; next} d && /^  [A-Z][A-Z0-9_]*:/ {sub(/:.*/, ""); print $1}' | sort -u)
# Keys the template can emit, read from its source: one emitted only behind an option counts too.
template=$(tr -d "\r" <charts/honeybeepf-llm/templates/configmap.yaml | grep -oE '^ +[A-Z][A-Z0-9_]*:' | tr -d ' :' | sort -u)
passed=$(awk '/configMapKeyRef:/ {r = 1; next} r && /key:/ {print $2; r = 0}' <<<"$daemonset" | sort -u)

if grep -q 'envFrom:' <<<"$daemonset"; then
  echo "::error::the DaemonSet takes envFrom again; list the ConfigMap keys it needs instead"
  exit 1
fi
unrendered=$(comm -23 <(echo "$template") <(echo "$config"))
if [ -n "$unrendered" ]; then
  echo "::error::ConfigMap keys tests/chart/all-options.yaml does not render; set the options that emit them: ${unrendered//$'\n'/ }"
  exit 1
fi
missing=$(comm -23 <(echo "$config") <(echo "$passed"))
if [ -n "$missing" ]; then
  echo "::error::ConfigMap keys not passed to the agent: ${missing//$'\n'/ }"
  exit 1
fi
# A collector CA only applies over TLS: with a plaintext endpoint the install must fail, not send in the clear.
if helm template env charts/honeybeepf-llm --set output.otlp.endpoint=c:4317 --set output.otlp.caSecret=ca >/dev/null 2>&1; then
  echo "::error::output.otlp.caSecret with a plaintext endpoint renders; it must fail"
  exit 1
fi
helm template env charts/honeybeepf-llm --set output.otlp.endpoint=https://c:4317 --set output.otlp.caSecret=ca >/dev/null
echo "ok - $(echo "$config" | wc -l) ConfigMap keys, all passed by name"
