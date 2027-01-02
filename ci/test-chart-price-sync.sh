#!/usr/bin/env bash
# Price sync renders nothing by default; on, its Role reaches one ConfigMap, its images are pinned by digest
# and the agent is pointed at the synced file. Its pods are placed like the agent's, and a long release name renders
# a valid CronJob name.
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
for tool in verify write; do
  step=$(awk -v tool="$tool" '/^ *- name: (pull|verify|write)$/ {on = $3 == tool} /^ *volumes:$/ {on = 0} on' <<<"$sync")
  grep -A1 -- '- name: HOME$' <<<"$step" | grep -q 'value: /home/sync$' || err "the HOME of '$tool' holds the files pulled"
  grep -A1 'mountPath: /work$' <<<"$step" | grep -q 'readOnly: true$' || err "'$tool' can change the files pulled"
done
grep -q 'mountPath: /current' <<<"$sync" || err "the sync does not see the copy in use, so it cannot refuse an older table"

cronjob_name() { awk '/^kind: / {c = /CronJob/} c && /^  name: / {print $2}'; }
[ "$(cronjob_name <<<"$sync")" = "$name" ] || err "the CronJob is not named $name"
# 53 characters, the longest release name Helm takes. The 38th is a dash, where the cut must not leave "--".
long=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbb
cron=$(helm template "$long" "$chart" "${on[@]}" --show-only templates/price-sync.yaml | tr -d '\r' | cronjob_name)
[[ ${#cron} -le 52 && $cron == *[a-z0-9]-prices-synced && $cron != *--* ]] || err "CronJob name is not valid for a long release name: $cron"

placed=$(helm template t "$chart" "${on[@]}" --show-only templates/price-sync.yaml --set nodeSelector.pool=infra \
  --set 'tolerations[0].key=dedicated' --set 'tolerations[0].operator=Exists' --set 'imagePullSecrets[0].name=regcred' | tr -d '\r')
for want in 'pool: infra' 'key: dedicated' 'name: regcred'; do
  grep -q "^ .*$want$" <<<"$placed" || err "the CronJob's pods do not get '$want'"
done

ds=$(helm template t "$chart" "${on[@]}" --show-only templates/daemonset.yaml | tr -d '\r')
grep -q 'value: /etc/honeybeepf-llm/prices-synced/prices.json' <<<"$ds" || err "the agent is not given the synced file"
grep -q 'mountPath: /etc/honeybeepf-llm/prices-synced' <<<"$ds" || err "the synced ConfigMap is not mounted"

[ "$fail" = 0 ] && echo "ok - price sync is off by default, scoped to one ConfigMap and placed like the agent"
exit "$fail"
