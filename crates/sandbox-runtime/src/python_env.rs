//! Python environment template (Phase 15, TODO 133/134).
//!
//! The template defines the interpreter, its flags, which host
//! environment variables (if any) reach the child, and which
//! third-party packages the operator has installed in the execution
//! image and therefore allows code to import. It is configuration,
//! not a package manager: packages are installed into the image by
//! the operator, and the template documents what is available. The
//! default template is stdlib-only (`allowlisted_packages` empty);
//! anything not installed fails naturally with `ModuleNotFoundError`
//! inside the sandbox, and `pip install` from user code cannot work
//! (isolated mode, cleared environment, no network).
//!
//! The template loads from `CORTEXENV_PYTHON_ENV_TEMPLATE` (a TOML
//! file) when set, otherwise the default is used. A template file
//! that weakens isolation fails closed: the flags must keep `-I`
//! (isolated mode) and `-S` (no site-packages) and end with `-`
//! (read source from stdin), and the interpreter must be non-empty.
//! `CORTEXENV_PYTHON` still overrides the interpreter, as before.

use sandbox_common::SandboxError;
use serde::{Deserialize, Serialize};
use std::{ffi::OsString, path::Path};

/// Environment variable for the template file path.
pub const PYTHON_ENV_TEMPLATE_VAR: &str = "CORTEXENV_PYTHON_ENV_TEMPLATE";

/// Python environment template: interpreter, flags, environment
/// allowlist, and the packages installed in the execution image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PythonEnvTemplate {
    /// Interpreter selector (`python3` by default).
    pub interpreter: String,
    /// Interpreter flags. Must contain `-I` and `-S` and end with `-`.
    pub args: Vec<String>,
    /// Host environment variable names passed through to the child.
    /// Empty by default: the child only gets `PYTHONIOENCODING`.
    pub env_allowlist: Vec<String>,
    /// Third-party packages installed in the execution image and
    /// therefore importable. Empty means stdlib only.
    pub allowlisted_packages: Vec<String>,
}

impl Default for PythonEnvTemplate {
    fn default() -> Self {
        Self {
            interpreter: "python3".to_string(),
            args: vec!["-I".to_string(), "-S".to_string(), "-".to_string()],
            env_allowlist: Vec::new(),
            allowlisted_packages: Vec::new(),
        }
    }
}

fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

impl PythonEnvTemplate {
    /// Parse a TOML template, failing closed when it would weaken
    /// isolation (missing `-I`/`-S`, wrong final arg, empty
    /// interpreter, malformed names).
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let template: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        template.validate()
    }

    /// Validate an already-built template.
    pub fn validate(self) -> Result<Self, String> {
        if self.interpreter.trim().is_empty() {
            return Err("python environment template: interpreter must not be empty".into());
        }
        if !self.args.iter().any(|arg| arg == "-I") || !self.args.iter().any(|arg| arg == "-S") {
            return Err(
                "python environment template: args must keep -I (isolated) and -S (no site)".into(),
            );
        }
        if self.args.last().map(String::as_str) != Some("-") {
            return Err(
                "python environment template: args must end with - (source comes from stdin)"
                    .into(),
            );
        }
        for name in &self.env_allowlist {
            if !valid_env_name(name) {
                return Err(format!(
                    "python environment template: invalid environment variable name `{name}`"
                ));
            }
        }
        for name in &self.allowlisted_packages {
            if !valid_package_name(name) {
                return Err(format!(
                    "python environment template: invalid package name `{name}`"
                ));
            }
        }
        Ok(self)
    }

    /// Load the template: `CORTEXENV_PYTHON_ENV_TEMPLATE` file when
    /// set, otherwise the default. A set-but-unreadable or invalid
    /// file fails closed — the operator asked for that template.
    pub fn load() -> Result<Self, SandboxError> {
        let Some(path) = std::env::var_os(PYTHON_ENV_TEMPLATE_VAR) else {
            return Ok(Self::default());
        };
        let text = std::fs::read_to_string(Path::new(&path)).map_err(|error| {
            SandboxError::Runtime(format!(
                "could not read python environment template {}: {error}",
                path.to_string_lossy()
            ))
        })?;
        Self::from_toml(&text).map_err(SandboxError::Runtime)
    }

    /// Interpreter to launch: `CORTEXENV_PYTHON` wins over the
    /// template, as before; Windows falls back to `python`.
    pub fn effective_interpreter(&self) -> OsString {
        if let Some(executable) = std::env::var_os("CORTEXENV_PYTHON") {
            if !executable.is_empty() {
                return executable;
            }
        }
        #[cfg(windows)]
        {
            OsString::from("python")
        }
        #[cfg(not(windows))]
        {
            OsString::from(&self.interpreter)
        }
    }

    /// Whether a third-party package is listed as installed in the
    /// execution image. This documents availability; the interpreter
    /// itself enforces it by failing the import when the package is
    /// not installed.
    pub fn is_package_allowlisted(&self, name: &str) -> bool {
        self.allowlisted_packages
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(name))
    }

    /// Copy allowlisted host environment variables into a child
    /// command. The default template allows none, so the child keeps
    /// its cleared environment plus what the caller sets explicitly.
    /// Note: under the supervisor the variables reach the supervisor
    /// process; the supervised child itself gets only what the
    /// supervisor passes on (today: `PYTHONIOENCODING`).
    pub fn apply_env(&self, command: &mut std::process::Command) {
        for (name, value) in self.passthrough_env() {
            command.env(name, value);
        }
    }

    /// Allowlisted host variables present in this process, for
    /// callers (tokio commands) that cannot use [`Self::apply_env`].
    pub fn passthrough_env(&self) -> Vec<(String, OsString)> {
        self.env_allowlist
            .iter()
            .filter_map(|name| std::env::var_os(name).map(|value| (name.clone(), value)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_template_is_stdlib_only_and_isolated() {
        let template = PythonEnvTemplate::default();
        assert_eq!(template.interpreter, "python3");
        assert_eq!(template.args, vec!["-I", "-S", "-"]);
        assert!(template.env_allowlist.is_empty());
        assert!(template.allowlisted_packages.is_empty());
        assert!(!template.is_package_allowlisted("pandas"));
    }

    #[test]
    fn template_with_data_packages_parses() {
        let template = PythonEnvTemplate::from_toml(
            r#"
            interpreter = "python3"
            args = ["-I", "-S", "-"]
            allowlisted_packages = ["pandas", "polars", "numpy", "matplotlib", "scipy"]
            "#,
        )
        .unwrap();
        for package in ["pandas", "polars", "numpy", "matplotlib", "scipy"] {
            assert!(template.is_package_allowlisted(package), "{package}");
        }
        assert!(!template.is_package_allowlisted("requests"));
    }

    #[test]
    fn template_without_isolated_flags_is_rejected() {
        for args in [
            vec!["-S", "-"],
            vec!["-I", "-"],
            vec!["-I", "-S"],
            vec!["-I", "-S", "script.py"],
        ] {
            let template = PythonEnvTemplate {
                args: args.iter().map(ToString::to_string).collect(),
                ..PythonEnvTemplate::default()
            };
            assert!(
                template.validate().is_err(),
                "args {args:?} must be rejected"
            );
        }
        let error =
            PythonEnvTemplate::from_toml("interpreter = \"\"\nargs = [\"-I\", \"-S\", \"-\"]")
                .unwrap_err();
        assert!(error.contains("interpreter"), "{error}");
        let error = PythonEnvTemplate::from_toml(
            "args = [\"-I\", \"-S\", \"-\"]\nallowlisted_packages = [\"bad name!\"]",
        )
        .unwrap_err();
        assert!(error.contains("package"), "{error}");
        let error = PythonEnvTemplate::from_toml(
            "args = [\"-I\", \"-S\", \"-\"]\nenv_allowlist = [\"HAS=EQUALS\"]",
        )
        .unwrap_err();
        assert!(error.contains("environment variable"), "{error}");
    }

    #[test]
    fn apply_env_passes_only_allowlisted_variables() {
        std::env::set_var("CORTEXENV_TEST_PASS", "yes");
        std::env::set_var("CORTEXENV_TEST_BLOCK", "no");
        let template = PythonEnvTemplate {
            env_allowlist: vec!["CORTEXENV_TEST_PASS".to_string()],
            ..PythonEnvTemplate::default()
        };
        let mut command = std::process::Command::new("python3");
        template.apply_env(&mut command);
        let envs: Vec<(String, String)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value
                        .map(|v| v.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();
        assert!(
            envs.iter()
                .any(|(key, value)| key == "CORTEXENV_TEST_PASS" && value == "yes"),
            "allowlisted var must be passed: {envs:?}"
        );
        assert!(
            !envs.iter().any(|(key, _)| key == "CORTEXENV_TEST_BLOCK"),
            "non-allowlisted var must not be passed: {envs:?}"
        );
        std::env::remove_var("CORTEXENV_TEST_PASS");
        std::env::remove_var("CORTEXENV_TEST_BLOCK");
    }
}
