#!/usr/bin/env python3
"""Validate the Phase 27 Terraform example (deploy/terraform/).

Structural checks only — the development VM has no terraform binary,
so this is NOT `terraform validate`/`plan` evidence and the example
has not been applied against a real AWS account. See
deploy/terraform/README.md for that caveat.

Checks:
1. Expected files exist; braces balance in every .tf file.
2. Required blocks: terraform/provider aws, aws_instance,
   aws_security_group, encrypted EBS data volume.
3. The api_key variable is sensitive with no default, and no
   secret-looking literal is hardcoded anywhere in the example.
4. The README keeps its example-only caveat.

Usage: python3 scripts/validate-terraform.py
Exit code 0 = all checks passed.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TF_DIR = ROOT / "deploy" / "terraform"
FAILURES: list[str] = []
CHECKS = 0


def check(label: str, condition: bool, detail: str = "") -> None:
    global CHECKS
    CHECKS += 1
    if condition:
        print(f"ok   {label}")
    else:
        FAILURES.append(label)
        print(f"FAIL {label} {detail}")


def main() -> int:
    expected = ["main.tf", "variables.tf", "outputs.tf", "user_data.sh.tftpl", "README.md"]
    texts: dict[str, str] = {}
    for name in expected:
        path = TF_DIR / name
        check(f"exists: deploy/terraform/{name}", path.is_file())
        if path.is_file():
            texts[name] = path.read_text(encoding="utf-8")

    for name in ["main.tf", "variables.tf", "outputs.tf"]:
        text = texts.get(name, "")
        check(f"{name}: braces balance", text.count("{") == text.count("}"))

    main_tf = texts.get("main.tf", "")
    for needle, label in [
        ('required_providers', "aws provider pinned"),
        ('provider "aws"', "aws provider block"),
        ('resource "aws_instance" "cortexenv"', "ec2 instance"),
        ('resource "aws_security_group" "cortexenv"', "security group"),
        ('resource "aws_ebs_volume" "data"', "data volume"),
        ("encrypted         = true", "data volume encrypted"),
        ('http_tokens = "required"', "IMDSv2 required"),
        ("var.allowed_cidr_blocks", "ingress restricted to variable CIDRs"),
    ]:
        check(f"main.tf: {label}", needle in main_tf)

    variables = texts.get("variables.tf", "")
    api_key_block = re.search(r'variable "api_key" \{(.*?)\n\}', variables, re.S)
    check("variables.tf: api_key variable exists", api_key_block is not None)
    if api_key_block:
        block = api_key_block.group(1)
        check("variables.tf: api_key is sensitive", "sensitive   = true" in block)
        check(
            "variables.tf: api_key has no default",
            not re.search(r"^\s*default\s*=", block, re.M),
        )
    check(
        "variables.tf: allowed_cidr_blocks defaults to placeholder",
        "203.0.113.0/32" in variables,
    )

    joined = "\n".join(texts.values())
    check(
        "no hardcoded secret literals",
        not re.search(r'(api_key|password|secret)\s*=\s*"[^"$][^"]{7,}"', joined),
    )
    check(
        "user_data: data dir owned by container uid 10001",
        "chown 10001:10001" in texts.get("user_data.sh.tftpl", ""),
    )
    check(
        "README: example-only caveat present",
        "not" in texts.get("README.md", "") and "applied" in texts.get("README.md", ""),
    )

    if FAILURES:
        print(f"\nTERRAFORM VALIDATION FAILED: {len(FAILURES)}/{CHECKS} check(s)")
        return 1
    print(f"\nTERRAFORM VALIDATION OK ({CHECKS} checks)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
