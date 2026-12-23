if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
    echo "test_helpers.sh is a library; source it from another script." >&2
    exit 64
fi

sigchat_repo_root() {
    local here
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    cd "$here/../.." && pwd
}

sigchat_load_env() {
    local root env
    root="$(sigchat_repo_root)"
    env="$root/tests/hosted/test_env"
    if [[ -f "$env" ]]; then
        # shellcheck source=/dev/null
        source "$env"
        return 0
    fi
    return 1
}

sigchat_require_env() {
    local missing=()
    local v
    for v in "$@"; do
        if [[ -z "${!v:-}" ]]; then
            missing+=("$v")
        fi
    done
    if (( ${#missing[@]} > 0 )); then
        echo "Missing required env vars: ${missing[*]}" >&2
        echo "Configure them in tests/hosted/test_env" >&2
        echo "(template: tests/hosted/test_env.example)" >&2
        return 2
    fi
    return 0
}

sigchat_require_cmd() {
    local cmd="$1"
    if ! command -v "$cmd" &>/dev/null; then
        echo "Required command not found: $cmd" >&2
        return 2
    fi
    return 0
}

sigchat_require_no_window() {
    if [[ -n "$(xdotool search --name "Precursor" 2>/dev/null)" ]]; then
        echo "ERROR: a window named Precursor is already open; the test's keys could go there. Close it first." >&2
        return 2
    fi
}

sigchat_find_window() {
    local win i
    for i in {1..60}; do
        win="$(xdotool search --name "Precursor" 2>/dev/null | head -1)"
        if [[ -n "$win" ]]; then
            echo "$win"
            return 0
        fi
        sleep 0.5
    done
    return 1
}

sigchat_stop_group() {
    local pgid="$1" i
    kill -TERM -- "-$pgid" 2>/dev/null || return 0
    for i in {1..10}; do
        kill -0 -- "-$pgid" 2>/dev/null || return 0
        sleep 0.5
    done
    kill -KILL -- "-$pgid" 2>/dev/null || true
}

sigchat_other_devices() {
    local out
    out="$(signal-cli -a "$1" listDevices 2>/dev/null)" || return 1
    grep -qE '^- Device [0-9]+ \(this device\)' <<<"$out" || return 1
    awk '
        /^- Device [0-9]+/ { if (id) print id; id = (/\(this device\)/ ? "" : $3 + 0) }
        id && /^ +Name: / { sub(/^ +Name: /, ""); print id, $0; id = "" }
        END { if (id) print id }' <<<"$out"
}

sigchat_remove_added_device() {
    local account="$1" before="$2" after added
    if ! after="$(sigchat_other_devices "$account")"; then
        echo "ERROR: could not list the linked devices; the one this test added may remain" >&2
        return 1
    fi
    added="$(grep -vxF -f <(printf '%s\n' "$before") <<<"$after")"
    if [[ -z "$added" ]]; then
        return 0
    fi
    if [[ ! "$added" =~ ^([0-9]+)\ xous$ ]]; then
        echo "ERROR: expected one new linked device named xous, none removed:" $added >&2
        return 1
    fi
    added="${BASH_REMATCH[1]}"
    if ! signal-cli -a "$account" removeDevice -d "$added" >/dev/null 2>&1; then
        echo "ERROR: could not remove linked device $added, which this test added" >&2
        return 1
    fi
}
