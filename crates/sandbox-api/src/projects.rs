//! Project model and durable project store (Phase 16).
//!
//! A project groups principals under one organization for shared work
//! and shared quota. A project has an owner principal, a member list
//! (principal id + role), and per-project quota fields — a daily
//! execution limit and a storage limit — with safe defaults.
//!
//! Storage layout (same pattern as [`JobStore`] in `durable.rs` and the
//! quota counters in `quota.rs`):
//!
//! ```text
//! projects/<uuid>.json   one Project per project (atomic tmp+rename+fsync)
//! ```
//!
//! With no data directory configured the store keeps everything in
//! memory. Project membership is the access rule for running work
//! under a project: the owner, a listed member, or an Operator+
//! principal may execute under it; anyone else gets 404 (no existence
//! leak), exactly like job visibility.
//!
//! **Single-node only.** Like the quota counters, the store is written
//! by one process; two servers sharing a data directory would each
//! enforce their own view. See `docs/projects.md`.

use crate::auth::Role;
use crate::durable::StoreError;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Default daily execution limit for a new project (0 = unlimited is
/// not the default: a project is a shared, billable scope, so it gets
/// a bounded default). Overridable per project at creation and via
/// `CORTEXENV_DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT`.
pub const DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT: u64 = 100;
/// Default storage limit for a new project, in bytes (1 GiB).
/// Overridable per project at creation and via
/// `CORTEXENV_DEFAULT_PROJECT_STORAGE_LIMIT_BYTES`.
pub const DEFAULT_PROJECT_STORAGE_LIMIT_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum project name length.
pub const MAX_PROJECT_NAME_LEN: usize = 256;

/// One project member: a principal id plus the role it holds inside
/// the project. The role is descriptive for now — membership itself
/// (owner or listed member) is what grants execution under the
/// project; the member role does not add API capabilities beyond
/// those of the principal's global roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMember {
    /// Principal id (`jwt:<sub>` or a principals-file id).
    pub principal: String,
    /// Role inside the project.
    pub role: Role,
}

/// A project: an org-scoped group of principals with its own quota.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    /// Stable project identifier.
    pub id: Uuid,
    /// Human-readable name (unique per org is not enforced).
    pub name: String,
    /// Organization the project belongs to, if any.
    #[serde(default)]
    pub org: Option<String>,
    /// Owning principal id. The owner may manage members and delete
    /// the project; the owner is not listed in `members`.
    pub owner: String,
    /// Members other than the owner.
    #[serde(default)]
    pub members: Vec<ProjectMember>,
    /// Daily execution limit (0 = unlimited). Counts every sync and
    /// async execution submitted with this project's id.
    #[serde(default = "default_daily_execution_limit")]
    pub daily_execution_limit: u64,
    /// Storage limit in bytes (0 = unlimited). Counts artifact bytes
    /// stored under this project (runtime-collected artifacts and
    /// explicit uploads on the project's jobs).
    #[serde(default = "default_storage_limit_bytes")]
    pub storage_limit_bytes: u64,
    /// Creation time.
    pub created_at: DateTime<Utc>,
}

fn default_daily_execution_limit() -> u64 {
    configured_default_project_daily_execution_limit()
}

fn default_storage_limit_bytes() -> u64 {
    configured_default_project_storage_limit_bytes()
}

/// Parse the default daily execution limit for new projects from the
/// environment, falling back to [`DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT`].
pub fn configured_default_project_daily_execution_limit() -> u64 {
    std::env::var("CORTEXENV_DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT)
}

/// Parse the default storage limit for new projects from the
/// environment, falling back to [`DEFAULT_PROJECT_STORAGE_LIMIT_BYTES`].
pub fn configured_default_project_storage_limit_bytes() -> u64 {
    std::env::var("CORTEXENV_DEFAULT_PROJECT_STORAGE_LIMIT_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_PROJECT_STORAGE_LIMIT_BYTES)
}

impl Project {
    /// Create a project with the configured defaults for its quota.
    pub fn new(id: Uuid, name: String, org: Option<String>, owner: String) -> Self {
        Self {
            id,
            name,
            org,
            owner,
            members: Vec::new(),
            daily_execution_limit: configured_default_project_daily_execution_limit(),
            storage_limit_bytes: configured_default_project_storage_limit_bytes(),
            created_at: Utc::now(),
        }
    }

    /// Whether the principal is the owner or a listed member.
    pub fn is_member(&self, principal: &str) -> bool {
        self.owner == principal || self.members.iter().any(|m| m.principal == principal)
    }

    /// Role the principal holds inside the project, if any. The owner
    /// counts as Administrator within the project.
    pub fn member_role(&self, principal: &str) -> Option<Role> {
        if self.owner == principal {
            return Some(Role::Administrator);
        }
        self.members
            .iter()
            .find(|m| m.principal == principal)
            .map(|m| m.role)
    }

    /// Add a member, or update the role when already a member.
    /// Returns false when the principal is the owner (owners are not
    /// members).
    pub fn add_member(&mut self, principal: String, role: Role) -> bool {
        if self.owner == principal {
            return false;
        }
        if let Some(member) = self.members.iter_mut().find(|m| m.principal == principal) {
            member.role = role;
        } else {
            self.members.push(ProjectMember { principal, role });
        }
        true
    }

    /// Remove a member. Returns false when the principal is not a
    /// member (including the owner, who cannot be removed this way).
    pub fn remove_member(&mut self, principal: &str) -> bool {
        let before = self.members.len();
        self.members.retain(|m| m.principal != principal);
        self.members.len() != before
    }
}

/// Durable (or in-memory) project store.
///
/// Same persistence pattern as [`JobStore`]: one JSON file per
/// project under `projects/`, written atomically (tmp file + rename +
/// fsync) and reloaded at open.
pub struct ProjectStore {
    dir: Option<PathBuf>,
    projects: DashMap<Uuid, Project>,
}

impl ProjectStore {
    /// Open (or create) a file-backed store under `dir`.
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(dir.join("projects")).map_err(|e| StoreError::Io(e.to_string()))?;
        let store = Self {
            dir: Some(dir.to_path_buf()),
            projects: DashMap::new(),
        };
        store.load()?;
        Ok(store)
    }

    /// Create an in-memory-only store (no data directory).
    pub fn new_memory() -> Self {
        Self {
            dir: None,
            projects: DashMap::new(),
        }
    }

    fn projects_dir(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join("projects"))
    }

    fn project_path(&self, id: &Uuid) -> Option<PathBuf> {
        self.projects_dir()
            .map(|dir| dir.join(format!("{id}.json")))
    }

    /// Atomically write one project record (tmp file + rename + fsync).
    fn persist(&self, project: &Project) -> Result<(), StoreError> {
        let Some(path) = self.project_path(&project.id) else {
            return Ok(());
        };
        let bytes =
            serde_json::to_vec_pretty(project).map_err(|e| StoreError::Io(e.to_string()))?;
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, &bytes).map_err(|e| StoreError::Io(e.to_string()))?;
        if let Ok(file) = fs::File::open(&tmp) {
            let _ = file.sync_all();
        }
        fs::rename(&tmp, &path).map_err(|e| StoreError::Io(e.to_string()))?;
        if let Ok(dir) = fs::File::open(path.parent().unwrap()) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    fn delete_persisted(&self, id: &Uuid) {
        if let Some(path) = self.project_path(id) {
            let _ = fs::remove_file(path);
        }
    }

    fn load(&self) -> Result<(), StoreError> {
        let Some(dir) = self.projects_dir() else {
            return Ok(());
        };
        let entries = fs::read_dir(&dir).map_err(|e| StoreError::Io(e.to_string()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                match fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<Project>(&text).ok())
                {
                    Some(project) => {
                        self.projects.insert(project.id, project);
                    }
                    None => {
                        tracing::warn!(path = %path.display(), "skipping unreadable project record");
                    }
                }
            }
        }
        Ok(())
    }

    /// Insert a new project. Returns false when the id already exists.
    pub fn create(&self, project: Project) -> Result<bool, StoreError> {
        if self.projects.contains_key(&project.id) {
            return Ok(false);
        }
        self.persist(&project)?;
        self.projects.insert(project.id, project);
        Ok(true)
    }

    /// Load one project by id.
    pub fn get(&self, id: &Uuid) -> Option<Project> {
        self.projects.get(id).map(|entry| entry.value().clone())
    }

    /// Update a project record (members or quota), persisting it.
    pub fn update(&self, project: &Project) -> Result<(), StoreError> {
        if !self.projects.contains_key(&project.id) {
            return Err(StoreError::NotFound);
        }
        self.persist(project)?;
        self.projects.insert(project.id, project.clone());
        Ok(())
    }

    /// Delete a project (and its file). Jobs that ran under it keep
    /// their `project_id`; later executions under the id are rejected
    /// because the lookup fails.
    pub fn delete(&self, id: &Uuid) -> Result<(), StoreError> {
        if !self.projects.contains_key(id) {
            return Err(StoreError::NotFound);
        }
        self.projects.remove(id);
        self.delete_persisted(id);
        Ok(())
    }

    /// List projects newest-first. `None` lists everything (Operator+
    /// callers); otherwise only projects owned by or listing the given
    /// principal.
    pub fn list(&self, principal: Option<&str>) -> Vec<Project> {
        let mut projects: Vec<Project> = self
            .projects
            .iter()
            .map(|entry| entry.value().clone())
            .filter(|project| match principal {
                None => true,
                Some(id) => project.is_member(id),
            })
            .collect();
        projects.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        projects
    }

    /// Number of projects stored.
    pub fn len(&self) -> usize {
        self.projects.len()
    }

    /// Whether the store holds no projects.
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_data_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cortexenv-projects-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn project(name: &str, owner: &str) -> Project {
        Project::new(
            Uuid::new_v4(),
            name.into(),
            Some("org-1".into()),
            owner.into(),
        )
    }

    #[test]
    fn defaults_are_bounded_and_overridable() {
        let p = project("alpha", "alice");
        assert_eq!(
            p.daily_execution_limit,
            DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT
        );
        assert_eq!(p.storage_limit_bytes, DEFAULT_PROJECT_STORAGE_LIMIT_BYTES);
        assert_eq!(p.daily_execution_limit, 100);
        assert_eq!(p.storage_limit_bytes, 1024 * 1024 * 1024);
        assert!(p.members.is_empty());
        assert!(p.is_member("alice"));
        assert!(!p.is_member("bob"));
        assert_eq!(p.member_role("alice"), Some(Role::Administrator));
        assert_eq!(p.member_role("bob"), None);
    }

    #[test]
    fn membership_add_update_remove() {
        let mut p = project("alpha", "alice");
        assert!(p.add_member("bob".into(), Role::Developer));
        assert!(p.is_member("bob"));
        assert_eq!(p.member_role("bob"), Some(Role::Developer));
        // Re-adding updates the role instead of duplicating the member.
        assert!(p.add_member("bob".into(), Role::User));
        assert_eq!(p.members.len(), 1);
        assert_eq!(p.member_role("bob"), Some(Role::User));
        // The owner cannot be added as a member.
        assert!(!p.add_member("alice".into(), Role::User));
        assert_eq!(p.members.len(), 1);
        // Removing a non-member (or the owner) returns false.
        assert!(!p.remove_member("alice"));
        assert!(!p.remove_member("carol"));
        assert!(p.remove_member("bob"));
        assert!(!p.is_member("bob"));
    }

    #[test]
    fn projects_survive_reopen_with_members_and_quota() {
        let dir = temp_data_dir();
        let id;
        {
            let store = ProjectStore::open(&dir).unwrap();
            let mut p = project("alpha", "alice");
            p.daily_execution_limit = 7;
            p.storage_limit_bytes = 4096;
            p.add_member("bob".into(), Role::Developer);
            id = p.id;
            assert!(store.create(p).unwrap());
            assert!(dir.join("projects").join(format!("{id}.json")).exists());
        }
        let store = ProjectStore::open(&dir).unwrap();
        assert_eq!(store.len(), 1);
        let p = store.get(&id).unwrap();
        assert_eq!(p.name, "alpha");
        assert_eq!(p.org.as_deref(), Some("org-1"));
        assert_eq!(p.owner, "alice");
        assert_eq!(p.daily_execution_limit, 7);
        assert_eq!(p.storage_limit_bytes, 4096);
        assert!(p.is_member("bob"));
        assert_eq!(p.member_role("bob"), Some(Role::Developer));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_create_is_rejected_and_delete_removes_the_file() {
        let dir = temp_data_dir();
        let store = ProjectStore::open(&dir).unwrap();
        let p = project("alpha", "alice");
        let id = p.id;
        assert!(store.create(p.clone()).unwrap());
        assert!(!store.create(p).unwrap());
        assert!(store.delete(&Uuid::new_v4()).is_err());
        store.delete(&id).unwrap();
        assert!(store.get(&id).is_none());
        assert!(!dir.join("projects").join(format!("{id}.json")).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_is_member_scoped() {
        let store = ProjectStore::new_memory();
        let mut mine = project("mine", "alice");
        mine.add_member("bob".into(), Role::User);
        let other = project("other", "carol");
        store.create(mine).unwrap();
        store.create(other).unwrap();
        assert_eq!(store.list(None).len(), 2);
        let alice = store.list(Some("alice"));
        assert_eq!(alice.len(), 1);
        assert_eq!(alice[0].name, "mine");
        let bob = store.list(Some("bob"));
        assert_eq!(bob.len(), 1);
        assert_eq!(bob[0].name, "mine");
        assert!(store.list(Some("dave")).is_empty());
    }

    #[test]
    fn update_persists_member_and_quota_changes() {
        let dir = temp_data_dir();
        let store = ProjectStore::open(&dir).unwrap();
        let mut p = project("alpha", "alice");
        store.create(p.clone()).unwrap();
        p.add_member("bob".into(), Role::Operator);
        p.daily_execution_limit = 3;
        store.update(&p).unwrap();
        let reopened = ProjectStore::open(&dir).unwrap();
        let got = reopened.get(&p.id).unwrap();
        assert_eq!(got.daily_execution_limit, 3);
        assert_eq!(got.member_role("bob"), Some(Role::Operator));
        // Updating an unknown project fails.
        assert!(store.update(&project("ghost", "alice")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_project_records_parse_with_quota_defaults() {
        let dir = temp_data_dir();
        fs::create_dir_all(dir.join("projects")).unwrap();
        let id = Uuid::new_v4();
        let legacy = serde_json::json!({
            "id": id,
            "name": "legacy",
            "owner": "alice",
            "members": [],
            "created_at": Utc::now()
        });
        fs::write(
            dir.join("projects").join(format!("{id}.json")),
            serde_json::to_vec_pretty(&legacy).unwrap(),
        )
        .unwrap();
        let store = ProjectStore::open(&dir).unwrap();
        let p = store.get(&id).unwrap();
        assert_eq!(
            p.daily_execution_limit,
            DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT
        );
        assert_eq!(p.storage_limit_bytes, DEFAULT_PROJECT_STORAGE_LIMIT_BYTES);
        assert!(p.org.is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
