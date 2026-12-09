//! Tool allowlist for the agent.
//!
//! The agent may only use the tools on this list. Everything else is
//! denied by default: there is no generic "run anything" tool, no host
//! shell, no network client, and no secret store. The model can only
//! request the actions the ReAct protocol defines, and every request is
//! checked here before dispatch.

use thiserror::Error;

/// Tools the agent is allowed to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolKind {
    /// Execute code through the sandbox runtime (the only way agent code
    /// ever runs — never host-exec).
    ExecuteCode,
    /// Read an artifact produced by a sandbox execution.
    ReadArtifact,
    /// Read a file inside the execution workspace.
    ReadWorkspaceFile,
}

impl ToolKind {
    /// Stable protocol name for this tool.
    pub fn name(&self) -> &'static str {
        match self {
            Self::ExecuteCode => "execute_code",
            Self::ReadArtifact => "read_artifact",
            Self::ReadWorkspaceFile => "read_workspace_file",
        }
    }

    /// Parse a protocol name. Unknown names return `None` (denied).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "execute_code" | "execute" => Some(Self::ExecuteCode),
            "read_artifact" => Some(Self::ReadArtifact),
            "read_workspace_file" | "read_file" => Some(Self::ReadWorkspaceFile),
            _ => None,
        }
    }
}

/// Error returned when the agent requests a tool that is not allowed.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("tool `{tool}` is not on the agent allowlist")]
pub struct ToolDenied {
    /// Requested tool name.
    pub tool: String,
}

/// Explicit allowlist for agent tools. Deny-by-default: a tool is
/// usable only when it is on this list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAllowlist {
    allowed: Vec<ToolKind>,
}

impl ToolAllowlist {
    /// The default allowlist: execution + artifact read + workspace file
    /// read. Nothing else.
    pub fn new() -> Self {
        Self {
            allowed: vec![
                ToolKind::ExecuteCode,
                ToolKind::ReadArtifact,
                ToolKind::ReadWorkspaceFile,
            ],
        }
    }

    /// Build an allowlist from an explicit set of tools.
    pub fn from_tools(tools: impl IntoIterator<Item = ToolKind>) -> Self {
        Self {
            allowed: tools.into_iter().collect(),
        }
    }

    /// Tools on the allowlist.
    pub fn allowed_tools(&self) -> &[ToolKind] {
        &self.allowed
    }

    /// Whether a tool name is allowed.
    pub fn is_allowed(&self, name: &str) -> bool {
        ToolKind::from_name(name).is_some_and(|kind| self.allowed.contains(&kind))
    }

    /// Check a tool name, returning the tool or a denial.
    pub fn check(&self, name: &str) -> Result<ToolKind, ToolDenied> {
        if self.is_allowed(name) {
            Ok(ToolKind::from_name(name).expect("allowed tool parses"))
        } else {
            Err(ToolDenied {
                tool: name.to_string(),
            })
        }
    }
}

impl Default for ToolAllowlist {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_allowlist_contains_only_the_three_agent_tools() {
        let allowlist = ToolAllowlist::new();
        assert_eq!(
            allowlist.allowed_tools(),
            &[
                ToolKind::ExecuteCode,
                ToolKind::ReadArtifact,
                ToolKind::ReadWorkspaceFile,
            ]
        );
        assert!(allowlist.is_allowed("execute_code"));
        assert!(allowlist.is_allowed("execute"));
        assert!(allowlist.is_allowed("read_artifact"));
        assert!(allowlist.is_allowed("read_workspace_file"));
    }

    #[test]
    fn everything_else_is_denied_by_default() {
        let allowlist = ToolAllowlist::new();
        for name in [
            "shell",
            "run_command",
            "network_fetch",
            "http_get",
            "read_secret",
            "get_api_key",
            "write_host_file",
            "delete",
            "export",
            "run_outside_sandbox",
            "",
        ] {
            assert!(!allowlist.is_allowed(name), "{name}");
            assert_eq!(
                allowlist.check(name),
                Err(ToolDenied {
                    tool: name.to_string()
                })
            );
        }
    }

    #[test]
    fn restricted_allowlist_denies_even_execution() {
        let allowlist = ToolAllowlist::from_tools([ToolKind::ReadArtifact]);
        assert!(!allowlist.is_allowed("execute_code"));
        assert!(allowlist.is_allowed("read_artifact"));
    }
}
