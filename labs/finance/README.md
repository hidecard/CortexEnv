# Finance simulation lab

Synthetic-price portfolio statistics: returns, volatility, Sharpe ratio, max drawdown. Simulation only — no live data, no trading, not financial advice.

## Run

```bash
python3 lab.py
```

Stdlib-only Python 3.10+. The same `lab.py` can be submitted to
CortexEnv as a Python execution (`POST /v1/execute`, language
`python`) — it needs no network and no files.

## Exercises

1. Build a two-asset portfolio and compute its combined volatility.
2. Compare Sharpe ratios across drift/volatility regimes.
3. Add a stop-loss rule and measure its effect on drawdown.
