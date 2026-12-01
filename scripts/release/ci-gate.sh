#!/usr/bin/env bash
# Says whether a branch head passed CI, and which of its parts may be
# released without testing them again (HAP-552). Run from a clone with the
# branch's history and tags:
#
#   scripts/release/ci-gate.sh <branch> <sha>
#
# Prints tab-separated lines, `<what>\t<state>\t<url>`, and exits 0 unless
# it cannot ask GitHub or git. Both checks read push runs of ci.yml on
# <branch>. Exit 3 means GitHub kept failing a read (a 5xx or a dropped
# stream, every try), so the same command is likely to work later; 2 means
# GitHub refused a read (a 4xx); 1 is anything else.
#
# 1. `head`: the newest push run for <sha>. Only its overall conclusion
#    counts, so a job its path filter skipped passes only because the run as
#    a whole succeeded.
#
#      passed     completed, conclusion success
#      running    queued or in progress
#      missing    no push run (a [skip ci] commit, say)
#      cancelled  cancelled
#      failed     any other conclusion
#
#    Anything but `passed` ends the output there.
#
# 2. One line per releasable part (the `server` filter and each SDK
#    package's filter in <sha>'s ci.yml): whether its code at <sha> was
#    tested. A newer push cancels the older push's run, and the newer run
#    tests only what the newer push changed, so a change in a cancelled push
#    can reach a head whose own run skipped that part's tests. Among the push
#    runs for commits since the part's last release tag, the newest one in
#    which the part's test jobs all ran is the one that counts: its test jobs
#    must have passed, and none of the part's paths may have changed between
#    its commit and <sha>. Only those jobs count, so a failure elsewhere in
#    that run (coverage, say) does not block the part.
#
#      passed     changed since its tag, and tested green
#      unchanged  nothing of it changed since its tag: nothing to release
#      failed     its newest complete test failed
#      untested   it changed after its newest complete test, or since its
#                 tag with no complete test at all
#
# A part's jobs "all ran" when none was skipped, cancelled or missing; a run
# cancelled partway through therefore never counts, whatever its finished
# jobs say.
#
# Runs are read newest first, and a part stops reading at the push run of
# its tag's commit: anything older tested code from before the tag. Runs cut
# off that way are passed over, never counted, so the cutoff can turn a part
# `untested` but never `passed`. If the tag's commit has several push runs,
# only the newest is read: when that one is incomplete and an older one
# failed, the part reads `untested` rather than `failed`. Neither releases.
#
# A run's job results are read from its check suite's check runs, not from
# the Actions jobs API (`gh run view --json jobs`). Both list the same names
# and conclusions, but the jobs API also loads every job's steps, and for
# some of this repository's runs it takes ten seconds or more and GitHub
# answers 502, on every try (HAP-589). The check runs come back in about a
# second.
#
# Each GitHub read is tried up to four times (gh-read.sh), and only a read
# that fails every time stops the gate.
#
# Env: GITHUB_REPOSITORY (owner/repo), GH_TOKEN (actions: read, checks: read),
# CI_GATE_MAX_PAGES (5: push runs are read 100 at a time, newest first).
set -euo pipefail

# shellcheck source=scripts/release/gh-read.sh
. "$(cd "$(dirname "$0")" && pwd)/gh-read.sh"

repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be owner/repo}"
branch="${1:?usage: ci-gate.sh <branch> <sha>}"
sha="${2:?usage: ci-gate.sh <branch> <sha>}"
sha="$(git rev-parse "$sha^{commit}")"
max_pages="${CI_GATE_MAX_PAGES:-5}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# read_failed <gh_read's status> <what>: says what could not be read, and
# exits 3 if GitHub is the trouble, 2 otherwise. `exit`, since a caller's
# `||` would otherwise switch `set -e` off and carry on.
read_failed() {
    if [ "$1" = 3 ]; then
        echo "ci-gate: could not read $2: GitHub's API failed every try (see the errors above). That is GitHub, not this commit: try again later." >&2
        exit 3
    fi
    echo "ci-gate: could not read $2: GitHub refused the read (see the error above)." >&2
    exit 2
}

# part | filter in ci.yml | its last release tag | its test jobs (a trailing
# `*` matches a matrix job's name prefix)
parts='server|server|v[0-9]*|unit-tests e2e-tests e2e-tests-sqlite lua-differential frontend playwright lint portability*
oauth-client|oauth-client|@happyview/oauth-client-v[0-9]*|test-oauth-client
oauth-client-browser|oauth-client-browser|@happyview/oauth-client-browser-v[0-9]*|test-oauth-client-browser
oauth-client-node|oauth-client-node|@happyview/oauth-client-node-v[0-9]*|test-oauth-client-node
lex-agent|lex-agent|@happyview/lex-agent-v[0-9]*|test-lex-agent
nsid|nsid|@happyview/nsid-v[0-9]*|test-nsid'

# --- push runs, newest first, one page at a time -------------------------------------
# One per line, `id|sha|status|conclusion|url|check suite id`: `|`, not a
# tab, since `read` folds the empty conclusion of a run in progress into the
# next field.
: > "$work/runs"
pages=0
more_runs() {
    [ "$pages" -lt "$max_pages" ] || return 1
    pages=$((pages + 1))
    local page rc=0
    # An API error ends the script here (read_failed), rather than reading as
    # "no more runs".
    page="$(gh_read api "repos/$repo/actions/workflows/ci.yml/runs?branch=$branch&event=push&per_page=100&page=$pages" \
        --jq '.workflow_runs[] | [(.id | tostring), .head_sha, .status, (.conclusion // ""), .html_url, (.check_suite_id | tostring)] | join("|")')" \
        || rc=$?
    [ "$rc" = 0 ] || read_failed "$rc" "the push runs of $branch (page $pages)"
    [ -n "$page" ] || { pages="$max_pages"; return 1; }
    printf '%s\n' "$page" >> "$work/runs"
}

# --- 1. the head's own push run ------------------------------------------------------
head_line=""
while :; do
    head_line="$(awk -F'|' -v s="$sha" '$2 == s { print; exit }' "$work/runs")"
    [ -n "$head_line" ] && break
    more_runs || break
done
if [ -z "$head_line" ]; then
    printf 'head\tmissing\t\n'
    exit 0
fi
IFS='|' read -r _ _ status conclusion url _ <<<"$head_line"
if [ "$status" != completed ]; then
    printf 'head\trunning\t%s\n' "$url"
    exit 0
fi
case "$conclusion" in
    success) printf 'head\tpassed\t%s\n' "$url" ;;
    cancelled) printf 'head\tcancelled\t%s\n' "$url"; exit 0 ;;
    *) printf 'head\tfailed\t%s\n' "$url"; exit 0 ;;
esac

# --- 2. each part's code at the head was tested -----------------------------------------
ci="$(git show "$sha:.github/workflows/ci.yml")"
globs() { # <filter>: its globs, from the ci.yml being released
    awk -v want="            $1:" '
        $0 == want { f = 1; next }
        f && /^            [a-z-]+:$/ { exit }
        f && /^ *- / { sub(/^ *- */, ""); gsub(/^'\''|'\''$/, ""); print }' <<<"$ci"
}
changed() { # <part> <from> <to>
    local spec=()
    while IFS= read -r g; do spec+=(":(glob)$g"); done < "$work/$1.globs"
    [ -n "$(git diff --name-only "$2" "$3" -- "${spec[@]}")" ]
}
# job conclusions of a run, "<conclusion>\t<name>", fetched once per run:
# the latest check run of each job in the run's check suite (a re-run's
# jobs replace the first attempt's). Fetched outside judge(): a failure
# inside its command substitution would not stop the script.
fetch_jobs() { # <run id> <check suite id>
    local rc=0
    [ -f "$work/jobs.$1" ] && return 0
    gh_read api --paginate "repos/$repo/check-suites/$2/check-runs?filter=latest&per_page=100" \
        --jq '.check_runs[] | "\(.conclusion // "")\t\(.name)"' > "$work/jobs.tmp" \
        || rc=$?
    [ "$rc" = 0 ] || read_failed "$rc" "the jobs of run $1 (check suite $2)"
    mv "$work/jobs.tmp" "$work/jobs.$1"
}
jobs_of() { cat "$work/jobs.$1"; }
# pass, fail or incomplete: the part's test jobs in a run
judge() { # <run id> <jobs>
    local jobs="$2" verdict=pass j c
    for j in $jobs; do
        if [ "${j%\*}" != "$j" ]; then
            c="$(jobs_of "$1" | awk -F'\t' -v p="${j%\*} (" 'index($2, p) == 1 { print $1 }' | sort -u)"
        else
            c="$(jobs_of "$1" | awk -F'\t' -v n="$j" '$2 == n { print $1 }' | sort -u)"
        fi
        case "$c" in
            success) ;;
            *failure*) verdict=fail ;;
            *) echo incomplete; return ;;
        esac
    done
    echo "$verdict"
}

pending=()
while IFS='|' read -r part filter tagglob jobs; do
    globs "$filter" > "$work/$part.globs"
    [ -s "$work/$part.globs" ] || { echo "ci-gate: no $filter filter in $sha's ci.yml" >&2; exit 1; }
    if tag="$(git describe --tags --abbrev=0 --match "$tagglob" "$sha" 2>/dev/null)"; then
        base="$(git rev-parse "$tag^{commit}")"
        { git rev-list "$base..$sha"; echo "$base"; } > "$work/$part.since"
    else
        base="$(git rev-list --max-parents=0 "$sha" | tail -n 1)"
        git rev-list "$sha" > "$work/$part.since"
    fi
    if ! changed "$part" "$base" "$sha"; then
        printf '%s\tunchanged\t%s\n' "$part" "$url"
        continue
    fi
    echo "$base" > "$work/$part.base"
    echo "$jobs" > "$work/$part.jobs"
    pending+=("$part")
done <<<"$parts"

seen=0
while [ ${#pending[@]} -gt 0 ]; do
    total="$(wc -l < "$work/runs" | tr -d ' ')"
    if [ "$seen" -ge "$total" ]; then
        more_runs || break
        continue
    fi
    seen=$((seen + 1))
    IFS='|' read -r id run_sha status _ run_url suite < <(sed -n "${seen}p" "$work/runs")
    [ "$status" = completed ] || continue
    left=()
    for part in "${pending[@]}"; do
        if ! grep -qx "$run_sha" "$work/$part.since"; then
            left+=("$part")
            continue
        fi
        fetch_jobs "$id" "$suite"
        case "$(judge "$id" "$(cat "$work/$part.jobs")")" in
            incomplete)
                # The tag's own commit: every older run tested older code
                # (or, rarely, the same commit again: see the top).
                if [ "$run_sha" = "$(cat "$work/$part.base")" ]; then
                    printf '%s\tuntested\t%s\n' "$part" "$run_url"
                else
                    left+=("$part")
                fi ;;
            fail) printf '%s\tfailed\t%s\n' "$part" "$run_url" ;;
            pass)
                if changed "$part" "$run_sha" "$sha"; then
                    printf '%s\tuntested\t%s\n' "$part" "$run_url"
                else
                    printf '%s\tpassed\t%s\n' "$part" "$run_url"
                fi ;;
        esac
    done
    pending=(${left[@]+"${left[@]}"})
done

for part in ${pending[@]+"${pending[@]}"}; do
    printf '%s\tuntested\t%s\n' "$part" "$url"
done
