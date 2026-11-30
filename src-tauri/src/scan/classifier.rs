//! Native result classification shared by disk-backed result queries.
//!
//! The rule data is deliberately embedded from the same JSON file used by the
//! TypeScript classifier. Keep the policy and the output shape in this module
//! so a native query cannot drift from the UI's result receipts.

use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const DAY_SECS: i128 = 86_400;
const DEFAULT_RULE_PACK_JSON: &str = include_str!("../../../src/domain/rule-pack-v1.json");
static DEFAULT_RULE_PACK: OnceLock<RulePack> = OnceLock::new();

fn embedded_rule_pack() -> &'static RulePack {
    DEFAULT_RULE_PACK.get_or_init(|| {
        serde_json::from_str(DEFAULT_RULE_PACK_JSON)
            .expect("embedded classifier rule pack must be valid JSON")
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulePack {
    promotion_threshold: f64,
    signal_weights: SignalWeights,
    categories: Vec<RuleCategory>,
    protected_home_relative: Vec<String>,
    protected_system_absolute: Vec<String>,
    cloud_sync_prefixes: Vec<String>,
    extension_families: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignalWeights {
    category_match: f64,
    location_cache: f64,
    location_user_content: f64,
    age_saturating: f64,
    extension_family: f64,
    size_boost_in_cache: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuleCategory {
    id: String,
    label: String,
    rating: String,
    cost_line: String,
    home_relative_paths: Vec<String>,
    owner_process_names: Vec<String>,
}

/// Flags that are independent of the action verdict.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Flags {
    pub large: bool,
    pub stale: bool,
}

/// One scored input and the measurement behind its points.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalContribution {
    pub id: String,
    pub label: String,
    pub points: f64,
    pub detail: String,
}

/// The category portion of a receipt.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Category {
    pub id: String,
    pub label: String,
    pub rating: String,
}

/// Complete classifier evidence for one item.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub verdict: String,
    pub score: f64,
    pub flags: Flags,
    pub signals: Vec<SignalContribution>,
    pub vetoes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<Category>,
    pub owner_process_names: Vec<String>,
}

/// Result returned by [`Classifier::classify`].
pub type Classification = Receipt;

/// Allocation-light classification fields persisted for result filtering.
/// Full evidence strings are built only when the UI requests a visible row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClassificationIndex {
    pub verdict_safe: bool,
    pub large: bool,
    pub stale: bool,
}

/// Inherited directory-level classification state propagated down the DFS stack.
///
/// Outside the handful of ancestor directories leading into `$HOME`, categories,
/// protected zones, or multi-segment cloud prefixes, child directories and files
/// inherit this compact `Copy` value with zero path parsing or heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirClassContext {
    category_index: Option<usize>,
    in_system_zone: bool,
    in_home_protected_zone: bool,
    in_cloud_sync: bool,
    has_parent_traversal: bool,
    needs_child_reeval: bool,
    at_multi_cloud_prefix: bool,
}

impl DirClassContext {
    fn fast_inherit(&self) -> bool {
        !self.needs_child_reeval && !self.at_multi_cloud_prefix
    }
}

/// The serializable shape returned for a normal result receipt.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TriageItem {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub deletion_authorized: bool,
    pub logical_bytes: u64,
    pub modified_time: Option<i64>,
    pub receipt: Classification,
    pub category_label: Option<String>,
    pub cost_line: Option<String>,
    pub vetoes: Vec<String>,
    pub owner_process_names: Vec<String>,
}

/// A review item with the cleanup estimate used by batch review.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CleanupReviewItem {
    #[serde(flatten)]
    pub item: TriageItem,
    #[serde(rename = "estimatedCleanupBytes")]
    pub estimated_cleanup_bytes: u64,
}

/// Immutable context and rule pack used for one result query.
#[derive(Debug, Clone)]
pub struct Classifier {
    platform: String,
    now_epoch_secs: u64,
    stale_secs: u64,
    large_bytes: u64,
    pack: RulePack,
    home_segments: Vec<String>,
    category_paths: Vec<Vec<Vec<String>>>,
    protected_home_paths: Vec<Vec<String>>,
    protected_system_paths: Vec<Vec<String>>,
    cloud_sync_paths: Vec<Vec<String>>,
    single_cloud_segments: Vec<String>,
    multi_cloud_heads: Vec<String>,
}

impl Classifier {
    /// Create a classifier with the scan's home, platform, clock, and limits.
    ///
    /// `platform` follows the TypeScript contract: `darwin`, `linux`, or
    /// `win32`. Both `win32` and `darwin` enable case-folded path comparisons.
    pub fn new(
        home_path: impl AsRef<str>,
        platform: impl AsRef<str>,
        now_epoch_secs: u64,
        stale_secs: u64,
        large_bytes: u64,
    ) -> Self {
        let pack = embedded_rule_pack().clone();
        let home_path = home_path.as_ref().to_owned();
        let platform = platform.as_ref().to_owned();
        let case_fold = platform == "win32" || platform == "darwin";
        let home_segments = segments_of(&home_path, case_fold);
        let category_paths = pack
            .categories
            .iter()
            .map(|category| {
                category
                    .home_relative_paths
                    .iter()
                    .map(|path| segments_of(path, true))
                    .collect()
            })
            .collect();
        let protected_home_paths = pack
            .protected_home_relative
            .iter()
            .map(|path| segments_of(path, case_fold))
            .collect();
        let protected_system_paths = pack
            .protected_system_absolute
            .iter()
            .map(|path| segments_of(path, case_fold))
            .collect();
        let cloud_sync_paths: Vec<Vec<String>> = pack
            .cloud_sync_prefixes
            .iter()
            .map(|path| segments_of(path, true))
            .collect();
        let mut single_cloud_segments = Vec::new();
        let mut multi_cloud_heads = Vec::new();
        for segments in &cloud_sync_paths {
            match segments.as_slice() {
                [single] => {
                    if !single_cloud_segments.contains(single) {
                        single_cloud_segments.push(single.clone());
                    }
                }
                [head, ..] => {
                    if !multi_cloud_heads.contains(head) {
                        multi_cloud_heads.push(head.clone());
                    }
                }
                [] => {}
            }
        }
        Self {
            platform,
            now_epoch_secs,
            stale_secs,
            large_bytes,
            pack,
            home_segments,
            category_paths,
            protected_home_paths,
            protected_system_paths,
            cloud_sync_paths,
            single_cloud_segments,
            multi_cloud_heads,
        }
    }

    /// Classify one absolute path using the embedded rule pack.
    pub fn classify(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> Classification {
        let evaluation = self.evaluate(path, logical_bytes, modified_time, is_dir);
        let mut signals = Vec::new();

        if let Some(category) = evaluation.category {
            if category.rating != "risky" {
                signals.push(SignalContribution {
                    id: "category".to_owned(),
                    label: format!("Category: {}", category.label),
                    points: self.pack.signal_weights.category_match,
                    detail: format!("matched {} ({})", category.id, category.rating),
                });
            } else {
                signals.push(SignalContribution {
                    id: "category".to_owned(),
                    label: format!("Category: {}", category.label),
                    points: 0.0,
                    detail: "risky category contributes zero positive points".to_owned(),
                });
            }
        }

        if evaluation.location_points != 0.0 {
            signals.push(SignalContribution {
                id: "location".to_owned(),
                label: match evaluation.location_class {
                    LocationClass::CacheTemp => "Inside a temp/cache location".to_owned(),
                    LocationClass::UserContent => "Inside user content".to_owned(),
                    LocationClass::Other => String::new(),
                },
                points: evaluation.location_points,
                detail: evaluation.location_class.as_str().to_owned(),
            });
        }

        if evaluation.age_points != 0.0 {
            signals.push(SignalContribution {
                id: "age".to_owned(),
                label: "Untouched for a long time".to_owned(),
                points: evaluation.age_points,
                detail: format!(
                    "{} days since modified",
                    evaluation.age_days.expect("age points require an age")
                ),
            });
        }

        if evaluation.extension_family {
            signals.push(SignalContribution {
                id: "extension".to_owned(),
                label: "Regenerable file type".to_owned(),
                points: self.pack.signal_weights.extension_family,
                detail: format!(".{}", evaluation.extension),
            });
        }

        if evaluation.size_points > 0.0 {
            signals.push(SignalContribution {
                id: "size".to_owned(),
                label: "Large within cache location".to_owned(),
                points: evaluation.size_points,
                detail: format!("{logical_bytes} bytes"),
            });
        }

        let mut vetoes = Vec::new();
        if evaluation.has_parent_traversal {
            vetoes.push("path contains parent-directory traversal".to_owned());
        }
        if evaluation.zones.in_system_zone {
            vetoes.push("protected system directory".to_owned());
        }
        if evaluation.zones.in_home_protected_zone {
            vetoes.push("inside your personal folders".to_owned());
        }
        if evaluation.zones.in_cloud_sync {
            vetoes.push("inside a synced folder, so deletion spreads everywhere".to_owned());
        }

        let flags = Flags {
            large: evaluation.large,
            stale: evaluation.stale,
        };

        let category_receipt = evaluation.category.map(|item| Category {
            id: item.id.clone(),
            label: item.label.clone(),
            rating: item.rating.clone(),
        });
        let owner_process_names = evaluation
            .category
            .map(|item| item.owner_process_names.clone())
            .unwrap_or_default();

        Receipt {
            verdict: if evaluation.verdict_safe {
                "safe"
            } else {
                "review"
            }
            .to_owned(),
            score: evaluation.score,
            flags,
            signals,
            vetoes,
            category: category_receipt,
            owner_process_names,
        }
    }

    /// Compute only the fields indexed by the scan store. This avoids building
    /// evidence strings for every filesystem entry during ingest.
    pub(crate) fn classify_index(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> ClassificationIndex {
        let evaluation = self.evaluate(path, logical_bytes, modified_time, is_dir);
        ClassificationIndex {
            verdict_safe: evaluation.verdict_safe,
            large: evaluation.large,
            stale: evaluation.stale,
        }
    }

    /// Compute the inherited classification context for one directory path.
    pub(crate) fn dir_context(&self, dir_path: &str) -> DirClassContext {
        let case_fold = self.platform == "win32" || self.platform == "darwin";
        let (absolute_segments, has_parent_traversal) = parse_path_segments(dir_path, case_fold);
        let is_under_home = !self.home_segments.is_empty()
            && starts_with_segments(&absolute_segments, &self.home_segments);
        let is_home_ancestor = !self.home_segments.is_empty()
            && absolute_segments.len() < self.home_segments.len()
            && starts_with_segments(&self.home_segments, &absolute_segments);
        let home_relative = if is_under_home {
            &absolute_segments[self.home_segments.len()..]
        } else {
            &[]
        };
        let lowered_home;
        let home_relative_lowered = if case_fold {
            home_relative
        } else {
            lowered_home = lowercase_segments(home_relative);
            &lowered_home
        };
        let lowered_absolute;
        let absolute_segments_lowered = if case_fold {
            absolute_segments.as_slice()
        } else {
            lowered_absolute = lowercase_segments(&absolute_segments);
            &lowered_absolute
        };

        let category_index = match_category_index(home_relative_lowered, &self.category_paths);
        let system_segments = system_comparable_segments(&absolute_segments, &self.platform);
        let zones = check_zones(
            system_segments,
            absolute_segments_lowered,
            home_relative,
            home_relative_lowered,
            is_under_home,
            &self.protected_system_paths,
            &self.protected_home_paths,
            &self.cloud_sync_paths,
        );

        let needs_system = !zones.in_system_zone
            && self
                .protected_system_paths
                .iter()
                .any(|zone| is_strict_segment_prefix(system_segments, zone));
        let needs_home_zone = is_under_home
            && !zones.in_home_protected_zone
            && self
                .protected_home_paths
                .iter()
                .any(|zone| is_strict_segment_prefix(home_relative, zone));
        let needs_category = is_under_home
            && category_index.is_none()
            && self.category_paths.iter().any(|paths| {
                paths
                    .iter()
                    .any(|prefix| is_strict_segment_prefix(home_relative_lowered, prefix))
            });
        let at_multi_cloud_prefix = !zones.in_cloud_sync
            && has_trailing_cloud_prefix(absolute_segments_lowered, &self.cloud_sync_paths);

        DirClassContext {
            category_index,
            in_system_zone: zones.in_system_zone,
            in_home_protected_zone: zones.in_home_protected_zone,
            in_cloud_sync: zones.in_cloud_sync,
            has_parent_traversal,
            needs_child_reeval: is_home_ancestor
                || needs_system
                || needs_home_zone
                || needs_category,
            at_multi_cloud_prefix,
        }
    }

    /// Resolve a child directory's classification context from its parent.
    /// Copies the parent context in O(1) when the child cannot cross any rule
    /// or cloud-sync boundary.
    pub(crate) fn child_dir_context(
        &self,
        parent: &DirClassContext,
        child_path: &str,
        child_name: &str,
    ) -> DirClassContext {
        if !parent.fast_inherit()
            || child_name.is_empty()
            || child_name == "."
            || child_name == ".."
            || child_name.contains('\\')
            || child_name.contains('/')
        {
            return self.dir_context(child_path);
        }
        if !parent.in_cloud_sync
            && (self.matches_single_cloud_name(child_name)
                || self.matches_multi_cloud_head_name(child_name))
        {
            return self.dir_context(child_path);
        }
        *parent
    }

    /// Classify a directory using its already-resolved [`DirClassContext`].
    pub(crate) fn classify_directory_index(
        &self,
        dir_ctx: &DirClassContext,
        logical_bytes: u64,
    ) -> ClassificationIndex {
        self.score_from_resolved(
            dir_ctx.category_index,
            ZoneCheckResult {
                in_system_zone: dir_ctx.in_system_zone,
                in_home_protected_zone: dir_ctx.in_home_protected_zone,
                in_cloud_sync: dir_ctx.in_cloud_sync,
            },
            dir_ctx.has_parent_traversal,
            "",
            logical_bytes,
            None,
            true,
        )
    }

    /// Classify a file inside `parent` with zero path allocations on the common
    /// path. Falls back to full path classification only on rare rule-boundary
    /// directories or names containing path separators.
    pub(crate) fn classify_index_in_dir(
        &self,
        parent: &DirClassContext,
        full_path: &str,
        file_name: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
    ) -> ClassificationIndex {
        if !parent.fast_inherit()
            || file_name.is_empty()
            || file_name == "."
            || file_name == ".."
            || file_name.contains('\\')
            || file_name.contains('/')
        {
            return self.classify_index(full_path, logical_bytes, modified_time, false);
        }
        let in_cloud_sync = parent.in_cloud_sync || self.matches_single_cloud_name(file_name);
        self.score_from_resolved(
            parent.category_index,
            ZoneCheckResult {
                in_system_zone: parent.in_system_zone,
                in_home_protected_zone: parent.in_home_protected_zone,
                in_cloud_sync,
            },
            parent.has_parent_traversal,
            file_name,
            logical_bytes,
            modified_time,
            false,
        )
    }

    fn matches_single_cloud_name(&self, name: &str) -> bool {
        self.single_cloud_segments
            .iter()
            .any(|target| matches_cloud_segment_raw(name, target))
    }

    fn matches_multi_cloud_head_name(&self, name: &str) -> bool {
        self.multi_cloud_heads
            .iter()
            .any(|target| matches_cloud_segment_raw(name, target))
    }

    #[allow(clippy::too_many_arguments)]
    fn score_from_resolved(
        &self,
        category_index: Option<usize>,
        zones: ZoneCheckResult,
        has_parent_traversal: bool,
        file_name: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> ClassificationIndex {
        let category = category_index.map(|index| &self.pack.categories[index]);
        let age_secs = modified_time.map(|modified| {
            (i128::from(self.now_epoch_secs) - i128::from(modified)).max(0) as u128
        });
        let large = logical_bytes >= self.large_bytes;
        let stale = age_secs.is_some_and(|secs| secs >= u128::from(self.stale_secs));
        let is_risky_or_caution = category.is_some_and(|item| item.rating != "safe");
        if has_parent_traversal
            || zones.in_system_zone
            || zones.in_home_protected_zone
            || zones.in_cloud_sync
            || is_risky_or_caution
        {
            return ClassificationIndex {
                verdict_safe: false,
                large,
                stale,
            };
        }
        let age_days = age_secs.map(|secs| (secs / (DAY_SECS as u128)) as u64);
        let cache_temp_by_category = category.is_some_and(|item| item.rating != "risky");
        let location_class = if zones.in_home_protected_zone {
            LocationClass::UserContent
        } else if cache_temp_by_category {
            LocationClass::CacheTemp
        } else {
            LocationClass::Other
        };
        let weights = &self.pack.signal_weights;
        let mut score = if cache_temp_by_category {
            weights.category_match
        } else {
            0.0
        };
        score += match location_class {
            LocationClass::CacheTemp => weights.location_cache,
            LocationClass::UserContent => -weights.location_user_content,
            LocationClass::Other => 0.0,
        };
        if !is_dir {
            if let Some(days) = age_days {
                score += js_round(weights.age_saturating * (days as f64 / 30.0).min(1.0));
            }
        }
        if location_class == LocationClass::CacheTemp {
            if let Some(ext) = extension_slice(file_name) {
                if self
                    .pack
                    .extension_families
                    .iter()
                    .any(|family| eq_ignore_case(ext, family))
                {
                    score += weights.extension_family;
                }
            }
            let denominator = self.large_bytes.max(1) as f64;
            score += js_round(
                weights.size_boost_in_cache * ((logical_bytes as f64) / denominator).min(1.0),
            );
        }
        ClassificationIndex {
            verdict_safe: score >= self.pack.promotion_threshold,
            large,
            stale,
        }
    }

    fn evaluate<'a>(
        &'a self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> ClassificationEvaluation<'a> {
        let case_fold = self.platform == "win32" || self.platform == "darwin";
        let (absolute_segments, has_parent_traversal) = parse_path_segments(path, case_fold);
        let file_name = absolute_segments.last().map(String::as_str).unwrap_or("");
        let extension = extension_of(file_name);
        let is_under_home = !self.home_segments.is_empty()
            && starts_with_segments(&absolute_segments, &self.home_segments);
        let home_relative = if is_under_home {
            &absolute_segments[self.home_segments.len()..]
        } else {
            &[]
        };
        let lowered_home;
        let home_relative_lowered = if case_fold {
            home_relative
        } else {
            lowered_home = lowercase_segments(home_relative);
            &lowered_home
        };
        let lowered_absolute;
        let absolute_segments_lowered = if case_fold {
            absolute_segments.as_slice()
        } else {
            lowered_absolute = lowercase_segments(&absolute_segments);
            &lowered_absolute
        };

        let category = match_category(
            home_relative_lowered,
            &self.pack.categories,
            &self.category_paths,
        );
        let system_segments = system_comparable_segments(&absolute_segments, &self.platform);
        let zones = check_zones(
            system_segments,
            absolute_segments_lowered,
            home_relative,
            home_relative_lowered,
            is_under_home,
            &self.protected_system_paths,
            &self.protected_home_paths,
            &self.cloud_sync_paths,
        );
        let age_secs = modified_time.map(|modified| {
            (i128::from(self.now_epoch_secs) - i128::from(modified)).max(0) as u128
        });
        let age_days = age_secs.map(|secs| (secs / (DAY_SECS as u128)) as u64);
        let cache_temp_by_category = category.is_some_and(|item| item.rating != "risky");
        let location_class = if zones.in_home_protected_zone {
            LocationClass::UserContent
        } else if cache_temp_by_category {
            LocationClass::CacheTemp
        } else {
            LocationClass::Other
        };
        let weights = &self.pack.signal_weights;
        let mut score = if category.is_some_and(|item| item.rating != "risky") {
            weights.category_match
        } else {
            0.0
        };
        let location_points = match location_class {
            LocationClass::CacheTemp => weights.location_cache,
            LocationClass::UserContent => -weights.location_user_content,
            LocationClass::Other => 0.0,
        };
        score += location_points;
        let age_points = if is_dir {
            0.0
        } else {
            age_days
                .map(|days| js_round(weights.age_saturating * (days as f64 / 30.0).min(1.0)))
                .unwrap_or(0.0)
        };
        score += age_points;
        let in_cache_location = location_class == LocationClass::CacheTemp;
        let extension_family = in_cache_location
            && self
                .pack
                .extension_families
                .iter()
                .any(|family| family == &extension);
        if extension_family {
            score += weights.extension_family;
        }
        let size_points = if in_cache_location {
            let denominator = self.large_bytes.max(1) as f64;
            js_round(weights.size_boost_in_cache * ((logical_bytes as f64) / denominator).min(1.0))
        } else {
            0.0
        };
        score += size_points;
        let large = logical_bytes >= self.large_bytes;
        let stale = age_secs.is_some_and(|secs| secs >= u128::from(self.stale_secs));
        let is_risky_or_caution = category.is_some_and(|item| item.rating != "safe");
        let verdict_safe = !has_parent_traversal
            && !zones.in_system_zone
            && !zones.in_home_protected_zone
            && !zones.in_cloud_sync
            && !is_risky_or_caution
            && score >= self.pack.promotion_threshold;

        ClassificationEvaluation {
            category,
            zones,
            has_parent_traversal,
            age_days,
            location_class,
            location_points,
            age_points,
            extension,
            extension_family,
            size_points,
            score,
            large,
            stale,
            verdict_safe,
        }
    }

    /// Build the complete serializable receipt item used by result queries.
    pub fn build_triage_item(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> TriageItem {
        let receipt = self.classify(path, logical_bytes, modified_time, is_dir);
        let category_label = receipt
            .category
            .as_ref()
            .map(|category| category.label.clone());
        let cost_line = self.cost_line_for(&receipt).map(str::to_owned);

        TriageItem {
            path: path.to_owned(),
            name: path_name(path),
            kind: if is_dir { "dir" } else { "file" }.to_owned(),
            deletion_authorized: true,
            logical_bytes,
            modified_time,
            vetoes: receipt.vetoes.clone(),
            owner_process_names: receipt.owner_process_names.clone(),
            receipt,
            category_label,
            cost_line,
        }
    }

    /// Build a review item with the cleanup estimate used by batch review.
    pub fn build_cleanup_review_item(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
        estimated_cleanup_bytes: u64,
    ) -> CleanupReviewItem {
        CleanupReviewItem {
            item: self.build_triage_item(path, logical_bytes, modified_time, is_dir),
            estimated_cleanup_bytes,
        }
    }

    /// Return the deletion-cost line for a matched category, if one exists.
    pub fn cost_line_for<'a>(&'a self, receipt: &Classification) -> Option<&'a str> {
        let category_id = receipt.category.as_ref()?.id.as_str();
        self.pack
            .categories
            .iter()
            .find(|category| category.id == category_id)
            .map(|category| category.cost_line.as_str())
    }

    /// Build the short reason line used by result rows.
    pub fn reason_for(&self, receipt: &Classification) -> String {
        if !receipt.vetoes.is_empty() {
            return format!("held back: {}", receipt.vetoes.join("; "));
        }
        if let (Some(category), Some(cost_line)) =
            (receipt.category.as_ref(), self.cost_line_for(receipt))
        {
            return format!("{}: {}", category.label, cost_line);
        }
        if !receipt.signals.is_empty() {
            return receipt
                .signals
                .iter()
                .map(|signal| signal.label.as_str())
                .collect::<Vec<_>>()
                .join(" \u{00b7} ");
        }
        "No category matched. Inspect before cleaning.".to_owned()
    }
}

struct ClassificationEvaluation<'a> {
    category: Option<&'a RuleCategory>,
    zones: ZoneCheckResult,
    has_parent_traversal: bool,
    age_days: Option<u64>,
    location_class: LocationClass,
    location_points: f64,
    age_points: f64,
    extension: String,
    extension_family: bool,
    size_points: f64,
    score: f64,
    large: bool,
    stale: bool,
    verdict_safe: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocationClass {
    CacheTemp,
    UserContent,
    Other,
}

impl LocationClass {
    fn as_str(self) -> &'static str {
        match self {
            LocationClass::CacheTemp => "cacheTemp",
            LocationClass::UserContent => "userContent",
            LocationClass::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ZoneCheckResult {
    in_system_zone: bool,
    in_home_protected_zone: bool,
    in_cloud_sync: bool,
}

fn is_windows_drive_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parse_path_segments(path: &str, case_fold: bool) -> (Vec<String>, bool) {
    let unified = path.replace('\\', "/");
    let stripped = unified
        .strip_prefix("//?/UNC/")
        .or_else(|| unified.strip_prefix("//?/unc/"))
        .or_else(|| unified.strip_prefix("//?/"))
        .unwrap_or(&unified);
    let mut segments: Vec<String> = Vec::new();
    let mut has_parent_traversal = false;
    for part in stripped.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            has_parent_traversal = true;
            if segments.len() > 1
                || (segments.len() == 1 && !is_windows_drive_segment(&segments[0]))
            {
                segments.pop();
            }
            continue;
        }
        segments.push(if case_fold {
            part.to_lowercase()
        } else {
            part.to_owned()
        });
    }
    (segments, has_parent_traversal)
}

fn segments_of(path: &str, case_fold: bool) -> Vec<String> {
    parse_path_segments(path, case_fold).0
}

fn system_comparable_segments<'a>(segments: &'a [String], platform: &str) -> &'a [String] {
    if platform == "win32"
        && segments
            .first()
            .is_some_and(|segment| is_windows_drive_segment(segment))
    {
        &segments[1..]
    } else {
        segments
    }
}

fn lowercase_segments(segments: &[String]) -> Vec<String> {
    segments
        .iter()
        .map(|segment| segment.to_lowercase())
        .collect()
}

fn starts_with_segments(segments: &[String], prefix: &[String]) -> bool {
    !prefix.is_empty()
        && segments.len() >= prefix.len()
        && prefix
            .iter()
            .enumerate()
            .all(|(index, expected)| segments[index] == *expected)
}

fn matches_cloud_segment(segment_lower: &str, target: &str) -> bool {
    if segment_lower == target {
        return true;
    }
    if target == "onedrive" && segment_lower.starts_with("onedrive - ") {
        return true;
    }
    if target == "dropbox" && segment_lower.starts_with("dropbox (") {
        return true;
    }
    false
}

fn starts_with_cloud_segments(segments_lower: &[String], prefix: &[String]) -> bool {
    !prefix.is_empty()
        && segments_lower.len() >= prefix.len()
        && prefix
            .iter()
            .enumerate()
            .all(|(index, expected)| matches_cloud_segment(&segments_lower[index], expected))
}

fn contains_cloud_run(hay: &[String], needle: &[String]) -> bool {
    if hay.len() < needle.len() || needle.is_empty() {
        return false;
    }
    for start in 0..=(hay.len() - needle.len()) {
        if needle
            .iter()
            .enumerate()
            .all(|(offset, expected)| matches_cloud_segment(&hay[start + offset], expected))
        {
            return true;
        }
    }
    false
}

fn is_strict_segment_prefix(segments: &[String], full: &[String]) -> bool {
    segments.len() < full.len()
        && segments
            .iter()
            .enumerate()
            .all(|(index, actual)| *actual == full[index])
}

fn eq_ignore_case(raw: &str, expected_lower: &str) -> bool {
    if raw.is_ascii() && expected_lower.is_ascii() {
        raw.eq_ignore_ascii_case(expected_lower)
    } else {
        raw.to_lowercase() == expected_lower
    }
}

fn matches_cloud_segment_raw(raw: &str, target_lower: &str) -> bool {
    if eq_ignore_case(raw, target_lower) {
        return true;
    }
    if target_lower == "onedrive" {
        if let Some(prefix) = raw.get(.."onedrive - ".len()) {
            return prefix.eq_ignore_ascii_case("onedrive - ");
        }
        return false;
    }
    if target_lower == "dropbox" {
        if let Some(prefix) = raw.get(.."dropbox (".len()) {
            return prefix.eq_ignore_ascii_case("dropbox (");
        }
        return false;
    }
    false
}

fn has_trailing_cloud_prefix(segments_lower: &[String], cloud_sync_paths: &[Vec<String>]) -> bool {
    for needle in cloud_sync_paths {
        if needle.len() < 2 {
            continue;
        }
        let max_prefix = (needle.len() - 1).min(segments_lower.len());
        for prefix_len in 1..=max_prefix {
            let tail = &segments_lower[segments_lower.len() - prefix_len..];
            if tail
                .iter()
                .enumerate()
                .all(|(index, segment)| matches_cloud_segment(segment, &needle[index]))
            {
                return true;
            }
        }
    }
    false
}

fn match_category_index(
    home_relative_lowered: &[String],
    category_paths: &[Vec<Vec<String>>],
) -> Option<usize> {
    for (index, paths) in category_paths.iter().enumerate() {
        for prefix in paths {
            if starts_with_segments(home_relative_lowered, prefix) {
                return Some(index);
            }
        }
    }
    None
}

fn extension_slice(file_name: &str) -> Option<&str> {
    let dot = file_name.rfind('.')?;
    if dot == 0 || dot == file_name.len() - 1 {
        return None;
    }
    Some(&file_name[dot + 1..])
}

fn match_category<'a>(
    home_relative_lowered: &[String],
    categories: &'a [RuleCategory],
    category_paths: &[Vec<Vec<String>>],
) -> Option<&'a RuleCategory> {
    match_category_index(home_relative_lowered, category_paths).map(|index| &categories[index])
}

#[allow(clippy::too_many_arguments)]
fn check_zones(
    absolute_segments: &[String],
    absolute_segments_lowered: &[String],
    home_relative: &[String],
    home_relative_lowered: &[String],
    is_under_home: bool,
    protected_system_paths: &[Vec<String>],
    protected_home_paths: &[Vec<String>],
    cloud_sync_paths: &[Vec<String>],
) -> ZoneCheckResult {
    let in_system_zone = protected_system_paths
        .iter()
        .any(|zone| starts_with_segments(absolute_segments, zone));

    let in_home_protected_zone = is_under_home
        && protected_home_paths
            .iter()
            .any(|zone| starts_with_segments(home_relative, zone));

    let mut in_cloud_sync = false;
    for prefix in cloud_sync_paths {
        if starts_with_cloud_segments(home_relative_lowered, prefix)
            || contains_cloud_run(absolute_segments_lowered, prefix)
        {
            in_cloud_sync = true;
            break;
        }
    }

    ZoneCheckResult {
        in_system_zone,
        in_home_protected_zone,
        in_cloud_sync,
    }
}

fn extension_of(file_name: &str) -> String {
    let Some(dot) = file_name.rfind('.') else {
        return String::new();
    };
    if dot == 0 || dot == file_name.len() - 1 {
        return String::new();
    }
    file_name[dot + 1..].to_lowercase()
}

fn path_name(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    normalized
        .split('/')
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// `Math.round` for the non-negative score components used by the rule pack.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000;
    const DAY: i64 = 86_400;
    const LARGE: u64 = 100 * 1024 * 1024;

    fn classifier(platform: &str) -> Classifier {
        Classifier::new("/Users/ada", platform, NOW, 90 * DAY as u64, LARGE)
    }

    fn assert_index_matches_receipt(
        classifier: &Classifier,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) {
        let receipt = classifier.classify(path, logical_bytes, modified_time, is_dir);
        let index = classifier.classify_index(path, logical_bytes, modified_time, is_dir);
        assert_eq!(index.verdict_safe, receipt.verdict == "safe");
        assert_eq!(index.large, receipt.flags.large);
        assert_eq!(index.stale, receipt.flags.stale);
    }

    #[test]
    fn compact_index_classification_matches_full_receipts() {
        let darwin = classifier("darwin");
        for (path, bytes, modified, is_dir) in [
            (
                "/Users/ada/.npm/_cacache/index.json",
                12,
                Some(NOW as i64 - 3_600),
                false,
            ),
            (
                "/Users/ada/Documents/cache.dat",
                500 * 1024 * 1024,
                Some(NOW as i64 - 400 * DAY),
                false,
            ),
            (
                "/Users/ada/Library/Developer/CoreSimulator/Devices/A1",
                900 * 1024 * 1024,
                Some(NOW as i64 - 200 * DAY),
                true,
            ),
            ("/System/Library/cache.bin", 42, None, true),
        ] {
            assert_index_matches_receipt(&darwin, path, bytes, modified, is_dir);
        }

        let windows = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        assert_index_matches_receipt(
            &windows,
            r"c:\USERS\ADA\.NPM\_CACache\index.CACHE",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );
    }

    #[test]
    fn promotes_a_small_fresh_npm_cache_item() {
        let classifier = classifier("darwin");
        let receipt = classifier.classify(
            "/Users/ada/.npm/_cacache/index.json",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );

        assert_eq!(receipt.verdict, "safe");
        assert_eq!(
            receipt
                .category
                .as_ref()
                .map(|category| category.id.as_str()),
            Some("npm-cache")
        );
        assert_eq!(
            receipt.flags,
            Flags {
                large: false,
                stale: false
            }
        );
        assert!(classifier
            .cost_line_for(&receipt)
            .is_some_and(|line| line.contains("re-downloads")));
        assert!(classifier.reason_for(&receipt).contains("npm cache"));
    }

    #[test]
    fn protected_documents_item_stays_review_even_when_large_and_old() {
        let classifier = classifier("darwin");
        let receipt = classifier.classify(
            "/Users/ada/Documents/cache.dat",
            500 * 1024 * 1024,
            Some(NOW as i64 - 400 * DAY),
            false,
        );

        assert_eq!(receipt.verdict, "review");
        assert!(receipt.flags.large);
        assert!(receipt.flags.stale);
        assert!(receipt
            .vetoes
            .iter()
            .any(|veto| veto.contains("personal folders")));
        assert!(classifier.reason_for(&receipt).starts_with("held back:"));
    }

    #[test]
    fn caution_and_risky_categories_never_promote() {
        let classifier = classifier("darwin");

        let caution = classifier.classify(
            "/Users/ada/Library/Logs/DiagnosticReports/x.ips",
            900 * 1024 * 1024,
            Some(NOW as i64 - 150 * DAY),
            false,
        );
        assert_eq!(caution.verdict, "review");
        assert_eq!(
            caution
                .category
                .as_ref()
                .map(|category| category.rating.as_str()),
            Some("caution")
        );
        assert!(classifier
            .cost_line_for(&caution)
            .is_some_and(|line| line.contains("gone forever")));

        let risky = classifier.classify(
            "/Users/ada/Library/Developer/CoreSimulator/Devices/A1",
            900 * 1024 * 1024,
            Some(NOW as i64 - 200 * DAY),
            true,
        );
        assert_eq!(risky.verdict, "review");
        assert_eq!(
            risky
                .category
                .as_ref()
                .map(|category| category.rating.as_str()),
            Some("risky")
        );
        assert_eq!(
            risky
                .signals
                .iter()
                .find(|signal| signal.id == "category")
                .map(|signal| signal.points),
            Some(0.0)
        );
    }

    #[test]
    fn large_and_stale_flags_follow_their_independent_thresholds() {
        let classifier = classifier("darwin");

        let large = classifier.classify(
            "/Users/ada/file.bin",
            LARGE,
            Some(NOW as i64 - 3_600),
            false,
        );
        assert!(large.flags.large);
        assert!(!large.flags.stale);

        let stale =
            classifier.classify("/Users/ada/old.txt", 10, Some(NOW as i64 - 91 * DAY), false);
        assert!(!stale.flags.large);
        assert!(stale.flags.stale);

        let directory = classifier.classify("/Users/ada/old-directory", 10, None, true);
        assert!(
            !directory.flags.stale,
            "stored directories have no modified time and cannot enter the Stale receipt"
        );
    }

    #[test]
    fn windows_case_folding_applies_to_home_and_category_paths() {
        let classifier = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        let receipt = classifier.classify(
            r"c:\USERS\ADA\.NPM\_CACache\index.CACHE",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );

        assert_eq!(receipt.verdict, "safe");
        assert_eq!(
            receipt
                .category
                .as_ref()
                .map(|category| category.id.as_str()),
            Some("npm-cache")
        );
    }

    #[test]
    fn triage_serialization_matches_the_typescript_shape() {
        let classifier = classifier("darwin");
        let triage = classifier.build_triage_item(
            "/Users/ada/.npm/_cacache/index.json",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );
        let value = serde_json::to_value(&triage).expect("serialize triage item");

        assert_eq!(value["name"], "index.json");
        assert_eq!(value["modifiedTime"], NOW as i64 - 3_600);
        assert_eq!(value["categoryLabel"], "npm cache");
        assert!(value["receipt"].get("ownerProcessNames").is_some());
        assert!(value["receipt"].get("estimatedCleanupBytes").is_none());
        assert!(value.get("estimatedCleanupBytes").is_none());

        let review = classifier.build_cleanup_review_item(
            "/Users/ada/Documents/report.zip",
            42,
            None,
            false,
            42,
        );
        let review_value = serde_json::to_value(&review).expect("serialize review item");
        assert_eq!(review_value["estimatedCleanupBytes"], 42);
        assert_eq!(review_value["categoryLabel"], serde_json::Value::Null);
        assert_eq!(review_value["costLine"], serde_json::Value::Null);
    }

    #[test]
    fn vetoes_traversal_verbatim_windows_system_macos_mixed_case_and_corporate_cloud() {
        let mac = classifier("darwin");
        let traversal = mac.classify(
            "/Users/ada/.npm/../Documents/tax.pdf",
            10,
            Some(NOW as i64),
            false,
        );
        assert_eq!(traversal.verdict, "review");
        assert!(traversal.vetoes.iter().any(|v| v.contains("traversal")));

        let mixed_case_mac = mac.classify(
            "/Users/ada/documents/cache.dat",
            500 * LARGE,
            Some(0),
            false,
        );
        assert_eq!(mixed_case_mac.verdict, "review");
        assert!(mixed_case_mac
            .vetoes
            .iter()
            .any(|v| v.contains("personal folders")));

        let onedrive = mac.classify("/Users/ada/OneDrive - Acme/doc.txt", 10, Some(0), false);
        assert_eq!(onedrive.verdict, "review");
        assert!(onedrive.vetoes.iter().any(|v| v.contains("synced folder")));

        let win = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        let win_sys = win.classify(
            r"\\?\C:\Windows\System32\cmd.exe",
            10,
            Some(NOW as i64),
            false,
        );
        assert_eq!(win_sys.verdict, "review");
        assert!(win_sys
            .vetoes
            .iter()
            .any(|v| v.contains("protected system")));

        // Exact non-day-multiple stale threshold boundary (3,600s).
        let hourly = Classifier::new("/Users/ada", "darwin", NOW, 3_600, LARGE);
        assert!(
            hourly
                .classify("/Users/ada/a", 10, Some(NOW as i64 - 3_600), false)
                .flags
                .stale
        );
        assert!(
            !hourly
                .classify("/Users/ada/a", 10, Some(NOW as i64 - 3_599), false)
                .flags
                .stale
        );
    }

    #[test]
    fn inherited_dir_context_matches_full_classify_index_across_boundaries() {
        for (platform, home, paths) in [
            (
                "darwin",
                "/Users/ada",
                vec![
                    ("/Users/ada/.npm/_cacache/sub", "blob.tmp"),
                    ("/Users/ada/.npm", "Dropbox"),
                    ("/Users/ada/.npm/OneDrive - Corp/sub", "blob.tmp"),
                    ("/Users/ada/Library/CloudStorage", "file.tmp"),
                    ("/Users/ada/Library/Caches/pip/http", "wheel.cache"),
                    ("/Users/ada/Documents/sub", "note.tmp"),
                    ("/Users/ada/Projects/app/node_modules", "index.js"),
                    ("/Users/ada/Projects/Library/CloudStorage", "synced.bin"),
                    ("/Users/ada/.npm", r"weird\..\name.tmp"),
                    ("/System/Library", "Core.framework"),
                ],
            ),
            (
                "linux",
                "/home/ada",
                vec![
                    ("/home/ada/.npm/sub", "blob.cache"),
                    ("/home/ada/.cache/pip/http", "pkg.tmp"),
                    ("/home/ada/Documents", "file.txt"),
                    ("/home/ada/Dropbox (Work)/sub", "doc.log"),
                    ("/var/lib/apt", "list.tmp"),
                ],
            ),
            (
                "win32",
                r"C:\Users\Ada",
                vec![
                    (r"C:\Users\Ada\.npm\sub", "blob.tmp"),
                    (r"C:\Users\Ada\AppData\Local\pip\Cache\sub", "wheel.cache"),
                    (r"C:\Users\Ada\OneDrive - Acme\sub", "sheet.tmp"),
                    (r"C:\Windows\Temp", "a.tmp"),
                ],
            ),
        ] {
            let cls = Classifier::new(home, platform, NOW, 90 * DAY as u64, LARGE);
            let sep = if platform == "win32" { '\\' } else { '/' };
            for (dir_path, file_name) in paths {
                // Walk ancestor directories step by step via child_dir_context.
                let mut current = String::new();
                let mut ctx: Option<DirClassContext> = None;
                let parts: Vec<&str> = dir_path
                    .split(['/', '\\'])
                    .filter(|s| !s.is_empty())
                    .collect();
                for (idx, part) in parts.iter().enumerate() {
                    if idx == 0 {
                        if platform == "win32" {
                            current.push_str(part);
                        } else {
                            current.push('/');
                            current.push_str(part);
                        }
                        ctx = Some(cls.dir_context(&current));
                    } else {
                        current.push(sep);
                        current.push_str(part);
                        let parent = ctx.expect("parent ctx");
                        ctx = Some(cls.child_dir_context(&parent, &current, part));
                    }
                    let current_ctx = ctx.expect("ctx");
                    assert_eq!(
                        cls.classify_directory_index(&current_ctx, 500 * LARGE),
                        cls.classify_index(&current, 500 * LARGE, None, true),
                        "dir mismatch on {platform} at {current}"
                    );
                }
                let dir_ctx = ctx.expect("leaf dir ctx");
                let full_file = format!("{dir_path}{sep}{file_name}");
                for (bytes, mtime) in [
                    (0_u64, Some(NOW as i64)),
                    (12_u64, Some(NOW as i64 - 100 * DAY)),
                    (LARGE, Some(NOW as i64 - 5 * DAY)),
                ] {
                    assert_eq!(
                        cls.classify_index_in_dir(&dir_ctx, &full_file, file_name, bytes, mtime),
                        cls.classify_index(&full_file, bytes, mtime, false),
                        "file mismatch on {platform} at {full_file}"
                    );
                }
            }
        }
    }
}
