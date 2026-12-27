# Beta-gate owner checklist (Phase 31)

**Status: external beta NOT passed.** Code-doable TODO work is
exhausted (276 done / 11 open of 287). The 11 open items below all
need the owner (Smith) or an external party — no code change in this
repo can close them. This checklist says exactly what to do, what
evidence to capture, and where to record it, in the order to do them.

Companion docs: `docs/beta-evidence-index.md` (claim → evidence map
for a reviewer), `docs/pilot/release-gate.md` (the gate itself),
`docs/release-pack.md` (release notes + signing steps).

Phase 32 prep pack (everything doable without owner/external input;
none of it is evidence): `docs/staging-runbook.md` +
`scripts/staging-bringup.sh` (item 1), `docs/monitoring-drill.md` +
`scripts/monitoring-drill.sh` (item 4), `docs/signing-setup.md`
(item 5), `docs/oidc-design.md` (item 6), `docs/pilot/invite-pack.md`
(items 7–8), `docs/reviewer-outreach.md` (item 9). Validate with
`scripts/validate-beta-pack.py`.

How to use: do the items in order, capture the evidence named, record
it where named, then tick the TODO item in `TODO.md` with the evidence
link/date. Do not tick an item on intention — only on evidence.

---

## 1. Staging host + pilot-gate re-run (TODO 374, gate item 25)

- **Who:** Smith (provisions host), then anyone with shell access.
- **Do:** Provision one Linux staging host (VPS or spare machine,
  Docker installed). Deploy the pilot stack
  (`docker-compose.pilot.yml` + `deploy/Caddyfile.pilot`, restricted
  mode, TLS). Run `scripts/pilot-gate.sh` on that host.
- **Evidence:** full gate output (7/7) with host kernel version,
  commit SHA, date; TLS endpoint answering `/health`; one restricted
  Python job completing through the public endpoint.
- **Record:** paste output into `docs/pilot/release-gate.md` item 25
  and tick TODO 374's staging part.
- **Effort/cost:** ~half a day; VPS roughly US$5–20/month.

## 2. Cgroup kernel-enforcement evidence (TODO 99, gate item 16)

- **Who:** Smith or anyone with a disposable Linux VM where cgroup v2
  controllers are delegated (the dev VM has none).
- **Do:** On that VM, run the supervised tests with a delegated
  cgroup root so `--cgroup-procs` attach really happens; run a
  memory-exhaustion and a pids-exhaustion guest and confirm the
  kernel kills/limits them via `memory.max` / `pids.max`
  (`memory.swap.max=0`).
- **Evidence:** test output + `memory.events` / `pids.current`
  readings, kernel version, commit SHA, date.
- **Record:** `docs/security-evidence-matrix.md` cgroup rows +
  `docs/pilot/release-gate.md` item 16; tick TODO 99.
- **Effort/cost:** ~2–4 hours once a suitable VM exists; disposable
  VM roughly US$0–10.

## 3. Smoke-script evidence in disposable VM/CI (TODO 184, gate item 22)

- **Who:** same VM as item 2 (do them together).
- **Do:** Run the security smoke scripts there and attach versioned
  output (commit, kernel, command, pass/fail).
- **Evidence:** script output files with versions/dates.
- **Record:** link from `docs/pilot/release-gate.md` item 22; tick
  TODO 184.
- **Effort/cost:** ~1 hour on top of item 2.

## 4. Monitoring / alerts / runbook drill (TODO 369)

- **Who:** Smith on the staging host from item 1.
- **Do:** Point Prometheus at `/metrics`, load
  `monitoring/prometheus-rules.yml`, import
  `monitoring/grafana-dashboard.json`; fire one alert on purpose
  (e.g. stop the server) and walk one runbook in
  `docs/operations.md` end to end.
- **Evidence:** screenshot/export of dashboard with live data, alert
  firing + resolving timestamps, runbook walk notes.
- **Record:** tick TODO 369 with date + where evidence lives.
- **Effort/cost:** ~half a day; no extra cost on the staging host.

## 5. Release signing key (TODO 270)

- **Who:** Smith only (key custody).
- **Do:** Generate a cosign key pair offline; commit `cosign.pub`;
  store `COSIGN_PRIVATE_KEY` (+ password) as a GitHub Actions
  secret; add the release-job snippet from `docs/release-signing.md`
  to `.github/workflows/release.yml` via the GitHub web UI. Full
  steps: `docs/release-pack.md` § Signing.
- **Evidence:** a signed `SHA256SUMS.sig` from a real bundle +
  `cosign verify-blob` output.
- **Record:** tick TODO 270; note key fingerprint in
  `docs/release-signing.md`.
- **Effort/cost:** ~1 hour; free (cosign is open source). Back the
  private key up offline — losing it means re-keying.

## 6. OIDC federation decision + IdP (TODO 229)

- **Who:** Smith decides; implementation is code work after that.
- **Do:** Pick an IdP (e.g. Google, GitHub, Keycloak self-hosted) and
  register CortexEnv as a client; provide issuer URL + client ID.
  Until then auth stays HS256 JWT + API keys — do not claim OIDC.
- **Evidence:** IdP registration details (no secrets in repo);
  after implementation, a federated login test against the real IdP.
- **Record:** decision in `docs/projects.md`; tick TODO 229 only
  after the login test passes.
- **Effort/cost:** decision ~1 hour; Google/GitHub IdP free,
  Keycloak = one more small host.

## 7. Trusted pilot users, 5–10 (TODO 343)

- **Who:** Smith selects and invites.
- **Do:** Fill the roster (`docs/pilot/roster.md`), run
  `scripts/provision-pilot-users.sh`, hand keys over privately,
  send `docs/pilot/onboarding.md` + `docs/pilot/notice.md`.
- **Evidence:** roster filled (names stay private), provisioning
  output, invitations sent dates.
- **Record:** tick TODO 343 (no user names/keys in the repo).
- **Effort/cost:** ~half a day plus waiting for replies.

## 8. Pilot feedback / satisfaction data (TODO 355)

- **Who:** pilot users; Smith collects.
- **Do:** After real pilot use, collect feedback into
  `pilot-data/feedback.jsonl` (format in `scripts/pilot-metrics.sh`)
  and run the metrics script.
- **Evidence:** metrics output incl. satisfaction numbers from real
  feedback — never invented.
- **Record:** tick TODO 355 with the metrics summary.
- **Effort/cost:** depends on pilot length; ~1 hour to collect.

## 9. Independent security review (TODO 186, gate item 23)

- **Who:** external reviewer (not the author). Start outreach early —
  scheduling is the slow part — but the review itself is most useful
  after items 1–4 produce staging/cgroup evidence.
- **Do:** Give the reviewer `docs/beta-evidence-index.md` first; scope
  = supervisor boundary, seccomp profiles, auth/tenant isolation,
  durable store. Fix or explicitly accept every finding.
- **Evidence:** reviewer report with date, scope, findings, and
  disposition of each finding.
- **Record:** link/summary in `docs/pilot/release-gate.md` item 23;
  tick TODO 186.
- **Effort/cost:** days to weeks elapsed; cost varies widely —
  a focused review by an independent consultant is typically
  US$2,000–15,000; a university/community reviewer may be free but
  slower. Get quotes; do not guess a fixed price.

## 10. Confirm the security release gate (TODO 360)

- **Who:** Smith, after items 1–9.
- **Do:** Re-mark every item in `docs/pilot/release-gate.md`
  PASS/FAIL against the captured evidence. External beta may start
  only when no FAIL remains.
- **Evidence:** the updated gate doc with dates/links per item.
- **Record:** tick TODO 360 only when the gate is fully green.
- **Effort/cost:** ~1 hour once evidence exists.

## 11. Live hardware / live trading (TODO 419) — decision only

- **Who:** Smith.
- **Do:** Decide whether this ever becomes a separate approved
  product. It is **not** part of CortexEnv or the beta gate; nothing
  to build here.
- **Evidence:** the decision, recorded in `TODO.md`.
- **Effort/cost:** decision only.

---

## Suggested order summary

1. Staging host + gate re-run → 2. Cgroup evidence → 3. Smoke
evidence (same VM) → 4. Monitoring drill → 5. Signing key →
6. OIDC decision → 7. Pilot users → 8. Feedback → 9. Independent
review (start outreach in parallel with 1) → 10. Gate confirmation →
11. Live hardware/trading decision (any time).
