#!/usr/bin/env bash
# Tests the chart's alert rules: promtool checks the rules file the chart renders into its ConfigMap and the
# annotation templates, runs the unit tests in tests/alerts against it (rendered from tests/alerts/values.yaml),
# checks that the PrometheusRule carries the same groups, that a value which is not a number fails the render, and
# that the bundled Prometheus chart mounts the ConfigMap, loads its file and scrapes its own namespace only.
# Usage: ci/test-alerts.sh   (needs helm with network access, and yq and promtool or Docker to run them)
set -euo pipefail

promtool_image='prom/prometheus:v3.17.0@sha256:a6f2ddb4d32d78318cb4b13444db5bc15121785be19b74599ae1067a9a20761c'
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

bash ci/fetch-subcharts.sh >/dev/null
helm template p charts/honeybeepf-llm-prometheus > "$work/prometheus.yaml"
deploy='select(.kind == "Deployment") | .spec.template.spec'
vol=$(run_yq "$deploy | .volumes[] | select(.configMap.name == \"$name\" and .configMap.optional == true) | .name" \
  < "$work/prometheus.yaml")
[ -n "$vol" ] || fail "the bundled Prometheus does not mount ConfigMap $name with optional: true"
mount=$(run_yq "$deploy | .containers[] | select(.name == \"prometheus-server\") | .volumeMounts[] |
  select(.name == \"$vol\") | .mountPath" < "$work/prometheus.yaml")
[ -n "$mount" ] || fail "the Prometheus server container does not mount volume $vol"
flags=$(run_yq "$deploy | .containers[] | select(.name == \"prometheus-server\") | .args[]" < "$work/prometheus.yaml")
grep -qx -- '--config.auto-reload' <<<"$flags" || fail "the bundled Prometheus does not reread changed rules"
if grep -q -- '--web.enable-lifecycle' <<<"$flags"; then fail "the bundled Prometheus does not need its lifecycle API"; fi
listed=$(run_yq "select(.kind == \"ConfigMap\") | .data.\"prometheus.yml\" | from_yaml | .rule_files[] |
  select(. == \"$mount/$file\")" < "$work/prometheus.yaml")
[ -n "$listed" ] || fail "the bundled Prometheus does not list $mount/$file in rule_files"
other=$(run_yq "select(.kind == \"ConfigMap\") | .data.\"prometheus.yml\" | from_yaml | .scrape_configs[] |
  select(.kubernetes_sd_configs) | select(.kubernetes_sd_configs[0].namespaces.own_namespace != true) | .job_name" \
  < "$work/prometheus.yaml")
[ -z "$other" ] || fail "the bundled Prometheus scrapes other namespaces: ${other//$'\n'/ }"
echo "alert rules: ok"
