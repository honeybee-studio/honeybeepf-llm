#!/usr/bin/env bash
# The collector chart warns about settings left under `config`, which it ignores, and says nothing otherwise.
# Needs the subcharts (ci/fetch-subcharts.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
fail=0
notes() {
  helm install t charts/honeybeepf-llm-otel-collector --dry-run=client "$@" 2>&1 | sed -n '/^NOTES:/,$p'
}
warns() {
  local want=$1; shift
  local got=no; grep -q 'opentelemetry-collector.config is ignored' <<<"$(notes "$@")" && got=yes
  [ "$got" = "$want" ] || { echo "::error::helm install $*: warning $got, want $want"; fail=1; }
}
key=opentelemetry-collector
warns no
warns yes --set $key.config.exporters.prometheus.const_labels.cluster=prod-a
warns no --set $key.alternateConfig.exporters.prometheus.metric_expiration=10m
# An upgrade with --reuse-values from 0.7.0 brings no alternateConfig, so config is still what the collector reads.
warns no --set $key.config.exporters.prometheus.metric_expiration=10m --set $key.alternateConfig=null
[ "$fail" = 0 ] && echo "ok - the collector chart warns about ignored settings"
exit "$fail"
