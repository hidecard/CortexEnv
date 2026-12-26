#!/usr/bin/env python3
"""IoT/device gateway lab: simulated sensor telemetry, gateway-side
aggregation, threshold alerting, and store-and-forward batching.
Simulation only — no real device or network access. The same code
shape runs on a gateway process or inside CortexEnv.
"""
import math
from dataclasses import dataclass, field


@dataclass
class Reading:
    device: str
    ts: int
    temperature_c: float
    humidity_pct: float


def simulate(device: str, steps: int, seed_phase: float) -> list[Reading]:
    """Deterministic diurnal temperature/humidity curve."""
    readings = []
    for t in range(steps):
        temp = 28.0 + 4.0 * math.sin(seed_phase + t / 6.0)
        humidity = 70.0 - 10.0 * math.sin(seed_phase + t / 6.0)
        readings.append(Reading(device, t, round(temp, 2), round(humidity, 2)))
    return readings


@dataclass
class Gateway:
    """Aggregates readings, raises alerts, batches uplinks."""

    temp_alert_c: float = 31.0
    batch_size: int = 10
    buffer: list[Reading] = field(default_factory=list)
    alerts: list[str] = field(default_factory=list)
    batches_sent: int = 0

    def ingest(self, reading: Reading) -> None:
        if reading.temperature_c > self.temp_alert_c:
            self.alerts.append(
                f"{reading.device} t={reading.ts} temp {reading.temperature_c}C over {self.temp_alert_c}C"
            )
        self.buffer.append(reading)
        if len(self.buffer) >= self.batch_size:
            self.flush()

    def flush(self) -> dict | None:
        if not self.buffer:
            return None
        batch, self.buffer = self.buffer, []
        self.batches_sent += 1
        return {
            "count": len(batch),
            "avg_temp_c": round(sum(r.temperature_c for r in batch) / len(batch), 2),
            "max_temp_c": max(r.temperature_c for r in batch),
        }


def main() -> None:
    gateway = Gateway()
    for device, phase in [("sensor-a", 0.0), ("sensor-b", 1.5)]:
        for reading in simulate(device, 24, phase):
            gateway.ingest(reading)
    last = gateway.flush()
    print(f"batches sent: {gateway.batches_sent}, last batch: {last}")
    print(f"alerts: {len(gateway.alerts)} (first: {gateway.alerts[0] if gateway.alerts else 'none'})")
    assert gateway.batches_sent == 5  # 48 readings, batch 10 + final flush
    assert gateway.alerts, "diurnal peak must cross the alert threshold"
    print("LAB OK iot-gateway")


if __name__ == "__main__":
    main()
