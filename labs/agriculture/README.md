# Agriculture analytics lab

Soil-moisture water balance, threshold irrigation scheduling, and a teaching-model yield estimate. Illustrative numbers, not agronomy advice.

## Run

```bash
python3 lab.py
```

Stdlib-only Python 3.10+. The same `lab.py` can be submitted to
CortexEnv as a Python execution (`POST /v1/execute`, language
`python`) — it needs no network and no files.

## Exercises

1. Compare irrigation thresholds 20/25/30 mm on water use vs stress days.
2. Add a crop growth stage factor to evapotranspiration.
3. Feed a real rainfall series (CSV) instead of the synthetic one.
