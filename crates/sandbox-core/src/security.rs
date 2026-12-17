//! Runtime security-mode selection and fail-closed production gating.

use sandbox_common::SandboxError;

/// Deployment mode for runtime execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityMode {
    /// Development-only mode for trusted local code.
    Trusted,
    /// Production-oriented mode requiring the OS child supervisor.
    Restricted,
    /// Hostile-code mode requiring the complete OS isolation boundary.
    HostileCode,
}

impl SecurityMode {
    /// Parse the `CORTEXENV_SECURITY_MODE` value.
    pub fn parse(value: &str) -> Result<Self, SandboxError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "trusted" | "trusted-development" => Ok(Self::Trusted),
            "restricted" | "production" => Ok(Self::Restricted),
            "hostile-code" | "hostile" => Ok(Self::HostileCode),
            _ => Err(SandboxError::InvalidRequest(
                "CORTEXENV_SECURITY_MODE must be trusted, restricted, or hostile-code".into(),
            )),
        }
    }

    /// Read the configured mode, defaulting to trusted development mode.
    pub fn configured() -> Result<Self, SandboxError> {
        std::env::var("CORTEXENV_SECURITY_MODE")
            .map(|value| Self::parse(&value))
            .unwrap_or(Ok(Self::Trusted))
    }

    /// Reject in-process execution when the required supervisor is not active.
    ///
    /// `trusted` runs the current adapters as-is. `restricted` allows only
    /// Python, WASM, JavaScript, Shell, TypeScript, R, Julia, and the
    /// C/C++/Go/Rust build profiles behind the native child supervisor
    /// (WASM via the `cortexenv-wasm-helper` binary,
    /// JavaScript/TypeScript via the `cortexenv-js-helper` binary, Shell
    /// via the `bash` child behind the Shell seccomp allowlist, R/Julia
    /// via their interpreter children, build profiles via the
    /// compile-and-run `bash` child behind the Build allowlist).
    /// `hostile-code` always fails closed: the complete isolation
    /// boundary (adversarial evidence, independent review) is not
    /// finished yet.
    pub fn ensure_in_process_execution_allowed(self) -> Result<(), SandboxError> {
        match self {
            Self::Trusted => Ok(()),
            Self::Restricted | Self::HostileCode => Err(SandboxError::Isolation),
        }
    }

    /// Allow the service to start in this mode. `trusted` and `restricted`
    /// start; execution requests are gated per request by
    /// [`Self::ensure_execution_allowed`]. `hostile-code` never starts.
    pub fn ensure_startup_allowed(self) -> Result<(), SandboxError> {
        match self {
            Self::Trusted | Self::Restricted => Ok(()),
            Self::HostileCode => Err(SandboxError::Isolation),
        }
    }

    /// Gate one execution request by language and supervisor availability.
    ///
    /// `supervisor_available` must report whether the native child
    /// supervisor path for this language can actually be launched:
    /// Python/Shell/R/Julia and the C/C++/Go/Rust build profiles behind
    /// `cortexenv-supervisor`, WASM behind the supervisor plus the
    /// `cortexenv-wasm-helper` binary, JavaScript/TypeScript behind the
    /// supervisor plus the `cortexenv-js-helper` binary. In
    /// `restricted` mode a missing supervisor fails closed rather than
    /// running the runtime unsupervised.
    pub fn ensure_execution_allowed(
        self,
        language: sandbox_common::Language,
        supervisor_available: bool,
    ) -> Result<(), SandboxError> {
        use sandbox_common::Language;
        match self {
            Self::Trusted => Ok(()),
            Self::Restricted => match language {
                Language::Python
                | Language::Wasm
                | Language::JavaScript
                | Language::Shell
                | Language::TypeScript
                | Language::R
                | Language::Julia
                | Language::C
                | Language::Cpp
                | Language::Go
                | Language::Rust
                    if supervisor_available =>
                {
                    Ok(())
                }
                _ => Err(SandboxError::Isolation),
            },
            Self::HostileCode => Err(SandboxError::Isolation),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_modes() {
        assert_eq!(
            SecurityMode::parse("trusted").unwrap(),
            SecurityMode::Trusted
        );
        assert_eq!(
            SecurityMode::parse("production").unwrap(),
            SecurityMode::Restricted
        );
        assert_eq!(
            SecurityMode::parse("HOSTILE-CODE").unwrap(),
            SecurityMode::HostileCode
        );
    }

    #[test]
    fn rejects_unknown_modes() {
        assert!(matches!(
            SecurityMode::parse("unsafe"),
            Err(SandboxError::InvalidRequest(_))
        ));
    }

    #[test]
    fn only_trusted_mode_allows_current_in_process_runtimes() {
        assert!(SecurityMode::Trusted
            .ensure_in_process_execution_allowed()
            .is_ok());
        assert!(SecurityMode::Restricted
            .ensure_in_process_execution_allowed()
            .is_err());
        assert!(SecurityMode::HostileCode
            .ensure_in_process_execution_allowed()
            .is_err());
    }

    #[test]
    fn restricted_mode_starts_but_gates_execution_per_request() {
        use sandbox_common::Language;
        assert!(SecurityMode::Restricted.ensure_startup_allowed().is_ok());
        assert!(SecurityMode::HostileCode.ensure_startup_allowed().is_err());
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::Python, true)
            .is_ok());
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::Python, false)
            .is_err());
        // WASM is allowed in restricted mode only behind the supervisor
        // + helper; without them it is still rejected.
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::Wasm, true)
            .is_ok());
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::Wasm, false)
            .is_err());
        // JavaScript is allowed in restricted mode only behind the
        // supervisor + JS helper; without them it is still rejected.
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::JavaScript, true)
            .is_ok());
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::JavaScript, false)
            .is_err());
        // Shell is allowed in restricted mode only behind the supervisor
        // + Shell seccomp allowlist; without them it is still rejected.
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::Shell, true)
            .is_ok());
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::Shell, false)
            .is_err());
        // TypeScript shares the JS helper path: allowed in restricted
        // mode only behind the supervisor + JS helper.
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::TypeScript, true)
            .is_ok());
        assert!(SecurityMode::Restricted
            .ensure_execution_allowed(Language::TypeScript, false)
            .is_err());
        // R/Julia and the C/C++/Go/Rust build profiles (Phase 25) are
        // allowed in restricted mode only behind the supervisor +
        // their seccomp allowlists; without them still rejected.
        for language in [
            Language::R,
            Language::Julia,
            Language::C,
            Language::Cpp,
            Language::Go,
            Language::Rust,
        ] {
            assert!(SecurityMode::Restricted
                .ensure_execution_allowed(language, true)
                .is_ok());
            assert!(SecurityMode::Restricted
                .ensure_execution_allowed(language, false)
                .is_err());
        }
        assert!(SecurityMode::HostileCode
            .ensure_execution_allowed(Language::Python, true)
            .is_err());
    }
}
