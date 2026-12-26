# IoT / device gateway lab

Simulated sensor telemetry with gateway-side aggregation, threshold alerts, and store-and-forward batching. No real device or network is touched.

## Run

```bash
python3 lab.py
```

Stdlib-only Python 3.10+. The same `lab.py` can be submitted to
CortexEnv as a Python execution (`POST /v1/execute`, language
`python`) — it needs no network and no files.

## Exercises

1. Add a humidity alert and a per-device alert cooldown.
2. Compress a batch (delta encoding) and measure the size saving.
3. Simulate an uplink outage: buffer grows, then drains in order.
