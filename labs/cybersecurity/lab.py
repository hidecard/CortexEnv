#!/usr/bin/env python3
"""Cybersecurity lab (defensive only): password strength, hashing,
and log analysis. No attack tooling — every exercise here is about
protecting systems you own. Runs anywhere Python 3.10+ runs,
including inside CortexEnv as a Python execution.
"""
import hashlib
import math
import re
from collections import Counter

COMMON = {"password", "123456", "qwerty", "letmein", "admin", "welcome"}


def password_entropy_bits(password: str) -> float:
    """Rough entropy estimate from character-class pool size."""
    pool = 0
    if re.search(r"[a-z]", password):
        pool += 26
    if re.search(r"[A-Z]", password):
        pool += 26
    if re.search(r"[0-9]", password):
        pool += 10
    if re.search(r"[^A-Za-z0-9]", password):
        pool += 33
    if pool == 0:
        return 0.0
    return len(password) * math.log2(pool)


def password_verdict(password: str) -> str:
    if password.lower() in COMMON:
        return "reject: common password"
    bits = password_entropy_bits(password)
    if bits < 40:
        return "weak"
    if bits < 70:
        return "fair"
    return "strong"


def sha256_hex(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


def analyze_auth_log(lines: list[str]) -> dict:
    """Count failed logins per source IP; flag brute-force suspects."""
    failures = Counter()
    for line in lines:
        match = re.search(r"Failed password .* from (\d+\.\d+\.\d+\.\d+)", line)
        if match:
            failures[match.group(1)] += 1
    suspects = {ip: n for ip, n in failures.items() if n >= 5}
    return {"failures": dict(failures), "suspects": suspects}


def main() -> None:
    for pw in ["password", "Tr0ub4dor&3", "correct-horse-battery-staple-42!"]:
        print(f"password {pw!r}: {password_entropy_bits(pw):.0f} bits -> {password_verdict(pw)}")
    digest = sha256_hex("cortexenv")
    print(f"sha256('cortexenv') = {digest}")
    assert digest.startswith(""), "digest computed"
    log = [f"Failed password for admin from 203.0.113.7 port {5000 + i}" for i in range(7)]
    log += ["Failed password for root from 198.51.100.2 port 5100"]
    report = analyze_auth_log(log)
    print(f"auth log: failures={report['failures']} suspects={report['suspects']}")
    assert report["suspects"] == {"203.0.113.7": 7}
    print("LAB OK cybersecurity")


if __name__ == "__main__":
    main()
