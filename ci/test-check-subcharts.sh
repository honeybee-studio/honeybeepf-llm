#!/usr/bin/env bash
# Runs check-subcharts.sh against throwaway trees, one per case.
set -euo pipefail

check="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-subcharts.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failed=0

# One chart without dependencies and one with a downloaded subchart that matches its pin.
setup() {
  root=$(mktemp -d "$tmp/root.XXXXXX")
  mkdir -p "$root/charts/agent" "$root/charts/wrapper/charts"
  printf 'apiVersion: v2\nname: agent\nversion: 0.1.0\n' >"$root/charts/agent/Chart.yaml"
  printf 'apiVersion: v2\nname: wrapper\nversion: 0.1.0\ndependencies:\n  - name: up\n    version: 1.0.0\n' \
    >"$root/charts/wrapper/Chart.yaml"
  echo 'upstream chart 1.0.0' >"$root/charts/wrapper/charts/up-1.0.0.tgz"
  (cd "$root/charts/wrapper" && sha256sum charts/up-1.0.0.tgz >subcharts.sha256)
}

expect() {
  local want=$1 name=$2 got=pass
  bash "$check" "$root" >"$tmp/out" 2>&1 || got=fail
  if [[ $got != "$want" ]]; then
    echo "FAIL: $name: expected $want, got $got"
    cat "$tmp/out"
    failed=1
  else
    echo "ok: $name"
  fi
}

setup
expect pass "archive matches its pin"

setup
sed -i 's/^[0-9a-f]*/0000000000000000000000000000000000000000000000000000000000000000/' "$root/charts/wrapper/subcharts.sha256"
expect fail "pinned sha256 is wrong"

setup
echo 'swapped upstream content' >"$root/charts/wrapper/charts/up-1.0.0.tgz"
expect fail "archive changed upstream"

setup
mv "$root/charts/wrapper/charts/up-1.0.0.tgz" "$root/charts/wrapper/charts/up-1.1.0.tgz"
expect fail "version bumped, pin not updated"

setup
echo 'extra' >"$root/charts/wrapper/charts/other-2.0.0.tgz"
expect fail "an archive nobody pinned"

setup
rm "$root/charts/wrapper/charts/up-1.0.0.tgz"
expect fail "dependencies not downloaded"

setup
rm -r "$root/charts/wrapper/charts"
expect fail "no charts directory at all"
grep -q 'not the ones subcharts.sha256 pins' "$tmp/out" || { echo "FAIL: no charts directory: no error line"; failed=1; }

setup
rm "$root/charts/wrapper/subcharts.sha256"
expect fail "chart with dependencies and no pin file"

setup
mkdir -p "$root/charts/wrapper/charts/unpacked"
expect fail "an unpacked subchart directory"

setup
mkdir -p "$root/charts/agent/charts"
echo 'stray' >"$root/charts/agent/charts/stray-1.0.0.tgz"
expect fail "an archive in a chart without dependencies"

setup
echo >>"$root/charts/wrapper/subcharts.sha256"
expect fail "a blank line in the pin file"
grep -q 'every line must be' "$tmp/out" || { echo "FAIL: blank line: wrong error"; failed=1; }

setup
root_ok=$root
root=$root/charts
expect fail "pointed at the wrong directory"
root=$root_ok

exit "$failed"
