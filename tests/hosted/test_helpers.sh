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

sigchat_verify_linked_device() {
    local account="$1"; shift
    if (( $# == 0 )); then
        echo "sigchat_verify_linked_device: caller must list at least one expected device" >&2
        return 64
    fi
    local devices rc
    devices="$(signal-cli -a "$account" listDevices 2>&1)"
    rc=$?
    if (( rc != 0 )); then
        echo "signal-cli listDevices failed for $account (rc=$rc):" >&2
        echo "$devices" | head -5 >&2
        return 2
    fi
    local expected
    for expected in "$@"; do
        if grep -qE "Name:.*$expected" <<<"$devices"; then
            return 0
        fi
    done
    echo "Expected linked device(s) not found on $account:" >&2
    printf "  - %s\n" "$@" >&2
    echo "Actual listDevices:" >&2
    echo "$devices" | sed 's/^/  /' >&2
    return 2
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

sigchat_clear_signal_cli_sessions() {
    local sender="$1"
    local target="$2"
    local signal_cli_root="${SIGNAL_CLI_ROOT:-$HOME/.local/share/signal-cli}"
    local accounts_json="$signal_cli_root/data/accounts.json"

    if [[ ! -f "$accounts_json" ]]; then
        echo "  (accounts.json missing — skipping session-clear)"
        return 0
    fi
    if ! command -v python3 &>/dev/null; then
        echo "  (python3 missing — skipping session-clear)"
        return 0
    fi

    python3 - "$accounts_json" "$sender" "$target" <<'PYEOF'
import sqlite3, json, os, sys

accounts_json, sender, target = sys.argv[1], sys.argv[2], sys.argv[3]

with open(accounts_json) as f:
    data = json.load(f)
sender_path = None
for acc in data.get("accounts", []):
    if acc.get("number") == sender:
        sender_path = acc.get("path")
        break
if not sender_path:
    print(f"  signal-cli has no account for {sender}; nothing to clear")
    sys.exit(0)

if not os.path.isabs(sender_path):
    sender_path = os.path.join(os.path.dirname(accounts_json), sender_path)
db_dir = sender_path if sender_path.endswith(".d") else sender_path + ".d"
db_path = os.path.join(db_dir, "account.db")
if not os.path.exists(db_path):
    print(f"  signal-cli db not at {db_path}; nothing to clear")
    sys.exit(0)

con = sqlite3.connect(db_path)
row = con.execute("SELECT aci FROM recipient WHERE number = ?", (target,)).fetchone()
if not row or not row[0]:
    print(f"  signal-cli has no recipient row for {target}; nothing to clear")
    con.close()
    sys.exit(0)
uuid = row[0]
cur = con.execute("DELETE FROM session WHERE address = ?", (uuid,))
con.commit()
print(f"  cleared {cur.rowcount} session row(s) for {target} (uuid={uuid})")
con.close()
PYEOF
    return 0
}
