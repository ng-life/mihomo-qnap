#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_dir"
./scripts/prepare-assets.sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release --target x86_64-unknown-linux-musl
install -m 0755 \
  target/x86_64-unknown-linux-musl/release/mihomo-qnap-manager \
  x86_64/bin/mihomo-qnap-manager
sh -n shared/mihomo-qnap.sh
./scripts/smoke-test.sh
fakeroot qbuild --build-arch x86_64 --strict
package_version="$(sed -n 's/^QPKG_VER="\([^"]*\)"/\1/p' qpkg.cfg)"
[[ -n "$package_version" ]] || { echo "QPKG version not found" >&2; exit 1; }
package="build/mihomo-qnap_${package_version}_x86_64.qpkg"
[[ -f "$package" ]] || { echo "QPKG output not found: $package" >&2; exit 1; }
(
  cd build
  md5sum "$(basename "$package")" >"$(basename "$package").md5"
)
./scripts/verify-qpkg.sh "$package"
