# CortexEnv Helm chart

Single-node deployment of the CortexEnv API server in `restricted`
mode. This chart renders the same objects as
`deploy/kubernetes/` (raw manifests) with values for the parts an
operator normally changes.

## Install

```sh
# 1. Build/publish the image first (or use a published tag):
#    docker build -t cortexenv:0.1.0 .
#    docker push registry.example.com/cortexenv:0.1.0

# 2. Secrets — never commit real values. Either pre-create them:
kubectl -n cortexenv create secret generic cortexenv-secrets \
  --from-literal=CORTEXENV_API_KEY='<random 32+ chars>' \
  --from-literal=CORTEXENV_JWT_SECRET='<random 32+ chars>'
kubectl -n cortexenv create secret generic cortexenv-principals \
  --from-file=principals.json=config/principals.json
#    ...and install with --set secrets.create=false, or pass values:
helm install cortexenv deploy/helm/cortexenv \
  --set image.repository=registry.example.com/cortexenv \
  --set image.tag=0.1.0 \
  --set ingress.host=cortexenv.example.com \
  --set secrets.apiKey='<random 32+ chars>' \
  --set secrets.jwtSecret='<random 32+ chars>'

# 3. Check:
kubectl -n cortexenv get pods
kubectl -n cortexenv exec deploy/cortexenv -- wget -qO- http://127.0.0.1:8080/health
```

## Values worth changing

| Value | Default | Notes |
| --- | --- | --- |
| `replicaCount` | `1` | Fixed at 1: durable store is one PVC. Do not raise without the deferred multi-node item. |
| `image.repository` / `image.tag` | `cortexenv` / `latest` | Pin a tag in production. |
| `ingress.host` / `ingress.tlsSecretName` | `cortexenv.example.com` | Point at a real host + certificate. |
| `persistence.size` / `storageClassName` | `10Gi` / `standard` | Durable jobs/audit/quota live here. |
| `resources` | `500m/512Mi` req, `2/2Gi` lim | Raise if jobs OOM under load. |
| `secrets.create` | `true` | Set `false` when pre-creating Secrets with kubectl. |

## Validate without a cluster

```sh
bash scripts/validate-k8s.sh   # helm lint + helm template + YAML checks
```

See `docs/kubernetes.md` for prerequisites (user namespaces on
nodes, StorageClass, Ingress controller) and limitations.
