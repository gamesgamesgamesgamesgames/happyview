#!/usr/bin/env bash
# Runs ci-gate.sh and nightly.sh against a local clone and a stub gh, so no
# network.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "nightly.test: $*" >&2; exit 1; }

# --- a repository -------------------------------------------------------------------
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
git init -q -b beta "$work/origin"
(
    cd "$work/origin"
    mkdir -p .github/workflows src docs
    echo "name: CI" > .github/workflows/ci.yml
    echo a > src/a
    git add . && git commit -qm "old ci"
    git branch old                                   # ci.yml without the marker
    cat > .github/workflows/ci.yml <<'YML'
name: CI
# NIGHTLY_RELEASE_CONTRACT
jobs:
  changes:
    steps:
      - uses: dorny/paths-filter@v4
        with:
          filters: |
            server:
              - 'src/**'
              # a comment inside the list
              - 'Cargo.*'
            moved-docs:
              - 'docs/**'
YML
    git commit -qam "nightly ci"
    git tag v1.0.0
    git branch tagged                                # head released as v1.0.0
    git checkout -q -b drafted beta
    git commit -q --allow-empty -m drafted
    git tag v1.0.1                                   # its release is a draft
    git checkout -q beta
    echo b > src/a && git commit -qam "c1: server"
    echo b > docs/x && git add docs && git commit -qm "c2: docs"
    echo c > docs/x && git commit -qam "c3: docs"
    git checkout -q -b docsonly v1.0.0
    mkdir -p docs && echo d > docs/y && git add docs && git commit -qm "docs only"
    git checkout -q beta
    for b in g-head g-edge g-older g-older-red g-none g-running g-missing g-cancelled g-red \
             green red pending nopush busy; do
        git branch "$b" beta
    done
)
git clone -q "$work/origin" "$work/clone"
rev() { git -C "$work/clone" rev-parse "$1"; }
T="$(rev v1.0.0)"; C1="$(rev beta~2)"; C2="$(rev beta~1)"; C3="$(rev beta)"; D="$(rev origin/docsonly)"

# --- recorded runs ----------------------------------------------------------------------
mkdir -p "$work/runs" "$work/view" "$work/release" "$work/dispatch" "$work/bin"
n=0
# pushrun <branch> <sha> <status> <conclusion> <unit-tests conclusion>; newest last
pushrun() {
    n=$((n + 1))
    local f="$work/runs/$1.json"
    [ -f "$f" ] || echo '[]' > "$f"
    jq --argjson id "$n" --arg sha "$2" --arg st "$3" --arg c "$4" \
        '. + [{databaseId: $id, headSha: $sha, status: $st, conclusion: $c,
               url: "https://push/\($id)", createdAt: "2026-11-01T00:00:\($id | tostring | if length < 2 then "0" + . else . end)Z"}]' \
        "$f" > "$f.new" && mv "$f.new" "$f"
    jq -n --arg sha "$2" --arg c "$4" --arg u "$5" --argjson id "$n" \
        '{headSha: $sha, conclusion: $c, url: "https://push/\($id)", status: "completed",
          jobs: [{name: "changes", conclusion: "success"}, {name: "unit-tests", conclusion: $u}]}' \
        > "$work/view/$n.json"
}

pushrun g-head      "$C3" completed success success
pushrun g-edge      "$T"  completed success success
pushrun g-edge      "$C1" completed cancelled cancelled
pushrun g-edge      "$C2" completed success skipped
pushrun g-edge      "$C3" completed success skipped
pushrun g-older     "$C1" completed success success
pushrun g-older     "$C3" completed success skipped
pushrun g-older-red "$C1" completed failure failure
pushrun g-older-red "$C3" completed success skipped
pushrun g-none      "$C3" completed success skipped
pushrun g-running   "$C3" in_progress "" ""
pushrun g-cancelled "$C3" completed cancelled cancelled
pushrun g-red       "$C3" completed failure failure
pushrun docsonly    "$D"  completed success skipped
pushrun green       "$C3" completed success success
pushrun busy        "$C3" completed success success
pushrun red         "$C3" completed failure failure
pushrun pending     "$C3" in_progress "" ""
echo '[{"headSha":"'"$C3"'","status":"in_progress","displayTitle":"Release busy","url":"https://runs/busy"}]' \
    > "$work/dispatch/busy.json"
echo '{"isDraft":true}' > "$work/release/v1.0.1.json"
echo '{"isDraft":false}' > "$work/release/v1.0.0.json"
echo '{"headSha":"'"$C3"'","status":"completed","conclusion":"success","url":"https://runs/42"}' > "$work/view/42.json"

cat > "$work/bin/gh" <<STUB
#!/usr/bin/env bash
# Serves the recorded runs; applies --jq as gh does (raw output).
echo "gh \$*" >> "$work/gh.log"
if [ "\$1" = api ]; then sub=api; shift; else sub="\$1 \$2"; shift 2; fi
pos=""; b=""; ev=""; jqx=""
while [ \$# -gt 0 ]; do
    case "\$1" in
        --branch) b="\$2"; shift 2 ;;
        --event) ev="\$2"; shift 2 ;;
        --jq) jqx="\$2"; shift 2 ;;
        -R|--repo|--workflow|--json|--limit|--commit|-f|-F|-X) shift 2 ;;
        *) [ -z "\$pos" ] && pos="\$1"; shift ;;
    esac
done
case "\$sub" in
  "run list")
    if [ "\$ev" = push ]; then f="$work/runs/\$b.json"; else f="$work/dispatch/\$b.json"; fi
    data="\$(cat "\$f" 2>/dev/null || echo '[]')" ;;
  "run view") data="\$(cat "$work/view/\$pos.json")" || exit 1 ;;
  "release view") data="\$(cat "$work/release/\$pos.json" 2>/dev/null)" || exit 1 ;;
  api)
    echo '{"workflow_run_id":42,"run_url":"x","html_url":"https://runs/42"}'; exit 0 ;;
  *) echo "unexpected gh \$sub \$*" >&2; exit 1 ;;
esac
if [ -n "\$jqx" ]; then jq -r "\$jqx" <<<"\$data"; else echo "\$data"; fi
STUB
chmod +x "$work/bin/gh"
export PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r

# --- ci-gate.sh ------------------------------------------------------------------------
gate() { ( cd "$work/clone" && bash "$here/ci-gate.sh" "$1" "origin/$1" ) | cut -f1; }
[ "$(gate g-head)" = passed ] || fail "gate: the head's own run tested it"
[ "$(gate g-edge)" = untested ] || fail "gate: a server change whose run was cancelled is untested ($(gate g-edge))"
[ "$(gate g-older)" = passed ] || fail "gate: tested at c1, no server change since"
[ "$(gate g-older-red)" = failed ] || fail "gate: the newest tested run failed"
[ "$(gate g-none)" = untested ] || fail "gate: server changed since the tag, never tested"
[ "$(gate docsonly)" = passed ] || fail "gate: nothing server-side changed since the tag"
[ "$(gate g-running)" = running ] || fail "gate: running"
[ "$(gate g-missing)" = missing ] || fail "gate: missing"
[ "$(gate g-cancelled)" = cancelled ] || fail "gate: cancelled"
[ "$(gate g-red)" = failed ] || fail "gate: failed"

# --- nightly.sh ----------------------------------------------------------------------------
run() {
    : > "$work/gh.log"
    ( cd "$work/clone" && POLL_SECONDS=0 GITHUB_STEP_SUMMARY="$work/summary" BRANCHES="$1" \
        bash "$here/nightly.sh" ) > "$work/out" 2>&1
}
dispatches() { grep -c 'dispatches' "$work/gh.log" || true; }

run "missing old tagged pending g-missing g-cancelled g-edge busy" \
    || fail "waiting branches must not fail the run: $(cat "$work/out")"
grep -q '^missing: skipped: no such branch' "$work/out" || fail "missing branch"
grep -q '^old: skipped: its ci.yml predates' "$work/out" || fail "an old ci.yml must be skipped"
grep -q '^tagged: skipped: .* already released as v1.0.0' "$work/out" || fail "a tagged head"
grep -q '^pending: waiting: .* is running' "$work/out" || fail "CI still running"
grep -q '^g-missing: waiting: .* is missing' "$work/out" || fail "no push run"
grep -q '^g-cancelled: waiting: .* is cancelled' "$work/out" || fail "a cancelled push run"
grep -q '^g-edge: waiting: .* is untested' "$work/out" || fail "untested server code waits"
grep -q '^busy: running: .*https://runs/busy' "$work/out" || fail "a release run already running"
[ "$(dispatches)" = 0 ] || fail "nothing above may be dispatched"
# shellcheck disable=SC2016 # literal backticks
grep -q '| `old` | skipped |' "$work/summary" || fail "summary row"

if run "red"; then fail "a failed push run must fail the nightly run"; fi
grep -q '^red: \*\*failed\*\*: .*https://push/' "$work/out" || fail "failed push run reported"
[ "$(dispatches)" = 0 ] || fail "a failed push run is not released"

if run "drafted"; then fail "a draft release must fail the nightly run"; fi
grep -q '^drafted: \*\*failed\*\*: v1.0.1 is still a draft.*release-artifacts.yml --ref drafted -f tag=v1.0.1' "$work/out" \
    || fail "draft reported: $(cat "$work/out")"

run "green" || fail "green: $(cat "$work/out")"
[ "$(dispatches)" = 1 ] || fail "green is dispatched"
grep -q 'ref=green -f inputs\[release\]=true -F return_run_details=true' "$work/gh.log" \
    || fail "dispatch inputs: $(cat "$work/gh.log")"
grep -q '^green: passed: nothing to release: https://runs/42' "$work/out" || fail "green result: $(cat "$work/out")"

echo "nightly.test: ok"
