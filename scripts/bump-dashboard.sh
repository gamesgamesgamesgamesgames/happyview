#!/usr/bin/env bash
#
# Pin a published @happyview/dashboard in dashboard.lock, once npm has checked
# its registry signature and provenance attestation.
#
#   $1   the version to pin, such as 1.2.0
set -euo pipefail

version=${1:?usage: scripts/bump-dashboard.sh <version>}
root=$(cd "$(dirname "$0")/.." && pwd)

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

(
  cd "$tmp"
  npm init -y > /dev/null
  npm install --ignore-scripts --no-audit --no-fund "@happyview/dashboard@$version" > /dev/null
  npm audit signatures
)

integrity=$(npm view "@happyview/dashboard@$version" dist.integrity)
attested=$(npm view "@happyview/dashboard@$version" dist.attestations.provenance.predicateType)
if [ -z "$attested" ]; then
  echo "@happyview/dashboard $version has no provenance attestation" >&2
  exit 1
fi

cat > "$root/dashboard.lock" <<LOCK
# The dashboard HappyView serves. Change it with scripts/bump-dashboard.sh.
version = "$version"
integrity = "$integrity"
LOCK

echo "dashboard.lock pins @happyview/dashboard $version"
