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
config=$(render configmap.yaml | awk '/^data:/ {d = 1; next} d && /^  [A-Z_]+:/ {sub(/:.*/, ""); print $1}' | sort -u)
passed=$(awk '/configMapKeyRef:/ {r = 1; next} r && /key:/ {print $2; r = 0}' <<<"$daemonset" | sort -u)

if grep -q 'envFrom:' <<<"$daemonset"; then
  echo "::error::the DaemonSet takes envFrom again; list the ConfigMap keys it needs instead"
  exit 1
fi
missing=$(comm -23 <(echo "$config") <(echo "$passed"))
if [ -n "$missing" ]; then
  echo "::error::ConfigMap keys not passed to the agent: $(echo $missing)"
  exit 1
fi
echo "ok - $(echo "$config" | wc -l) ConfigMap keys, all passed by name"
