# Vertical labs

Example domain packs (Phase 29) showing CortexEnv running
domain-shaped Python workloads. Each lab is stdlib-only,
deterministic, simulation/defensive only, and prints a
`LAB OK <name>` marker on success. Validate all of them with:

```bash
python3 scripts/validate-labs.py
```

| Lab | What it shows |
|---|---|
| `cybersecurity/` | Password strength, hashing, auth-log analysis (defensive) |
| `iot-gateway/` | Sensor telemetry simulation, gateway aggregation + alerts |
| `robotics/` | 2-link arm kinematics, PID joint control simulation |
| `agriculture/` | Soil-moisture balance, irrigation scheduling, yield model |
| `finance/` | Synthetic portfolio returns, Sharpe ratio, drawdown |

These are teaching examples, not production domain products. Live
hardware control and live trading remain a separate approved
product (TODO 419) and are intentionally not included.
