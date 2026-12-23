use crate::diag::Diag;
use crate::settings::Retention;
use crate::source::dir_name;
use lr_abstractions::metric::{CACHE_EVICTED_TOTAL, CACHE_USED_MB, REASON, RUNNER};
use lr_abstractions::{
    CacheEntry, CacheKey, DiskSpace, Files, FilesError, Level, Meter, RunnerStore, StoreError,
};
use lr_core::{cache_env_var, Timestamp};
use std::path::{Component, Path, PathBuf};

const DAY_MS: u64 = 86_400_000;
const MB: u64 = 1024 * 1024;
const LEVELS: usize = 3;

/// Where named caches live: `<job root>/cache/<client>/<project>/<name>`, each part a safe
/// directory name made unique by a hash, so two clients never share a directory unless the
/// broker sends them the same cache client (`[cache] share = "project"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheLayout {
    root: PathBuf,
}

impl CacheLayout {
    /// The layout inside the runner's job root.
    pub fn new(job_root: PathBuf) -> CacheLayout {
        CacheLayout {
            root: job_root.join("cache"),
        }
    }

    /// Directory of the cache `key`.
    pub fn path(&self, key: &CacheKey) -> PathBuf {
        self.root
            .join(dir_name("c", &[&key.client]))
            .join(dir_name(&key.project, &[&key.project]))
            .join(dir_name(&key.name, &[&key.name]))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Eviction {
    Age,
    Size,
    Unindexed,
    Disk,
}

impl Eviction {
    fn label(self) -> &'static str {
        match self {
            Eviction::Age => "age",
            Eviction::Size => "size",
            Eviction::Unindexed => "unindexed",
            Eviction::Disk => "disk",
        }
    }
}

/// Entries to remove (spec 3.10): first those unused for longer than `retention_days`, then,
/// while the rest is above `max_size_gb`, the least recently used (`lru`). Entries in `in_use`
/// are never removed.
pub fn plan_sweep(
    entries: &[CacheEntry],
    now: Timestamp,
    limits: &Retention,
    in_use: &[CacheKey],
) -> Vec<CacheKey> {
    let mut doomed = Vec::new();
    let mut kept: Vec<&CacheEntry> = Vec::new();
    for e in entries {
        let stale = limits
            .retention_days
            .is_some_and(|d| now.millis_since(e.last_used) > d.saturating_mul(DAY_MS));
        if stale && !in_use.contains(&e.key) {
            doomed.push(e.key.clone());
        } else {
            kept.push(e);
        }
    }
    if let Some(max) = limits.max_bytes() {
        let mut total = kept.iter().fold(0u64, |t, e| t.saturating_add(e.bytes));
        kept.sort_by_key(|e| (e.last_used, e.key.clone()));
        for e in kept {
            if total <= max {
                break;
            }
            if !in_use.contains(&e.key) {
                total = total.saturating_sub(e.bytes);
                doomed.push(e.key.clone());
            }
        }
    }
    doomed
}

/// The entries `runner cache clean` removes: those unused for longer than `older_than_days`
/// (all of them without it), except the ones in `in_use`.
pub fn plan_clean(
    entries: &[CacheEntry],
    now: Timestamp,
    older_than_days: Option<u64>,
    in_use: &[CacheKey],
) -> Vec<CacheEntry> {
    entries
        .iter()
        .filter(|e| !in_use.contains(&e.key))
        .filter(|e| {
            older_than_days.is_none_or(|d| now.millis_since(e.last_used) > d.saturating_mul(DAY_MS))
        })
        .cloned()
        .collect()
}

pub(crate) struct Caches<'a> {
    pub(crate) store: &'a dyn RunnerStore,
    pub(crate) files: &'a dyn Files,
    pub(crate) diag: &'a Diag,
    pub(crate) meter: &'a dyn Meter,
    pub(crate) runner: &'a str,
    pub(crate) layout: CacheLayout,
    pub(crate) cache: Retention,
    pub(crate) disk: &'a dyn DiskSpace,
    pub(crate) job_root: &'a Path,
    pub(crate) min_free_mb: Option<u64>,
}

impl Caches<'_> {
    fn store_err(&self, what: &str, e: &StoreError) {
        self.diag
            .event(Level::Error, what, &[("error", &e.to_string())]);
    }

    pub(crate) async fn sweep(&self, now: Timestamp, in_use: &[CacheKey]) {
        let mut left = match self.store.cache_entries().await {
            Ok(e) => e,
            Err(e) => return self.store_err("cache index unreadable", &e),
        };
        self.warn_if_linked().await;
        let age_only = Retention {
            max_size_gb: None,
            ..self.cache
        };
        let mut stuck = Vec::new();
        for key in plan_sweep(&left, now, &age_only, in_use) {
            let Some(i) = left.iter().position(|e| e.key == key) else {
                continue;
            };
            if self.evict_entry(&left[i], Eviction::Age).await {
                left.remove(i);
            } else {
                stuck.push(key);
            }
        }
        if let Some(max) = self.cache.max_bytes() {
            let other = self.trim_unindexed(&left, in_use, max).await;
            let mut total = left.iter().fold(other, |t, e| t.saturating_add(e.bytes));
            left.sort_by_key(|e| (e.last_used, e.key.clone()));
            for e in &left {
                if total <= max {
                    break;
                }
                if in_use.contains(&e.key) || stuck.contains(&e.key) {
                    continue;
                }
                if self.evict_entry(e, Eviction::Size).await {
                    total = total.saturating_sub(e.bytes);
                }
            }
        }
        self.free_up(in_use).await;
        self.used_mb().await;
    }

    /// Whether `path` lies inside the cache folder by its components and no component below
    /// the folder is a link, so that removing it cannot reach anything outside.
    async fn owned(&self, path: &Path) -> Result<bool, FilesError> {
        let Ok(below) = path.strip_prefix(&self.layout.root) else {
            return Ok(false);
        };
        let plain = below
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        if !plain || below.as_os_str().is_empty() {
            return Ok(false);
        }
        let mut at = self.layout.root.clone();
        for part in below.components() {
            at.push(part);
            if self.files.is_link(&at).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn forget(&self, e: &CacheEntry) -> Result<(), StoreError> {
        self.diag.event(
            Level::Warn,
            "cache entry forgotten, its files stay: the path is not inside the cache folder",
            &[("path", &e.path)],
        );
        self.store.remove_cache(&e.key).await
    }

    fn not_removed(&self, path: &str, e: &FilesError) {
        self.diag.event(
            Level::Error,
            "cache directory not removed",
            &[("path", path), ("error", &e.to_string())],
        );
    }

    /// Whether the entry no longer counts: its files are removed, or it is forgotten.
    async fn evict_entry(&self, e: &CacheEntry, why: Eviction) -> bool {
        let path = Path::new(&e.path);
        match self.owned(path).await {
            Ok(true) => {}
            Ok(false) => {
                return match self.forget(e).await {
                    Ok(()) => true,
                    Err(err) => {
                        self.store_err("cache entry not removed", &err);
                        false
                    }
                };
            }
            Err(err) => {
                self.not_removed(&e.path, &err);
                return false;
            }
        }
        if let Err(err) = self.files.remove_dir_all(path).await {
            self.not_removed(&e.path, &err);
            return false;
        }
        if let Err(err) = self.store.remove_cache(&e.key).await {
            self.store_err("cache entry not removed", &err);
        }
        self.diag
            .event(Level::Info, "cache entry removed", &[("path", &e.path)]);
        self.count(why.label());
        true
    }

    /// Whether the cache folder itself is a link or cannot be told apart from one.
    async fn linked(&self) -> bool {
        match self.files.is_link(&self.layout.root).await {
            Ok(linked) => linked,
            Err(e) => {
                self.unreadable(&self.layout.root, &e);
                true
            }
        }
    }

    async fn warn_if_linked(&self) {
        if self.linked().await {
            self.diag.event(
                Level::Warn,
                "the cache folder is a link: what is not in the index is neither measured nor removed",
                &[("path", &self.layout.root.display().to_string())],
            );
        }
    }

    fn short_of_space(&self) -> bool {
        let free = self.disk.free_mb(self.job_root);
        self.min_free_mb
            .zip(free)
            .is_some_and(|(floor, free)| free < floor)
    }

    /// Removes unindexed content, then the least recently used entries, while the volume of
    /// the job root has less than `min_free_gb` free; an unmeasurable volume removes nothing.
    async fn free_up(&self, in_use: &[CacheKey]) {
        if !self.short_of_space() {
            return;
        }
        let mut entries = match self.store.cache_entries().await {
            Ok(e) => e,
            Err(e) => return self.store_err("cache index unreadable", &e),
        };
        for (path, _) in self.unindexed(&entries, in_use).await {
            if !self.short_of_space() {
                return;
            }
            self.evict_stray(&path).await;
        }
        entries.sort_by_key(|e| (e.last_used, e.key.clone()));
        for e in entries.iter().filter(|e| !in_use.contains(&e.key)) {
            if !self.short_of_space() {
                return;
            }
            self.evict_entry(e, Eviction::Disk).await;
        }
    }

    fn count(&self, reason: &str) {
        let labels = [(RUNNER, self.runner), (REASON, reason)];
        self.meter.add(CACHE_EVICTED_TOTAL, &labels, 1);
    }

    fn unreadable(&self, path: &Path, e: &FilesError) {
        self.diag.event(
            Level::Warn,
            "cache folder unreadable",
            &[
                ("path", &path.display().to_string()),
                ("error", &e.to_string()),
            ],
        );
    }

    /// What lies in the cache folder and belongs to no index entry and to no cache in use: the
    /// highest such directories and the files beside them, with their sizes, in path order. A
    /// cache folder that is a link has none.
    /// Nothing outside the cache folder is
    /// ever named and links below it are not followed.
    pub(crate) async fn unindexed(
        &self,
        entries: &[CacheEntry],
        in_use: &[CacheKey],
    ) -> Vec<(PathBuf, u64)> {
        if self.linked().await {
            return Vec::new();
        }
        let keep: Vec<PathBuf> = entries
            .iter()
            .flat_map(|e| [PathBuf::from(&e.path), self.layout.path(&e.key)])
            .chain(in_use.iter().map(|k| self.layout.path(k)))
            .collect();
        let mut found = Vec::new();
        let mut level = vec![self.layout.root.clone()];
        for _ in 0..LEVELS {
            let mut next = Vec::new();
            for dir in level {
                match self.files.list_files(&dir).await {
                    Ok(names) => found.extend(
                        names
                            .iter()
                            .map(|n| dir.join(n))
                            .filter(|p| !keep.contains(p)),
                    ),
                    Err(e) => self.unreadable(&dir, &e),
                }
                match self.files.list_dirs(&dir).await {
                    Ok(names) => {
                        for path in names.iter().map(|n| dir.join(n)) {
                            if keep.contains(&path) {
                                continue;
                            }
                            if keep.iter().any(|k| k.starts_with(&path)) {
                                next.push(path);
                            } else {
                                found.push(path);
                            }
                        }
                    }
                    Err(e) => self.unreadable(&dir, &e),
                }
            }
            level = next;
        }
        found.sort();
        let mut sized = Vec::new();
        for path in found {
            let bytes = self.files.size(&path).await.unwrap_or_else(|e| {
                self.unreadable(&path, &e);
                0
            });
            sized.push((path, bytes));
        }
        sized
    }

    async fn remove_stray(&self, path: &Path) -> Result<(), FilesError> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(());
        };
        let files = self.files.list_files(parent).await?;
        if files.iter().any(|f| name == f.as_str()) {
            self.files.remove_file(path).await
        } else {
            self.files.remove_dir_all(path).await
        }
    }

    async fn evict_stray(&self, path: &Path) -> bool {
        let shown = path.display().to_string();
        if let Err(e) = self.remove_stray(path).await {
            self.diag.event(
                Level::Error,
                "unindexed cache content not removed",
                &[("path", &shown), ("error", &e.to_string())],
            );
            return false;
        }
        self.diag.event(
            Level::Info,
            "unindexed cache content removed",
            &[("path", &shown)],
        );
        self.count(Eviction::Unindexed.label());
        true
    }

    /// Removes unindexed content while the folder is above `max` bytes; gives the unindexed
    /// bytes left.
    async fn trim_unindexed(&self, entries: &[CacheEntry], in_use: &[CacheKey], max: u64) -> u64 {
        let strays = self.unindexed(entries, in_use).await;
        let indexed = entries.iter().fold(0u64, |t, e| t.saturating_add(e.bytes));
        let mut other = strays.iter().fold(0u64, |t, s| t.saturating_add(s.1));
        for (path, bytes) in strays {
            if indexed.saturating_add(other) <= max {
                break;
            }
            if self.evict_stray(&path).await {
                other = other.saturating_sub(bytes);
            }
        }
        other
    }

    /// Removes (or, with `dry_run`, only counts) the entries of [`plan_clean`]; gives how many
    /// entries and bytes.
    pub(crate) async fn clean(
        &self,
        now: Timestamp,
        older_than_days: Option<u64>,
        dry_run: bool,
        in_use: &[CacheKey],
    ) -> Result<(u64, u64), String> {
        let entries = self
            .store
            .cache_entries()
            .await
            .map_err(|e| e.to_string())?;
        self.warn_if_linked().await;
        let (mut count, mut bytes) = (0u64, 0u64);
        for e in plan_clean(&entries, now, older_than_days, in_use) {
            let path = Path::new(&e.path);
            let owned = self.owned(path).await.map_err(|err| err.to_string())?;
            if !owned {
                if !dry_run {
                    self.forget(&e).await.map_err(|err| err.to_string())?;
                }
                continue;
            }
            if !dry_run {
                self.files
                    .remove_dir_all(path)
                    .await
                    .map_err(|err| format!("{} not removed: {err}", e.path))?;
                self.store
                    .remove_cache(&e.key)
                    .await
                    .map_err(|err| err.to_string())?;
                self.count("clean");
            }
            count += 1;
            bytes = bytes.saturating_add(e.bytes);
        }
        if older_than_days.is_none() {
            for (path, size) in self.unindexed(&entries, in_use).await {
                if !dry_run {
                    self.remove_stray(&path)
                        .await
                        .map_err(|err| format!("{} not removed: {err}", path.display()))?;
                    self.count("clean");
                }
                count += 1;
                bytes = bytes.saturating_add(size);
            }
        }
        if !dry_run {
            self.used_mb().await;
        }
        Ok((count, bytes))
    }

    pub(crate) async fn touch(&self, key: CacheKey, path: &Path, now: Timestamp) {
        let bytes = match self.files.size(path).await {
            Ok(b) => b,
            Err(e) => {
                self.diag.event(
                    Level::Warn,
                    "cache size unreadable",
                    &[("error", &e.to_string())],
                );
                0
            }
        };
        let entry = CacheEntry {
            key,
            path: path.display().to_string(),
            bytes,
            last_used: now,
        };
        if let Err(e) = self.store.upsert_cache(entry).await {
            self.store_err("cache entry not stored", &e);
        }
    }

    pub(crate) async fn open(
        &self,
        client: &str,
        project: &str,
        names: &[String],
        now: Timestamp,
    ) -> Result<(Vec<CacheKey>, Vec<(String, String)>), String> {
        let mut keys = Vec::new();
        let mut env = Vec::new();
        for name in names {
            let key = CacheKey {
                client: client.to_string(),
                project: project.to_string(),
                name: name.clone(),
            };
            let path = self.layout.path(&key);
            self.files
                .create_dir_all(&path)
                .await
                .map_err(|e| format!("cache {name} not created: {}", e.0))?;
            self.touch(key.clone(), &path, now).await;
            env.push((cache_env_var(name), path.display().to_string()));
            keys.push(key);
        }
        Ok((keys, env))
    }

    pub(crate) async fn used_mb(&self) -> Option<u64> {
        match self.store.cache_entries().await {
            Ok(entries) => {
                let strays = self.unindexed(&entries, &[]).await;
                let mb = entries
                    .iter()
                    .map(|e| e.bytes)
                    .chain(strays.iter().map(|s| s.1))
                    .fold(0u64, u64::saturating_add)
                    / MB;
                self.meter
                    .set(CACHE_USED_MB, &[(RUNNER, self.runner)], mb as f64);
                Some(mb)
            }
            Err(e) => {
                self.store_err("cache index unreadable", &e);
                None
            }
        }
    }
}
