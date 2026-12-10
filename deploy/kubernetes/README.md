# CortexEnv — plain Kubernetes manifests

Same deployment as the Helm chart (`deploy/helm/cortexenv/`), written
out as static YAML for clusters without Helm.

## Install

```sh
# 1. Secrets first (never commit real values):
kubectl create namespace cortexenv
kubectl -n cortexenv create secret generic cortexenv-secrets \
  --from-literal=CORTEXENV_API_KEY='<random 32+ chars>' \
  --from-literal=CORTEXENV_JWT_SECRET='<random 32+ chars>'
kubectl -n cortexenv create secret generic cortexenv-principals \
  --from-file=principals.json=config/principals.json

# 2. Apply everything (secret.yaml in this directory holds
#    placeholders only — delete it or overwrite with the Secrets
#    above before applying, or the placeholders win):
kubectl apply -f deploy/kubernetes/ --exclude secret.yaml 2>/dev/null || \
  kubectl apply -f deploy/kubernetes/
#    If you applied secret.yaml with placeholders, replace them:
#    kubectl -n cortexenv create secret generic cortexenv-secrets \
#      --from-literal=... --dry-run=client -o yaml | kubectl apply -f -

# 3. Edit the Ingress host + TLS secret name for your domain:
#    deploy/kubernetes/ingress.yaml (cortexenv.example.com)

# 4. Check:
kubectl -n cortexenv get pods
kubectl -n cortexenv exec deploy/cortexenv -- wget -qO- http://127.0.0.1:8080/health
```

See `docs/kubernetes.md` for prerequisites and limitations.
Validate the YAML without a cluster with `bash scripts/validate-k8s.sh`.
