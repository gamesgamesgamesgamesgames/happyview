#!/usr/bin/env bash
# Says whether a branch head passed CI, so a release run may release it
# without testing it again (HAP-552). Run from a clone with the branch's
# history and tags:
#
#   scripts/release/ci-gate.sh <branch> <sha>
#
# Prints one line, `<state>\t<url>`, and exits 0 unless it cannot ask GitHub
# or git. Two checks, both on push runs of ci.yml on <branch>:
#
# 1. The newest push run for <sha> itself. Only its overall conclusion
#    counts, so a job its path filter skipped passes only because the run as
#    a whole succeeded.
#
#      running    queued or in progress
#      missing    no push run (a [skip ci] commit, say)
#      cancelled  cancelled
#      failed     any other conclusion than success
#
# 2. If it succeeded: that the server code at <sha> was tested. A newer push
#    cancels the older push's run, and the newer push's run tests only what
#    the newer push changed, so a server change in a cancelled push can reach
#    a head whose own run skipped the server tests and passed. Among the push
#    runs for commits from the last v* tag up to <sha>, the newest in which
#    `unit-tests` actually ran (passed or failed) must have succeeded, and no
#    server path (the `server` filter in <sha>'s ci.yml) may have changed
#    between its commit and <sha>.
#
#      passed     both checks hold
#      failed     that newest tested run failed
#      untested   server paths changed after the newest tested run, or
#                 changed since the tag with no tested run at all
#
# Env: GITHUB_REPOSITORY (owner/repo), GH_TOKEN (actions: read).
set -euo pipefail

repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be owner/repo}"
branch="${1:?usage: ci-gate.sh <branch> <sha>}"
sha="${2:?usage: ci-gate.sh <branch> <sha>}"
sha="$(git rev-parse "$sha^{commit}")"

say() { printf '%s\t%s\n' "$1" "${2:-}"; exit 0; }

# Newest first.
runs="$(gh run list -R "$repo" --workflow ci.yml --event push --branch "$branch" --limit 100 \
    --json databaseId,headSha,status,conclusion,url,createdAt)"
runs="$(jq -c 'sort_by(.createdAt) | reverse' <<<"$runs")"

# --- 1. the head's own push run ------------------------------------------------
head_run="$(jq -c --arg sha "$sha" '[.[] | select(.headSha == $sha)] | first // empty' <<<"$runs")"
[ -n "$head_run" ] || say missing
url="$(jq -r .url <<<"$head_run")"
[ "$(jq -r .status <<<"$head_run")" = completed ] || say running "$url"
case "$(jq -r .conclusion <<<"$head_run")" in
    success) ;;
    cancelled) say cancelled "$url" ;;
    *) say failed "$url" ;;
esac

# --- 2. the server code at the head was tested -----------------------------------
# The `server` filter's globs, from the ci.yml being released.
pathspec=()
while IFS= read -r g; do
    pathspec+=(":(glob)$g")
done < <(git show "$sha:.github/workflows/ci.yml" | awk '
    /^            server:$/ { f = 1; next }
    f && /^            [a-z-]+:$/ { exit }
    f && /^ *- / { sub(/^ *- */, ""); gsub(/^'\''|'\''$/, ""); print }')
[ ${#pathspec[@]} -gt 0 ] || { echo "ci-gate: no server filter in $sha's ci.yml" >&2; exit 1; }
server_changed() { # <from> <to>
    [ -n "$(git diff --name-only "$1" "$2" -- "${pathspec[@]}")" ]
}

if tag="$(git describe --tags --abbrev=0 --match 'v[0-9]*' "$sha" 2>/dev/null)"; then
    base="$(git rev-parse "$tag^{commit}")"
    since="$( { git rev-list "$base..$sha"; echo "$base"; } )"
else
    base="$(git rev-list --max-parents=0 "$sha" | tail -n 1)"
    since="$(git rev-list "$sha")"
fi

for id in $(jq -r --arg since "$since" \
    '($since | split("\n")) as $s | .[] | select(.status == "completed" and (.headSha as $h | any($s[]; . == $h))) | .databaseId' \
    <<<"$runs"); do
    run="$(gh run view "$id" -R "$repo" --json headSha,conclusion,url,jobs)"
    tests="$(jq -r '[.jobs[] | select(.name == "unit-tests") | .conclusion] | first // ""' <<<"$run")"
    case "$tests" in
        success | failure) ;;
        *) continue ;;     # skipped by the path filter, cancelled, or never reached
    esac
    tested="$(jq -r .headSha <<<"$run")"
    tested_url="$(jq -r .url <<<"$run")"
    [ "$(jq -r .conclusion <<<"$run")" = success ] || say failed "$tested_url"
    if server_changed "$tested" "$sha"; then
        say untested "$tested_url"
    fi
    say passed "$url"
done

if server_changed "$base" "$sha"; then
    say untested "$url"
fi
say passed "$url"
