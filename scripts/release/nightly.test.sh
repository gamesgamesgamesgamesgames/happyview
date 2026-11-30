#!/usr/bin/env bash
# Runs nightly.sh against a local clone and a stub gh, so no network.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "nightly.test: $*" >&2; exit 1; }

export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
git init -q -b beta "$work/origin"
(
    cd "$work/origin"
    mkdir -p .github/workflows
    echo "name: CI" > .github/workflows/ci.yml
    git add . && git commit -qm "old ci"
    git branch old                                   # ci.yml without the marker
    echo "# NIGHTLY_RELEASE_CONTRACT" >> .github/workflows/ci.yml
    git commit -qam "nightly ci"
    git tag v1.0.0
    git branch tagged                                # head released as v1.0.0
    for b in fresh ok redrun running cancelled; do
        git checkout -q -b "$b" beta
        git commit -q --allow-empty -m "$b"
    done
    git checkout -q beta
)
git clone -q "$work/origin" "$work/clone"
sha() { git -C "$work/clone" rev-parse "origin/$1"; }

mkdir "$work/bin"
cat > "$work/bin/gh" <<STUB
#!/usr/bin/env bash
echo "gh \$*" >> "$work/gh.log"
case "\$1 \$2" in
  "run list")
    # --branch's value follows the flag.
    while [ \$# -gt 0 ]; do [ "\$1" = --branch ] && b="\$2"; shift; done
    case "\$b" in
      ok)        printf 'completed\tsuccess\thttps://runs/ok\n' ;;
      redrun)    printf 'completed\tfailure\thttps://runs/redrun\n' ;;
      running)   printf 'in_progress\t\thttps://runs/running\n' ;;
      cancelled) printf 'completed\tcancelled\thttps://runs/cancelled\n' ;;
    esac ;;
  "api -X")
    echo '{"workflow_run_id":42,"run_url":"x","html_url":"https://runs/42"}' ;;
  "run view")
    printf 'completed\tsuccess\t$(sha fresh)\n' ;;
  *) echo "unexpected gh \$*" >&2; exit 1 ;;
esac
STUB
chmod +x "$work/bin/gh"

run() {
    : > "$work/gh.log"
    ( cd "$work/clone" && PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r POLL_SECONDS=0 \
        GITHUB_STEP_SUMMARY="$work/summary" BRANCHES="$1" bash "$here/nightly.sh" ) > "$work/out" 2>&1
}

run "missing old tagged ok running"
grep -q '^missing: skipped: no such branch' "$work/out" || fail "missing branch"
grep -q '^old: skipped: its ci.yml predates' "$work/out" || fail "an old ci.yml must be skipped"
grep -q '^tagged: skipped: .* already released as v1.0.0' "$work/out" || fail "a tagged head"
grep -q '^ok: skipped: .* already had a release run' "$work/out" || fail "a head already run"
grep -q '^running: running:' "$work/out" || fail "a running release"
if grep -q 'api -X POST' "$work/gh.log"; then fail "nothing above may be dispatched"; fi
# shellcheck disable=SC2016 # literal backticks
grep -q '| `old` | skipped |' "$work/summary" || fail "summary row"

if run "redrun"; then fail "a failed release run must fail the nightly run"; fi
grep -q '^redrun: \*\*failed\*\*: .*https://runs/redrun' "$work/out" || fail "failed run reported"
if grep -q 'api -X POST' "$work/gh.log"; then fail "a failed run is not retried"; fi

run "fresh cancelled" || fail "fresh: $(cat "$work/out")"
[ "$(grep -c 'api -X POST' "$work/gh.log")" = 2 ] || fail "fresh and cancelled are both dispatched"
grep -q 'ref=fresh -f inputs\[release\]=true -f inputs\[server\]=false' "$work/gh.log" \
    || fail "dispatch inputs: $(cat "$work/gh.log")"
grep -q '^fresh: passed: nothing to release: https://runs/42' "$work/out" || fail "fresh result: $(cat "$work/out")"

echo "nightly.test: ok"
