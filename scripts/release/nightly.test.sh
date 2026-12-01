#!/usr/bin/env bash
# Runs ci-gate.sh and nightly.sh against a local clone and a stub gh, so no
# network.
# shellcheck disable=SC2016 # patterns match literal backticks
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "nightly.test: $*" >&2; exit 1; }

# --- a repository -------------------------------------------------------------------
#
#   v1.0.0 (and every package's first tag)
#     ├─ C1 server change ─ C2 docs ─ C3 docs        (beta, and the g-* branches)
#     ├─ D docs only                                  (docsonly)
#     └─ P1 oauth-client change ─ P2 docs             (p-* branches)
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
git init -q -b beta "$work/origin"
(
    cd "$work/origin"
    mkdir -p .github/workflows src docs packages/oauth-client
    echo "name: CI" > .github/workflows/ci.yml
    echo a > src/a
    echo a > packages/oauth-client/a
    echo a > docs/a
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
            oauth-client:
              - 'packages/oauth-client/**'
            oauth-client-browser:
              - 'packages/oauth-client/**'
              - 'packages/oauth-client-browser/**'
            oauth-client-node:
              - 'packages/oauth-client/**'
              - 'packages/oauth-client-node/**'
            lex-agent:
              - 'packages/oauth-client/**'
              - 'packages/lex-agent/**'
            nsid:
              - 'packages/nsid/**'
            moved-docs:
              - 'docs/**'
YML
    git commit -qam "nightly ci"
    git tag v1.0.0
    for p in oauth-client oauth-client-browser oauth-client-node lex-agent nsid; do
        git tag "@happyview/$p-v1.0.0"
    done
    git branch tagged                                # head released as v1.0.0
    for b in drafted drafted-busy relerr; do
        git checkout -q -b "$b" beta
        git commit -q --allow-empty -m "$b"
        git tag "v1.0.1-$b"                          # a release still a draft (or unreadable)
    done
    git checkout -q beta
    echo b > src/a && git commit -qam "C1: server"
    echo b > docs/a && git commit -qam "C2: docs"
    echo c > docs/a && git commit -qam "C3: docs"
    git checkout -q -b docsonly v1.0.0
    echo d > docs/a && git commit -qam "D: docs only"
    git checkout -q -b p-base v1.0.0
    echo b > packages/oauth-client/a && git commit -qam "P1: oauth-client"
    echo e > docs/a && git commit -qam "P2: docs"
    git checkout -q beta
    for b in g-head g-edge g-older g-older-red g-none g-running g-missing g-cancelled g-red \
             g-cancelled-pass g-cancelled-partial g-other-fail apierr \
             flaky notfound g-deep jobs502 jobs404 \
             green gcancel red pending busy; do
        git branch "$b" beta
    done
    for b in p-untested p-ok; do git branch "$b" p-base; done
)
git clone -q "$work/origin" "$work/clone"
rev() { git -C "$work/clone" rev-parse "$1"; }
T="$(rev v1.0.0)"; C1="$(rev beta~2)"; C2="$(rev beta~1)"; C3="$(rev beta)"
D="$(rev origin/docsonly)"; P1="$(rev origin/p-base~1)"; P2="$(rev origin/p-base)"

# --- recorded runs ----------------------------------------------------------------------
mkdir -p "$work/runs" "$work/jobs" "$work/view" "$work/release" "$work/dispatch" "$work/bin"
n=100
SERVER_JOBS="unit-tests e2e-tests e2e-tests-sqlite lua-differential frontend playwright lint portability_(x86_64)"
PACKAGE_JOBS="test-oauth-client test-oauth-client-browser test-oauth-client-node test-lex-agent test-nsid"
# pushrun <branch> <sha> <status> <conclusion> <server jobs> [job=conclusion ...]; oldest first
pushrun() {
    local b="$1" sha="$2" st="$3" c="$4" srv="$5" j
    shift 5
    n=$((n + 1))
    [ -f "$work/runs/$b" ] || : > "$work/runs/$b"
    # A run's check suite is its id plus 1000, so a mix-up of the two fails.
    printf '{"id":%s,"head_sha":"%s","status":"%s","conclusion":%s,"html_url":"https://push/%s","check_suite_id":%s}\n' \
        "$n" "$sha" "$st" "$( [ -n "$c" ] && echo "\"$c\"" || echo null)" "$n" "$((n + 1000))" >> "$work/runs/$b"
    {
        echo "success	changes"
        echo "${c:-}	coverage"
        for j in $SERVER_JOBS; do echo "$srv	${j//_/ }"; done
        for j in $PACKAGE_JOBS; do echo "skipped	$j"; done
    } > "$work/jobs/$n"
    for j in "$@"; do                                # overrides, job=conclusion
        awk -F'\t' -v OFS='\t' -v n="${j%%=*}" -v c="${j#*=}" '$2 == n { $1 = c } { print }' \
            "$work/jobs/$n" > "$work/jobs/$n.new" && mv "$work/jobs/$n.new" "$work/jobs/$n"
    done
}

pushrun g-head      "$C3" completed success success
pushrun g-edge      "$T"  completed success success
pushrun g-edge      "$C1" completed cancelled cancelled
pushrun g-edge      "$C2" completed success skipped
pushrun g-edge      "$C3" completed success skipped
pushrun g-older     "$C1" completed success success
pushrun g-older     "$C3" completed success skipped
pushrun g-older-red "$C1" completed failure success unit-tests=failure
pushrun g-older-red "$C3" completed success skipped
pushrun g-none      "$C3" completed success skipped
pushrun g-running   "$C3" in_progress "" ""
pushrun g-cancelled "$C3" completed cancelled cancelled
pushrun g-red       "$C3" completed failure failure
pushrun g-cancelled-pass    "$C1" completed cancelled success   # every server job finished green
pushrun g-cancelled-pass    "$C3" completed success skipped
pushrun g-cancelled-partial "$C1" completed cancelled success e2e-tests=cancelled
pushrun g-cancelled-partial "$C3" completed success skipped
pushrun g-other-fail "$C1" completed failure success coverage=failure
pushrun g-other-fail "$C3" completed success skipped
pushrun docsonly    "$D"  completed success skipped
pushrun p-untested  "$P1" completed cancelled skipped test-oauth-client=cancelled
pushrun p-untested  "$P2" completed success skipped
pushrun p-ok        "$P1" completed success skipped test-oauth-client=success test-oauth-client-browser=success \
    test-oauth-client-node=success test-lex-agent=success
pushrun p-ok        "$P2" completed success skipped
for b in green gcancel busy; do pushrun "$b" "$C3" completed success success; done
pushrun red         "$C3" completed failure failure
pushrun flaky       "$C3" completed success success; FLAKY_RUN=$n
pushrun jobs502     "$C3" completed success success; JOBS502_RUN=$n
pushrun jobs404     "$C3" completed success success; JOBS404_RUN=$n
pushrun g-deep      "$T"  completed success success  # older than the tag's newest run: never read
pushrun g-deep      "$T"  completed cancelled cancelled
pushrun g-deep      "$C3" completed success skipped
pushrun pending     "$C3" in_progress "" ""
for b in drafted drafted-busy; do
    echo "{\"headSha\":\"$(rev "origin/$b")\",\"status\":\"completed\",\"displayTitle\":\"Release $b\",\"url\":\"https://runs/old\"}" \
        > "$work/dispatch/$b"
done
echo "{\"headSha\":\"$(rev origin/drafted-busy)\",\"status\":\"in_progress\",\"displayTitle\":\"Release drafted-busy\",\"url\":\"https://runs/drafted-busy\"}" \
    >> "$work/dispatch/drafted-busy"
echo "{\"headSha\":\"$C3\",\"status\":\"in_progress\",\"displayTitle\":\"Release busy\",\"url\":\"https://runs/busy\"}" > "$work/dispatch/busy"
echo "{\"headSha\":\"$C3\",\"status\":\"in_progress\",\"displayTitle\":\"CI\",\"url\":\"https://runs/plain\"}" > "$work/dispatch/green"
for b in drafted drafted-busy; do echo '{"isDraft":true}' > "$work/release/v1.0.1-$b"; done
echo '{"isDraft":false}' > "$work/release/v1.0.0"
echo '{"status":"completed","conclusion":"success","headSha":"'"$C3"'"}' > "$work/view/42"
echo '{"status":"completed","conclusion":"cancelled","headSha":"'"$C3"'"}' > "$work/view/43"

cat > "$work/bin/gh" <<STUB
#!/usr/bin/env bash
# Serves the recorded runs, PAGE_SIZE to a page; applies --jq as gh does.
echo "gh \$*" >> "$work/gh.log"
w="$work"
jqx=""; pos=""; b=""; ev=""; ref=""; prev=""
for a in "\$@"; do
    case "\$prev" in
        --jq) jqx="\$a" ;; --branch) b="\$a" ;; --event) ev="\$a" ;;
        -f) case "\$a" in ref=*) ref="\${a#ref=}" ;; esac ;;
    esac
    prev="\$a"
done
out() { if [ -n "\$jqx" ]; then jq -r "\$jqx"; else cat; fi; }
# flaky <key>: fails the first two calls for <key>, as a dropped stream or a
# 502 would, then succeeds.
flaky() { local f="\$w/flaky.\$1" c; c=\$(cat "\$f" 2>/dev/null || echo 0); echo \$((c + 1)) > "\$f"; [ "\$c" -ge 2 ]; }
case "\$1 \$2" in
  "api repos/o/r/actions/workflows/ci.yml/runs?"*)
    q="\${2#*\?}"; b="\${q#branch=}"; b="\${b%%&*}"; page="\${q##*page=}"
    [ "\$b" = apierr ] && { echo "HTTP 502: Bad Gateway" >&2; exit 1; }
    [ "\$b" = notfound ] && { echo "HTTP 404: Not Found" >&2; exit 1; }
    if [ "\$b" = flaky ] && ! flaky "list.\$page"; then
      echo "stream error: stream ID 5; CANCEL; received from peer" >&2; exit 1
    fi
    size="\${PAGE_SIZE:-100}"
    { [ -f "\$w/runs/\$b" ] && cat "\$w/runs/\$b"; true; } | jq -s --argjson p "\$page" --argjson n "\$size" \
        '{workflow_runs: (reverse | .[(\$p - 1) * \$n : \$p * \$n])}' | out ;;
  "api -X")
    id=42; [ "\$ref" = gcancel ] && id=43
    echo "{\"workflow_run_id\":\$id,\"html_url\":\"https://runs/\$id\"}" ;;
  "run list")
    { [ -f "\$w/dispatch/\$b" ] && cat "\$w/dispatch/\$b"; true; } | jq -s . | out ;;
  "api --paginate")
    # a check suite's check runs: the jobs of run <suite - 1000>
    case "\$3" in
      repos/o/r/check-suites/*/check-runs\?filter=latest\&per_page=100) ;;
      *) echo "unexpected gh \$*" >&2; exit 1 ;;
    esac
    run="\${3#repos/o/r/check-suites/}"; run=\$(( \${run%%/*} - 1000 ))
    if [ "\$run" = "$FLAKY_RUN" ] && ! flaky checks; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
    [ "\$run" = "$JOBS502_RUN" ] && { echo "HTTP 502: Server Error" >&2; exit 1; }
    [ "\$run" = "$JOBS404_RUN" ] && { echo "HTTP 404: Not Found" >&2; exit 1; }
    jq -R -s '{check_runs: [split("\n")[] | select(length > 0) | split("\t") | {conclusion: .[0], name: .[1]}]}' "\$w/jobs/\$run" | out ;;
  "run view")
    # only nightly.sh's poll of a release run; never a run's jobs
    case " \$* " in *" --json jobs "*) echo "the jobs API is not used (HAP-589): gh \$*" >&2; exit 1 ;; esac
    out < "\$w/view/\$3" ;;
  "release view")
    [ -f "\$w/release/\$3" ] || { echo "HTTP 502" >&2; exit 1; }
    out < "\$w/release/\$3" ;;
  *) echo "unexpected gh \$*" >&2; exit 1 ;;
esac
STUB
chmod +x "$work/bin/gh"
export PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r PAGE_SIZE=2 GH_READ_DELAYS="0 0 0"

# --- ci-gate.sh ------------------------------------------------------------------------
gate() { ( cd "$work/clone" && bash "$here/ci-gate.sh" "$1" "origin/$1" ) | awk -F'\t' -v w="$2" '$1 == w { print $2 }'; }
expect() { # <branch> <part> <state> <why>
    local got
    got="$(gate "$1" "$2")"
    [ "$got" = "$3" ] || fail "gate $1 $2: want $3, got '${got}': $4"
}
expect g-head head passed "the head's own run passed"
expect g-head server passed "the head's own run tested the server"
expect g-head oauth-client unchanged "nothing of oauth-client changed since its tag"
expect g-edge server untested "a server change whose run was cancelled (found on page 2)"
expect g-older server passed "tested at C1, no server change since"
expect g-older-red server failed "the newest complete server test failed"
expect g-none server untested "server changed since the tag, never tested"
expect docsonly server unchanged "nothing server-side changed since the tag"
expect g-running head running "head run in progress"
expect g-missing head missing "no head run"
expect g-cancelled head cancelled "head run cancelled"
expect g-red head failed "head run failed"
expect g-cancelled-pass server passed "a cancelled run whose server jobs all passed counts"
expect g-cancelled-partial server untested "a cancelled run with a cancelled server job does not count, nor fail"
expect g-other-fail server passed "a failure outside the server jobs does not fail the server"
expect p-untested oauth-client untested "an oauth-client change whose tests were cancelled"
expect p-untested oauth-client-browser untested "oauth-client-browser covers oauth-client's files"
expect p-untested server unchanged "the server did not change"
expect p-ok oauth-client passed "oauth-client tested green"
expect p-ok nsid unchanged "nsid did not change"
[ "$(gate g-running server)" = "" ] || fail "no part lines unless the head passed"
if ( cd "$work/clone" && bash "$here/ci-gate.sh" apierr origin/apierr ) >/dev/null 2>"$work/err"; then
    fail "an API error must fail ci-gate.sh"
fi
grep -q 'try 4 of 4 failed: HTTP 502' "$work/err" || fail "the last try's error names the status: $(cat "$work/err")"
grep -q 'could not read the push runs of apierr.*try again later' "$work/err" || fail "the gate says what it could not read: $(cat "$work/err")"

# A dropped stream on the run list and a 502 on the jobs, twice each, are
# retried; a 404 is not.
: > "$work/gh.log"
got="$(cd "$work/clone" && bash "$here/ci-gate.sh" flaky origin/flaky 2>/dev/null | cut -f1,2 | paste -sd' ' -)" \
    || fail "two failed reads, then a good one, must not fail ci-gate.sh"
case " $got " in *" head	passed "*" server	passed "*) ;; *) fail "flaky: $got" ;; esac
[ "$(grep -c 'branch=flaky' "$work/gh.log")" = 3 ] || fail "the run list read three times: $(cat "$work/gh.log")"
[ "$(grep -c "check-suites/$((FLAKY_RUN + 1000))/check-runs" "$work/gh.log")" = 3 ] || fail "the jobs read three times: $(cat "$work/gh.log")"
: > "$work/gh.log"
if ( cd "$work/clone" && bash "$here/ci-gate.sh" notfound origin/notfound ) >/dev/null 2>&1; then
    fail "a 404 must fail ci-gate.sh"
fi
[ "$(grep -c 'branch=notfound' "$work/gh.log")" = 1 ] || fail "a 404 is not retried: $(cat "$work/gh.log")"

# Exit codes: 3 when GitHub kept failing (try again later), 2 when it refused.
gate_rc() { ( cd "$work/clone" && bash "$here/ci-gate.sh" "$1" "origin/$1" ) >/dev/null 2>"$work/err" && echo 0 || echo $?; }
[ "$(gate_rc apierr)" = 3 ] || fail "a 502 on every try of the run list exits 3"
[ "$(gate_rc jobs502)" = 3 ] || fail "a 502 on every try of a run's jobs exits 3"
grep -q "could not read the jobs of run $JOBS502_RUN (check suite $((JOBS502_RUN + 1000))).*try again later" "$work/err" \
    || fail "the gate names the run and says to try again later: $(cat "$work/err")"
[ "$(gate_rc notfound)" = 2 ] || fail "a 404 on the run list exits 2"
[ "$(gate_rc jobs404)" = 2 ] || fail "a 404 on a run's jobs exits 2"
if grep -q 'try again later' "$work/err"; then fail "a 404 is not something to try again later: $(cat "$work/err")"; fi

# gh_read itself: what is tried again, and what is not.
tries() { # <gh's error>: how many times gh_read calls a gh that always fails with it
    # shellcheck source=scripts/release/gh-read.sh
    ( . "$here/gh-read.sh"
      : > "$work/tries"
      # shellcheck disable=SC2329 # called by gh_read
      gh() { echo x >> "$work/tries"; echo "$GH_ERR" >&2; return 1; }
      GH_ERR="$1" gh_read api x 2>/dev/null || true
      wc -l < "$work/tries" | tr -d ' ' )
}
status() { # <gh's error>: gh_read's status once it gives up
    # shellcheck source=scripts/release/gh-read.sh
    ( . "$here/gh-read.sh"
      # shellcheck disable=SC2329 # called by gh_read
      gh() { echo "$GH_ERR" >&2; return 1; }
      GH_ERR="$1" gh_read api x 2>/dev/null && echo 0 || echo $? )
}
[ "$(status 'HTTP 502: Bad Gateway')" = 3 ] || fail "a 502 on every try returns 3"
[ "$(status 'stream error: stream ID 5; CANCEL; received from peer')" = 3 ] || fail "a dropped stream on every try returns 3"
[ "$(status 'HTTP 404: Not Found')" = 1 ] || fail "a 404 returns 1"
[ "$(tries 'HTTP 502: Bad Gateway')" = 4 ] || fail "a 502 is tried four times"
[ "$(tries 'HTTP 429: Too Many Requests')" = 4 ] || fail "a 429 is tried four times"
[ "$(tries 'HTTP 403: API rate limit exceeded for installation')" = 4 ] || fail "a rate-limit 403 is tried four times"
[ "$(tries 'HTTP 403: Resource not accessible by integration')" = 1 ] || fail "any other 403 is tried once"
[ "$(tries 'release not found')" = 1 ] || fail "a missing release is tried once"
[ "$(tries 'stream error: stream ID 5; CANCEL; received from peer')" = 4 ] || fail "a dropped stream is tried four times"

# Reading stops at the tag's own run: the older run on page 2 is never read.
: > "$work/gh.log"
expect g-deep server untested "the tag's run was cancelled, and older runs do not count"
if grep -q 'branch=g-deep.*page=2' "$work/gh.log"; then fail "read past the tag's run: $(cat "$work/gh.log")"; fi

# --- nightly.sh ----------------------------------------------------------------------------
run() { # <branches> [dry run: true]
    : > "$work/gh.log"; : > "$work/summary"
    ( cd "$work/clone" && POLL_SECONDS=0 GITHUB_STEP_SUMMARY="$work/summary" BRANCHES="$1" DRY_RUN="${2:-false}" \
        bash "$here/nightly.sh" ) > "$work/out" 2>&1
}
dispatches() { grep -c 'dispatches' "$work/gh.log" || true; }
says() { grep -q "$1" "$work/out" || fail "$2: $(cat "$work/out")"; }

run "missing old tagged pending g-missing g-cancelled g-edge busy drafted-busy p-untested" \
    || fail "waiting branches must not fail the run: $(cat "$work/out")"
says '^missing: skipped: no such branch' "missing branch"
says '^old: skipped: its ci.yml predates' "an old ci.yml must be skipped"
says '^tagged: skipped: .* already released as v1.0.0' "a tagged head"
says '^pending: waiting: .* is running' "CI still running"
says '^g-missing: waiting: .* is missing' "no push run"
says '^g-cancelled: waiting: .* is cancelled' "a cancelled push run"
says '^g-edge: waiting: `server` changed after' "untested server code waits"
says '^busy: running: .*https://runs/busy' "a release run already running"
says '^drafted-busy: running: .*https://runs/drafted-busy' "a draft whose release run still runs is not failed"
says '^p-untested: waiting: `oauth-client` changed' "untested package waits"
grep -q '| `old` | skipped |' "$work/summary" || fail "summary row"
[ "$(dispatches)" = 0 ] || fail "nothing above may be dispatched: nothing passed that changed"

if run "red"; then fail "a failed push run must fail the nightly run"; fi
says '^red: \*\*failed\*\*: the push run .*https://push/' "failed push run reported"
[ "$(dispatches)" = 0 ] || fail "a failed push run is not released"

if run "drafted"; then fail "a draft release must fail the nightly run"; fi
says '^drafted: \*\*failed\*\*: v1.0.1-drafted is still a draft.*--ref drafted -f tag=v1.0.1-drafted' "draft reported"

if run "relerr"; then fail "an unreadable release must fail the nightly run"; fi
says '^relerr: \*\*error\*\*' "a release that cannot be read is an error, not released"

if run "apierr green"; then fail "an API error must fail the nightly run"; fi
says '^apierr: \*\*error\*\*: GitHub.s API failed every try.*try again later' "API error reported, as GitHub's"
says '^green: passed: no server version' "the other branches still run after an API error"
grep -q '| `apierr` | \*\*error\*\* |' "$work/summary" || fail "the summary is written after an error"

if run "g-older-red"; then fail "a failed server test must fail the nightly run"; fi
says '^g-older-red: \*\*failed\*\*: `server`' "failed part reported"

if run "jobs404"; then fail "a refused read must fail the nightly run"; fi
says '^jobs404: \*\*error\*\*: a GitHub API call failed' "a refused read is a plain error"
if grep -q 'try again later' "$work/out"; then fail "a 404 is not something to try again later: $(cat "$work/out")"; fi

rm -f "$work"/flaky.*
run "flaky" || fail "two failed reads, then a good one, must not fail the nightly run: $(cat "$work/out")"
[ "$(dispatches)" = 1 ] || fail "flaky is dispatched once its reads go through"
says 'try 2 of 4 failed: stream error' "the failed tries are logged"

run "green" || fail "green: $(cat "$work/out")"
[ "$(dispatches)" = 1 ] || fail "green is dispatched (a plain CI dispatch is not a release run)"
grep -q 'ref=green -f inputs\[release\]=true -F return_run_details=true' "$work/gh.log" \
    || fail "dispatch inputs: $(cat "$work/gh.log")"

run "green" true || fail "dry run: $(cat "$work/out")"
[ "$(dispatches)" = 0 ] || fail "a dry run dispatches nothing: $(cat "$work/gh.log")"
says '^green: would release: dry run' "a dry run says what it would release"
if run "red" true; then fail "a dry run still fails on a failed push run"; fi

if run "gcancel"; then fail "a cancelled release run must fail the nightly run"; fi
says '^gcancel: \*\*failed\*\*: the release run was cancelled' "a cancelled release run is reported as such"

echo "nightly.test: ok"
