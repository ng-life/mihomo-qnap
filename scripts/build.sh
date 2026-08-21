#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_dir"
./scripts/prepare-assets.sh
sh -n shared/mihomo-qnap.sh
qbuild --build-arch x86_64 --strict
package="$(find build -maxdepth 1 -name 'mihomo-qnap_*_x86_64.qpkg' -print -quit)"
[[ -n "$package" ]] || { echo "QPKG output not found" >&2; exit 1; }
(
  cd build
  md5sum "$(basename "$package")" >"$(basename "$package").md5"
)
./scripts/verify-qpkg.sh "$package"
