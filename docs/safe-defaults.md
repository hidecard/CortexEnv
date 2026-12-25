# Safe defaults (Phase 15)

The server's defaults are fail-closed where a wrong default would
admit hostile code, and permissive only where the scope is local
development. This document pins them; the tests named below assert
each row, so a default cannot drift silently.

| Setting | Default | Why it is safe |
| --- | --- | --- |
| `CORTEXENV_SECURITY_MODE` | `trusted` | Development default only. It permits the current adapters for trusted local work; `restricted`/`production` gate execution per request behind the supervisor, and `hostile-code` fails at startup (`SecurityMode::ensure_startup_allowed`). Production deployments must set the mode explicitly — the pilot compose file sets `restricted`. |
| Network policy | `deny` | Every adapter rejects anything but `network: deny` today; the network namespace + seccomp `socket` deny enforce it where the supervisor runs. |
| Package installation | off | The Python child runs isolated (`-I -S`), with a cleared environment and no network, so `pip install` from user code cannot work. See `docs/python-environment.md`. |
| Output capture | 1 MiB per stream (`ResourceLimits::default().output_bytes`) | Bounded capture + the 1 MiB flood margin: a flooding child is throttled by the OS pipe after the margin instead of growing API memory. |
| Execution timeout | 5 s (`ResourceLimits::default().timeout_ms`) | Every execution is wrapped in a deadline; the child group is killed on expiry. |
| Memory | 128 MiB per execution (`memory_bytes`) | Enforced by the guest (WASM), cgroup/rlimit where configured (Python), and the supervisor's `RLIMIT_AS` (JS). |
| Concurrency | 128 queued jobs, bounded execution slots | The queue rejects with 503 when full instead of growing without bound. |
| Authentication | open when unconfigured | No API key/JWT means no auth — this is the local-dev default, not a production default. Set `CORTEXENV_API_KEY` or `CORTEXENV_JWT_SECRET` (≥ 32 bytes) for any shared deployment; the pilot provisioning script does this. |
| Audit | append-only, hash-chained | Always on; there is no flag to disable it. |
| Metrics | Operator+ only | `/metrics` requires an Operator role when auth is configured. |
| Agent LLM | unconfigured | No model, no key, no endpoint is ever guessed. Session runs fail closed with 503 until `CORTEXENV_LLM_*` is set. |
| Deletion approval | off (`CORTEXENV_REQUIRE_DELETE_APPROVAL=false`) | Destructive deletes are role-gated (Administrator); the approval gate is opt-in per deployment. |
| Guest-output redaction | off (`CORTEXENV_REDACT_GUEST_OUTPUT=false`) | Guest stdout/stderr and artifact bytes are the user's own program output and stay byte-faithful by default. Operators can opt in (Phase 27) to secret-redact stdout/stderr and UTF-8 artifacts before return/persistence; binary artifacts are never altered. Server logs, audit details, and error messages are always redacted. |

Tests pinning these: `sandbox-core` security-mode tests
(hostile-code fails startup; restricted gates per request),
`ResourceLimits::default()` value assertions in `sandbox-common`
plus the profile-defaults test in `sandbox-runtime`, the
`supervised_output_flood_is_truncated` + `drain_stream_stops_after_flood_margin`
tests in `sandbox-runtime`, and the session-run 503 test in
`sandbox-api`. The `trusted` mode default itself is documented in
`SecurityMode::configured()`; it is deliberately not asserted in a
test because the function reads process environment.
