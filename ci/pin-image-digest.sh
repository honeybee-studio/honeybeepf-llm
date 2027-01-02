#!/usr/bin/env bash
# Writes the image the release built into the agent chart: in values.yaml for the DaemonSet, and in Chart.yaml so that
# the chart can tell its own digest from one an upgrade with --reuse-values brought along.
# Usage: ci/pin-image-digest.sh <digest> [chart-dir]
set -euo pipefail

digest=$1
chart=${2:-charts/honeybeepf-llm}
[[ $digest =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "::error::'$digest' is not a sha256 digest"; exit 1; }

pin() {  # <file> <line up to the empty value>
  sed -i "s|^  $2: \"\"\(\r\{0,1\}\)\$|  $2: \"$digest\"\1|" "$1"
  grep -q "^  $2: \"$digest\"" "$1" || { echo "::error file=$1::no empty '$2' to fill"; exit 1; }
}
pin "$chart/values.yaml" digest
pin "$chart/Chart.yaml" honeybeepf/image-digest
