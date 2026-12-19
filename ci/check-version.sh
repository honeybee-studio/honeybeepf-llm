#!/usr/bin/env bash
# The agent crate, the charts and the release tag name one version, so a chart release runs the image built with it.
# Usage: ci/check-version.sh [repo-dir [tag]]   prints the version when they agree
set -euo pipefail

root=${1:-.}
has_tag=$(($# >= 2))
tag=${2:-}
cargo_toml=honeybeepf-llm/honeybeepf-llm/Cargo.toml

# Only the [package] table: dependency tables carry version keys too.
crate=$(awk '/^\[/ { pkg = ($0 == "[package]") }
  pkg && /^version[[:space:]]*=/ { if (match($0, /=[[:space:]]*"[^"]*"/)) { v = substr($0, RSTART, RLENGTH); sub(/^=[[:space:]]*"/, "", v); sub(/"$/, "", v); print v }; exit }' \
  "$root/$cargo_toml")

failed=0
fail() {
  echo "::error file=$1::$2" >&2
  failed=1
}

[[ $crate =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
  fail "$cargo_toml" "[package] version '$crate' is not X.Y.Z"
# The collector and Prometheus charts are released with the agent's version, so one release pins all three.
for name in honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus; do
  chart_yaml=charts/$name/Chart.yaml
  chart=$(sed -nE 's/^version:[[:space:]]*"?([^"[:space:]]*)"?[[:space:]]*$/\1/p' "$root/$chart_yaml")
  app=$(sed -nE 's/^appVersion:[[:space:]]*"?([^"[:space:]]*)"?[[:space:]]*$/\1/p' "$root/$chart_yaml")
  [[ $chart == "$crate" ]] || fail "$chart_yaml" "version '$chart' differs from the agent crate's $crate"
  [[ $app == "$crate" ]] || fail "$chart_yaml" "appVersion '$app' differs from the agent crate's $crate"
done
# The install docs pin the release chart and tag, so a version bump must move them too.
readme_pin="oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version $crate"
grep -qF -- "$readme_pin" "$root/README.md" || fail README.md "Quickstart does not install '$readme_pin'"
# Every translation of the install guide pins it too, and the dashboard link matches the release's metric names.
for doc in README.md "$root"/docs/*/install.md "$root"/docs/*/grafana/README.md; do
  doc=${doc#"$root/"}
  [[ -f $root/$doc ]] || continue
  if grep -q 'honeybeepf-llm/blob/main/docs/grafana' "$root/$doc"; then
    fail "$doc" "links the dashboard on main, not at the release tag v$crate"
  fi
  while read -r pinned; do
    [[ $pinned == "$crate" ]] || fail "$doc" "pins release $pinned, not the agent crate's $crate"
  done < <(grep -oE -- '(charts/honeybeepf-llm --version |clone --branch v|latest release, v|honeybeepf-llm/blob/v)[0-9][^ ,/]*' "$root/$doc" |
    sed -E 's/.*(--version |--branch v|release, v|blob\/v)//')
done
# A given but empty tag is a caller bug, not "no tag".
if ((has_tag)) && [[ $tag != "v$crate" ]]; then
  echo "::error::tag $tag is not v$crate (the version in $cargo_toml)" >&2
  failed=1
fi

if ((failed)); then
  exit 1
fi
echo "$crate"
