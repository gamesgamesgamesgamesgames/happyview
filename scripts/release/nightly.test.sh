#!/usr/bin/env bash
# Runs nightly.sh and ci-gate.sh against a local clone and a stub gh, so no
# network.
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
    git checkout -q -b drafted beta
    git commit -q --allow-empty -m drafted
    git tag v1.0.1                                   # its release is a draft
    for b in green red pending nopush cancelledci busy; do
        git checkout -q -b "$b" beta
        git commit -q --allow-empty -m "$b"
    done
    git checkout -q beta
)
git clone -q "$work/origin" "$work/clone"

mkdir "$work/bin"
cat > "$work/bin/gh" <<STUB
#!/usr/bin/env bash
echo "gh \$*" >> "$work/gh.log"
args="\$*"
b=""; prev=""
for a in "\$@"; do [ "\$prev" = --branch ] && b="\$a"; prev="\$a"; done
case "\$1 \$2" in
  "run list")
    case "\$args" in
      *"--event push"*)
        # ci-gate.sh: the push run for the head
        case "\$b" in
          green|busy) printf 'completed\tsuccess\thttps://push/%s\n' "\$b" ;;
          red)        printf 'completed\tfailure\thttps://push/red\n' ;;
          pending)    printf 'in_progress\t\thttps://push/pending\n' ;;
          cancelledci) printf 'completed\tcancelled\thttps://push/cancelledci\n' ;;
        esac ;;
      *"--event workflow_dispatch"*)
        if [ "\$b" = busy ]; then echo https://runs/busy; fi ;;
    esac ;;
  "release view")
    [ "\$3" = v1.0.1 ] && echo true || echo false ;;
  "api -X")
    echo '{"workflow_run_id":42,"run_url":"x","html_url":"https://runs/42"}' ;;
  "run view")
    printf 'completed\tsuccess\t%s\n' "\$(git -C "$work/clone" rev-parse origin/green)" ;;
  *) echo "unexpected gh \$*" >&2; exit 1 ;;
esac
STUB
chmod +x "$work/bin/gh"

run() {
    : > "$work/gh.log"
    ( cd "$work/clone" && PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r POLL_SECONDS=0 \
        GITHUB_STEP_SUMMARY="$work/summary" BRANCHES="$1" bash "$here/nightly.sh" ) > "$work/out" 2>&1
}
dispatches() { grep -c 'api -X POST' "$work/gh.log" || true; }

# --- ci-gate.sh ----------------------------------------------------------------
gate() { PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r bash "$here/ci-gate.sh" "$1" deadbeef; }
[ "$(gate green)" = "$(printf 'passed\thttps://push/green')" ] || fail "gate: passed"
[ "$(gate red | cut -f1)" = failed ] || fail "gate: failed"
[ "$(gate pending | cut -f1)" = running ] || fail "gate: running"
[ "$(gate cancelledci | cut -f1)" = cancelled ] || fail "gate: cancelled"
[ "$(gate nopush | cut -f1)" = missing ] || fail "gate: missing"
grep -q -- '--branch nopush --commit deadbeef' "$work/gh.log" || fail "gate asks for the branch and commit"

# --- nightly.sh: nothing to start, and nothing red ------------------------------
run "missing old tagged pending nopush cancelledci busy" || fail "only waiting branches must not fail: $(cat "$work/out")"
grep -q '^missing: skipped: no such branch' "$work/out" || fail "missing branch"
grep -q '^old: skipped: its ci.yml predates' "$work/out" || fail "an old ci.yml must be skipped"
grep -q '^tagged: skipped: .* already released as v1.0.0' "$work/out" || fail "a tagged head"
grep -q '^pending: waiting: .* is running' "$work/out" || fail "CI still running"
grep -q '^nopush: waiting: .* is missing' "$work/out" || fail "no push run"
grep -q '^cancelledci: waiting: .* is cancelled' "$work/out" || fail "a cancelled push run"
grep -q '^busy: running: .*https://runs/busy' "$work/out" || fail "a release run already running"
[ "$(dispatches)" = 0 ] || fail "nothing above may be dispatched"
# shellcheck disable=SC2016 # literal backticks
grep -q '| `old` | skipped |' "$work/summary" || fail "summary row"

# --- nightly.sh: red ----------------------------------------------------------------
if run "red"; then fail "a failed push run must fail the nightly run"; fi
grep -q '^red: \*\*failed\*\*: .*https://push/red' "$work/out" || fail "failed push run reported"
[ "$(dispatches)" = 0 ] || fail "a failed push run is not released"

if run "drafted"; then fail "a draft release must fail the nightly run"; fi
grep -q '^drafted: \*\*failed\*\*: v1.0.1 is still a draft.*release-artifacts.yml --ref drafted -f tag=v1.0.1' "$work/out" \
    || fail "draft reported: $(cat "$work/out")"

# --- nightly.sh: a release run -------------------------------------------------------
run "green" || fail "green: $(cat "$work/out")"
[ "$(dispatches)" = 1 ] || fail "green is dispatched"
grep -q 'ref=green -f inputs\[release\]=true -F return_run_details=true' "$work/gh.log" \
    || fail "dispatch inputs: $(cat "$work/gh.log")"
grep -q '^green: passed: nothing to release: https://runs/42' "$work/out" || fail "green result: $(cat "$work/out")"

echo "nightly.test: ok"
