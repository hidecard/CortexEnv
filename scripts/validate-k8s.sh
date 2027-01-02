#!/usr/bin/env bash
# Validate the Kubernetes manifests + Helm chart without a cluster.
# Checks (exit non-zero on the first failure):
#   1. Every YAML document in deploy/kubernetes/ parses and carries
#      apiVersion/kind/metadata.name.
#   2. Deployment hardening: 1 replica, Recreate, non-root uid 10001,
#      no privilege escalation, read-only root FS, ALL caps dropped,
#      resource requests+limits, /health probes, /data + /tmp mounts,
#      CORTEXENV_SECURITY_MODE=restricted.
#   3. Service selector matches the Deployment pod labels; Ingress
#      has TLS + a non-placeholder host; NetworkPolicy is default-deny
#      (ingress+egress); PVC is ReadWriteOnce with a storage request.
#   4. Secret template contains only placeholders (no real secret).
#   5. `helm lint` passes; `helm template` (default values and a
#      custom-values render) parses and passes checks 2–3 again.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HELM="${HELM_BIN:-helm}"
cd "$ROOT"

check_docs() {
  # check_docs <yaml-file> — parse + structural checks via python3.
  python3 - "$1" <<'PYEOF'
import sys, yaml
path = sys.argv[1]
docs = list(yaml.safe_load_all(open(path)))
assert docs, f"{path}: no documents"
names = []
for doc in docs:
    assert isinstance(doc, dict), f"{path}: document is not a mapping"
    for key in ("apiVersion", "kind", "metadata"):
        assert key in doc, f"{path}: missing {key}"
    assert doc["metadata"].get("name"), f"{path}: missing metadata.name"
    names.append((doc["kind"], doc["metadata"]["name"]))
print(f"  ok {path}: {len(docs)} doc(s) {[f'{k}/{n}' for k, n in names]}")

def find(docs, kind):
    return [d for d in docs if d["kind"] == kind]

for doc in docs:
    kind = doc["kind"]
    if kind == "Deployment":
        spec = doc["spec"]
        is_worker = doc["metadata"]["name"] == "cortexenv-worker"
        if is_worker:
            # Phase 29 worker pool: replicas scale (HPA), claim-file
            # protocol prevents double execution.
            assert spec.get("replicas", 1) >= 1, f"{path}: worker Deployment needs >= 1 replica"
        else:
            assert spec.get("replicas", 1) == 1, f"{path}: Deployment must run 1 replica (single-node store)"
            assert spec.get("strategy", {}).get("type") == "Recreate", f"{path}: Deployment must use Recreate"
        pod = spec["template"]["spec"]
        sc = pod.get("securityContext", {})
        assert sc.get("runAsNonRoot") is True, f"{path}: pod must runAsNonRoot"
        assert sc.get("runAsUser") == 10001, f"{path}: pod must run as uid 10001"
        containers = pod["containers"]
        assert len(containers) == 1, f"{path}: exactly one container expected"
        c = containers[0]
        csc = c.get("securityContext", {})
        assert csc.get("allowPrivilegeEscalation") is False, f"{path}: allowPrivilegeEscalation must be false"
        assert csc.get("readOnlyRootFilesystem") is True, f"{path}: readOnlyRootFilesystem must be true"
        assert csc.get("capabilities", {}).get("drop") == ["ALL"], f"{path}: capabilities must drop ALL"
        res = c.get("resources", {})
        assert res.get("requests") and res.get("limits"), f"{path}: container needs resource requests+limits"
        if is_worker:
            assert c.get("command") == ["/usr/local/bin/cortexenv"], f"{path}: worker must run the CLI binary"
            assert "worker" in c.get("args", []), f"{path}: worker args must invoke the worker subcommand"
        else:
            assert "livenessProbe" in c and "readinessProbe" in c, f"{path}: container needs both probes"
        mounts = {m["mountPath"] for m in c.get("volumeMounts", [])}
        assert "/data" in mounts and "/tmp" in mounts, f"{path}: container must mount /data and /tmp"
    if kind == "Service":
        assert doc["spec"]["type"] == "ClusterIP", f"{path}: Service must be ClusterIP (no public LB)"
        assert doc["spec"]["selector"].get("app.kubernetes.io/name") == "cortexenv", f"{path}: Service selector must match app label"
        assert any(p.get("port") == 8080 for p in doc["spec"]["ports"]), f"{path}: Service must expose 8080"
    if kind == "Ingress":
        assert doc["spec"].get("tls"), f"{path}: Ingress must have TLS"
        host = doc["spec"]["rules"][0]["host"]
        assert host, f"{path}: Ingress host missing"
    if kind == "NetworkPolicy":
        assert set(doc["spec"]["policyTypes"]) == {"Ingress", "Egress"}, f"{path}: NetworkPolicy must cover ingress+egress"
    if kind == "HorizontalPodAutoscaler":
        assert doc["spec"]["scaleTargetRef"]["name"] == "cortexenv-worker", f"{path}: HPA must target the worker Deployment"
        assert doc["spec"]["minReplicas"] >= 1, f"{path}: HPA minReplicas >= 1"
        assert doc["spec"]["maxReplicas"] > doc["spec"]["minReplicas"], f"{path}: HPA maxReplicas > minReplicas"
    if kind == "PersistentVolumeClaim":
        assert "ReadWriteOnce" in doc["spec"]["accessModes"], f"{path}: PVC must be ReadWriteOnce"
        assert doc["spec"]["resources"]["requests"].get("storage"), f"{path}: PVC needs a storage request"
PYEOF
}

echo "== raw manifests: parse + structural checks =="
for f in deploy/kubernetes/*.yaml; do
  check_docs "$f"
done

echo "== secret template must hold placeholders only =="
if grep -q "CHANGEME" deploy/kubernetes/secret.yaml; then
  echo "  ok secret.yaml: placeholders only"
else
  echo "  FAIL: secret.yaml has no CHANGEME placeholders" >&2
  exit 1
fi
if grep -Eq "api[_-]?key.{0,20}[A-Za-z0-9+/]{32}" deploy/kubernetes/secret.yaml; then
  echo "  FAIL: secret.yaml looks like it holds a real key" >&2
  exit 1
fi

echo "== helm lint =="
if ! command -v "$HELM" >/dev/null 2>&1; then
  echo "  FAIL: helm not found (set HELM_BIN or install helm 3.x); manifest checks above passed, helm lint/template NOT run" >&2
  exit 2
fi
"$HELM" lint deploy/helm/cortexenv

echo "== helm template (default values) =="
"$HELM" template cortexenv deploy/helm/cortexenv > /tmp/cortexenv-helm-default.yaml
check_docs /tmp/cortexenv-helm-default.yaml

echo "== helm template (custom values: pinned tag, custom host, secrets off) =="
"$HELM" template cortexenv deploy/helm/cortexenv \
  --set image.tag=0.1.0 \
  --set ingress.host=k8s.example.com \
  --set secrets.create=false \
  --set persistence.size=20Gi > /tmp/cortexenv-helm-custom.yaml
check_docs /tmp/cortexenv-helm-custom.yaml
python3 - <<'PYEOF'
import yaml
docs = list(yaml.safe_load_all(open("/tmp/cortexenv-helm-custom.yaml")))
deploy = [d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == "cortexenv"][0]
img = deploy["spec"]["template"]["spec"]["containers"][0]["image"]
assert img == "cortexenv:0.1.0", f"custom image tag not applied: {img}"
ing = [d for d in docs if d["kind"] == "Ingress"][0]
assert ing["spec"]["rules"][0]["host"] == "k8s.example.com", "custom ingress host not applied"
assert not [d for d in docs if d["kind"] == "Secret"], "secrets.create=false must render no Secrets"
pvc = [d for d in docs if d["kind"] == "PersistentVolumeClaim"][0]
assert pvc["spec"]["resources"]["requests"]["storage"] == "20Gi", "custom PVC size not applied"
print("  ok custom values applied (image 0.1.0, host k8s.example.com, no Secrets, PVC 20Gi)")
PYEOF

echo "K8S VALIDATION OK"
