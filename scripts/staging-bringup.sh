#!/usr/bin/env bash
# Staging bring-up for the CortexEnv pilot stack (Phase 32).
#
# One documented flow wiring the existing pieces together:
# docker-compose.pilot.yml + deploy/Caddyfile.pilot +
# scripts/provision-pilot-users.sh + scripts/pilot-gate.sh.
# Runbook + evidence template: docs/staging-runbook.md.
# Checklist item 1 (TODO 374): docs/beta-gate-checklist.md.
#
#   ./scripts/staging-bringup.sh --preflight   # checks only, no changes
#   ./scripts/staging-bringup.sh --dry-run     # print every command, run none
#   ./scripts/staging-bringup.sh               # real bring-up (staging host)
#   ./scripts/staging-bringup.sh --evidence    # print evidence block to paste
#
# Safety: never prints secret values; refuses to overwrite pilot.env
# or config/principals.json; real mode requires Docker + Compose.
# This script does NOT claim staging evidence — evidence exists only
# when the real run + pilot gate pass on the staging host and the
# output is recorded (see docs/staging-runbook.md).
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
MODE="real"
case "${1:-}" in
    --preflight) MODE="preflight" ;;
    --dry-run) MODE="dry-run" ;;
    --evidence) MODE="evidence" ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    "") ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
esac

fail=0
note() { echo "  $*"; }
ok()   { echo "OK   $*"; }
bad()  { echo "FAIL $*"; fail=1; }
warn() { echo "WARN $*"; }

echo "== CortexEnv staging bring-up ($MODE) =="
echo "repo: $ROOT"
echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "kernel: $(uname -srm 2>/dev/null || echo unknown)"
echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"

echo "-- preflight --"
for f in docker-compose.pilot.yml deploy/Caddyfile.pilot pilot.env.example \
         scripts/provision-pilot-users.sh scripts/pilot-gate.sh; do
    [ -f "$f" ] && ok "$f present" || bad "$f missing"
done
if command -v docker >/dev/null 2>&1; then
    ok "docker present ($(docker --version 2>/dev/null | head -1))"
    docker compose version >/dev/null 2>&1 && ok "docker compose present" \
        || bad "docker compose plugin missing"
else
    [ "$MODE" = "real" ] && bad "docker missing (required for real bring-up)" \
        || warn "docker missing (expected in dev VM; required on staging host)"
fi
if [ -f pilot.env ]; then
    ok "pilot.env present (values not printed)"
    grep -q '^CORTEXENV_PILOT_HOST=.\+' pilot.env \
        && ok "CORTEXENV_PILOT_HOST set" || bad "CORTEXENV_PILOT_HOST empty in pilot.env"
    grep -Eq 'CHANGE_ME|example|placeholder' pilot.env \
        && bad "pilot.env still contains placeholder values" \
        || ok "pilot.env placeholders replaced"
else
    [ "$MODE" = "real" ] && bad "pilot.env missing (cp pilot.env.example pilot.env, fill secrets)" \
        || warn "pilot.env missing (create on staging host; never commit it)"
fi
if [ -f config/principals.json ]; then
    ./scripts/provision-pilot-users.sh --check --out config/principals.json >/dev/null 2>&1 \
        && ok "config/principals.json valid" || bad "config/principals.json invalid"
else
    warn "config/principals.json missing (provision from roster first)"
fi
[ -f web/dist/index.html ] && ok "web/dist built" \
    || warn "web/dist absent (Caddy serves 503 for /; API still works)"

if [ "$MODE" = "preflight" ]; then
    [ "$fail" -eq 0 ] && echo "PREFLIGHT PASS" || echo "PREFLIGHT FAIL"
    exit "$fail"
fi

steps=(
    "cp -n pilot.env.example pilot.env   # then fill secrets, never commit"
    "./scripts/provision-pilot-users.sh --roster roster.csv --out config/principals.json"
    "(cd web && npm ci && npm run build)"
    "docker compose -f docker-compose.pilot.yml --env-file pilot.env up -d --build"
    "curl -sf http://127.0.0.1:8080/health"
    "curl -sf https://\$CORTEXENV_PILOT_HOST/health   # TLS via Caddy"
    "./scripts/pilot-gate.sh   # must print 7/7 on this host"
    "# one restricted Python job through the public endpoint (see runbook)"
    "./scripts/staging-bringup.sh --evidence   # paste into release-gate item 25"
)

if [ "$MODE" = "dry-run" ]; then
    echo "-- dry-run: commands that WOULD run (none executed) --"
    printf '  %s\n' "${steps[@]}"
    echo "DRY-RUN OK (preflight fail flag: $fail)"
    exit 0
fi

if [ "$MODE" = "evidence" ]; then
    cat <<EOF
### Staging evidence (paste into docs/pilot/release-gate.md item 25)
- Date (UTC): $(date -u +%Y-%m-%dT%H:%M:%SZ)
- Host: <hostname / provider / region>
- Kernel: $(uname -srm)
- Commit: $(git rev-parse HEAD 2>/dev/null || echo '<sha>')
- Pilot gate output: <paste full scripts/pilot-gate.sh output, must be 7/7>
- TLS /health: <curl output + HTTP status>
- Restricted Python job via public endpoint: <job id + result>
- Backup drill: <cortexenv backup + restore output>
- Verdict: PASS / FAIL (tick TODO 374 only on PASS)
EOF
    exit 0
fi

# Real mode.
[ "$fail" -eq 0 ] || { echo "PREFLIGHT FAIL — fix above, nothing started"; exit 1; }
echo "-- bring-up --"
docker compose -f docker-compose.pilot.yml --env-file pilot.env up -d --build || exit 1
for i in $(seq 1 30); do
    curl -sf http://127.0.0.1:8080/health >/dev/null && break
    sleep 2
done
curl -sf http://127.0.0.1:8080/health && echo " <- /health OK" || {
    echo "FAIL /health did not answer; check: docker compose -f docker-compose.pilot.yml logs"
    exit 1
}
echo "Next: ./scripts/pilot-gate.sh, then --evidence (docs/staging-runbook.md)"
