use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::storage::{ResolvedStoragePath, StorageCategory, glob_matches};
use crate::traits::{SystemAdapter, path_is_within};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SizeScanReport {
    pub bytes: u64,
    pub skipped_entries: u64,
    pub warnings: Vec<String>,
}

impl SizeScanReport {
    pub fn merge(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.skipped_entries = self.skipped_entries.saturating_add(other.skipped_entries);
        self.warnings.extend(other.warnings);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OwnershipBucket {
    App,
    Category(StorageCategory),
    Excluded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetRule {
    pub path: PathBuf,
    pub bucket: OwnershipBucket,
    pub match_glob: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BudgetSummary {
    pub app: SizeScanReport,
    pub by_category: BTreeMap<StorageCategory, SizeScanReport>,
    pub extra_warnings: Vec<String>,
}

impl BudgetSummary {
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.by_category
            .values()
            .fold(self.app.bytes, |acc, r| acc.saturating_add(r.bytes))
    }

    #[must_use]
    pub fn regenerable_bytes(&self) -> u64 {
        self.by_category
            .iter()
            .filter(|(cat, _)| cat.is_regenerable())
            .fold(0u64, |acc, (_, r)| acc.saturating_add(r.bytes))
    }

    #[must_use]
    pub fn user_data_bytes(&self) -> u64 {
        self.by_category
            .iter()
            .filter(|(cat, _)| cat.is_user_data_tier())
            .fold(0u64, |acc, (_, r)| acc.saturating_add(r.bytes))
    }

    #[must_use]
    pub fn category_bytes_map(&self) -> BTreeMap<StorageCategory, u64> {
        self.by_category
            .iter()
            .map(|(cat, report)| (*cat, report.bytes))
            .collect()
    }

    #[must_use]
    pub fn skipped_entries(&self) -> u64 {
        self.by_category
            .values()
            .fold(self.app.skipped_entries, |acc, r| {
                acc.saturating_add(r.skipped_entries)
            })
    }

    #[must_use]
    pub fn all_warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.extend(self.app.warnings.iter().cloned());
        for report in self.by_category.values() {
            out.extend(report.warnings.iter().cloned());
        }
        out.extend(self.extra_warnings.iter().cloned());
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct PathOwnershipBudget {
    rules: Vec<BudgetRule>,
}

impl PathOwnershipBudget {
    #[must_use]
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn add_path(&mut self, path: impl Into<PathBuf>, bucket: OwnershipBucket) -> &mut Self {
        let path = path.into();
        if !path.as_os_str().is_empty() {
            self.rules.push(BudgetRule {
                path,
                bucket,
                match_glob: None,
            });
        }
        self
    }

    pub fn add_glob_path(
        &mut self,
        dir: impl Into<PathBuf>,
        match_glob: impl Into<String>,
        bucket: OwnershipBucket,
    ) -> &mut Self {
        let dir = dir.into();
        let glob = match_glob.into();
        if !dir.as_os_str().is_empty() && !glob.trim().is_empty() {
            self.rules.push(BudgetRule {
                path: dir,
                bucket,
                match_glob: Some(glob),
            });
        }
        self
    }

    pub fn add_storage_paths(&mut self, paths: &[ResolvedStoragePath]) -> &mut Self {
        for item in paths {
            if item.path.as_os_str().is_empty() {
                continue;
            }
            self.rules.push(BudgetRule {
                path: item.path.clone(),
                bucket: OwnershipBucket::Category(item.category),
                match_glob: item.match_glob.clone(),
            });
        }
        self
    }

    pub fn add_excluded(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.add_path(path, OwnershipBucket::Excluded)
    }

    #[must_use]
    pub fn compute(&self, sys: &dyn SystemAdapter) -> BudgetSummary {
        let mut summary = BudgetSummary::default();

        let mut tree_rules: Vec<BudgetRule> = Vec::new();
        let mut glob_rules: Vec<BudgetRule> = Vec::new();

        for rule in &self.rules {
            if rule.match_glob.is_some() {
                glob_rules.push(rule.clone());
            } else {
                upsert_tree_rule(&mut tree_rules, rule.clone());
            }
        }

        let mut expanded_rules = tree_rules;
        for g_rule in glob_rules {
            let Some(pattern) = g_rule.match_glob.as_deref() else {
                continue;
            };
            if !sys.path_exists(&g_rule.path) {
                continue;
            }
            match sys.list_dir_entries(&g_rule.path) {
                Ok(entries) => {
                    for entry_path in entries {
                        let Some(name) = entry_path.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        if glob_matches(pattern, name) {
                            upsert_tree_rule(
                                &mut expanded_rules,
                                BudgetRule {
                                    path: entry_path,
                                    bucket: g_rule.bucket,
                                    match_glob: None,
                                },
                            );
                        }
                    }
                }
                Err(err) => {
                    let report = SizeScanReport {
                        bytes: 0,
                        skipped_entries: 1,
                        warnings: vec![format!(
                            "skipped directory '{}' during glob scan: {err}",
                            g_rule.path.display()
                        )],
                    };
                    merge_bucket_report(&mut summary, g_rule.bucket, report);
                }
            }
        }

        let expanded_keys: Vec<String> = expanded_rules
            .iter()
            .map(|r| normalize_key(&r.path))
            .collect();

        for (idx, rule) in expanded_rules.iter().enumerate() {
            if rule.bucket == OwnershipBucket::Excluded {
                continue;
            }
            let rule_key = &expanded_keys[idx];

            let excludes: Vec<PathBuf> = expanded_rules
                .iter()
                .enumerate()
                .filter(|(other_idx, other)| {
                    *other_idx != idx
                        && &expanded_keys[*other_idx] != rule_key
                        && path_is_within(&other.path, &rule.path)
                })
                .map(|(_, other)| other.path.clone())
                .collect();

            let report = sys.scan_size_report(&rule.path, &excludes);
            merge_bucket_report(&mut summary, rule.bucket, report);
        }

        summary
    }

    #[must_use]
    pub fn compute_conservative_app_bytes(
        &self,
        sys: &dyn SystemAdapter,
        explicit_files: &[PathBuf],
        install_dir: &Path,
        cleanup_globs: &[String],
    ) -> SizeScanReport {
        let mut storage_roots: Vec<PathBuf> = Vec::new();
        for rule in &self.rules {
            if matches!(
                rule.bucket,
                OwnershipBucket::Category(_) | OwnershipBucket::Excluded
            ) && rule.match_glob.is_none()
            {
                storage_roots.push(rule.path.clone());
            }
        }

        let mut target_files: Vec<PathBuf> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for file in explicit_files {
            let key = normalize_key(file);
            if !key.is_empty() && seen.insert(key) {
                target_files.push(file.clone());
            }
        }

        if !cleanup_globs.is_empty() && sys.is_dir(install_dir) {
            match sys.list_dir_entries(install_dir) {
                Ok(entries) => {
                    for entry in entries {
                        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        if cleanup_globs.iter().any(|pat| glob_matches(pat, name)) {
                            let key = normalize_key(&entry);
                            if !key.is_empty() && seen.insert(key) {
                                target_files.push(entry);
                            }
                        }
                    }
                }
                Err(err) => {
                    return SizeScanReport {
                        bytes: 0,
                        skipped_entries: 1,
                        warnings: vec![format!(
                            "skipped install_dir '{}' during cleanup glob scan: {err}",
                            install_dir.display()
                        )],
                    };
                }
            }
        }

        let mut total = SizeScanReport::default();
        for path in target_files {
            if storage_roots.iter().any(|root| path_is_within(&path, root)) {
                continue;
            }
            let report = sys.scan_size_report(&path, &storage_roots);
            total.merge(report);
        }
        total
    }
}

fn merge_bucket_report(
    summary: &mut BudgetSummary,
    bucket: OwnershipBucket,
    report: SizeScanReport,
) {
    match bucket {
        OwnershipBucket::App => summary.app.merge(report),
        OwnershipBucket::Category(cat) => {
            summary.by_category.entry(cat).or_default().merge(report);
        }
        OwnershipBucket::Excluded => {}
    }
}

fn upsert_tree_rule(rules: &mut Vec<BudgetRule>, candidate: BudgetRule) {
    let cand_key = normalize_key(&candidate.path);
    if cand_key.is_empty() {
        return;
    }
    if let Some(existing) = rules
        .iter_mut()
        .find(|r| normalize_key(&r.path) == cand_key)
    {
        if bucket_priority(candidate.bucket) > bucket_priority(existing.bucket) {
            *existing = candidate;
        }
        return;
    }
    rules.push(candidate);
}

const fn bucket_priority(bucket: OwnershipBucket) -> u8 {
    match bucket {
        OwnershipBucket::App => 1,
        OwnershipBucket::Category(_) => 2,
        OwnershipBucket::Excluded => 3,
    }
}

fn normalize_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim().trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}
