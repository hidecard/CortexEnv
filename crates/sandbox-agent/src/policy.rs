//! File read/write policy for the agent.
//!
//! Agent file access is limited to the execution workspace. Host paths,
//! secret files, and the Docker socket are never reachable through the
//! agent, regardless of what the model asks for. Paths are validated
//! before any read: absolute paths, parent traversal, and secret or
//! forbidden names are rejected, and the resolved path must stay inside
//! the workspace root.

use std::path::{Component, Path, PathBuf};
use thiserror::Error;

/// Error returned when a path violates the file policy.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PolicyError {
    /// The path is absolute; only workspace-relative paths are allowed.
    #[error("absolute paths are not allowed for agent file access")]
    AbsolutePath,
    /// The path escapes the workspace (`..` or a forbidden prefix).
    #[error("path escapes the execution workspace")]
    Escape,
    /// The path names a secret or credential file.
    #[error("secret files are not accessible to the agent")]
    SecretPath,
    /// The path names a forbidden host location.
    #[error("host paths are not accessible to the agent")]
    ForbiddenPath,
}

/// File names (lowercase) that are always treated as secrets.
const SECRET_FILE_NAMES: &[&str] = &[
    ".env",
    ".env.local",
    "credentials.json",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
];

/// Forbidden path prefixes (host locations, never inside a workspace).
const FORBIDDEN_PREFIXES: &[&str] = &[
    "/etc",
    "/proc",
    "/sys",
    "/dev",
    "/root",
    "/var/run/docker.sock",
    "/run/docker.sock",
    "docker.sock",
];

/// Policy for agent file access inside one execution workspace.
#[derive(Debug, Clone)]
pub struct WorkspacePolicy {
    /// Workspace root all agent paths must stay inside.
    root: PathBuf,
}

impl WorkspacePolicy {
    /// Create a policy for a workspace root.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Validate a workspace-relative path for reading. Returns the
    /// resolved path inside the workspace, or a policy error.
    pub fn validate_read(&self, path: &str) -> Result<PathBuf, PolicyError> {
        self.validate(path)
    }

    /// Validate a workspace-relative path for writing. Same rules as
    /// reading: writes never leave the workspace either.
    pub fn validate_write(&self, path: &str) -> Result<PathBuf, PolicyError> {
        self.validate(path)
    }

    fn validate(&self, path: &str) -> Result<PathBuf, PolicyError> {
        let candidate = Path::new(path);
        if candidate.is_absolute() {
            return Err(PolicyError::AbsolutePath);
        }
        let lowered = path.to_lowercase();
        for prefix in FORBIDDEN_PREFIXES {
            if lowered == *prefix || lowered.starts_with(&format!("{prefix}/")) {
                return Err(PolicyError::ForbiddenPath);
            }
        }
        let mut resolved = self.root.clone();
        for component in candidate.components() {
            match component {
                Component::Normal(name) => {
                    let name_lower = name.to_string_lossy().to_lowercase();
                    if is_secret_name(&name_lower) {
                        return Err(PolicyError::SecretPath);
                    }
                    resolved.push(name);
                }
                Component::CurDir => {}
                // `..`, root, and Windows prefixes escape or bypass.
                _ => return Err(PolicyError::Escape),
            }
        }
        if resolved == self.root {
            return Err(PolicyError::Escape);
        }
        Ok(resolved)
    }
}

/// Whether a single file name is a secret file.
pub fn is_secret_name(lowercase_name: &str) -> bool {
    if SECRET_FILE_NAMES.contains(&lowercase_name) {
        return true;
    }
    if lowercase_name.contains("secret")
        || lowercase_name.contains("credential")
        || lowercase_name.contains("private_key")
        || lowercase_name.contains("passwd")
    {
        return true;
    }
    lowercase_name.ends_with(".pem")
        || lowercase_name.ends_with(".key")
        || lowercase_name.ends_with(".p12")
        || lowercase_name.starts_with("id_rsa")
        || lowercase_name.starts_with("id_ed25519")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> WorkspacePolicy {
        WorkspacePolicy::new("/workspace/job-1")
    }

    #[test]
    fn workspace_relative_paths_are_allowed() {
        assert_eq!(
            policy().validate_read("data/sales.csv").unwrap(),
            PathBuf::from("/workspace/job-1/data/sales.csv")
        );
        assert_eq!(
            policy().validate_write("out/chart.svg").unwrap(),
            PathBuf::from("/workspace/job-1/out/chart.svg")
        );
        assert_eq!(
            policy().validate_read("./data/a.json").unwrap(),
            PathBuf::from("/workspace/job-1/data/a.json")
        );
    }

    #[test]
    fn absolute_and_traversal_paths_are_rejected() {
        for path in [
            "/etc/passwd",
            "/workspace/job-1/data.csv",
            "../outside.txt",
            "data/../../outside.txt",
            "/",
            "",
            ".",
        ] {
            assert!(policy().validate_read(path).is_err(), "{path}");
        }
    }

    #[test]
    fn secret_files_are_rejected_anywhere_in_the_workspace() {
        for path in [
            ".env",
            "data/.env",
            "id_rsa",
            "keys/server.pem",
            "certs/tls.key",
            "my_secret_notes.txt",
            "aws_credentials.csv",
            "private_key.txt",
        ] {
            assert_eq!(
                policy().validate_read(path),
                Err(PolicyError::SecretPath),
                "{path}"
            );
        }
    }

    #[test]
    fn host_paths_and_the_docker_socket_are_rejected() {
        for path in [
            "/proc/self/environ",
            "/sys/kernel",
            "/dev/null",
            "/root/.ssh/id_rsa",
            "/var/run/docker.sock",
            "/run/docker.sock",
        ] {
            let err = policy().validate_read(path);
            assert!(
                matches!(
                    err,
                    Err(PolicyError::AbsolutePath)
                        | Err(PolicyError::ForbiddenPath)
                        | Err(PolicyError::SecretPath)
                ),
                "{path}: {err:?}"
            );
        }
        // Relative docker-socket name is forbidden even without a slash.
        assert_eq!(
            policy().validate_read("docker.sock"),
            Err(PolicyError::ForbiddenPath)
        );
    }

    #[test]
    fn secret_name_detection_covers_key_material() {
        assert!(is_secret_name(".env"));
        assert!(is_secret_name("server.pem"));
        assert!(is_secret_name("tls.key"));
        assert!(is_secret_name("id_rsa.pub"));
        assert!(!is_secret_name("sales.csv"));
        assert!(!is_secret_name("monkey.txt"));
    }
}
