#!/usr/bin/env python3
"""Validate the Phase 32 beta-gate prep pack.

Checks the prepared docs/scripts exist, cross-link, keep the
beta-NOT-passed wording, contain evidence templates, and contain
no private-key material. Exit 0 only if every check passes.
"""
import os
import re
import sys

ROOT = os.path.join(os.path.dirname(__file__), "..")
os.chdir(ROOT)
fail = 0
count = 0


def check(cond, label):
    global fail, count
    count += 1
    print(("OK   " if cond else "FAIL ") + label)
    if not cond:
        fail += 1


pack = {
    "scripts/staging-bringup.sh": ["--preflight", "--dry-run", "--evidence",
                                   "never commit"],
    "scripts/monitoring-drill.sh": ["--live-steps", "TODO 369"],
    "docs/staging-runbook.md": ["No staging evidence exists yet",
                                "Evidence template", "TODO 374"],
    "docs/monitoring-drill.md": ["No drill evidence exists yet",
                                 "Evidence template"],
    "docs/oidc-design.md": ["OIDC is NOT implemented", "Decision Smith"],
    "docs/pilot/invite-pack.md": ["No pilot users exist",
                                  "Invite message — English",
                                  "Invite message — Myanmar",
                                  "Feedback questions"],
    "docs/reviewer-outreach.md": ["No reviewer has", "Evidence bundle",
                                  "Draft message"],
    "docs/signing-setup.md": ["Nothing is signed today",
                              "never commit", "verify-blob"],
}
for path, needles in pack.items():
    exists = os.path.isfile(path)
    check(exists, f"{path} exists")
    if not exists:
        continue
    body = open(path, encoding="utf-8").read()
    for needle in needles:
        check(needle in body, f"{path} contains {needle!r}")
    check("PRIVATE KEY-----" not in body.replace("`PRIVATE KEY`", ""),
          f"{path} has no private-key material")

for script in ["scripts/staging-bringup.sh", "scripts/monitoring-drill.sh"]:
    check(os.access(script, os.X_OK), f"{script} executable")

checklist = open("docs/beta-gate-checklist.md", encoding="utf-8").read()
for ref in ["staging-runbook.md", "monitoring-drill.md", "oidc-design.md",
            "invite-pack.md", "reviewer-outreach.md", "signing-setup.md"]:
    check(ref in checklist, f"checklist links {ref}")
check("external beta NOT passed" in checklist,
      "checklist keeps beta-NOT-passed wording")

readme = open("README.md", encoding="utf-8").read()
check("beta-gate-checklist.md" in readme, "README links checklist")
check("External beta is NOT passed" in readme,
      "README keeps beta-NOT-passed wording")

todo = open("TODO.md", encoding="utf-8").read()
done = len(re.findall(r"^- \[x\]", todo, re.M))
open_ = len(re.findall(r"^- \[ \]", todo, re.M))
check((done, open_) == (276, 11),
      f"TODO counts unchanged 276/11 (got {done}/{open_})")

print(f"{count - fail}/{count} checks OK")
sys.exit(1 if fail else 0)
