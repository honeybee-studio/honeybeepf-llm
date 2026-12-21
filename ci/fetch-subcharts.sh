#!/usr/bin/env bash
# Downloads every chart's subcharts the same way in CI and the release: add each repository named in Chart.yaml, then
# `helm dependency build`. Check the result with ci/check-subcharts.sh.
set -euo pipefail
shopt -s nullglob

root=${1:-.}

for chart in "$root"/charts/*/Chart.yaml; do
  grep -q '^dependencies:' "$chart" || continue
  dir=$(dirname "$chart")
  # Once a Chart.lock exists, helm dependency build refuses a repository URL that was not added with helm repo add.
  for url in $(sed -nE 's/^ *repository: *"?([^"[:space:]]+)"?.*/\1/p' "$chart" | tr -d '\r'); do
    name=$(printf '%s' "$url" | sed -E 's#^https?://##; s#[^A-Za-z0-9]+#-#g; s#-+$##')
    helm repo add --force-update "$name" "$url" >/dev/null
  done
  helm dependency build "$dir"
done
