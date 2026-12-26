#!/usr/bin/env python3
"""Robotics simulation lab: 2-link arm forward kinematics and a PID
controller driving a simulated joint to a target angle. Pure
simulation — no hardware is touched.
"""
import math


def forward_kinematics(l1: float, l2: float, theta1_deg: float, theta2_deg: float):
    """End-effector (x, y) for a planar 2-link arm."""
    t1 = math.radians(theta1_deg)
    t12 = math.radians(theta1_deg + theta2_deg)
    return (l1 * math.cos(t1) + l2 * math.cos(t12),
            l1 * math.sin(t1) + l2 * math.sin(t12))


class PidJoint:
    """One joint with inertia + damping, driven by a PID controller."""

    def __init__(self, kp: float, ki: float, kd: float):
        self.kp, self.ki, self.kd = kp, ki, kd
        self.angle = 0.0
        self.velocity = 0.0
        self.integral = 0.0
        self.prev_error = 0.0

    def step(self, target: float, dt: float) -> float:
        error = target - self.angle
        self.integral += error * dt
        derivative = (error - self.prev_error) / dt
        self.prev_error = error
        torque = self.kp * error + self.ki * self.integral + self.kd * derivative
        # Simple plant: torque accelerates, damping resists.
        self.velocity += (torque - 0.8 * self.velocity) * dt
        self.angle += self.velocity * dt
        return self.angle


def main() -> None:
    x, y = forward_kinematics(1.0, 0.8, 30.0, 45.0)
    print(f"arm tip at theta=(30,45): x={x:.3f} y={y:.3f}")
    joint = PidJoint(kp=8.0, ki=0.2, kd=2.0)
    for _ in range(800):
        joint.step(target=90.0, dt=0.01)
    print(f"joint settled at {joint.angle:.2f} deg (target 90)")
    assert abs(joint.angle - 90.0) < 1.0, "PID must settle near target"
    x, y = forward_kinematics(1.0, 0.8, joint.angle, -45.0)
    print(f"arm tip after move: x={x:.3f} y={y:.3f}")
    print("LAB OK robotics")


if __name__ == "__main__":
    main()
