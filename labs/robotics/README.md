# Robotics simulation lab

Planar 2-link arm forward kinematics plus a PID joint controller on a simulated plant. Pure simulation; no hardware.

## Run

```bash
python3 lab.py
```

Stdlib-only Python 3.10+. The same `lab.py` can be submitted to
CortexEnv as a Python execution (`POST /v1/execute`, language
`python`) — it needs no network and no files.

## Exercises

1. Add inverse kinematics for a target (x, y).
2. Tune kp/ki/kd for faster settling without overshoot; plot the error.
3. Add gravity torque to the plant and see what the integral term does.
