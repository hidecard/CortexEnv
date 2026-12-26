# Kubernetes deployment

CortexEnv runs on Kubernetes as a **single-node** deployment: one API
pod + one ReadWriteOnce PVC holding the durable store (jobs, audit,
quota, projects, sessions). Two ways to install it — raw manifests
(`deploy/kubernetes/`) or the Helm chart (`deploy/helm/cortexenv/`);
both render the same objects. Validate either without a cluster with
`bash scripts/validate-k8s.sh` (needs `helm` on PATH or `HELM_BIN`
set; a copy is kept at `~/workspace/cortexenv-check/bin/helm` in the
dev VM, it is not part of the repo).

## Prerequisites

- A cluster with a StorageClass (defaults use `standard`), an
  Ingress controller (defaults assume ingress-nginx), and a TLS
  certificate for your host (cert-manager or manual).
- **Unprivileged user namespaces on every node** — the supervisor
  creates user/mount/PID/network namespaces as an unprivileged user
  (uid 10001, no `privileged: true` anywhere). On Debian/Ubuntu
  nodes that means `kernel.unprivileged_userns_clone=1`. If the
  kernel refuses, the server still starts (health/metrics serve) but
  every execution in `restricted` mode fails closed with
  `Isolation` — that is the gate working, not a crash.
- An image: `docker build -t cortexenv:0.1.0 .` and push it to a
  registry the cluster can pull from. Pin a tag in production
  (`image.tag`, not `latest`).

## Install

Helm (recommended):

```sh
kubectl -n cortexenv create secret generic cortexenv-secrets \
  --from-literal=CORTEXENV_API_KEY='<random 32+ chars>' \
  --from-literal=CORTEXENV_JWT_SECRET='<random 32+ chars>'
kubectl -n cortexenv create secret generic cortexenv-principals \
  --from-file=principals.json=config/principals.json
helm install cortexenv deploy/helm/cortexenv \
  --set image.repository=registry.example.com/cortexenv \
  --set image.tag=0.1.0 \
  --set ingress.host=cortexenv.example.com \
  --set secrets.create=false
```

Raw manifests: `deploy/kubernetes/README.md` (same steps, `kubectl
apply -f deploy/kubernetes/`).

## What is deployed

| Object | Notes |
| --- | --- |
| Namespace `cortexenv` | Everything lives here. |
| Deployment `cortexenv` (1 replica, `Recreate`) | API server on 8080, `/health` liveness+readiness probes. |
| Service `cortexenv` (ClusterIP) | Internal only; TLS terminates at the Ingress. |
| Ingress | TLS + forced redirect; `proxy-body-size: 12m` for uploads. |
| PVC `cortexenv-data` (10Gi, RWO) | The only stateful piece. Back up with `cortexenv backup`. |
| ConfigMap `cortexenv-config` | Non-secret env (mode, limits, retention). |
| Secrets | API key + JWT secret; principals file mounted read-only at `/config/principals.json`. Placeholders only in-repo. |
| ServiceAccount `cortexenv` | **No Role/RoleBinding**: the server never calls the K8s API. |
| NetworkPolicy (default-deny) | Ingress only from the Ingress controller; egress DNS only. |
| PodDisruptionBudget (`minAvailable: 1`) | Blocks voluntary eviction of the only pod. |
| Deployment `cortexenv-worker` (Phase 29) | Worker pool claiming jobs from the shared `/data` (atomic claim protocol). Set `CORTEXENV_EXTERNAL_WORKERS=true` on the API when workers own execution. |
| HorizontalPodAutoscaler `cortexenv-worker` (Phase 29) | Scales workers 1–8 on CPU 70%; queue-depth scaling needs a custom-metrics adapter. |

## Security posture

Mirrors the Docker Compose pilot: uid 10001, non-root, read-only
root filesystem, no privilege escalation, ALL capabilities dropped,
`seccompProfile: RuntimeDefault`, emptyDir `/tmp` (128 MiB),
`restricted` security mode (Python/WASM/JavaScript behind the
supervisor only). The pod itself is unprivileged — isolation comes
from the supervisor's namespaces + seccomp, not from pod privilege.

## Limitations (honest)

- **One API replica.** The durable store is local disk on one PVC;
  the API Deployment is `Recreate` for that reason. Execution
  scales out through the Phase 29 worker pool instead
  (`docs/worker-pool.md`): workers claim jobs from the shared
  data directory, and the HPA scales worker replicas. True
  multi-node workers need a ReadWriteMany volume — the shipped
  PVC is RWO (single-node multi-attach only). Distributed quota
  remains open (Redis item).
- **No staging evidence.** These manifests were validated by
  `scripts/validate-k8s.sh` (YAML parse + structural checks +
  `helm lint` + `helm template`) in the dev VM. They have NOT been
  applied to a real cluster — first apply is still unproven, and
  the external-beta gate still needs staging-host verification.
- **Multi-region is per-deployment.** One cluster = one region
  (`CORTEXENV_REGION` stamp + strict-residency sync refusal,
  Phase 29, `docs/multi-region.md`); run one deployment per
  region. No cross-region replication.
