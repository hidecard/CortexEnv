//! Offline package/model cache (Phase 28, TODO 407).
//!
//! A content-addressed store for files the operator wants available
//! without network access: Python wheels for image builds, model
//! weights for the local agent, datasets, and similar blobs. Objects
//! live at `<cache-dir>/objects/<sha256>`; `index.json` maps a
//! human name + kind to the object hash, size, and add time.
//!
//! The cache is operator-side. Guest code still cannot `pip install`
//! (isolated mode, cleared environment, no network — by design); the
//! cache feeds image builds (`cache export` materializes a wheelhouse
//! directory) and local model files, and `cache verify` rehashes
//! every object so bit-rot or tampering is detected before use.
//!
//! Cache directory resolution: `--cache-dir` flag, then
//! `CORTEXENV_CACHE_DIR`, then `<data-dir>/cache`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Environment variable overriding the cache directory.
pub const CACHE_DIR_VAR: &str = "CORTEXENV_CACHE_DIR";

const INDEX_FILE: &str = "index.json";
const OBJECTS_DIR: &str = "objects";

/// One cached file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    /// Human name (usually the original file name).
    pub name: String,
    /// Entry kind: `wheel`, `model`, or `file` (free-form, validated).
    pub kind: String,
    /// SHA-256 of the object bytes, hex.
    pub sha256: String,
    /// Object size in bytes.
    pub size: u64,
    /// Unix time the entry was added (refreshed on re-add).
    pub added_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheIndex {
    version: u32,
    #[serde(default)]
    entries: Vec<CacheEntry>,
}

impl Default for CacheIndex {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

/// Resolve the cache directory from flag / environment / data dir.
pub fn resolve_cache_dir(flag: Option<PathBuf>, data_dir: &Path) -> PathBuf {
    if let Some(dir) = flag {
        return dir;
    }
    if let Some(dir) = std::env::var_os(CACHE_DIR_VAR) {
        return PathBuf::from(dir);
    }
    data_dir.join("cache")
}

fn valid_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 32
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.contains('/')
        && !name.contains('\\')
        && name != "."
        && name != ".."
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file =
        fs::File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

/// The offline cache rooted at one directory.
#[derive(Debug, Clone)]
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    /// Open (creating if needed) the cache at `dir`.
    pub fn open(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(dir.join(OBJECTS_DIR))
            .with_context(|| format!("could not create cache dir {}", dir.display()))?;
        Ok(Self { dir })
    }

    /// Cache root directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    fn object_path(&self, sha256: &str) -> PathBuf {
        self.dir.join(OBJECTS_DIR).join(sha256)
    }

    fn load_index(&self) -> Result<CacheIndex> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(CacheIndex::default());
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let index: CacheIndex = serde_json::from_str(&text)
            .with_context(|| format!("cache index {} is corrupt", path.display()))?;
        if index.version != 1 {
            bail!("unsupported cache index version {}", index.version);
        }
        Ok(index)
    }

    fn save_index(&self, index: &CacheIndex) -> Result<()> {
        let text = serde_json::to_string_pretty(index)?;
        // Unique tmp name: concurrent CLI invocations must not race on
        // one shared tmp path (Phase 17 lesson).
        let tmp = self.dir.join(format!(
            ".index.json.tmp-{}-{}",
            std::process::id(),
            now_unix()
        ));
        fs::write(&tmp, text)?;
        fs::rename(&tmp, self.index_path())?;
        Ok(())
    }

    /// Add a file to the cache. Identical content is stored once;
    /// re-adding a name replaces its entry and refreshes the time.
    pub fn add(&self, file: &Path, name: Option<String>, kind: &str) -> Result<CacheEntry> {
        if !valid_kind(kind) {
            bail!("invalid cache kind `{kind}` (lowercase letters, digits, `-`)");
        }
        let name = match name {
            Some(name) => name,
            None => file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        if !valid_name(&name) {
            bail!("invalid cache entry name `{name}`");
        }
        let (sha256, size) = sha256_file(file)?;
        let object = self.object_path(&sha256);
        if !object.exists() {
            let tmp = self.dir.join(OBJECTS_DIR).join(format!(
                ".tmp-{}-{}",
                std::process::id(),
                now_unix()
            ));
            fs::copy(file, &tmp)
                .with_context(|| format!("could not copy {} into cache", file.display()))?;
            // Rehash the copy: a torn copy must never become the object.
            let (copied_sha, _) = sha256_file(&tmp)?;
            if copied_sha != sha256 {
                let _ = fs::remove_file(&tmp);
                bail!("cache copy of {} failed verification", file.display());
            }
            fs::rename(&tmp, &object)?;
        }
        let entry = CacheEntry {
            name,
            kind: kind.to_string(),
            sha256,
            size,
            added_at_unix: now_unix(),
        };
        let mut index = self.load_index()?;
        index.entries.retain(|e| e.name != entry.name);
        index.entries.push(entry.clone());
        index.entries.sort_by(|a, b| a.name.cmp(&b.name));
        self.save_index(&index)?;
        Ok(entry)
    }

    /// All entries, sorted by name.
    pub fn list(&self) -> Result<Vec<CacheEntry>> {
        Ok(self.load_index()?.entries)
    }

    /// Object path for a named entry.
    pub fn path(&self, name: &str) -> Result<PathBuf> {
        let index = self.load_index()?;
        let entry = index
            .entries
            .iter()
            .find(|e| e.name == name)
            .with_context(|| format!("no cache entry named `{name}`"))?;
        Ok(self.object_path(&entry.sha256))
    }

    /// Rehash every referenced object. Returns one problem string per
    /// missing/corrupt entry; empty means the cache is intact.
    pub fn verify(&self) -> Result<Vec<String>> {
        let index = self.load_index()?;
        let mut problems = Vec::new();
        for entry in &index.entries {
            let object = self.object_path(&entry.sha256);
            if !object.exists() {
                problems.push(format!(
                    "{}: object {} is missing",
                    entry.name, entry.sha256
                ));
                continue;
            }
            match sha256_file(&object) {
                Ok((actual, size)) => {
                    if actual != entry.sha256 {
                        problems.push(format!(
                            "{}: corrupt (expected {}, found {})",
                            entry.name, entry.sha256, actual
                        ));
                    } else if size != entry.size {
                        problems.push(format!(
                            "{}: size mismatch (index {}, object {})",
                            entry.name, entry.size, size
                        ));
                    }
                }
                Err(error) => problems.push(format!("{}: unreadable ({error})", entry.name)),
            }
        }
        Ok(problems)
    }

    /// Evict oldest entries until total referenced size is at most
    /// `max_bytes`, and delete unreferenced objects. Returns the
    /// names evicted.
    pub fn prune(&self, max_bytes: u64) -> Result<Vec<String>> {
        let mut index = self.load_index()?;
        let mut evicted = Vec::new();
        loop {
            // Referenced bytes count each distinct object once.
            let mut seen = BTreeSet::new();
            let mut total = 0u64;
            for entry in &index.entries {
                if seen.insert(entry.sha256.clone()) {
                    total += entry.size;
                }
            }
            if total <= max_bytes || index.entries.is_empty() {
                break;
            }
            let oldest = index
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| (e.added_at_unix, e.name.clone()))
                .map(|(i, _)| i)
                .expect("entries non-empty");
            evicted.push(index.entries.remove(oldest).name);
        }
        self.save_index(&index)?;
        // Delete objects no entry references any more.
        let referenced: BTreeSet<&str> = index.entries.iter().map(|e| e.sha256.as_str()).collect();
        for item in fs::read_dir(self.dir.join(OBJECTS_DIR))? {
            let item = item?;
            let file_name = item.file_name().to_string_lossy().into_owned();
            if file_name.starts_with(".tmp-") || !referenced.contains(file_name.as_str()) {
                let _ = fs::remove_file(item.path());
            }
        }
        Ok(evicted)
    }

    /// Copy entries (optionally one kind) into `out_dir` under their
    /// entry names — e.g. a wheelhouse for an offline image build.
    /// Returns the names exported.
    pub fn export(&self, out_dir: &Path, kind: Option<&str>) -> Result<Vec<String>> {
        fs::create_dir_all(out_dir)
            .with_context(|| format!("could not create {}", out_dir.display()))?;
        let index = self.load_index()?;
        let mut exported = Vec::new();
        for entry in &index.entries {
            if let Some(kind) = kind {
                if entry.kind != kind {
                    continue;
                }
            }
            let object = self.object_path(&entry.sha256);
            if !object.exists() {
                bail!(
                    "cache entry `{}` is missing its object; run `cache verify`",
                    entry.name
                );
            }
            fs::copy(&object, out_dir.join(&entry.name))?;
            exported.push(entry.name.clone());
        }
        Ok(exported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cortexenv-cache-test-{tag}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn add_list_path_and_dedupe() {
        let root = temp_dir("add");
        let cache = Cache::open(root.join("cache")).unwrap();
        let wheel = root.join("demo-1.0-py3-none-any.whl");
        fs::write(&wheel, b"wheel-bytes").unwrap();
        let entry = cache.add(&wheel, None, "wheel").unwrap();
        assert_eq!(entry.name, "demo-1.0-py3-none-any.whl");
        assert_eq!(entry.size, 11);
        // Same content under a second name shares one object.
        let copy = root.join("copy.whl");
        fs::write(&copy, b"wheel-bytes").unwrap();
        cache.add(&copy, None, "wheel").unwrap();
        assert_eq!(cache.list().unwrap().len(), 2);
        let objects: Vec<_> = fs::read_dir(root.join("cache/objects")).unwrap().collect();
        assert_eq!(objects.len(), 1);
        assert_eq!(
            fs::read(cache.path("copy.whl").unwrap()).unwrap(),
            b"wheel-bytes"
        );
        assert!(cache.path("nope").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_detects_corruption_and_missing() {
        let root = temp_dir("verify");
        let cache = Cache::open(root.join("cache")).unwrap();
        let model = root.join("model.gguf");
        fs::write(&model, b"weights").unwrap();
        let entry = cache.add(&model, None, "model").unwrap();
        assert!(cache.verify().unwrap().is_empty());
        fs::write(cache.object_path(&entry.sha256), b"tampered!").unwrap();
        let problems = cache.verify().unwrap();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("corrupt"), "{problems:?}");
        fs::remove_file(cache.object_path(&entry.sha256)).unwrap();
        let problems = cache.verify().unwrap();
        assert!(problems[0].contains("missing"), "{problems:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_evicts_oldest_and_unreferenced() {
        let root = temp_dir("prune");
        let cache = Cache::open(root.join("cache")).unwrap();
        for (name, bytes) in [("a.bin", 100usize), ("b.bin", 100), ("c.bin", 100)] {
            let file = root.join(name);
            fs::write(&file, vec![b'x'; bytes]).unwrap();
            // Distinct content per file so objects differ.
            fs::write(&file, name.repeat(20)).unwrap();
            cache.add(&file, None, "file").unwrap();
        }
        // Force distinct ages: a oldest, c newest.
        let mut index = cache.load_index().unwrap();
        for entry in &mut index.entries {
            entry.added_at_unix = match entry.name.as_str() {
                "a.bin" => 100,
                "b.bin" => 200,
                _ => 300,
            };
            entry.size = 100;
        }
        cache.save_index(&index).unwrap();
        let evicted = cache.prune(150).unwrap();
        assert_eq!(evicted, vec!["a.bin".to_string(), "b.bin".to_string()]);
        assert_eq!(cache.list().unwrap().len(), 1);
        let objects: Vec<_> = fs::read_dir(root.join("cache/objects")).unwrap().collect();
        assert_eq!(objects.len(), 1, "unreferenced objects deleted");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn export_materializes_wheelhouse_by_kind() {
        let root = temp_dir("export");
        let cache = Cache::open(root.join("cache")).unwrap();
        let wheel = root.join("pkg-2.0.whl");
        fs::write(&wheel, b"wheel").unwrap();
        cache.add(&wheel, None, "wheel").unwrap();
        let model = root.join("m.gguf");
        fs::write(&model, b"model").unwrap();
        cache.add(&model, None, "model").unwrap();
        let out = root.join("wheelhouse");
        let exported = cache.export(&out, Some("wheel")).unwrap();
        assert_eq!(exported, vec!["pkg-2.0.whl".to_string()]);
        assert_eq!(fs::read(out.join("pkg-2.0.whl")).unwrap(), b"wheel");
        assert!(!out.join("m.gguf").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_kind_and_name_fail_closed() {
        let root = temp_dir("invalid");
        let cache = Cache::open(root.join("cache")).unwrap();
        let file = root.join("x.bin");
        fs::write(&file, b"x").unwrap();
        assert!(cache.add(&file, None, "Wheel!").is_err());
        assert!(cache
            .add(&file, Some("../escape".to_string()), "file")
            .is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
