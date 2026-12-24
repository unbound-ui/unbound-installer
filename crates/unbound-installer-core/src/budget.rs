//! 单一最长前缀归属去重体积引擎（PathOwnershipBudget）与局部容错扫描报告（SizeScanReport）。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::storage::{ResolvedStoragePath, StorageCategory, glob_matches};
use crate::traits::{SystemAdapter, path_is_within};

/// 目录或文件体积扫描报告（单条目权限拒绝或消失仅跳过并计数，绝不令整份退化为未知）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SizeScanReport {
    /// 成功统计到的物理字节数。
    pub bytes: u64,
    /// 扫描期间因权限拒绝、目标消失或不可读而跳过的条目数。
    pub skipped_entries: u64,
    /// 扫描期间记录的非致命告警信息。
    pub warnings: Vec<String>,
}

impl SizeScanReport {
    /// 将另一份扫描报告累加合并到当前报告中。
    pub fn merge(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.skipped_entries = self.skipped_entries.saturating_add(other.skipped_entries);
        self.warnings.extend(other.warnings);
    }
}

/// 体积归属桶标识：区分应用本体、8 类存储资产以及显式排除区（如临时备份目录）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OwnershipBucket {
    /// 应用安装目录本体。
    App,
    /// 8 类强类型存储目录之一。
    Category(StorageCategory),
    /// 仅用于屏蔽内部临时目录（例如 `.unbound-backup`），不计入任何展示或 ARP 体积。
    Excluded,
}

/// 单条参与最长前缀归属裁决的路径规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetRule {
    /// 目标根目录或文件路径。
    pub path: PathBuf,
    /// 归属桶。
    pub bucket: OwnershipBucket,
    /// 可选直接子项文件名通配符（仅统计该目录下匹配通配符的子项）。
    pub match_glob: Option<String>,
}

/// `PathOwnershipBudget` 计算输出的去重分类体积汇总。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BudgetSummary {
    /// 应用本体归属桶的扫描报告。
    pub app: SizeScanReport,
    /// 按 `StorageCategory` 划分的各分类去重扫描报告。
    pub by_category: BTreeMap<StorageCategory, SizeScanReport>,
    /// 汇总后的额外非致命告警（不含已包含在各桶报告中的告警）。
    pub extra_warnings: Vec<String>,
}

impl BudgetSummary {
    /// 返回应用本体与全部存储分类的去重总字节数（零重复计费）。
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.by_category
            .values()
            .fold(self.app.bytes, |acc, r| acc.saturating_add(r.bytes))
    }

    /// 返回全部可再生资产分类（`cache`/`logs`/`crash_dumps`/`updates`/`runtime`/`temp`）的合计字节数。
    #[must_use]
    pub fn regenerable_bytes(&self) -> u64 {
        self.by_category
            .iter()
            .filter(|(cat, _)| cat.is_regenerable())
            .fold(0u64, |acc, (_, r)| acc.saturating_add(r.bytes))
    }

    /// 返回用户数据与配置分类（`user_data`/`config`）的合计字节数。
    #[must_use]
    pub fn user_data_bytes(&self) -> u64 {
        self.by_category
            .iter()
            .filter(|(cat, _)| cat.is_user_data_tier())
            .fold(0u64, |acc, (_, r)| acc.saturating_add(r.bytes))
    }

    /// 返回各分类字节数映射表。
    #[must_use]
    pub fn category_bytes_map(&self) -> BTreeMap<StorageCategory, u64> {
        self.by_category
            .iter()
            .map(|(cat, report)| (*cat, report.bytes))
            .collect()
    }

    /// 返回全量扫描中跳过的总条目数。
    #[must_use]
    pub fn skipped_entries(&self) -> u64 {
        self.by_category
            .values()
            .fold(self.app.skipped_entries, |acc, r| {
                acc.saturating_add(r.skipped_entries)
            })
    }

    /// 收集所有桶与汇总级的诊断警告列表。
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

/// 单一最长前缀归属去重体积引擎。
///
/// 通过基于规范化路径的最长前缀裁决，确保任意物理文件仅归属距离最近的单个声明桶，
/// 彻底消除 `cache ⊂ data`、`data ⊂ app`、`data ⊂ cache`、`app ⊂ data` 等任意嵌套场景的重复计费。
#[derive(Debug, Clone, Default)]
pub struct PathOwnershipBudget {
    rules: Vec<BudgetRule>,
}

impl PathOwnershipBudget {
    /// 创建一个空的去重体积预算表。
    #[must_use]
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// 注册整目录或单文件归属规则。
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

    /// 注册带文件名通配符的定向子项归属规则。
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

    /// 批量导入展开后的 `ResolvedStoragePath` 条目。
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

    /// 注册不计入体积统计的显式排除目录（例如 `.unbound-backup`）。
    pub fn add_excluded(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.add_path(path, OwnershipBucket::Excluded)
    }

    /// 通过 `SystemAdapter` 执行最长前缀归属扫描并返回去重汇总报告。
    #[must_use]
    pub fn compute(&self, sys: &dyn SystemAdapter) -> BudgetSummary {
        let mut summary = BudgetSummary::default();

        // 1. 拆分整子树规则与带通配符的定向规则，并对同路径整子树规则按优先级去重。
        let mut tree_rules: Vec<BudgetRule> = Vec::new();
        let mut glob_rules: Vec<BudgetRule> = Vec::new();

        for rule in &self.rules {
            if rule.match_glob.is_some() {
                glob_rules.push(rule.clone());
            } else {
                upsert_tree_rule(&mut tree_rules, rule.clone());
            }
        }

        // 2. 先将带 glob 的定向规则展开为具体匹配子项路径，也纳入最长前缀归属表参与互斥。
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

        // 3. 预计算每条展开规则的规范化键，避免在 O(N^2) 子规则排除匹配中重复执行路径规范化分配。
        let expanded_keys: Vec<String> = expanded_rules
            .iter()
            .map(|r| normalize_key(&r.path))
            .collect();

        // 4. 对每条非 Excluded 规则计算其严格更深层的子规则作为排除集，执行扫描并归桶。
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

    /// 针对 `owns_install_dir == false` 的保守卸载口径：
    /// 仅统计明确会被删除的文件集合（已安装文件 + 卸载器 + 收据 + 匹配 `cleanup_globs` 的文件），
    /// 并排除已归属给存储类桶的路径，避免与存储目录重复计费。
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

/// 将单次扫描报告合并至对应桶位。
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

/// 按规范化路径插入或覆盖整子树规则（同路径冲突时优先级：`Excluded > Category > App`）。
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

/// 定义同路径规则冲突时的确定性归属优先级。
const fn bucket_priority(bucket: OwnershipBucket) -> u8 {
    match bucket {
        OwnershipBucket::App => 1,
        OwnershipBucket::Category(_) => 2,
        OwnershipBucket::Excluded => 3,
    }
}

/// 将路径规范化为跨平台一致的去重键（Windows 下忽略 ASCII 大小写与斜杠差异）。
fn normalize_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim().trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}
