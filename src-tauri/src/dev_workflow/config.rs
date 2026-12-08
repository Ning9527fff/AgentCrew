//! Render configuration of a project workflow. The JSON keys match the upstream
//! generator's render configuration, without `tools`, `models`, `replace` and
//! `skip`.

use super::scan::{ScanLanguage, ScanSummary};
use super::store::{TIER_LIGHT, TIER_STANDARD, TIER_STRICT};
use serde::{Deserialize, Serialize};

pub(super) const TIER_NAME_LIGHT: &str = "轻量";
pub(super) const TIER_NAME_STANDARD: &str = "标准";
pub(super) const TIER_NAME_STRICT: &str = "严格";
const TIER_NAMES: [&str; 3] = [TIER_NAME_LIGHT, TIER_NAME_STANDARD, TIER_NAME_STRICT];

/// Style findings are reported but do not block.
pub(super) const STYLE_REVIEW_ADVISORY: &str = "建议";
/// Style findings block as well.
pub(super) const STYLE_REVIEW_REQUIRED: &str = "必改";
const STYLE_REVIEWS: [&str; 2] = [STYLE_REVIEW_ADVISORY, STYLE_REVIEW_REQUIRED];

const DEFAULT_PROJECT_SLUG: &str = "project";
const GENERAL_LANGUAGE_NAME: &str = "通用";
const GENERAL_LANGUAGE_ID: &str = "general";
const DOC_EXTENSION: &str = ".md";

const DEFAULT_STYLE_TOOLS: &str =
    "- 待确认：扫描没有读取格式化与 lint 工具的配置，使用前向用户确认。";
/// Placeholder for the written style rules. The rules are not derived by a model;
/// the Architect drafts them from the code and the user confirms them later.
const DEFAULT_STYLE_RULES: &str = "### 待补充

本项目的文字风格规则尚未确定。Architect 按现有代码抽样整理规则草案，经用户确认后写入本节；在此之前，风格以被修改文件周围的现有写法为准。

来源：AgentCrew 生成时的默认内容";
const DEFAULT_CONTRACT_DOC_SCOPE: &str = "扫描发现的项目文档，适用范围待确认";
/// The generated tree lives two levels below the project root, so paths written
/// in the specification do not name the project's own files of the same name.
const WORKFLOW_LOCATION_NOTE: &str = "- 本规范由 AgentCrew 生成，位于项目的 `.agentcrew/workflow/` 目录；规范中写作 `AGENTS.md`、`.agents/…` 的路径都相对该目录，不是项目根目录的同名文件。";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowConfig {
    pub project: String,
    pub tier: String,
    pub gate: String,
    pub style_review: String,
    pub style_review_tests: bool,
    pub languages: Vec<WorkflowLanguage>,
    pub contract_docs: Vec<ContractDoc>,
    pub high_risk_areas: Vec<HighRiskArea>,
    pub domain_checks: Vec<DomainCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migration: Option<Migration>,
    pub existing_collab: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowLanguage {
    pub name: String,
    pub id: String,
    pub dirs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lint_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style_tools: Option<String>,
    pub style_rules: String,
    pub plan_routes: Vec<PlanRoute>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanRoute {
    pub label: String,
    pub title: String,
    /// Project-relative.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContractDoc {
    pub name: String,
    /// Project-relative.
    pub path: String,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HighRiskArea {
    pub area: String,
    pub code: String,
    pub invariants: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DomainCheck {
    pub capability: String,
    pub checks: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Migration {
    pub plan: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_cmd: Option<String>,
}

impl HighRiskArea {
    /// Field names and values in the column order of the generated table.
    pub(super) fn cells(&self) -> [(&'static str, &str); 4] {
        [
            ("area", &self.area),
            ("code", &self.code),
            ("invariants", &self.invariants),
            ("source", &self.source),
        ]
    }
}

impl DomainCheck {
    /// Field names and values in the column order of the generated table.
    pub(super) fn cells(&self) -> [(&'static str, &str); 3] {
        [
            ("capability", &self.capability),
            ("checks", &self.checks),
            ("source", &self.source),
        ]
    }
}

/// Builds the configuration used when nothing has been confirmed with the user
/// yet. `tier` is the value stored for the dev project.
pub(super) fn default_config(
    project_name: &str,
    tier: &str,
    scan: &ScanSummary,
) -> Result<WorkflowConfig, String> {
    let (tier_name, gate, style_review) = match tier {
        TIER_LIGHT => (TIER_NAME_LIGHT, "整体完成独立审查后", STYLE_REVIEW_ADVISORY),
        TIER_STANDARD => (
            TIER_NAME_STANDARD,
            "每批任务完成独立审查后",
            STYLE_REVIEW_REQUIRED,
        ),
        TIER_STRICT => (
            TIER_NAME_STRICT,
            "每个小任务完成独立审查后",
            STYLE_REVIEW_REQUIRED,
        ),
        _ => return Err("审查档位无效。".into()),
    };

    let languages = if scan.languages.is_empty() {
        vec![default_language(&ScanLanguage {
            name: GENERAL_LANGUAGE_NAME.to_owned(),
            id: GENERAL_LANGUAGE_ID.to_owned(),
            dirs: vec![".".to_owned()],
            build_cmd: None,
            test_cmd: None,
            format_cmd: None,
            lint_cmd: None,
        })]
    } else {
        scan.languages.iter().map(default_language).collect()
    };

    let mut existing_collab = vec![WORKFLOW_LOCATION_NOTE.to_owned()];
    existing_collab.extend(scan.collab_files.iter().map(|path| {
        format!("- 项目已有 `{path}`：保留，不由本规范替换；与本规范不一致时先向用户确认。")
    }));

    Ok(WorkflowConfig {
        project: project_slug(project_name),
        tier: tier_name.to_owned(),
        gate: gate.to_owned(),
        style_review: style_review.to_owned(),
        style_review_tests: true,
        languages,
        contract_docs: scan
            .docs
            .iter()
            .map(|path| default_contract_doc(path))
            .collect(),
        high_risk_areas: Vec::new(),
        domain_checks: Vec::new(),
        migration: None,
        existing_collab,
    })
}

fn default_language(language: &ScanLanguage) -> WorkflowLanguage {
    WorkflowLanguage {
        name: language.name.clone(),
        id: language.id.clone(),
        dirs: language.dirs.clone(),
        format_cmd: language.format_cmd.clone(),
        lint_cmd: language.lint_cmd.clone(),
        test_cmd: language.test_cmd.clone(),
        build_cmd: language.build_cmd.clone(),
        style_tools: Some(DEFAULT_STYLE_TOOLS.to_owned()),
        style_rules: DEFAULT_STYLE_RULES.to_owned(),
        plan_routes: Vec::new(),
    }
}

fn default_contract_doc(path: &str) -> ContractDoc {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    ContractDoc {
        name: file_name
            .strip_suffix(DOC_EXTENSION)
            .unwrap_or(file_name)
            .to_owned(),
        path: path.to_owned(),
        scope: DEFAULT_CONTRACT_DOC_SCOPE.to_owned(),
    }
}

/// Short project name used in skill names: lowercase ASCII letters and digits,
/// with every run of other characters turned into a single hyphen.
fn project_slug(project_name: &str) -> String {
    let mut slug = String::new();
    for character in project_name.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }

    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        DEFAULT_PROJECT_SLUG.to_owned()
    } else {
        slug.to_owned()
    }
}

/// Checks the configuration the way the upstream generator does before it
/// renders. `project` and each language `id` become path components of the
/// generated files, so rendering relies on this check to keep them plain names.
pub(super) fn validate_config(config: &WorkflowConfig) -> Result<(), String> {
    let mut errors = Vec::new();
    validate_basics(config, &mut errors);
    validate_languages(config, &mut errors);
    validate_lists(config, &mut errors);

    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("规范配置有误：{}。", errors.join("；")))
    }
}

/// Lowercase ASCII letters and digits in groups joined by single hyphens.
fn is_slug(value: &str) -> bool {
    value.split('-').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

fn validate_basics(config: &WorkflowConfig, errors: &mut Vec<String>) {
    if !is_slug(&config.project) {
        errors.push("project 须为小写字母、数字和连字符，如 my-app".to_owned());
    }
    if !TIER_NAMES.contains(&config.tier.as_str()) {
        errors.push(format!("tier 须为{}之一", TIER_NAMES.join("、")));
    }
    if !STYLE_REVIEWS.contains(&config.style_review.as_str()) {
        errors.push(format!("style_review 须为{}之一", STYLE_REVIEWS.join("、")));
    }

    let is_migration_plan_missing = config
        .migration
        .as_ref()
        .is_some_and(|migration| migration.plan.is_empty());
    if is_migration_plan_missing {
        errors.push("migration 须包含 plan（迁移规划的说明与链接）".to_owned());
    }
}

fn validate_languages(config: &WorkflowConfig, errors: &mut Vec<String>) {
    if config.languages.is_empty() {
        errors.push("languages 至少包含一种语言".to_owned());
        return;
    }

    let mut seen_ids: Vec<&str> = Vec::new();
    for (index, language) in config.languages.iter().enumerate() {
        let location = format!("languages[{index}]");

        if language.name.is_empty() {
            errors.push(format!("{location} 缺少 name"));
        }
        if language.dirs.is_empty() {
            errors.push(format!("{location} 缺少 dirs"));
        }

        if language.id.is_empty() {
            errors.push(format!("{location} 缺少 id"));
        } else {
            if !is_slug(&language.id) {
                errors.push(format!("{location}.id 须为小写字母、数字和连字符"));
            }
            if seen_ids.contains(&language.id.as_str()) {
                errors.push(format!("{location}.id 重复：{}", language.id));
            }
            seen_ids.push(&language.id);
        }

        if language.style_rules.is_empty() {
            errors.push(format!(
                "{location} 须提供 style_rules（所有档位都生成文字风格规则）"
            ));
        }

        let has_incomplete_route = language
            .plan_routes
            .iter()
            .any(|route| route.label.is_empty() || route.title.is_empty() || route.path.is_empty());
        if has_incomplete_route {
            errors.push(format!(
                "{location}.plan_routes 每项须包含 label、title、path"
            ));
        }
    }
}

fn validate_lists(config: &WorkflowConfig, errors: &mut Vec<String>) {
    for (index, area) in config.high_risk_areas.iter().enumerate() {
        validate_table_cells(&format!("high_risk_areas[{index}]"), &area.cells(), errors);
    }
    for (index, check) in config.domain_checks.iter().enumerate() {
        validate_table_cells(&format!("domain_checks[{index}]"), &check.cells(), errors);
    }

    for (index, doc) in config.contract_docs.iter().enumerate() {
        if doc.name.is_empty() || doc.path.is_empty() || doc.scope.is_empty() {
            errors.push(format!("contract_docs[{index}] 须包含 name、path、scope"));
        }
    }
}

/// Each cell becomes one cell of a Markdown table row, so it must be filled in
/// and must not contain the characters that end a cell or a row.
fn validate_table_cells(location: &str, cells: &[(&str, &str)], errors: &mut Vec<String>) {
    if cells.iter().any(|(_, value)| value.is_empty()) {
        let field_names: Vec<&str> = cells.iter().map(|(field, _)| *field).collect();
        errors.push(format!("{location} 须包含 {}", field_names.join("、")));
        return;
    }

    for (field, value) in cells {
        if value.contains('|') || value.contains('\n') {
            errors.push(format!(
                "{location}.{field} 是表格单元格，不能包含 | 或换行"
            ));
        }
    }
}
