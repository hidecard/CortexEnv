#!/usr/bin/env python3
"""Agriculture analytics lab: soil-moisture water balance,
irrigation scheduling, and a simple yield estimate. Model numbers
are illustrative teaching values, not agronomy advice.
"""


def simulate_field(days: int, rain_mm: list[float], et_mm_day: float = 4.5,
                   field_capacity_mm: float = 60.0, start_mm: float = 40.0,
                   irrigate_below_mm: float = 25.0, irrigation_mm: float = 20.0):
    """Daily soil-moisture balance with threshold irrigation."""
    moisture = start_mm
    irrigations = 0
    stress_days = 0
    history = []
    for day in range(days):
        moisture += rain_mm[day % len(rain_mm)]
        moisture = min(moisture, field_capacity_mm)  # excess drains away
        if moisture < irrigate_below_mm:
            moisture += irrigation_mm
            irrigations += 1
        moisture -= et_mm_day  # evapotranspiration
        moisture = max(moisture, 0.0)
        if moisture < 15.0:
            stress_days += 1
        history.append(round(moisture, 1))
    return {"history": history, "irrigations": irrigations, "stress_days": stress_days}


def yield_estimate_t_ha(stress_days: int, potential_t_ha: float = 6.0) -> float:
    """Each stress day costs 2% of potential yield (teaching model)."""
    return round(potential_t_ha * max(0.0, 1.0 - 0.02 * stress_days), 2)


def main() -> None:
    # A 90-day season: rain every ~9 days.
    rain = [12.0 if d % 9 == 0 else 0.0 for d in range(90)]
    result = simulate_field(90, rain)
    estimate = yield_estimate_t_ha(result["stress_days"])
    print(f"irrigations: {result['irrigations']}, stress days: {result['stress_days']}")
    print(f"final moisture: {result['history'][-1]} mm, yield estimate: {estimate} t/ha")
    assert result["irrigations"] > 0, "dry spells must trigger irrigation"
    dry = simulate_field(90, [0.0] * 90, irrigate_below_mm=0.0)
    print(f"no-rain/no-irrigation stress days: {dry['stress_days']}, "
          f"yield: {yield_estimate_t_ha(dry['stress_days'])} t/ha")
    assert dry["stress_days"] > result["stress_days"]
    print("LAB OK agriculture")


if __name__ == "__main__":
    main()
