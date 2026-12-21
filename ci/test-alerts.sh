#!/usr/bin/env bash
# Tests the chart's alert rules: promtool checks the rules file the chart renders into its ConfigMap and the
# annotation templates, runs the unit tests in tests/alerts against it (rendered from tests/alerts/values.yaml),
# checks that the PrometheusRule carries the same groups, that a value which is not a number fails the render, and
# that the bundled Prometheus chart mounts the ConfigMap and loads its file.
# Usage: ci/test-alerts.sh   (needs helm with network access, and yq and promtool or Docker to run them)
set -euo pipefail

promtool_image='prom/prometheus:v3.16.0@sha256:e04987641b57704f408e31f6373ba4138ecf27cb4a165d24aabb6c38fddd0f06'
yq_image='mikefarah/yq:4.44.3'

root=$(git rev-parse --show-toplevel)
cd "$root"
work=$(mktemp -d)
chmod 755 "$work" # the promtool container runs as nobody
trap 'rm -rf "$work"' EXIT

run_promtool() {
  if command -v promtool >/dev/null; then
    (cd "$work" && promtool "$@")
  else
    docker run --rm -v "$work:/w" -w /w --entrypoint promtool "$promtool_image" "$@"
  fi
}

run_yq() {
  if command -v yq >/dev/null; then
    yq "$@"
  else
    docker run --rm -i "$yq_image" "$@"
  fi
}

fail() {
  echo "::error::$*"
  exit 1
}

render() {
  helm template alerts charts/honeybeepf-llm -f tests/alerts/values.yaml --show-only "templates/$1" "${@:2}"
}

render alert-rules.yaml > "$work/configmap.yaml"
name=$(run_yq '.metadata.name' < "$work/configmap.yaml")
file=$(run_yq '.data | keys | .[0]' < "$work/configmap.yaml")
run_yq ".data.\"$file\"" < "$work/configmap.yaml" > "$work/full.yml"
# The unit tests compare labels only; the annotation templates are checked by `check rules` on full.yml.
run_yq 'del(.groups[].rules[].annotations)' < "$work/full.yml" > "$work/rules.yml"
cp tests/alerts/rules.test.yml "$work/"

run_promtool check rules --lint-fatal full.yml
run_promtool test rules rules.test.yml

render prometheusrule.yaml | run_yq -o=json -I=0 '.spec.groups' > "$work/operator.json"
run_yq -o=json -I=0 '.groups' < "$work/full.yml" > "$work/configmap.json"
cmp -s "$work/operator.json" "$work/configmap.json" ||
  fail "the PrometheusRule and the rules ConfigMap render different groups"
# Prometheus does not start with a rule that does not parse, so a value that is not a number must fail the install.
if render alert-rules.yaml --set alerts.budgets.team-a=50USD >/dev/null 2>&1; then
  fail "a budget that is not a number renders; it must fail"
fi

helm dependency build charts/honeybeepf-llm-prometheus >/dev/null
helm template p charts/honeybeepf-llm-prometheus > "$work/prometheus.yaml"
deploy='select(.kind == "Deployment") | .spec.template.spec'
vol=$(run_yq "$deploy | .volumes[] | select(.configMap.name == \"$name\" and .configMap.optional == true) | .name" \
  < "$work/prometheus.yaml")
[ -n "$vol" ] || fail "the bundled Prometheus does not mount ConfigMap $name with optional: true"
mount=$(run_yq "$deploy | .containers[] | select(.name == \"prometheus-server\") | .volumeMounts[] |
  select(.name == \"$vol\") | .mountPath" < "$work/prometheus.yaml")
[ -n "$mount" ] || fail "the Prometheus server container does not mount volume $vol"
watched=$(run_yq "$deploy | .containers[] | select(.args[] == \"--watched-dir=$mount\") |
  .volumeMounts[] | select(.name == \"$vol\" and .mountPath == \"$mount\") | .name" < "$work/prometheus.yaml")
[ -n "$watched" ] || fail "no config reloader mounts and watches $mount"
listed=$(run_yq "select(.kind == \"ConfigMap\") | .data.\"prometheus.yml\" | from_yaml | .rule_files[] |
  select(. == \"$mount/$file\")" < "$work/prometheus.yaml")
[ -n "$listed" ] || fail "the bundled Prometheus does not list $mount/$file in rule_files"
echo "alert rules: ok"
