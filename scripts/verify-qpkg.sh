#!/usr/bin/env bash
set -euo pipefail

[[ $# -eq 1 ]] || { echo "Usage: $0 PACKAGE.qpkg" >&2; exit 2; }
package="$(readlink -f "$1")"
[[ -f "$package" ]] || { echo "Package not found: $package" >&2; exit 1; }
checksum_file="${package}.md5"
if [[ -f "$checksum_file" ]]; then
  expected_md5="$(awk 'NR == 1 { print $1 }' "$checksum_file")"
  [[ "$expected_md5" =~ ^[0-9a-fA-F]{32}$ ]] || { echo "Invalid MD5 file" >&2; exit 1; }
  echo "$expected_md5  $package" | md5sum -c -
fi
qbuild --query info "$package"
sha256sum "$package"
work_dir="$(mktemp -d /tmp/mihomo-qnap-verify.XXXXXX)"
cleanup() { find "$work_dir" -depth -delete 2>/dev/null || true; }
trap cleanup EXIT
mkdir "$work_dir/control" "$work_dir/data"
qbuild --extract "$package" "$work_dir/control" >/dev/null
gzip -cd "$work_dir/control/data.tar.gz" >"$work_dir/data.tar" 2>/dev/null || [[ -s "$work_dir/data.tar" ]]
tar -tf "$work_dir/data.tar" | sort >"$work_dir/manifest.txt"
if grep -Eq '(^|/)\.gitkeep$' "$work_dir/manifest.txt"; then
  echo "Generated placeholder .gitkeep was packaged" >&2
  exit 1
fi
tar -xf "$work_dir/data.tar" -C "$work_dir/data"

for required in \
  .qpkg_icon.gif .qpkg_icon_80.gif .qpkg_icon_gray.gif \
  bin/mihomo bin/mihomo-qnap-manager mihomo-qnap.sh index.html var/ui/index.html \
  licenses/MiHoMo-LICENSE licenses/ZASHBOARD-LICENSE; do
  [[ -e "$work_dir/data/$required" ]] || { echo "Missing $required" >&2; exit 1; }
done

sh -n "$work_dir/data/mihomo-qnap.sh"
file "$work_dir/data/bin/mihomo"
file "$work_dir/data/bin/mihomo-qnap-manager"
for executable in "$work_dir/data/bin/mihomo" "$work_dir/data/bin/mihomo-qnap-manager"; do
  ldd_output="$(ldd "$executable" 2>&1 || true)"
  if ! grep -Eq 'not a dynamic executable|statically linked' <<<"$ldd_output"; then
    echo "Packaged executable is dynamically linked: $executable" >&2
    exit 1
  fi
done
echo "Project-specific QPKG verification completed successfully."
