# Independent reviewer outreach pack (Phase 32)

Checklist item 9 (TODO 186, gate item 23). Draft ready; Smith sends.
Start outreach early (scheduling is slow), review itself after
staging/cgroup evidence (checklist items 1–4). **No reviewer has
been engaged; no review exists.**

## Scope to offer

Supervisor boundary (namespaces, pivot_root rootfs, seccomp
profiles, capability drop), auth + tenant isolation, durable
store/audit chain, restricted-mode fail-closed behavior. Out of
scope unless quoted separately: frontend, SDKs, desktop shell,
GPU/Redis/Tauri unverified surfaces (listed honestly in the
evidence index).

## Evidence bundle to send

1. `docs/beta-evidence-index.md` — start here (claims with/without
   evidence, audit path).
2. `docs/security-evidence-matrix.md` — per-control detail.
3. `docs/pilot/release-gate.md` — 25-item gate with verdicts.
4. `docs/beta-gate-checklist.md` — what owner/external work remains.
5. Repo + CI run 156 (Ubuntu/Windows/Docker/Trivy green).
6. `scripts/pilot-gate.sh` output from staging once item 1 lands.

## Draft message

> Subject: Independent security review — CortexEnv sandbox engine
>
> Hi <name>, I build CortexEnv, an open-source Rust sandbox engine
> for executing untrusted code (Wasmtime/Axum, Linux supervisor
> with namespaces/seccomp/pivot_root). Before any external beta I
> want an independent review of the isolation boundary, auth/tenant
> isolation, and durable store.
>
> I've prepared an evidence index that separates proven claims from
> unproven ones (cgroup enforcement and staging evidence are still
> being captured — I'd rather you see the gaps than discover them):
> <link to docs/beta-evidence-index.md>
>
> Could you quote scope, timeline, and price? Happy to do a short
> call first. Findings can be public after fixes, with credit.
>
> — Smith, <contact>

## Handling findings

Every finding gets fixed or explicitly accepted with a written
rationale; dispositions recorded in `docs/pilot/release-gate.md`
item 23. TODO 186 ticks only with the reviewer report + dispositions.
