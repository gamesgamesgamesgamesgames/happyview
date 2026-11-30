#!/usr/bin/env bash
# Says whether a branch head passed CI, so a release run may release it
# without testing it again (HAP-552):
#
#   scripts/release/ci-gate.sh <branch> <sha>
#
# Prints one line, `<state>\t<url>`, and always exits 0 unless it cannot
# ask GitHub. <state> is that of the newest push run of ci.yml for that
# commit on that branch:
#
#   passed     completed, conclusion success
#   running    queued or in progress
#   missing    no push run (a [skip ci] commit, say)
#   cancelled  cancelled
#   failed     any other conclusion
#
# Only the run's own conclusion counts. A job its path filter skipped counts
# as passing only because the run as a whole succeeded.
#
# Env: GITHUB_REPOSITORY (owner/repo), GH_TOKEN (actions: read).
set -euo pipefail

repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be owner/repo}"
branch="${1:?usage: ci-gate.sh <branch> <sha>}"
sha="${2:?usage: ci-gate.sh <branch> <sha>}"

line="$(gh run list -R "$repo" --workflow ci.yml --event push --branch "$branch" --commit "$sha" \
    --limit 20 --json status,conclusion,url,createdAt \
    --jq 'sort_by(.createdAt) | last // empty | "\(.status)\t\(.conclusion)\t\(.url)"')"

if [ -z "$line" ]; then
    printf 'missing\t\n'
    exit 0
fi
IFS=$'\t' read -r status conclusion url <<<"$line"
if [ "$status" != completed ]; then
    state=running
else
    case "$conclusion" in
        success) state=passed ;;
        cancelled) state=cancelled ;;
        *) state=failed ;;
    esac
fi
printf '%s\t%s\n' "$state" "$url"
