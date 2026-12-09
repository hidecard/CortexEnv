#!/usr/bin/env bash
# Pilot metrics report (Phase 10).
#
# Computes pilot metrics from the DURABLE JobStore (jobs/*.json) and
# the audit log — never invented. Run it against a real pilot data dir:
#
#   ./scripts/pilot-metrics.sh --data-dir /var/lib/cortexenv
#   ./scripts/pilot-metrics.sh --data-dir /var/lib/cortexenv --json
#   ./scripts/pilot-metrics.sh --data-dir /var/lib/cortexenv \
#       --feedback pilot-data/feedback.jsonl \
#       --metrics-url http://127.0.0.1:8080/metrics
#
# Metrics (definitions are printed in the report):
# - task success rate  = jobs that finished with exit_code 0 / terminal
#   jobs. NOTE: JobState::Completed means "the execution ran to
#   completion", whatever the exit code — a user-code failure (exit 1)
#   is still Completed (Failed is reserved for infrastructure
#   failures), and /metrics counts it as completed too. Success MUST
#   therefore be judged on result.exit_code, never on the state alone;
#   jobs that completed with a non-zero exit are reported separately.
# - completion rate    = terminal / all jobs admitted
# - median/p95 latency = execution duration (result.duration_ms) of
#   completed jobs; queue wait (queue_wait_ms) median/p95 alongside
# - timeout rate       = timed_out / terminal jobs
# - failure recovery   = retried jobs (attempts > 1) that ended
#   completed / all retried jobs ("n/a" when nothing was retried)
# - cost per successful task = (sum of completed-job wall-clock
#   duration x --cost-per-cpu-hour) / completed jobs. Wall-clock
#   duration is a PROXY for CPU time (no CPU accounting exists yet);
#   the rate is an operator-set placeholder, default $0.10/CPU-hour.
# - user satisfaction  = mean 1-5 rating from a feedback JSONL file
#   (one {"user","task","rating","comment","date"} per line, see
#   pilot-data/README.md). "No feedback yet" when the file is absent
#   or empty — a missing score is reported as missing, never as 5.
#
# --metrics-url is an optional cross-check against live /metrics
# (Operator+ token via CORTEXENV_PILOT_METRICS_TOKEN). The counters
# reset on restart while the JobStore is durable, so a mismatch is
# expected after a restart and is reported, not hidden.
set -euo pipefail

DATA_DIR="${CORTEXENV_DATA_DIR:-}"
FEEDBACK=""
COST_PER_CPU_HOUR="0.10"
METRICS_URL=""
JSON_OUT=0

while [ $# -gt 0 ]; do
    case "$1" in
        --data-dir) DATA_DIR="$2"; shift 2 ;;
        --feedback) FEEDBACK="$2"; shift 2 ;;
        --cost-per-cpu-hour) COST_PER_CPU_HOUR="$2"; shift 2 ;;
        --metrics-url) METRICS_URL="$2"; shift 2 ;;
        --json) JSON_OUT=1; shift ;;
        -h|--help) sed -n '2,33p' "$0"; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ -z "$DATA_DIR" ]; then
    echo "error: --data-dir is required (or set CORTEXENV_DATA_DIR)" >&2
    exit 2
fi
if [ ! -d "$DATA_DIR/jobs" ]; then
    echo "error: no jobs/ under $DATA_DIR — is this a CortexEnv data dir?" >&2
    exit 2
fi
if [ -z "$FEEDBACK" ]; then
    # Default feedback location: pilot-data/feedback.jsonl in this repo.
    SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
    if [ -f "$SCRIPT_DIR/../pilot-data/feedback.jsonl" ]; then
        FEEDBACK="$SCRIPT_DIR/../pilot-data/feedback.jsonl"
    fi
fi

export PILOT_DATA_DIR="$DATA_DIR"
export PILOT_FEEDBACK="$FEEDBACK"
export PILOT_COST_PER_CPU_HOUR="$COST_PER_CPU_HOUR"
export PILOT_METRICS_URL="$METRICS_URL"
export PILOT_JSON_OUT="$JSON_OUT"

python3 - <<'PY'
import json, math, os, statistics, sys, urllib.request

data_dir = os.environ["PILOT_DATA_DIR"]
feedback_path = os.environ.get("PILOT_FEEDBACK") or ""
cost_per_cpu_hour = float(os.environ.get("PILOT_COST_PER_CPU_HOUR") or "0.10")
metrics_url = os.environ.get("PILOT_METRICS_URL") or ""
json_out = os.environ.get("PILOT_JSON_OUT") == "1"

jobs_dir = os.path.join(data_dir, "jobs")
jobs = []
for name in sorted(os.listdir(jobs_dir)):
    if not name.endswith(".json"):
        continue
    try:
        with open(os.path.join(jobs_dir, name)) as f:
            jobs.append(json.load(f))
    except Exception as e:
        print(f"warning: skipping unreadable job file {name}: {e}", file=sys.stderr)

TERMINAL = {"completed", "failed", "timed_out", "cancelled", "expired"}
by_state = {}
for j in jobs:
    by_state[j.get("state", "?")] = by_state.get(j.get("state", "?"), 0) + 1
total = len(jobs)
terminal = sum(n for s, n in by_state.items() if s in TERMINAL)
completed = by_state.get("completed", 0)
failed = by_state.get("failed", 0)
timed_out = by_state.get("timed_out", 0)
cancelled = by_state.get("cancelled", 0)

def exit_code(job):
    result = job.get("result") or {}
    return result.get("exit_code")

# Success is exit_code == 0, NOT state == Completed (see header note).
successful = [j for j in jobs
              if j.get("state") == "completed" and exit_code(j) == 0]
completed_nonzero = [j for j in jobs
                     if j.get("state") == "completed" and exit_code(j) not in (0, None)]
completed_no_code = [j for j in jobs
                     if j.get("state") == "completed" and exit_code(j) is None]

def pct(p, n):
    return None if n == 0 else 100.0 * p / n

def percentile(values, p):
    if not values:
        return None
    s = sorted(values)
    rank = math.ceil(p / 100.0 * len(s))
    return s[max(0, min(rank, len(s)) - 1)]

durations = [j["result"]["duration_ms"] for j in successful
             if j.get("result") and j["result"].get("duration_ms") is not None]
queue_waits = [j["queue_wait_ms"] for j in jobs if j.get("queue_wait_ms") is not None]
retried = [j for j in jobs if (j.get("attempts") or 0) > 1]
recovered = [j for j in retried if j.get("state") == "completed" and exit_code(j) == 0]

total_duration_ms = sum(durations)
cost_total = total_duration_ms / 3_600_000.0 * cost_per_cpu_hour
cost_per_success = (cost_total / len(successful)) if successful else None

# User satisfaction from the feedback file (real responses only).
satisfaction = {"responses": 0, "mean_rating": None}
if feedback_path and os.path.isfile(feedback_path):
    ratings = []
    with open(feedback_path) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                entry = json.loads(line)
                r = entry.get("rating")
                if isinstance(r, (int, float)) and 1 <= r <= 5:
                    ratings.append(float(r))
            except Exception:
                continue
    satisfaction = {"responses": len(ratings),
                    "mean_rating": (sum(ratings) / len(ratings)) if ratings else None}

# Optional live /metrics cross-check.
live = None
if metrics_url:
    req = urllib.request.Request(metrics_url)
    token = os.environ.get("CORTEXENV_PILOT_METRICS_TOKEN", "")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        text = urllib.request.urlopen(req, timeout=10).read().decode()
        live = {}
        for line in text.splitlines():
            if line.startswith("cortexenv_executions_") and not line.startswith("#"):
                key, _, val = line.partition(" ")
                live[key] = float(val)
    except Exception as e:
        print(f"warning: could not fetch {metrics_url}: {e}", file=sys.stderr)

report = {
    "data_dir": data_dir,
    "jobs_total": total,
    "jobs_by_state": by_state,
    "jobs_terminal": terminal,
    "task_success_rate_pct": pct(len(successful), terminal),
    "successful_jobs": len(successful),
    "completed_nonzero_exit_jobs": len(completed_nonzero),
    "completed_no_exit_code_jobs": len(completed_no_code),
    "completion_rate_pct": pct(terminal, total),
    "timeout_rate_pct": pct(timed_out, terminal),
    "latency_ms": {
        "completed_jobs": len(durations),
        "note": "successful (exit 0) jobs only",
        "median": percentile(durations, 50),
        "p95": percentile(durations, 95),
    },
    "queue_wait_ms": {
        "observations": len(queue_waits),
        "median": percentile(queue_waits, 50),
        "p95": percentile(queue_waits, 95),
    },
    "failure_recovery": {
        "retried_jobs": len(retried),
        "recovered_jobs": len(recovered),
        "recovery_rate_pct": pct(len(recovered), len(retried)),
    },
    "cost_usd": {
        "rate_per_cpu_hour": cost_per_cpu_hour,
        "basis": "wall-clock duration proxy (no CPU accounting yet)",
        "total_estimated": round(cost_total, 6),
        "per_successful_task": (round(cost_per_success, 6) if cost_per_success is not None else None),
    },
    "user_satisfaction": satisfaction,
    "live_metrics_cross_check": live,
}

if json_out:
    print(json.dumps(report, indent=2))
    sys.exit(0)

def fmt_pct(v):
    return "n/a" if v is None else f"{v:.1f}%"

def fmt_ms(v):
    return "n/a" if v is None else f"{v} ms"

print("CortexEnv pilot metrics")
print(f"data dir: {data_dir}")
print(f"jobs: {total} total, {terminal} terminal  {by_state}")
print()
print(f"task success rate : {fmt_pct(report['task_success_rate_pct'])}  (exit 0: {len(successful)} / terminal {terminal}; Completed-state jobs: {completed}, of which non-zero exit: {len(completed_nonzero)}, no exit code: {len(completed_no_code)})")
print(f"completion rate   : {fmt_pct(report['completion_rate_pct'])}  (terminal {terminal} / admitted {total})")
print(f"timeout rate      : {fmt_pct(report['timeout_rate_pct'])}  (timed out {timed_out} / terminal {terminal})")
print(f"latency (completed, n={len(durations)}): median {fmt_ms(report['latency_ms']['median'])}, p95 {fmt_ms(report['latency_ms']['p95'])}")
print(f"queue wait (n={len(queue_waits)}): median {fmt_ms(report['queue_wait_ms']['median'])}, p95 {fmt_ms(report['queue_wait_ms']['p95'])}")
if retried:
    print(f"failure recovery  : {fmt_pct(report['failure_recovery']['recovery_rate_pct'])}  (recovered {len(recovered)} / retried {len(retried)})")
else:
    print("failure recovery  : n/a — no retried jobs in this data set")
print(f"cost (rate ${cost_per_cpu_hour:.2f}/CPU-hour, wall-clock proxy): "
      f"total ${report['cost_usd']['total_estimated']:.6f}, "
      f"per successful task ${report['cost_usd']['per_successful_task']:.6f}" if report['cost_usd']['per_successful_task'] is not None else
      f"cost (rate ${cost_per_cpu_hour:.2f}/CPU-hour, wall-clock proxy): "
      f"total ${report['cost_usd']['total_estimated']:.6f}, per successful task n/a (no successful jobs)")
if satisfaction["responses"]:
    print(f"user satisfaction : {satisfaction['mean_rating']:.2f}/5  ({satisfaction['responses']} response(s))")
else:
    print("user satisfaction : no feedback yet (pilot-data/feedback.jsonl absent or empty)")
if live is not None:
    print(f"live /metrics     : completed={live.get('cortexenv_executions_completed_total')}, "
          f"failed={live.get('cortexenv_executions_failed_total')}, "
          f"timed_out={live.get('cortexenv_executions_timed_out_total')} "
          "(counters reset on restart; JobStore above is durable)")
PY
