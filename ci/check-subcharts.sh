#!/usr/bin/env bash
# Fails unless each chart's subchart archives are exactly the ones its subcharts.sha256 pins, byte for byte.
# Run after `helm dependency build`; release.yml packages and signs only charts that pass.
set -euo pipefail
shopt -s nullglob

root=${1:-.}
status=0
checked=0

for chart in "$root"/charts/*/Chart.yaml; do
  checked=$((checked + 1))
  dir=$(dirname "$chart")
  name=${dir#"$root"/}
  pins=$dir/subcharts.sha256
  # helm packages anything under charts/, unpacked directories too, so every entry there must be a pinned archive.
  present=$(cd "$dir" && { find charts -mindepth 1 -maxdepth 1 2>/dev/null || true; } | sort)
  if [[ ! -f $pins ]]; then
    if grep -q '^dependencies:' "$chart" || [[ -n $present ]]; then
      echo "::error::$name has subcharts but no subcharts.sha256"
      status=1
    fi
    continue
  fi
  if grep -qvE '^[0-9a-f]{64}  charts/[^/]+\.tgz$' "$pins"; then
    echo "::error::$name/subcharts.sha256: every line must be '<sha256>  charts/<name>-<version>.tgz' (LF, no blank lines)"
    status=1
    continue
  fi
  # A version bump renames the archive, so a stale pin file fails here, before any hash is compared.
  listed=$(awk '{print $2}' "$pins" | sort)
  if [[ $listed != "$present" ]]; then
    echo "::error::$name: the downloaded subcharts are not the ones subcharts.sha256 pins; update it with the version in Chart.yaml"
    echo "pinned:"
    echo "$listed"
    echo "downloaded:"
    echo "$present"
    status=1
    continue
  fi
  if ! (cd "$dir" && sha256sum --check --strict subcharts.sha256); then
    echo "::error::$name: a subchart archive does not match its pinned sha256"
    status=1
  fi
done

if ((checked == 0)); then
  echo "::error::no charts under $root/charts"
  status=1
fi

exit "$status"
