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
# Every page that installs or upgrades a chart pins it too, and the dashboard link matches the release's metric names.
chart_ref='charts/honeybeepf-llm(-otel-collector|-prometheus)?'
for doc in README.md "$root"/docs/*/{install,alerts,guides/logs,grafana/README}.md; do
  doc=${doc#"$root/"}
  [[ -f $root/$doc ]] || continue
  if grep -q 'honeybeepf-llm/blob/main/docs/grafana' "$root/$doc"; then
    fail "$doc" "links the dashboard on main, not at the release tag v$crate"
  fi
  # A local chart path or a missing --version would slip past the pin check below.
  while IFS=: read -r line _; do
    fail "$doc" "line $line: helm command without an oci://ghcr.io/honeybee-studio chart and --version $crate"
  done < <(grep -nE "helm (install|upgrade|template) .*$chart_ref" "$root/$doc" |
    grep -vE "oci://ghcr\.io/honeybee-studio/$chart_ref --version [0-9]")
  pin="$chart_ref --version |clone --branch v|honeybeepf-llm/blob/v"
  # The install guides also name the release in a sentence, worded differently in each language.
  [[ $doc != */install.md ]] || pin+='| v'
  while read -r pinned; do
    [[ $pinned == "$crate" ]] || fail "$doc" "pins release $pinned, not the agent crate's $crate"
  done < <(grep -oE -- "($pin)[0-9][0-9A-Za-z.+-]*[0-9A-Za-z]" "$root/$doc" | sed -E 's/.*(--version | v|\/v)//')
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
