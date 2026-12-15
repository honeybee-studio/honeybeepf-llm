#!/usr/bin/env bash
# Price sync renders nothing by default; on, its Role reaches one ConfigMap, its images are pinned by digest
# and the agent is pointed at the synced file.
set -euo pipefail
cd "$(dirname "$0")/.."
chart=charts/honeybeepf-llm
name=t-honeybeepf-llm-prices-synced
fail=0
err() { echo "::error::$*"; fail=1; }

helm template t "$chart" | grep -q -e prices-synced -e LLM_PRICES_SYNCED_FILE \
  && err "price sync renders with priceSync.enabled off"

on=(--set builtinProbes.llm.priceSync.enabled=true)
sync=$(helm template t "$chart" "${on[@]}" --show-only templates/price-sync.yaml | tr -d '\r')
role=$(awk '/^kind: Role$/,/^---/' <<<"$sync")
[ "$(grep -c -- '- apiGroups' <<<"$role")" = 1 ] || err "the sync Role has more than one rule"
grep -q '^    resources: \["configmaps"\]$' <<<"$role" || err "the sync Role reaches more than configmaps"
grep -q "^    resourceNames: \[\"$name\"\]$" <<<"$role" || err "the sync Role is not limited to $name"
grep -q '^    verbs: \["get", "patch"\]$' <<<"$role" || err "the sync Role has verbs other than get and patch"
while read -r image; do
  [[ $image == *@sha256:* ]] || err "price sync image not pinned by digest: $image"
done < <(sed -n 's/^ *image: "\(.*\)"$/\1/p' <<<"$sync")
grep -q 'mountPath: /current' <<<"$sync" || err "the sync does not see the copy in use, so it cannot refuse an older table"

ds=$(helm template t "$chart" "${on[@]}" --show-only templates/daemonset.yaml | tr -d '\r')
grep -q 'value: /etc/honeybeepf-llm/prices-synced/prices.json' <<<"$ds" || err "the agent is not given the synced file"
grep -q 'mountPath: /etc/honeybeepf-llm/prices-synced' <<<"$ds" || err "the synced ConfigMap is not mounted"

[ "$fail" = 0 ] && echo "ok - price sync is off by default and scoped to one ConfigMap"
exit "$fail"
