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
mkdir "$work_dir/data"
archive_valid=false
for attempt in 1 2 3; do
  control_dir="$work_dir/control-$attempt"
  mkdir "$control_dir"
  if qbuild --extract "$package" "$control_dir" >/dev/null \
      && { gzip -cd "$control_dir/data.tar.gz" >"$work_dir/data.tar" 2>/dev/null || [[ -s "$work_dir/data.tar" ]]; } \
      && tar -tf "$work_dir/data.tar" >"$work_dir/manifest.unsorted" 2>/dev/null; then
    archive_valid=true
    break
  fi
done
[[ "$archive_valid" == true ]] || { echo "Cannot extract a complete QPKG data archive" >&2; exit 1; }
sort "$work_dir/manifest.unsorted" >"$work_dir/manifest.txt"
tar --numeric-owner -tvf "$work_dir/data.tar" >"$work_dir/ownership.txt"
if awk '$2 != "0/0" { print; found=1 } END { exit found ? 0 : 1 }' "$work_dir/ownership.txt" >"$work_dir/bad-owners.txt"; then
  echo "Packaged payload contains entries not owned by UID:GID 0:0:" >&2
  cat "$work_dir/bad-owners.txt" >&2
  exit 1
fi
if awk '$1 !~ /^[-d]rwxr-xr-x$/ { print; found=1 } END { exit found ? 0 : 1 }' "$work_dir/ownership.txt" >"$work_dir/bad-modes.txt"; then
  echo "Packaged payload contains files or directories not set to mode 0755:" >&2
  cat "$work_dir/bad-modes.txt" >&2
  exit 1
fi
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
