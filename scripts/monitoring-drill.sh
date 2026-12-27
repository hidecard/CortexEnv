#!/usr/bin/env bash
# Monitoring / alert / runbook drill (Phase 32, checklist item 4,
# TODO 369). Local part: validate the alert rules, dashboard, and
# runbook references actually line up. Live part (staging host):
# fire one alert on purpose and walk one runbook — steps printed by
# --live-steps; evidence template in docs/monitoring-drill.md.
#
#   ./scripts/monitoring-drill.sh            # local validation (default)
#   ./scripts/monitoring-drill.sh --live-steps
#
# This script does NOT claim drill evidence. TODO 369 ticks only
# after the live drill on staging with timestamps recorded.
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ "${1:-}" = "--live-steps" ]; then
    cat <<'EOF'
Live drill (staging host, after scripts/staging-bringup.sh):
1. Prometheus: scrape the API /metrics (Operator+ token), load
   monitoring/prometheus-rules.yml as rule_files, confirm all
   cortexenv groups evaluate without error (Status > Rules).
2. Grafana: import monitoring/grafana-dashboard.json, confirm
   panels show live data (not "No data") for executions + queue.
3. Fire one alert on purpose: stop the cortexenv container
   (docker compose -f docker-compose.pilot.yml stop cortexenv),
   wait for the alert to fire, note the timestamp; start it again,
   note the resolve timestamp.
4. Walk docs/operations.md#incident-response-runbook end to end
   against that incident; note every step that was wrong/missing.
5. Record evidence per docs/monitoring-drill.md; tick TODO 369
   only with firing + resolving timestamps and dashboard proof.
EOF
    exit 0
fi

fail=0
ok()  { echo "OK   $*"; }
bad() { echo "FAIL $*"; fail=1; }

echo "== monitoring drill: local validation =="
python3 - <<'PY' || fail=1
import json, re, sys
try:
    import yaml
except ImportError:
    print("WARN pyyaml missing; regex checks only")
    yaml = None

rules_text = open("monitoring/prometheus-rules.yml").read()
alerts = re.findall(r"alert:\s*(\S+)", rules_text)
print(f"OK   {len(alerts)} alerts defined: {', '.join(alerts)}")
if yaml:
    doc = yaml.safe_load(rules_text)
    assert doc["groups"], "no rule groups"
    print("OK   prometheus-rules.yml parses as YAML")
for ref in sorted(set(re.findall(r'runbook:\s*"([^"]+)"', rules_text))):
    path, _, anchor = ref.partition("#")
    body = open(path).read().lower()
    slug = anchor.replace("-", " ")
    assert slug in body, f"runbook anchor missing: {ref}"
    print(f"OK   runbook reference resolves: {ref}")

dash = json.load(open("monitoring/grafana-dashboard.json"))
panels = dash.get("panels", [])
print(f"OK   grafana-dashboard.json parses, {len(panels)} panels, title={dash.get('title')!r}")
assert panels, "dashboard has no panels"

ops = open("docs/operations.md").read()
for heading in ["Dashboards and alerts", "Incident response runbook",
                "Upgrade / rollback runbook"]:
    assert heading in ops, f"operations.md missing: {heading}"
    print(f"OK   operations.md has '{heading}'")
PY
[ "$fail" -eq 0 ] && echo "LOCAL VALIDATION PASS (live drill still owed on staging)" \
                  || echo "LOCAL VALIDATION FAIL"
exit "$fail"
