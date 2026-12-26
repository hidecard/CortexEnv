#!/usr/bin/env python3
"""Finance simulation lab: portfolio returns, volatility, Sharpe
ratio, and max drawdown on synthetic prices. Simulation only —
no live market data, no trading, not financial advice.
"""
import math
import random
import statistics


def synthetic_prices(days: int, drift: float, vol: float, seed: int) -> list[float]:
    rng = random.Random(seed)
    prices = [100.0]
    for _ in range(days - 1):
        shock = rng.gauss(drift, vol)
        prices.append(round(prices[-1] * math.exp(shock), 4))
    return prices


def daily_returns(prices: list[float]) -> list[float]:
    return [math.log(b / a) for a, b in zip(prices, prices[1:])]


def sharpe_ratio(returns: list[float], risk_free_daily: float = 0.0) -> float:
    excess = [r - risk_free_daily for r in returns]
    sd = statistics.pstdev(excess)
    if sd == 0:
        return 0.0
    return (statistics.mean(excess) / sd) * math.sqrt(252)


def max_drawdown(prices: list[float]) -> float:
    peak = prices[0]
    worst = 0.0
    for price in prices:
        peak = max(peak, price)
        worst = max(worst, (peak - price) / peak)
    return worst


def main() -> None:
    prices = synthetic_prices(252, drift=0.0004, vol=0.012, seed=42)
    returns = daily_returns(prices)
    total = prices[-1] / prices[0] - 1.0
    print(f"start 100.00 end {prices[-1]:.2f} total return {total:+.1%}")
    print(f"annualized vol {statistics.pstdev(returns) * math.sqrt(252):.1%}, "
          f"Sharpe {sharpe_ratio(returns):.2f}, max drawdown {max_drawdown(prices):.1%}")
    # A flat series has no drawdown and no Sharpe signal.
    assert max_drawdown([100.0] * 10) == 0.0
    assert sharpe_ratio([0.0] * 10) == 0.0
    print("LAB OK finance")


if __name__ == "__main__":
    main()
