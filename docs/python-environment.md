# Python environment template (Phase 15)

The Python adapter runs `python3 -I -S -` with source on stdin and a
cleared environment. The environment template defines the interpreter,
its flags, which host environment variables (if any) reach the child,
and which third-party packages the operator has installed in the
execution image and therefore allows code to import.

## Template

`crates/sandbox-runtime/src/python_env.rs` (`PythonEnvTemplate`).
Loads from `CORTEXENV_PYTHON_ENV_TEMPLATE` (a TOML file) when set,
otherwise the default is used. An example is
`deploy/python-env.toml.example`.

```toml
interpreter = "python3"
args = ["-I", "-S", "-"]
env_allowlist = []
allowlisted_packages = ["pandas", "polars", "numpy", "matplotlib", "scipy"]
```

Rules, enforced when the template loads (an invalid template fails
the execution instead of running with weakened isolation):

- `args` must keep `-I` (isolated mode: ignores `PYTHONPATH` and the
  user site) and `-S` (no `site` module), and must end with `-`
  (source comes from stdin).
- `interpreter` must be non-empty. `CORTEXENV_PYTHON` still overrides
  it, as before.
- `env_allowlist` entries must be plain variable names; the default
  is empty, so the child only gets `PYTHONIOENCODING` plus what the
  caller sets explicitly. Under the supervisor the allowlisted
  variables reach the supervisor process; the supervised child itself
  gets only what the supervisor passes on (today: `PYTHONIOENCODING`).

## Packages

The template documents availability; it is not a package manager.
Packages are installed into the execution image by the operator, and
the template lists what is there. The default template is stdlib-only
(`allowlisted_packages` empty). Anything not installed fails naturally
with `ModuleNotFoundError` inside the sandbox, and `pip install` from
user code cannot work: isolated mode, a cleared environment, and no
network (`network: deny`).

To make a package available: install it into the image that provides
the interpreter (or the supervisor's runtime root), then list it in
`allowlisted_packages` so the template documents it. `is_package_allowlisted`
is the lookup; there is no import scanner in the execution path.
