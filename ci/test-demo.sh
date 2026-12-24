#!/usr/bin/env bash
# examples/demo/demo.sh changes only namespaces it created: runs it against stub kubectl and helm that log each change.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export STATE="$tmp" PATH="$tmp:$PATH"
cat >"$tmp/kubectl" <<'SH'
#!/usr/bin/env bash
# $STATE/ns holds "<namespace> [demo]" lines; without it the cluster is unreachable.
if [ "$1 $2 ${3:-}" = "get namespace -l" ]; then
  [ -e "$STATE/ns" ] || exit 1
  while read -r ns demo; do
    case "$4" in '!'*) [ -z "$demo" ] ;; *) [ -n "$demo" ] ;; esac && printf '%s ' "$ns"
  done <"$STATE/ns"
  exit 0
fi
in=; case "$*" in *"-f -"*) in=$(cat) ;; esac
[ "$1" = get ] || echo "kubectl $* $in" >>"$STATE/calls"
case "$*" in *"rollout status ${FAIL_WAIT:-none} "*) exit 1 ;; esac
SH
cat >"$tmp/helm" <<'SH'
#!/usr/bin/env bash
if [ "$1" != list ]; then echo "helm $*" >>"$STATE/calls"; exit 0; fi
printf 'NAME NAMESPACE\n'
case "$*" in *' -A '*--pending*) cat "$STATE/releases" ;; esac
SH
chmod +x "$tmp/kubectl" "$tmp/helm"

fail=0
run() {  # run <up|down> <namespaces> <releases> : sets rc, and the logged changes in $tmp/calls
  printf '%b' "$2" >"$tmp/ns"; printf '%b' "$3" >"$tmp/releases"; : >"$tmp/calls"
  rc=0; examples/demo/demo.sh "$1" >"$tmp/out" 2>&1 </dev/null || rc=$?
}
check() { local what=$1; shift; "$@" || { echo "::error::demo.sh: $what"; cat "$tmp/out"; fail=1; }; }

run up 'team-a\nother\n' ''
check "up with a user's team-a must fail" [ "$rc" = 1 ]
check "up with a user's team-a must change nothing" [ ! -s "$tmp/calls" ]
check "up must name team-a" grep -q 'namespace team-a$' "$tmp/out"

run up '' 'honeybeepf-llm prod\n'
check "up with a user's release must fail" [ "$rc" = 1 ]
check "up with a user's release must change nothing" [ ! -s "$tmp/calls" ]
check "up must name the release" grep -q 'release honeybeepf-llm in namespace prod$' "$tmp/out"

run up 'other\n' ''
check "up on a free cluster must work" [ "$rc" = 0 ]
check "up must label its five namespaces" [ "$(grep -c 'honeybeepf-llm-demo: "true"' "$tmp/calls")" = 5 ]
check "up must install Prometheus without a volume" \
  grep -q 'install honeybeepf-llm-prometheus .*prometheus.server.persistentVolume.enabled=false' "$tmp/calls"

export FAIL_WAIT=deploy/honeybeepf-llm-prometheus-server
run up 'other\n' ''
unset FAIL_WAIT
check "up must fail when Prometheus is not ready" [ "$rc" = 1 ]
check "up must say that Prometheus is not ready" grep -q 'Prometheus is not ready' "$tmp/out"

run up 'llm-demo demo\nhoneybeepf demo\nteam-a demo\nteam-b demo\nteam-c demo\n' 'honeybeepf-llm honeybeepf\n'
check "up must run again over its own install" [ "$rc" = 0 ]

run down 'llm-demo demo\nhoneybeepf\nteam-a\nteam-b demo\n' 'honeybeepf-llm honeybeepf\n'
check "down must delete the demo's namespaces" grep -q 'delete namespace llm-demo team-b ' "$tmp/calls"
check "down must leave a user's namespace and release" [ -z "$(grep -E 'honeybeepf|team-a' "$tmp/calls")" ]

run down 'honeybeepf\nteam-a\n' 'honeybeepf-llm honeybeepf\n'
check "down with nothing of its own must change nothing" [ ! -s "$tmp/calls" ]

rm "$tmp/ns"; : >"$tmp/calls"
examples/demo/demo.sh up >"$tmp/out" 2>&1 </dev/null && rc=0 || rc=$?
check "up must stop when it cannot list namespaces" [ "$rc" != 0 ]
check "up must change nothing when it cannot list namespaces" [ ! -s "$tmp/calls" ]

[ "$fail" = 0 ] && echo "ok - demo.sh changes only what it created"
exit "$fail"
