#!/usr/bin/env bash
# The chart runs the release's image by digest when the release set one, and the tag a user sets otherwise.
set -euo pipefail
cd "$(dirname "$0")/.."
chart=charts/honeybeepf-llm
digest=sha256:$(printf '%064d' 7)
image() {
  helm template t "$chart" "$@" --show-only templates/daemonset.yaml | tr -d '\r' | sed -n 's/^ *image: "\(.*\)"$/\1/p'
}
version=$(sed -n 's/^appVersion: "\(.*\)"\r\{0,1\}$/\1/p' "$chart/Chart.yaml")
fail=0
check() {
  local want=$1; shift
  local got; got=$(image "$@")
  [ "$got" = "$want" ] || { echo "::error::helm template $*: image $got, want $want"; fail=1; }
}
check "ghcr.io/honeybee-studio/honeybeepf-llm:$version"
check "ghcr.io/honeybee-studio/honeybeepf-llm:$version@$digest" --set image.digest=$digest
check "ghcr.io/honeybee-studio/honeybeepf-llm:latest" --set image.digest=$digest --set image.tag=latest
# The release pins the digest with this sed (release.yml); it must still match the values file.
sed "s|^  digest: \"\"\r\$|  digest: \"$digest\"\r|" "$chart/values.yaml" | grep -q "^  digest: \"$digest\"" \
  || { echo "::error::release.yml's digest sed no longer matches $chart/values.yaml"; fail=1; }
[ "$fail" = 0 ] && echo "ok - the chart's image follows tag and digest"
exit "$fail"
