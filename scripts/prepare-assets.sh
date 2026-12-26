#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work_dir="$(mktemp -d /tmp/mihomo-qnap-assets.XXXXXX)"
cleanup() {
  find "$work_dir" -depth -delete 2>/dev/null || true
}
trap cleanup EXIT

mihomo_version="1.19.30"
mihomo_asset="mihomo-linux-amd64-v1-go123-v${mihomo_version}.gz"
mihomo_sha256="4c993d90d9ed4101e99af836d17a56bd3ddd508e90ec83f6d9a3d1833fb63422"
metacubexd_version="1.281.1"
metacubexd_asset="compressed-dist.tgz"
metacubexd_sha256="fc9da9bdeebfad817584379cb955d38188417a961e3ba2f0a345de1cdf9b0b1e"
logo_sha256="0d48a2ea1ee05ad4579b6e6996889548fa8a61a5ff6c85a32f7622cddfcb5782"

curl -fL --retry 3 -o "$work_dir/$mihomo_asset" \
  "https://github.com/MetaCubeX/mihomo/releases/download/v${mihomo_version}/${mihomo_asset}"
echo "$mihomo_sha256  $work_dir/$mihomo_asset" | sha256sum -c -
mkdir -p "$project_dir/x86_64/bin"
gzip -cd "$work_dir/$mihomo_asset" >"$project_dir/x86_64/bin/mihomo"
chmod 755 "$project_dir/x86_64/bin/mihomo"

curl -fL --retry 3 -o "$work_dir/$metacubexd_asset" \
  "https://github.com/MetaCubeX/metacubexd/releases/download/v${metacubexd_version}/${metacubexd_asset}"
echo "$metacubexd_sha256  $work_dir/$metacubexd_asset" | sha256sum -c -
rm -rf "$project_dir/shared/var/ui"
mkdir -p "$project_dir/shared/var/ui"
tar -xzf "$work_dir/$metacubexd_asset" -C "$project_dir/shared/var/ui"
if [[ ! -f "$project_dir/shared/var/ui/index.html" ]]; then
  nested_index="$(find "$project_dir/shared/var/ui" -mindepth 2 -name index.html -print -quit)"
  [[ -n "$nested_index" ]] || { echo "MetaCubeXD index.html not found" >&2; exit 1; }
  nested_root="$(dirname "$nested_index")"
  mkdir -p "$work_dir/ui-flat"
  cp -a "$nested_root"/. "$work_dir/ui-flat/"
  rm -rf "$project_dir/shared/var/ui"
  mv "$work_dir/ui-flat" "$project_dir/shared/var/ui"
fi

fetch_verified_geo() {
  local upstream_name="$1"
  local local_name="$2"
  local base_urls=(
    "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest"
    "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/release"
  )
  local attempt base_url expected_sha
  for attempt in 1 2 3; do
    for base_url in "${base_urls[@]}"; do
      rm -f "$work_dir/${upstream_name}.sha256sum" "$work_dir/${upstream_name}"
      if curl -fL --retry 2 --max-time 60 -o "$work_dir/${upstream_name}.sha256sum" \
          "${base_url}/${upstream_name}.sha256sum" \
        && read -r expected_sha _ <"$work_dir/${upstream_name}.sha256sum" \
        && [[ "$expected_sha" =~ ^[0-9a-fA-F]{64}$ ]] \
        && curl -fL --retry 2 --max-time 120 -o "$work_dir/${upstream_name}" \
          "${base_url}/${upstream_name}" \
        && echo "${expected_sha,,}  $work_dir/${upstream_name}" | sha256sum -c -; then
        mv "$work_dir/${upstream_name}" "$project_dir/shared/var/geodata/${local_name}"
        chmod 0755 "$project_dir/shared/var/geodata/${local_name}"
        printf '%s  %s\n' "${expected_sha,,}" "${local_name}" \
          >>"$project_dir/shared/var/geodata/SHA256SUMS"
        return 0
      fi
    done
    sleep 2
  done
  echo "Failed to download and verify geodata asset: ${upstream_name}" >&2
  return 1
}

rm -rf "$project_dir/shared/var/geodata"
mkdir -p "$project_dir/shared/var/geodata"
: >"$project_dir/shared/var/geodata/SHA256SUMS"
fetch_verified_geo "geoip.metadb" "geoip.metadb"
fetch_verified_geo "geosite.dat" "geosite.dat"
fetch_verified_geo "geoip.dat" "geoip.dat"
fetch_verified_geo "GeoLite2-ASN.mmdb" "ASN.mmdb"
chmod 0755 "$project_dir/shared/var/geodata/SHA256SUMS"

mkdir -p "$work_dir/geo-check"
cp -a "$project_dir/shared/var/geodata"/. "$work_dir/geo-check/"
cat >"$work_dir/geo-mmdb.yaml" <<'EOF'
mixed-port: 7893
mode: rule
geodata-mode: false
geox-url:
  mmdb: http://127.0.0.1:1/offline
  asn: http://127.0.0.1:1/offline
  geoip: http://127.0.0.1:1/offline
  geosite: http://127.0.0.1:1/offline
rules:
  - GEOIP,cn,DIRECT,no-resolve
  - GEOIP,telegram,DIRECT,no-resolve
  - GEOSITE,cn,DIRECT
  - IP-ASN,13335,DIRECT,no-resolve
  - MATCH,DIRECT
EOF
cat >"$work_dir/geo-dat.yaml" <<'EOF'
mixed-port: 7893
mode: rule
geodata-mode: true
geox-url:
  mmdb: http://127.0.0.1:1/offline
  asn: http://127.0.0.1:1/offline
  geoip: http://127.0.0.1:1/offline
  geosite: http://127.0.0.1:1/offline
rules:
  - GEOIP,cn,DIRECT,no-resolve
  - GEOIP,telegram,DIRECT,no-resolve
  - GEOSITE,cn,DIRECT
  - IP-ASN,13335,DIRECT,no-resolve
  - MATCH,DIRECT
EOF
"$project_dir/x86_64/bin/mihomo" -t -d "$work_dir/geo-check" -f "$work_dir/geo-mmdb.yaml"
"$project_dir/x86_64/bin/mihomo" -t -d "$work_dir/geo-check" -f "$work_dir/geo-dat.yaml"

mkdir -p "$project_dir/shared/licenses" "$project_dir/icons"
rm -f "$project_dir/shared/licenses/ZASHBOARD-LICENSE"
curl -fsSL "https://raw.githubusercontent.com/MetaCubeX/mihomo/v${mihomo_version}/LICENSE" \
  -o "$project_dir/shared/licenses/MiHoMo-LICENSE"
curl -fsSL "https://raw.githubusercontent.com/MetaCubeX/metacubexd/v${metacubexd_version}/LICENSE" \
  -o "$project_dir/shared/licenses/METACUBEXD-LICENSE"
curl -fsSL "https://raw.githubusercontent.com/MetaCubeX/mihomo/Meta/docs/logo.png" \
  -o "$project_dir/icons/mihomo-official.png"
echo "$logo_sha256  $project_dir/icons/mihomo-official.png" | sha256sum -c -

python3 "$project_dir/scripts/render-icons.py" \
  "$project_dir/icons/mihomo-official.png" "$project_dir/icons" "mihomo-qnap"
file "$project_dir/x86_64/bin/mihomo"
"$project_dir/x86_64/bin/mihomo" -v
