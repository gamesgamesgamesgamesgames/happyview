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
#   - its head carries a v* tag: already released, skipped. If that release
#     is still a draft, its build failed: reported as failed, with the
#     command that rebuilds it.
#   - the push run of ci.yml for its head, and whether its server code was
#     tested (ci-gate.sh): only `passed` is released. `failed` is reported as
#     failed; `running`, `cancelled`, `missing` and `untested` are reported
#     and wait for tomorrow, without failing this run.
#   - a release run for its head still running: left to finish.
#   - otherwise a release run is started.
# A release run tests nothing, so starting one for a head with nothing to
# release costs a minute or two.
#
# Nothing here depends on the time of day, so a scheduled run that starts
# hours late, or two runs back to back, do the same as one on time.
#
# Env: GITHUB_REPOSITORY (owner/repo), GH_TOKEN (actions: write),
# BRANCHES, POLL_SECONDS (300), MAX_WAIT_SECONDS (7200),
# GITHUB_STEP_SUMMARY (stdout when unset).
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be owner/repo}"
branches="${BRANCHES:-main beta alpha}"
poll="${POLL_SECONDS:-300}"
max_wait="${MAX_WAIT_SECONDS:-7200}"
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
        draft="$(gh release view "$tag" -R "$repo" --json isDraft --jq .isDraft 2>/dev/null || echo unknown)"
        if [ "$draft" = true ]; then
            note "$b" "**failed**" "$tag is still a draft: its build failed. Rebuild it with \`gh workflow run release-artifacts.yml --ref $b -f tag=$tag\`"
            failed=1
        else
            note "$b" skipped "$short is already released as $tag"
        fi
        continue
    fi

    gate="$(bash "$here/ci-gate.sh" "$b" "$head")"
    IFS=$'\t' read -r state url <<<"$gate"
    case "$state" in
        passed) ;;
        failed)
            note "$b" "**failed**" "the push run for $short failed, so it is not released: $url"
            failed=1
            continue ;;
        *)
            note "$b" waiting "the push run for $short is $state, so it is not released tonight${url:+: $url}"
            continue ;;
    esac

    # ci.yml names a release run "Release <branch>"; a plain dispatch of it
    # keeps GitHub's own name, so it is not mistaken for one.
    running="$(gh run list -R "$repo" --workflow ci.yml --branch "$b" --event workflow_dispatch \
        --limit 50 --json headSha,status,displayTitle,url \
        --jq "[.[] | select(.headSha == \"$head\" and .status != \"completed\"
                           and (.displayTitle | startswith(\"Release \")))]
              | first // empty | .url")"
    if [ -n "$running" ]; then
        note "$b" running "a release run for $short is already running: $running"
        continue
    fi

    # Only `release`: a release run releases what changed since the last
    # release and ignores the other inputs.
    if ! resp="$(gh api -X POST "repos/$repo/actions/workflows/ci.yml/dispatches" \
        -f ref="$b" -f 'inputs[release]=true' -F return_run_details=true)"; then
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
