# GPU / ML execution profiles (Phase 29)

TODO 413.

## Profiles

Every execution request carries a `profile` (default
`standard`):

| Profile | Timeout default | Memory default | CPU | Processes / FDs | GPU |
|---|---|---|---|---|---|
| `standard` | 5 s | 128 MiB | 1 core | 32 / 64 | no |
| `ml_cpu` | 120 s | 2 GiB | 4 cores | 128 / 256 | no |
| `ml_gpu` | 300 s | 4 GiB | 4 cores | 128 / 256 | **required** |

A profile only fills in fields the caller left at the standard
default — explicitly set limits always win. The profile is
accepted on the plain request shape and the v1 contract
(`"profile": "ml_cpu"`), in the Python/TypeScript SDKs, and in
the MCP execute tool.

```bash
curl -X POST localhost:8080/v1/execute -H 'Content-Type: application/json' -d '{
  "language": "python",
  "code": "import statistics; print(statistics.mean(range(1000000)))",
  "profile": "ml_cpu"
}'
```

## GPU requirement (fail closed)

`ml_gpu` requires a GPU device on the host and **never silently
falls back to CPU**. Detection, in order:

1. `CORTEXENV_GPU_DEVICE` — if set, only this path counts and it
   must exist (set it to the device node, e.g. `/dev/nvidia0`).
2. `/dev/nvidia0` present.
3. `nvidia-smi` on `PATH`.

No device → the execution is rejected before any guest code runs
with an error naming the profile and the override variable.

## Honest limits

- The dev VM and CI runners have no GPU, so the verified branch
  is the fail-closed one plus `ml_cpu` execution. Real GPU
  execution is **unverified**.
- Restricted mode's pivot_root rootfs contains `/usr` only; GPU
  device nodes are not exposed inside it yet, so `ml_gpu` is a
  trusted-mode profile until device passthrough into the
  supervisor rootfs is implemented and reviewed. Guest
  environment is cleared by design; CUDA variables are not
  injected.
- No CUDA/ML libraries are bundled. The host Python environment
  provides whatever ML stack the operator installed (see
  `docs/python-environment.md` and the offline cache,
  `docs/offline-cache.md`, for model weights).

## Verified

- Profile default-filling unit tests (explicit limits win,
  legacy payloads default to `standard`).
- `ml_cpu` Python execution runs with the raised limits.
- `ml_gpu` with `CORTEXENV_GPU_DEVICE` pointing at a missing
  device fails closed before execution, deterministically on
  any host.
