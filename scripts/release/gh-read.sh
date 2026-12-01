# shellcheck shell=bash
# Sourced, not run. gh_read runs a gh command that only reads, and tries it
# again when GitHub fails it, so one dropped stream or 502 does not stop a
# release (HAP-574):
#
#   out="$(gh_read api "repos/$repo/...")" || { echo "...: could not ..." >&2; exit 2; }
#
# Four tries, 2, 5 and 10 seconds apart; GH_READ_DELAYS sets the waits (and
# so the number of tries), which lets the tests run without them. Each failed
# try is logged to stderr with gh's own error, which names the HTTP status
# when there is one. A 4xx is not retried, since asking again gets the same
# answer, and neither is gh's "release not found", which carries no status;
# 429 and a 403 for a rate limit are. On success it prints gh's output,
# ending in one newline (nothing at all for empty output); once every try
# has failed it returns 1, and the caller says what it could not read.
#
# Only for reads. Never wrap a write, such as a workflow dispatch, in it: a
# write that GitHub carried out but whose answer was lost would run twice.

# gh_read_final <stderr file>: whether gh's error says asking again is no use.
gh_read_final() {
    grep -qi 'rate limit' "$1" && return 1
    grep -Eq 'HTTP 4([01][0-9]|2[0-8]|[3-9][0-9])|release not found' "$1"
}

gh_read() {
    local waits err out try=0
    read -r -a waits <<<"${GH_READ_DELAYS-2 5 10}"
    local tries=$(( ${#waits[@]} + 1 ))
    err="$(mktemp)"
    while :; do
        try=$((try + 1))
        if out="$(gh "$@" 2>"$err")"; then
            rm -f "$err"
            [ -z "$out" ] || printf '%s\n' "$out"
            return 0
        fi
        echo "gh $*: try $try of $tries failed: $(tr '\n' ' ' < "$err")" >&2
        if [ "$try" -ge "$tries" ] || gh_read_final "$err"; then
            rm -f "$err"
            return 1
        fi
        sleep "${waits[$((try - 1))]}"
    done
}
