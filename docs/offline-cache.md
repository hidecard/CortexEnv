# Offline package/model cache (Phase 28)

`cortexenv cache` is a content-addressed store for files the operator
wants available without network access: Python wheels for image
builds, model weights for the local agent, datasets, and similar
blobs.

```sh
# Add files (identical content is stored once)
cortexenv cache add ./numpy-2.0-cp312-manylinux.whl --kind wheel
cortexenv cache add ./qwen2.5-3b.gguf --kind model

cortexenv cache list
cortexenv cache verify            # rehash everything; fails on rot
cortexenv cache path qwen2.5-3b.gguf
cortexenv cache prune --max-bytes 5000000000   # evict oldest first

# Materialize a wheelhouse for an offline Docker/image build
cortexenv cache export --kind wheel --out ./wheelhouse
pip download --no-index --find-links ./wheelhouse numpy  # example
```

Layout: objects at `<cache-dir>/objects/<sha256>`, names/kinds/sizes
in `<cache-dir>/index.json` (atomic writes). Cache directory
resolution: `--cache-dir`, then `CORTEXENV_CACHE_DIR`, then
`<data-dir>/cache` (`--data-dir` defaults to `cortexenv-data`).

## Scope and limits (honest)

- The cache is **operator-side**. Guest code still cannot
  `pip install` — isolated mode (`-I -S`), cleared environment, and
  no network are by design. The cache feeds image builds (export a
  wheelhouse, install into the execution image, list the packages in
  the Python environment template) and local model files.
- `verify` detects missing/corrupt objects before use; it does not
  repair them — re-add the file from a trusted source.
- Entries are not signed; integrity is the SHA-256 in the index, so
  protect `index.json` like any other operator state.
- Kinds are free-form labels (`wheel`, `model`, `file`, …), not a
  package manager: no dependency resolution, no version solving.

Tests: 5 CLI cache tests (add/list/path/dedupe, verify detects
corruption + missing, prune evicts oldest + unreferenced objects,
export by kind, invalid kind/name fail closed).
