#!/usr/bin/env bash
# Starts a release run of ci.yml for each release branch whose head passed
# CI and is not released yet, waits for them, and fails if any failed
# (HAP-552). Run by nightly-release.yml from a full clone (every branch and
# tag fetched):
#
#   BRANCHES="main beta alpha" scripts/release/nightly.sh
#
# For each branch, in order:
#   - its ci.yml lacks the NIGHTLY_RELEASE_CONTRACT marker: skipped. That is
#     an older ci.yml, whose dispatch with `server` set would release by
#     itself.
#   - a release run for its head is still running: left to finish (and not
#     judged, since a draft it is still building is not a failure yet).
#   - its head carries a v* tag: already released, skipped. If that release
#     is still a draft, its build failed: failed, with the command that
#     rebuilds it.
#   - ci-gate.sh for its head. `head` failed: failed. `head` running,
#     cancelled or missing: waiting for tomorrow. Otherwise each part
#     (server, each SDK package) that failed is reported as failed and each
#     untested part as waiting, and a release run is started if any part
#     changed and passed: the release run releases only those parts.
# A release run tests nothing, so starting one for a head with nothing to
# release costs a minute or two.
#
# Failed rows turn this run red; waiting rows do not. A GitHub API error for
# a branch is a failed row too, after every other branch has been handled:
# a gate that cannot be read every night is broken, not waiting. Each read
# is tried up to four times first (gh-read.sh); the dispatch is a write and
# is not. When GitHub kept failing a read (a 5xx or a dropped stream on
# every try), the row says so and to try again later, since nothing is
# wrong with the branch.
#
# DRY_RUN=true reads everything and dispatches nothing: each branch that
# would be released gets a `would release` row instead, and the run is
# judged as usual. Nothing it does writes to GitHub.
#
# Nothing here depends on the time of day, so a scheduled run that starts
# hours late, or two runs back to back, do the same as one on time.
#
# Env: GITHUB_REPOSITORY (owner/repo), GH_TOKEN (actions: write, checks:
# read), BRANCHES, DRY_RUN (false), POLL_SECONDS (300), MAX_WAIT_SECONDS (7200),
# GITHUB_STEP_SUMMARY (stdout when unset).
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=scripts/release/gh-read.sh
. "$here/gh-read.sh"
repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be owner/repo}"
branches="${BRANCHES:-main beta alpha}"
poll="${POLL_SECONDS:-300}"
max_wait="${MAX_WAIT_SECONDS:-7200}"
summary="${GITHUB_STEP_SUMMARY:-/dev/stdout}"
dry_run="${DRY_RUN:-false}"
marker=NIGHTLY_RELEASE_CONTRACT

rows=()
watch=()
failed=0

note() { # <branch> <result> <detail>
    rows+=("| \`$1\` | $2 | $3 |")
    echo "$1: $2: $3"
    case "$2" in *failed* | *error*) failed=1 ;; esac
}
# shellcheck disable=SC2329 # run by the EXIT trap
write_summary() {
    {
        echo "## Nightly release"
        echo
        echo "| Branch | Result | Detail |"
        echo "| --- | --- | --- |"
        printf '%s\n' ${rows[@]+"${rows[@]}"}
    } >> "$summary"
}
trap write_summary EXIT

branch() { # <branch>: handles one branch; returns non-zero on a GitHub API error, 3 if GitHub kept failing
    local b="$1" head short tag draft running gate what state url any_passed resp id
    if ! head="$(git rev-parse -q --verify "refs/remotes/origin/$b^{commit}")"; then
        note "$b" skipped "no such branch"
        return 0
    fi
    short="${head:0:12}"
    if ! git show "$head:.github/workflows/ci.yml" 2>/dev/null | grep -q "$marker"; then
        note "$b" skipped "its ci.yml predates nightly releases"
        return 0
    fi

    # ci.yml names a release run "Release <branch>"; a plain dispatch of it
    # keeps GitHub's own name, so it is not mistaken for one.
    running="$(gh_read run list -R "$repo" --workflow ci.yml --branch "$b" --event workflow_dispatch \
        --limit 50 --json headSha,status,displayTitle,url \
        --jq "[.[] | select(.headSha == \"$head\" and .status != \"completed\"
                           and (.displayTitle | startswith(\"Release \")))]
              | first // empty | .url")" || return $?
    if [ -n "$running" ]; then
        note "$b" running "a release run for $short is still running: $running"
        return 0
    fi

    if tag="$(git describe --tags --exact-match --match 'v[0-9]*' "$head" 2>/dev/null)"; then
        draft="$(gh_read release view "$tag" -R "$repo" --json isDraft --jq .isDraft)" || return $?
        case "$draft" in
            false) note "$b" skipped "$short is already released as $tag" ;;
            true) note "$b" "**failed**" "$tag is still a draft: its build failed. Rebuild it with \`gh workflow run release-artifacts.yml --ref $b -f tag=$tag\`" ;;
            *) return 1 ;;
        esac
        return 0
    fi

    gate="$(bash "$here/ci-gate.sh" "$b" "$head")" || return $?
    any_passed=false
    while IFS=$'\t' read -r what state url; do
        case "$what:$state" in
            head:passed) ;;
            head:failed)
                note "$b" "**failed**" "the push run for $short failed, so nothing is released: $url" ;;
            head:*)
                note "$b" waiting "the push run for $short is $state, so nothing is released tonight${url:+: $url}" ;;
            *:passed) any_passed=true ;;
            *:unchanged) ;;
            *:failed)
                note "$b" "**failed**" "\`$what\`: its newest complete test run failed, so it is not released: $url" ;;
            *:untested)
                note "$b" waiting "\`$what\` changed after its last complete test run, so it is not released tonight${url:+: $url}" ;;
            *) echo "unexpected gate line: $what $state" >&2; return 1 ;;
        esac
    done <<<"$gate"
    [ "$any_passed" = true ] || return 0

    if [ "$dry_run" = true ]; then
        note "$b" "would release" "dry run: $short passed its gate, and no release run was started"
        return 0
    fi

    # Only `release`: a release run releases what changed since the last
    # release, and only the parts its own gate passes.
    resp="$(gh api -X POST "repos/$repo/actions/workflows/ci.yml/dispatches" \
        -f ref="$b" -f 'inputs[release]=true' -F return_run_details=true)" || return 1
    id="$(jq -r '.workflow_run_id // empty' <<<"$resp")"
    url="$(jq -r '.html_url // empty' <<<"$resp")"
    [ -n "$id" ] || { echo "the dispatch named no run: $resp" >&2; return 1; }
    echo "$b: started $url"
    watch+=("$b|$id|$url")
}

for b in $branches; do
    rc=0
    branch "$b" || rc=$?
    case "$rc" in
        0) ;;
        3) note "$b" "**error**" "GitHub's API failed every try (a 5xx or a dropped connection; see this run's log), so nothing was released. That is GitHub, not the branch: try again later" ;;
        *) note "$b" "**error**" "a GitHub API call failed; see this run's log" ;;
    esac
done

deadline=$(( $(date +%s) + max_wait ))
pending=(${watch[@]+"${watch[@]}"})
while [ ${#pending[@]} -gt 0 ]; do
    sleep "$poll"
    next=()
    for w in "${pending[@]}"; do
        IFS='|' read -r b id url <<<"$w"
        # A run just started can 404 for a moment; it is asked again next time.
        if ! line="$(gh run view "$id" -R "$repo" --json status,conclusion,headSha \
            --jq '"\(.status)|\(.conclusion)|\(.headSha)"' 2>/dev/null)"; then
            next+=("$w")
            continue
        fi
        IFS='|' read -r status conclusion sha <<<"$line"
        if [ "$status" != completed ]; then
            next+=("$w")
            continue
        fi
        case "$conclusion" in
            success)
                git fetch -q --tags origin 2>/dev/null || true
                if tag="$(git describe --tags --exact-match --match 'v[0-9]*' "$sha" 2>/dev/null)"; then
                    note "$b" released "$tag: $url"
                else
                    note "$b" passed "no server version; see the run for SDK packages: $url"
                fi ;;
            cancelled)
                note "$b" "**failed**" "the release run was cancelled; a version it cut may be left a draft: $url" ;;
            *)
                note "$b" "**failed**" "the release run ended $conclusion: $url" ;;
        esac
    done
    pending=(${next[@]+"${next[@]}"})
    if [ ${#pending[@]} -gt 0 ] && [ "$(date +%s)" -ge "$deadline" ]; then
        for w in "${pending[@]}"; do
            IFS='|' read -r b id url <<<"$w"
            note "$b" "**failed**" "still running after $(( max_wait / 60 )) minutes: $url"
        done
        break
    fi
done

exit "$failed"
