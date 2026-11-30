#!/usr/bin/env bash
# Starts a release run of ci.yml for each release branch that has something
# to release, waits for them, and fails if any failed (HAP-552). Run by
# nightly-release.yml from a full clone (every branch and tag fetched):
#
#   BRANCHES="main beta alpha release/v2" scripts/release/nightly.sh
#
# A branch is skipped when:
#   - its ci.yml lacks the NIGHTLY_RELEASE_CONTRACT marker: an older ci.yml,
#     whose dispatch with `server` set would release by itself;
#   - its head already carries a v* tag: released, nothing new;
#   - a release run for its head already succeeded (it had nothing to
#     release) or is still running.
# A release run for the head that failed is not retried until the branch
# moves, so a red branch is not re-tested every night, but it still fails
# this run, so the failure is reported every night until it is dealt with.
# A cancelled one is retried.
#
# Nothing here depends on the time of day, so a scheduled run that starts
# hours late, or two runs back to back, do the same as one on time.
#
# Env: GITHUB_REPOSITORY (owner/repo), GH_TOKEN (actions: write),
# BRANCHES, POLL_SECONDS (300), MAX_WAIT_SECONDS (14400),
# GITHUB_STEP_SUMMARY (stdout when unset).
set -euo pipefail

repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be owner/repo}"
branches="${BRANCHES:-main beta alpha release/v2}"
poll="${POLL_SECONDS:-300}"
max_wait="${MAX_WAIT_SECONDS:-14400}"
summary="${GITHUB_STEP_SUMMARY:-/dev/stdout}"
marker=NIGHTLY_RELEASE_CONTRACT

rows=()
watch=()
failed=0

note() {
    rows+=("| \`$1\` | $2 | $3 |")
    echo "$1: $2: $3"
}

for b in $branches; do
    if ! head="$(git rev-parse -q --verify "refs/remotes/origin/$b^{commit}")"; then
        note "$b" skipped "no such branch"
        continue
    fi
    short="${head:0:12}"
    if ! git show "$head:.github/workflows/ci.yml" 2>/dev/null | grep -q "$marker"; then
        note "$b" skipped "its ci.yml predates nightly releases"
        continue
    fi
    if tag="$(git describe --tags --exact-match --match 'v[0-9]*' "$head" 2>/dev/null)"; then
        note "$b" skipped "$short is already released as $tag"
        continue
    fi

    # ci.yml names a release run "Release <branch>"; a plain dispatch of it
    # keeps GitHub's own name, so it is not mistaken for one.
    prev="$(gh run list -R "$repo" --workflow ci.yml --branch "$b" --event workflow_dispatch \
        --limit 50 --json headSha,status,conclusion,displayTitle,url \
        --jq "[.[] | select(.headSha == \"$head\" and (.displayTitle | startswith(\"Release \")))]
              | first // empty | \"\(.status)\t\(.conclusion)\t\(.url)\"")"
    if [ -n "$prev" ]; then
        IFS=$'\t' read -r status conclusion url <<<"$prev"
        if [ "$status" != completed ]; then
            note "$b" running "a release run for $short is already running: $url"
            continue
        fi
        case "$conclusion" in
            success)
                note "$b" skipped "$short already had a release run, with nothing to release: $url"
                continue ;;
            cancelled | skipped) ;;
            *)
                note "$b" "**failed**" "the release run for $short failed ($conclusion) and is not retried until $b moves; re-run it once fixed: $url"
                failed=1
                continue ;;
        esac
    fi

    # Only `release`: `changes` decides what to test and release from what
    # changed since the last release, and `server` (on by default) would
    # force a server release.
    if ! resp="$(gh api -X POST "repos/$repo/actions/workflows/ci.yml/dispatches" \
        -f ref="$b" -f 'inputs[release]=true' -f 'inputs[server]=false' \
        -F return_run_details=true)"; then
        note "$b" "**failed**" "could not dispatch the release run"
        failed=1
        continue
    fi
    id="$(jq -r '.workflow_run_id // empty' <<<"$resp")"
    url="$(jq -r '.html_url // empty' <<<"$resp")"
    if [ -z "$id" ]; then
        note "$b" "**failed**" "the dispatch named no run: $resp"
        failed=1
        continue
    fi
    echo "$b: started $url"
    watch+=("$b|$id|$url")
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
            --jq '"\(.status)\t\(.conclusion)\t\(.headSha)"' 2>/dev/null)"; then
            next+=("$w")
            continue
        fi
        IFS=$'\t' read -r status conclusion sha <<<"$line"
        if [ "$status" != completed ]; then
            next+=("$w")
        elif [ "$conclusion" = success ]; then
            git fetch -q --tags origin 2>/dev/null || true
            if tag="$(git describe --tags --exact-match --match 'v[0-9]*' "$sha" 2>/dev/null)"; then
                note "$b" released "$tag: $url"
            else
                note "$b" passed "nothing to release: $url"
            fi
        else
            note "$b" "**failed**" "the release run ended $conclusion: $url"
            failed=1
        fi
    done
    pending=(${next[@]+"${next[@]}"})
    if [ ${#pending[@]} -gt 0 ] && [ "$(date +%s)" -ge "$deadline" ]; then
        for w in "${pending[@]}"; do
            IFS='|' read -r b id url <<<"$w"
            note "$b" "**failed**" "still running after $(( max_wait / 60 )) minutes: $url"
        done
        failed=1
        break
    fi
done

{
    echo "## Nightly release"
    echo
    echo "| Branch | Result | Detail |"
    echo "| --- | --- | --- |"
    printf '%s\n' ${rows[@]+"${rows[@]}"}
} >> "$summary"

exit "$failed"
