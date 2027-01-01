#!/usr/bin/env bash
# The chart runs the release's image by digest when the release set one, and the tag a user sets otherwise.
# A digest left from another version of the chart stops the install or upgrade.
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
# The same chart as the release packages it.
released=$(mktemp -d)
trap 'rm -rf "$released"' EXIT
cp -r "$chart/." "$released"
bash ci/pin-image-digest.sh "$digest" "$released"
chart=$released
check "ghcr.io/honeybee-studio/honeybeepf-llm:$version@$digest"
# helm upgrade --reuse-values brings the digest of the chart installed before, or none from a clone of the repository.
old=sha256:$(printf '%064d' 8)
for reused in "$old" ""; do
  if out=$(helm template t "$chart" --set "image.digest=$reused" 2>&1); then
    echo "::error::image.digest='$reused' of another chart renders"; fail=1
  elif ! grep -q -- '--reset-then-reuse-values' <<<"$out"; then
    echo "::error::the message does not name the flag to use: $out"; fail=1
  fi
done
check "ghcr.io/honeybee-studio/honeybeepf-llm:latest" --set "image.digest=$old" --set image.tag=latest
[ "$fail" = 0 ] && echo "ok - the chart's image follows tag and digest"
exit "$fail"
