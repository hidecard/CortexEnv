#!/usr/bin/env bash
# Provision pilot principals from a roster CSV (Phase 10).
#
#   ./scripts/provision-pilot-users.sh --roster docs/pilot/roster.example.csv \
#       --out config/principals.json
#   ./scripts/provision-pilot-users.sh --check --out config/principals.json
#
# The roster CSV has columns: pilot_id,org,role (see
# docs/pilot/roster.example.csv). One API key is generated per user
# (32 random bytes, hex). Keys are written only to the output file
# (mode 0600); this script prints pilot ids and the LAST FOUR
# characters of each key, never full keys — hand each key to its user
# over a private channel, then delete the handover note.
#
# Safety: refuses to overwrite an existing principals file unless
# --force is given (so a live pilot file is never clobbered by
# accident). --check validates an existing file instead of writing:
# JSON parses, every entry has a non-empty key/id, roles are known,
# and keys are unique.
set -euo pipefail

ROSTER=""
OUT=""
FORCE=0
CHECK=0

while [ $# -gt 0 ]; do
    case "$1" in
        --roster) ROSTER="$2"; shift 2 ;;
        --out) OUT="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        --check) CHECK=1; shift ;;
        -h|--help)
            sed -n '2,20p' "$0"
            exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ -z "$OUT" ]; then
    echo "error: --out <principals.json> is required" >&2
    exit 2
fi

# Validate a principals file: JSON + known roles + unique non-empty keys.
validate_file() {
    python3 - "$1" <<'PY'
import json, sys
path = sys.argv[1]
try:
    data = json.load(open(path))
except Exception as e:
    print(f"INVALID: {path}: not valid JSON: {e}")
    sys.exit(1)
keys = data.get("keys", [])
if not isinstance(keys, list) or not keys:
    print(f"INVALID: {path}: no keys array or empty")
    sys.exit(1)
allowed = {"user", "developer", "operator", "administrator", "admin"}
seen = set()
for i, entry in enumerate(keys):
    key = entry.get("key", "")
    pid = entry.get("id", "")
    if not key or not pid:
        print(f"INVALID: entry {i}: empty key or id")
        sys.exit(1)
    if key in seen:
        print(f"INVALID: duplicate key for id {pid}")
        sys.exit(1)
    seen.add(key)
    for role in entry.get("roles", []):
        if role.lower() not in allowed:
            print(f"INVALID: entry {pid}: unknown role {role!r}")
            sys.exit(1)
print(f"VALID: {path}: {len(keys)} principal(s), roles OK, keys unique")
PY
}

if [ "$CHECK" -eq 1 ]; then
    validate_file "$OUT"
    exit 0
fi

if [ -z "$ROSTER" ]; then
    echo "error: --roster <roster.csv> is required (or use --check)" >&2
    exit 2
fi
if [ ! -f "$ROSTER" ]; then
    echo "error: roster file not found: $ROSTER" >&2
    exit 2
fi
if [ -e "$OUT" ] && [ "$FORCE" -eq 0 ]; then
    echo "error: $OUT already exists; re-run with --force to overwrite" >&2
    exit 2
fi

# Generate the principals JSON from the CSV (roles validated here).
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT
python3 - "$ROSTER" "$TMP" <<'PY'
import csv, json, secrets, sys
roster_path, out_path = sys.argv[1], sys.argv[2]
allowed = {"user", "developer", "operator", "administrator"}
entries = []
seen_ids = set()
lines = [ln for ln in open(roster_path) if not ln.lstrip().startswith("#")]
if True:
    reader = csv.DictReader(lines)
    if reader.fieldnames is None or [h.strip() for h in reader.fieldnames] != ["pilot_id", "org", "role"]:
        print("INVALID: roster header must be exactly: pilot_id,org,role", file=sys.stderr)
        sys.exit(1)
    for row in reader:
        pid = (row.get("pilot_id") or "").strip()
        org = (row.get("org") or "").strip()
        role = (row.get("role") or "").strip().lower()
        if not pid or pid in seen_ids:
            print(f"INVALID: bad or duplicate pilot_id: {pid!r}", file=sys.stderr)
            sys.exit(1)
        if role not in allowed:
            print(f"INVALID: {pid}: unknown role {role!r} (want one of {sorted(allowed)})", file=sys.stderr)
            sys.exit(1)
        seen_ids.add(pid)
        entries.append({
            "key": secrets.token_hex(32),
            "id": pid,
            "org": org or None,
            "roles": [role],
        })
if not (5 <= len(entries) <= 10):
    print(f"WARNING: pilot roster has {len(entries)} users; the pilot is defined as 5-10 trusted users", file=sys.stderr)
json.dump({"keys": entries}, open(out_path, "w"), indent=2)
print(f"wrote {len(entries)} principals")
PY

mkdir -p "$(dirname "$OUT")"
cp "$TMP" "$OUT"
chmod 0600 "$OUT"
validate_file "$OUT"

echo "Provisioned principals (hand each key to its user privately):"
python3 - "$OUT" <<'PY'
import json, sys
for e in json.load(open(sys.argv[1]))["keys"]:
    print(f"  {e['id']:12s} org={e.get('org') or '-':16s} roles={','.join(e['roles']):14s} key=...{e['key'][-4:]}")
PY
echo "Full keys are ONLY in $OUT (mode 0600). Do not commit it."
