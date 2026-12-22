#!/usr/bin/env bash
# Runs check-version.sh against throwaway trees, one per case.
set -euo pipefail

check="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-version.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failed=0

# An agent crate and three charts that all say 0.1.0.
setup() {
  root=$(mktemp -d "$tmp/root.XXXXXX")
  mkdir -p "$root/honeybeepf-llm/honeybeepf-llm" "$root/charts/honeybeepf-llm"
  cat >"$root/honeybeepf-llm/honeybeepf-llm/Cargo.toml" <<'EOF'
[package]
name = "honeybeepf-llm"
version = "0.1.0"
edition.workspace = true

[dependencies]
tokio = { version = "1.47", features = ["full"] }

[build-dependencies]
version = "9.9.9"
EOF
  cat >"$root/charts/honeybeepf-llm/Chart.yaml" <<'EOF'
apiVersion: v2
name: honeybeepf-llm
type: application
version: 0.1.0
appVersion: "0.1.0"
EOF
  for wrapper in otel-collector prometheus; do
    mkdir -p "$root/charts/honeybeepf-llm-$wrapper"
    printf 'apiVersion: v2\nname: honeybeepf-llm-%s\nversion: 0.1.0\nappVersion: "0.1.0"\ndependencies:\n  - name: x\n    version: 9.9.9\n' \
      "$wrapper" >"$root/charts/honeybeepf-llm-$wrapper/Chart.yaml"
  done
  mkdir -p "$root/docs/en"
  echo 'helm install x oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.1.0 -n x' >"$root/README.md"
  echo 'git clone --branch v0.1.0 https://github.com/honeybee-studio/honeybeepf-llm.git' >"$root/docs/en/install.md"
}

cargo_version() { sed -i -E "0,/^version = .*/s//version = \"$1\"/" "$root/honeybeepf-llm/honeybeepf-llm/Cargo.toml"; }
chart_field() { sed -i -E "s/^$1:.*/$1: $2/" "$root/charts/honeybeepf-llm/Chart.yaml"; }

# expect <case> <pass|fail> <text the output must contain> [tag]
expect() {
  local got=pass
  bash "$check" "$root" "${@:4}" >"$tmp/out" 2>&1 || got=fail
  if [[ $got == "$2" && $(<"$tmp/out") == *"$3"* ]]; then
    echo "ok - $1"
  else
    echo "not ok - $1 (got $got)"
    cat "$tmp/out"
    failed=1
  fi
}

setup
expect "agent and chart agree, no tag" pass "0.1.0"

setup
expect "matching tag" pass "0.1.0" v0.1.0

setup
chart_field appVersion 0.1.0
expect "unquoted appVersion" pass "0.1.0" v0.1.0

setup
expect "tag names another version" fail "tag v0.2.0 is not v0.1.0" v0.2.0

setup
expect "tag without v" fail "tag 0.1.0 is not v0.1.0" 0.1.0

setup
expect "pre-release tag" fail "tag v0.1.0-rc.1 is not v0.1.0" v0.1.0-rc.1

setup
chart_field version 0.1.1
expect "chart version differs" fail "file=charts/honeybeepf-llm/Chart.yaml::version '0.1.1' differs from the agent crate's 0.1.0"

setup
chart_field appVersion '"0.2.0"'
expect "appVersion differs" fail "file=charts/honeybeepf-llm/Chart.yaml::appVersion '0.2.0' differs from the agent crate's 0.1.0"

setup
cargo_version 0.2.0
expect "crate bumped alone" fail "version '0.1.0' differs from the agent crate's 0.2.0" v0.2.0

setup
cargo_version 0.2.0-dev
chart_field version 0.2.0-dev
chart_field appVersion 0.2.0-dev
expect "pre-release crate version" fail "file=honeybeepf-llm/honeybeepf-llm/Cargo.toml::[package] version '0.2.0-dev' is not X.Y.Z"

setup
sed -i '0,/^version = /{/^version = /d}' "$root/honeybeepf-llm/honeybeepf-llm/Cargo.toml"
expect "dependency versions are not the crate version" fail "[package] version '' is not X.Y.Z"

setup
cargo_version 01.2.3
chart_field version 01.2.3
chart_field appVersion 01.2.3
expect "leading zero" fail "[package] version '01.2.3' is not X.Y.Z"

setup
printf 'dependencies:\n  - name: x\n    version: 9.9.9\n' >>"$root/charts/honeybeepf-llm/Chart.yaml"
expect "chart dependency versions are not the chart version" pass "0.1.0" v0.1.0

setup
sed -i 's/^version: .*/version: 1.0.0/' "$root/charts/honeybeepf-llm-otel-collector/Chart.yaml"
expect "collector chart version differs" fail \
  "file=charts/honeybeepf-llm-otel-collector/Chart.yaml::version '1.0.0' differs from the agent crate's 0.1.0"

setup
sed -i '/^appVersion:/d' "$root/charts/honeybeepf-llm-prometheus/Chart.yaml"
expect "prometheus chart without appVersion" fail \
  "file=charts/honeybeepf-llm-prometheus/Chart.yaml::appVersion '' differs from the agent crate's 0.1.0"

setup
chart_field appVersion '0.1.0 # pinned'
expect "trailing comment is not read as a version" fail "appVersion '' differs"

setup
expect "empty tag argument" fail "tag  is not v0.1.0" ""

setup
sed -i "s/^version = .*/version = '0.1.0'/" "$root/honeybeepf-llm/honeybeepf-llm/Cargo.toml"
expect "single-quoted crate version" fail "[package] version '' is not X.Y.Z"

setup
cargo_version 0.2.0
chart_field version 0.2.0
chart_field appVersion 0.2.0
expect "release bumped, README still pins the old chart" fail \
  "file=README.md::Quickstart does not install 'oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.2.0'"

setup
sed -i 's/--branch v0.1.0/--branch v0.0.9/' "$root/docs/en/install.md"
expect "install guide clones another tag" fail "file=docs/en/install.md::pins release 0.0.9, not the agent crate's 0.1.0"

setup
mkdir -p "$root/docs/ko"
echo 'git clone --branch v0.0.9 https://github.com/honeybee-studio/honeybeepf-llm.git' >"$root/docs/ko/install.md"
expect "translated install guide clones another tag" fail "file=docs/ko/install.md::pins release 0.0.9, not the agent crate's 0.1.0"

setup
echo 'These steps install the latest release, v0.0.9, with a bundled Prometheus.' >>"$root/docs/en/install.md"
expect "install guide names another latest release" fail "file=docs/en/install.md::pins release 0.0.9"

setup
mkdir -p "$root/docs/es"
echo 'Estos pasos instalan la última versión, v0.0.9, con un Prometheus incluido.' >"$root/docs/es/install.md"
expect "translated install guide names another latest release" fail "file=docs/es/install.md::pins release 0.0.9"

oci=oci://ghcr.io/honeybee-studio/charts
for page in en/install en/alerts ko/alerts en/guides/logs; do
  for chart in honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus; do
    setup
    doc=docs/$page.md
    mkdir -p "$(dirname "$root/$doc")"
    echo "helm install x $oci/$chart --version 0.1.0 -n x" >"$root/$doc"
    expect "$page pins $chart" pass "0.1.0"
    echo "helm install x $oci/$chart --version 0.0.9 -n x" >"$root/$doc"
    expect "$page pins another $chart" fail "file=$doc::pins release 0.0.9"
    echo "helm install x $oci/$chart -n x" >"$root/$doc"
    expect "$page leaves $chart unpinned" fail "file=$doc::line 1: helm command without"
    echo "Run \`helm upgrade x charts/$chart -n x\`." >"$root/$doc"
    expect "$page uses a local $chart" fail "file=$doc::line 1: helm command without"
  done
done

setup
mkdir -p "$root/docs/en/grafana"
echo 'Upload [it](https://github.com/honeybee-studio/honeybeepf-llm/blob/v0.0.9/docs/grafana/honeybeepf-cost.json).' >"$root/docs/en/grafana/README.md"
expect "dashboard link at another tag" fail "file=docs/en/grafana/README.md::pins release 0.0.9"

setup
mkdir -p "$root/docs/en/grafana"
echo 'Upload [it](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/docs/grafana/honeybeepf-cost.json).' >"$root/docs/en/grafana/README.md"
expect "dashboard link on main" fail "file=docs/en/grafana/README.md::links the dashboard on main"

setup
mkdir -p "$root/docs/en/grafana"
echo 'Upload [it](https://github.com/honeybee-studio/honeybeepf-llm/blob/v0.1.0/docs/grafana/honeybeepf-cost.json).' >"$root/docs/en/grafana/README.md"
expect "dashboard link at the release tag" pass "0.1.0"

setup
echo 'helm install x charts/honeybeepf-llm' >"$root/README.md"
expect "README installs the local chart" fail "Quickstart does not install"

setup
rm "$root/docs/en/install.md"
expect "no install guide" pass "0.1.0"

exit "$failed"
