//! Principal model, roles, and credential sources (Phase 6).
//!
//! A principal is an authenticated identity: a JWT subject, an API key, or
//! a service account from the principals file. Roles are hierarchical:
//! `Administrator` > `Operator` > `Developer` > `User`. A role includes
//! every capability of the roles below it.
//!
//! Credential sources, in order:
//! 1. `CORTEXENV_PRINCIPALS_FILE` — JSON file with API keys mapped to an
//!    id, organization, and roles (service accounts and users).
//! 2. `CORTEXENV_API_KEY` — a single static key; the `api-key` principal
//!    with the Administrator role (single-node operator credential).
//! 3. `CORTEXENV_JWT_SECRET` — HS256 JWTs with `sub`, `exp`, and optional
//!    `org` and `roles` claims.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Roles, ordered from least to most privileged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Submit executions and read their own jobs and artifacts.
    User,
    /// User plus artifact uploads.
    Developer,
    /// Developer plus cancelling/listing any job and reading metrics.
    Operator,
    /// Operator plus deleting any job and reading the audit log.
    Administrator,
}

impl Role {
    /// Parse a role name (case-insensitive). Accepts `admin` as an alias
    /// for `administrator`.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "developer" => Some(Self::Developer),
            "operator" => Some(Self::Operator),
            "administrator" | "admin" => Some(Self::Administrator),
            _ => None,
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User => "user",
            Self::Developer => "developer",
            Self::Operator => "operator",
            Self::Administrator => "administrator",
        })
    }
}

/// An authenticated identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// Stable identity (`jwt:<sub>` or the principals-file/API-key id).
    pub id: String,
    /// Organization the principal belongs to, if any.
    pub org: Option<String>,
    /// Granted roles (at least one).
    pub roles: Vec<Role>,
}

impl Principal {
    /// Create a principal, defaulting to the User role when no roles are given.
    pub fn new(id: String, org: Option<String>, roles: Vec<Role>) -> Self {
        let roles = if roles.is_empty() {
            vec![Role::User]
        } else {
            roles
        };
        Self { id, org, roles }
    }

    /// Whether the principal holds at least the given role.
    pub fn has_role(&self, role: Role) -> bool {
        self.roles.iter().any(|held| *held >= role)
    }

    /// Whether the principal may see a record owned by `owner`.
    /// Operators (and above) see everything; others see only their own.
    pub fn can_see(&self, owner: Option<&str>) -> bool {
        self.has_role(Role::Operator) || owner == Some(self.id.as_str())
    }

    /// The owner string stored on jobs and artifacts for this principal.
    pub fn owner(&self) -> String {
        self.id.clone()
    }
}

/// One entry of the principals file.
#[derive(Debug, Clone, Deserialize)]
pub struct PrincipalEntry {
    /// API key value (compared in constant time).
    pub key: String,
    /// Identity id.
    pub id: String,
    /// Organization, if any.
    #[serde(default)]
    pub org: Option<String>,
    /// Granted roles.
    #[serde(default)]
    pub roles: Vec<String>,
}

/// The principals file format.
#[derive(Debug, Clone, Deserialize)]
pub struct PrincipalsFile {
    /// API-key entries.
    #[serde(default)]
    pub keys: Vec<PrincipalEntry>,
}

/// Load and validate a principals file. Unknown role names fail closed.
pub fn load_principals_file(path: &Path) -> Result<Vec<(String, Principal)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let file: PrincipalsFile =
        serde_json::from_str(&text).map_err(|e| format!("invalid principals file: {e}"))?;
    let mut out = Vec::new();
    for entry in file.keys {
        if entry.key.trim().is_empty() || entry.id.trim().is_empty() {
            return Err("principals file entry with empty key or id".into());
        }
        let mut roles = Vec::new();
        for name in &entry.roles {
            match Role::parse(name) {
                Some(role) => roles.push(role),
                None => return Err(format!("unknown role `{name}` in principals file")),
            }
        }
        out.push((entry.key, Principal::new(entry.id, entry.org, roles)));
    }
    Ok(out)
}

/// Constant-time API-key comparison.
pub fn key_matches(candidate: &str, expected: &str) -> bool {
    use subtle::ConstantTimeEq;
    expected.as_bytes().ct_eq(candidate.as_bytes()).into()
}

/// JWT claims accepted by the API (HS256, `sub` + `exp` required).
#[derive(Debug, Deserialize)]
pub struct JwtClaims {
    /// Subject (identity id).
    pub sub: String,
    /// Expiry (unix seconds).
    pub exp: u64,
    /// Organization, if any.
    #[serde(default)]
    pub org: Option<String>,
    /// Granted roles, if any.
    #[serde(default)]
    pub roles: Option<Vec<String>>,
}

impl JwtClaims {
    /// Convert claims to a principal, failing closed on unknown roles.
    pub fn to_principal(&self) -> Result<Principal, String> {
        let mut roles = Vec::new();
        if let Some(names) = &self.roles {
            for name in names {
                match Role::parse(name) {
                    Some(role) => roles.push(role),
                    None => return Err(format!("unknown role `{name}` in JWT")),
                }
            }
        }
        Ok(Principal::new(
            format!("jwt:{}", self.sub),
            self.org.clone(),
            roles,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_are_hierarchical() {
        let admin = Principal::new("a".into(), None, vec![Role::Administrator]);
        assert!(admin.has_role(Role::User));
        assert!(admin.has_role(Role::Operator));
        assert!(admin.has_role(Role::Administrator));
        let user = Principal::new("u".into(), None, vec![Role::User]);
        assert!(user.has_role(Role::User));
        assert!(!user.has_role(Role::Operator));
    }

    #[test]
    fn operator_sees_everything_users_see_only_their_own() {
        let operator = Principal::new("op".into(), None, vec![Role::Operator]);
        assert!(operator.can_see(Some("alice")));
        assert!(operator.can_see(None));
        let alice = Principal::new("alice".into(), None, vec![Role::User]);
        assert!(alice.can_see(Some("alice")));
        assert!(!alice.can_see(Some("bob")));
        assert!(!alice.can_see(None));
    }

    #[test]
    fn jwt_claims_reject_unknown_roles() {
        let claims = JwtClaims {
            sub: "alice".into(),
            exp: 9_999_999_999,
            org: Some("org-1".into()),
            roles: Some(vec!["user".into(), "superuser".into()]),
        };
        assert!(claims.to_principal().is_err());
        let claims = JwtClaims {
            sub: "alice".into(),
            exp: 9_999_999_999,
            org: None,
            roles: Some(vec!["developer".into()]),
        };
        let principal = claims.to_principal().unwrap();
        assert_eq!(principal.id, "jwt:alice");
        assert!(principal.has_role(Role::Developer));
        assert!(!principal.has_role(Role::Operator));
    }

    #[test]
    fn principals_file_parses_and_rejects_unknown_roles() {
        let dir =
            std::env::temp_dir().join(format!("cortexenv-principals-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("principals.json");
        std::fs::write(
            &path,
            r#"{"keys": [{"key": "k1", "id": "svc-1", "org": "org-1", "roles": ["developer"]}]}"#,
        )
        .unwrap();
        let loaded = load_principals_file(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].1.id, "svc-1");
        assert!(loaded[0].1.has_role(Role::Developer));
        std::fs::write(
            &path,
            r#"{"keys": [{"key": "k1", "id": "svc-1", "roles": ["wizard"]}]}"#,
        )
        .unwrap();
        assert!(load_principals_file(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
