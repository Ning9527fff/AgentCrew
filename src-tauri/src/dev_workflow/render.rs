//! Renders the embedded workflow templates for one project. The semantics follow
//! the upstream `render.py` with no host tools configured. The generated tree is
//! rooted at the project's `.agentcrew/workflow/`, which is why script commands
//! and links to project files are rewritten.

use super::config::{
    validate_config, WorkflowConfig, WorkflowLanguage, STYLE_REVIEW_ADVISORY, TIER_NAME_LIGHT,
    TIER_NAME_STRICT,
};
use super::templates;
use std::collections::BTreeSet;

const SNAPSHOT_SCRIPT_PATH: &str = ".agents/scripts/snapshot.sh";
const CHECK_DOCS_SCRIPT_PATH: &str = ".agents/scripts/check_docs.py";
const CONFIG_COPY_PATH: &str = ".agents/scripts/workflow-config.json";
const MARKDOWN_EXTENSION: &str = ".md";

/// The templates write these commands relative to the directory that holds
/// `AGENTS.md`. Agents run commands from the project root, two levels above the
/// generated tree, and `check_docs.py` takes the tree root as its argument.
const RELOCATED_COMMANDS: [(&str, &str); 2] = [
    (
        "bash .agents/scripts/snapshot.sh",
        "bash .agentcrew/workflow/.agents/scripts/snapshot.sh",
    ),
    (
        "python3 .agents/scripts/check_docs.py",
        "python3 .agentcrew/workflow/.agents/scripts/check_docs.py .agentcrew/workflow",
    ),
];
/// Path from the root of the generated tree to the project root.
const PROJECT_ROOT_FROM_TREE: &str = "../../";

const LINK_MARK: &str = "@@";
const PLACEHOLDER_OPEN: &str = "{{";
const PLACEHOLDER_CLOSE: &str = "}}";
const COMMENT_OPEN: &str = "<!--";
const COMMENT_CLOSE: &str = "-->";
const CONDITION_KEYWORD: &str = "条件";

const PENDING: &str = "待确认";
/// Shown as the suggested main session model. AgentCrew binds models per dev
/// session, so the generated specification never names one.
const MODEL_UNSPECIFIED: &str = "未指定";
const BLOCKING_TO_P1: &str = "P0、P1";
const BLOCKING_TO_P2: &str = "P0、P1、P2";
const STYLE_SCOPE_WITH_TESTS: &str = "本次差异新增或修改的行（含测试代码）";
const STYLE_SCOPE_WITHOUT_TESTS: &str = "本次差异新增或修改的行（不含测试代码）";
const NO_CONTRACT_DOCS: &str =
    "- 待确认：扫描未找到业务契约文档；需要时由 Architect 向用户确认，确认后补入本页";

const TIER_CONDITION_PREFIX: &str = "档位=";
const COND_MULTI_LANGUAGE: &str = "多语言";
const COND_SINGLE_LANGUAGE: &str = "单语言";
const COND_HIGH_RISK: &str = "有高风险区域";
const COND_LIGHT_ESCALATION: &str = "轻量升档";
const COND_DOMAIN_CHECKS: &str = "有领域要点";
const COND_MIGRATION: &str = "迁移项目";
const COND_EXISTING_COLLAB: &str = "有已有协作文件";
const COND_ESCALATION_RAISES_BLOCKING: &str = "升档提高阻断";

const CODER_SKILL_SUFFIX: &str = "coder";
const COORDINATOR_SKILL_SUFFIX: &str = "review-coordinator";

/// Topics generated once per language, next to the language's coding index.
const LANGUAGE_TOPICS: [&str; 2] = ["style", "toolchain"];
/// Topics generated only when the named condition holds.
const OPTIONAL_TOPICS: [(&str, &str); 3] = [
    ("high-risk-areas", COND_HIGH_RISK),
    ("domain-checks", COND_DOMAIN_CHECKS),
    ("migration-comparison", COND_MIGRATION),
];

/// Output path and template path of the decision and task record files, which
/// are generated for every project.
const RECORD_TEMPLATES: [(&str, &str); 6] = [
    (".agents/decisions/README.md", "decisions/README.md"),
    (".agents/decisions/_template.md", "decisions/_template.md"),
    (".agents/agentRecord/README.md", "agent-record/README.md"),
    (
        ".agents/agentRecord/_template.md",
        "agent-record/_template.md",
    ),
    (
        ".agents/agentRecord/_contract-template.md",
        "agent-record/_contract-template.md",
    ),
    (
        ".agents/agentRecord/_autonomous-template.md",
        "agent-record/_autonomous-template.md",
    ),
];

const MALFORMED_CONDITION_ERROR: &str = "条件标记格式错误（须各占一行、成对出现、不嵌套）。";

#[derive(Debug, Clone, PartialEq)]
pub struct RenderedFile {
    /// Relative to `.agentcrew/workflow/`, '/' separated.
    pub rel_path: String,
    pub content: String,
    /// True only for `.agents/scripts/snapshot.sh`.
    pub executable: bool,
}

/// One file rendered from a template. `language` is set for the files that
/// belong to a language, and for the root entry, which uses the first language.
struct PlannedFile<'a> {
    rel_path: String,
    template_path: String,
    language: Option<&'a WorkflowLanguage>,
}

/// Renders every file of the workflow tree. The result depends only on `config`
/// and the embedded templates: no file system, network or model is involved.
pub(super) fn render_workflow(config: &WorkflowConfig) -> Result<Vec<RenderedFile>, String> {
    validate_config(config)?;
    reject_placeholder_text(config)?;

    let conditions = conditions(config);
    let mut files = Vec::new();
    for planned in plan_files(config, &conditions) {
        let values = placeholder_values(config, planned.language);
        let content = render_template(
            &planned.template_path,
            &planned.rel_path,
            &values,
            &conditions,
        )?;
        files.push(RenderedFile {
            rel_path: planned.rel_path,
            content: relocate_script_commands(content),
            executable: false,
        });
    }

    files.push(RenderedFile {
        rel_path: SNAPSHOT_SCRIPT_PATH.to_owned(),
        content: templates::SNAPSHOT_SCRIPT.to_owned(),
        executable: true,
    });
    files.push(RenderedFile {
        rel_path: CHECK_DOCS_SCRIPT_PATH.to_owned(),
        content: templates::CHECK_DOCS_SCRIPT.to_owned(),
        executable: false,
    });
    let config_json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    files.push(RenderedFile {
        rel_path: CONFIG_COPY_PATH.to_owned(),
        content: format!("{config_json}\n"),
        executable: false,
    });

    verify_rendered(&files)?;
    Ok(files)
}

// ---------- Conditions and the file plan ----------

fn blocking_levels(config: &WorkflowConfig) -> &'static str {
    // When style findings block, stopping at P1 would let the more severe P2
    // through, so the line reaches P2 unless style review is only advisory.
    if config.tier == TIER_NAME_LIGHT && config.style_review == STYLE_REVIEW_ADVISORY {
        BLOCKING_TO_P1
    } else {
        BLOCKING_TO_P2
    }
}

fn conditions(config: &WorkflowConfig) -> Vec<String> {
    let is_light_tier = config.tier == TIER_NAME_LIGHT;
    let has_high_risk_areas = !config.high_risk_areas.is_empty();
    let language_count_condition = if config.languages.len() > 1 {
        COND_MULTI_LANGUAGE
    } else {
        COND_SINGLE_LANGUAGE
    };

    let mut conditions = vec![
        format!("{TIER_CONDITION_PREFIX}{}", config.tier),
        language_count_condition.to_owned(),
    ];
    if has_high_risk_areas {
        conditions.push(COND_HIGH_RISK.to_owned());
        if is_light_tier {
            conditions.push(COND_LIGHT_ESCALATION.to_owned());
        }
    }
    if !config.domain_checks.is_empty() {
        conditions.push(COND_DOMAIN_CHECKS.to_owned());
    }
    if config.migration.is_some() {
        conditions.push(COND_MIGRATION.to_owned());
    }
    if !config.existing_collab.is_empty() {
        conditions.push(COND_EXISTING_COLLAB.to_owned());
    }

    let style_condition = format!("风格{}", config.style_review);
    if config.tier != TIER_NAME_STRICT {
        // The strict tier has a separate style review role; in the other tiers
        // the code review role checks style.
        conditions.push(format!("代码审查{style_condition}"));
    }
    conditions.push(style_condition);

    if is_light_tier && has_high_risk_areas && blocking_levels(config) == BLOCKING_TO_P1 {
        // An escalated review blocks at the standard tier's threshold, which
        // adds P2 to what this project blocks on otherwise.
        conditions.push(COND_ESCALATION_RAISES_BLOCKING.to_owned());
    }
    conditions
}

fn has_condition(conditions: &[String], name: &str) -> bool {
    conditions.iter().any(|condition| condition == name)
}

/// Path of a skill file, relative to the root of the generated tree.
fn skill_file_path(config: &WorkflowConfig, suffix: &str) -> String {
    format!(".agents/skills/{}-{suffix}/SKILL.md", config.project)
}

/// The skill files the roles of a dev session are pointed to, relative to the
/// root of the generated tree.
pub(super) struct RoleSkillPaths {
    pub coder: String,
    /// Every review skill of the project's tier. The coordinator skill is left
    /// out: the orchestrator does the coordinating, and one reviewer
    /// conversation takes each of these roles in turn.
    pub reviewer: Vec<String>,
}

pub(super) fn role_skill_paths(config: &WorkflowConfig) -> RoleSkillPaths {
    let conditions = conditions(config);
    let reviewer = skill_list(config, &conditions)
        .into_iter()
        .map(|(_, suffix)| suffix)
        .filter(|suffix| !matches!(*suffix, CODER_SKILL_SUFFIX | COORDINATOR_SKILL_SUFFIX))
        .map(|suffix| skill_file_path(config, suffix))
        .collect();

    RoleSkillPaths {
        coder: skill_file_path(config, CODER_SKILL_SUFFIX),
        reviewer,
    }
}

/// Template path and skill name suffix of the Coder skill and each review skill.
fn skill_list(config: &WorkflowConfig, conditions: &[String]) -> Vec<(&'static str, &'static str)> {
    let is_light_tier = config.tier == TIER_NAME_LIGHT;
    let mut skills = vec![
        ("roles/coder.md", CODER_SKILL_SUFFIX),
        ("review/code-review.md", "code-review"),
        ("review/behavior-verification.md", "behavior-verification"),
    ];
    if is_light_tier {
        skills.push(("review/single-reviewer.md", "review"));
    }
    if !is_light_tier || has_condition(conditions, COND_LIGHT_ESCALATION) {
        skills.push(("review/coordinator.md", COORDINATOR_SKILL_SUFFIX));
    }
    if config.tier == TIER_NAME_STRICT {
        skills.push(("review/style-review.md", "style-review"));
    }
    skills
}

/// The files rendered from templates, in output order. `validate_config` has
/// already made sure there is at least one language.
fn plan_files<'a>(config: &'a WorkflowConfig, conditions: &[String]) -> Vec<PlannedFile<'a>> {
    let planned = |rel_path: String, template_path: &str, language| PlannedFile {
        rel_path,
        template_path: template_path.to_owned(),
        language,
    };
    let languages = &config.languages;
    let mut files = vec![planned(
        "AGENTS.md".to_owned(),
        "root-entry.md",
        languages.first(),
    )];

    for language in languages {
        let base = format!(".agents/{}", language.id);
        if languages.len() > 1 {
            files.push(planned(
                format!("{base}/entry.md"),
                "lang-entry.md",
                Some(language),
            ));
        }
        files.push(planned(
            format!("{base}/coding-index.md"),
            "coding-index.md",
            Some(language),
        ));
        for topic in LANGUAGE_TOPICS {
            files.push(planned(
                format!("{base}/{topic}.md"),
                &format!("topics/{topic}.md"),
                Some(language),
            ));
        }
    }

    for topic in templates::topic_names() {
        let is_needed = OPTIONAL_TOPICS
            .iter()
            .find(|(optional_topic, _)| *optional_topic == topic)
            .is_none_or(|(_, condition)| has_condition(conditions, condition));
        if LANGUAGE_TOPICS.contains(&topic) || !is_needed {
            continue;
        }
        files.push(planned(
            format!(".agents/references/{topic}.md"),
            &format!("topics/{topic}.md"),
            None,
        ));
    }

    for (template_path, suffix) in skill_list(config, conditions) {
        files.push(planned(
            skill_file_path(config, suffix),
            template_path,
            None,
        ));
    }

    for (rel_path, template_path) in RECORD_TEMPLATES {
        files.push(planned(rel_path.to_owned(), template_path, None));
    }
    files
}

// ---------- Placeholder values ----------

fn dirs_text(language: &WorkflowLanguage) -> String {
    let quoted: Vec<String> = language.dirs.iter().map(|dir| format!("`{dir}`")).collect();
    quoted.join("、")
}

fn table_row(cells: &[(&str, &str)]) -> String {
    let values: Vec<&str> = cells.iter().map(|(_, value)| *value).collect();
    format!("| {} |", values.join(" | "))
}

fn command_or_pending(command: &Option<String>) -> String {
    command
        .as_deref()
        .filter(|command| !command.is_empty())
        .unwrap_or(PENDING)
        .to_owned()
}

/// Link mark for a file of the project, written relative to the root of the
/// generated tree as link marks are. Only plan routes use it: they are rows of
/// a route table and have to be links.
fn project_file_mark(project_relative_path: &str) -> String {
    format!("{LINK_MARK}{PROJECT_ROOT_FROM_TREE}{project_relative_path}{LINK_MARK}")
}

/// The value of every placeholder a template may use. Link marks in the values
/// are resolved later, against the file each value is written into.
fn placeholder_values(
    config: &WorkflowConfig,
    language: Option<&WorkflowLanguage>,
) -> Vec<(&'static str, String)> {
    let lines = |lines: Vec<String>| lines.join("\n");
    // Written as a path, not as a link: a link to a project document leaves the
    // generated tree, and the copied `check_docs.py` reports such links as errors.
    let contract_docs = lines(
        config
            .contract_docs
            .iter()
            .map(|doc| {
                format!(
                    "- {}（`{}`，路径相对项目根目录）：{}",
                    doc.name, doc.path, doc.scope
                )
            })
            .collect(),
    );
    let language_routes = lines(
        config
            .languages
            .iter()
            .map(|language| {
                format!(
                    "| {name} 代码开发、测试、迁移或运行配置（{dirs}） | [{name} 入口]({LINK_MARK}.agents/{id}/entry.md{LINK_MARK}) |",
                    name = language.name,
                    dirs = dirs_text(language),
                    id = language.id,
                )
            })
            .collect(),
    );
    let language_index_routes = lines(
        config
            .languages
            .iter()
            .map(|language| {
                format!(
                    "| {name} 改动的编码规范 | [{name} 编码索引]({LINK_MARK}.agents/{id}/coding-index.md{LINK_MARK}) |",
                    name = language.name,
                    id = language.id,
                )
            })
            .collect(),
    );
    let style_scope = if config.style_review_tests {
        STYLE_SCOPE_WITH_TESTS
    } else {
        STYLE_SCOPE_WITHOUT_TESTS
    };
    let migration = config.migration.as_ref();

    let mut values = vec![
        ("PROJECT", config.project.clone()),
        ("TIER", config.tier.clone()),
        ("GATE", config.gate.clone()),
        ("BLOCKING_LEVELS", blocking_levels(config).to_owned()),
        ("STYLE_SCOPE", style_scope.to_owned()),
        (
            "CONTRACT_DOCS",
            if contract_docs.is_empty() {
                NO_CONTRACT_DOCS.to_owned()
            } else {
                contract_docs
            },
        ),
        ("LANG_ROUTES", language_routes),
        ("LANG_INDEX_ROUTES", language_index_routes),
        (
            "HIGH_RISK_AREAS",
            lines(
                config
                    .high_risk_areas
                    .iter()
                    .map(|area| table_row(&area.cells()))
                    .collect(),
            ),
        ),
        (
            "DOMAIN_CHECKS",
            lines(
                config
                    .domain_checks
                    .iter()
                    .map(|check| table_row(&check.cells()))
                    .collect(),
            ),
        ),
        (
            "MIGRATION_PLAN",
            migration
                .map(|migration| migration.plan.clone())
                .unwrap_or_default(),
        ),
        (
            "MIGRATION_TEST_CMD",
            migration.map_or_else(
                || PENDING.to_owned(),
                |migration| command_or_pending(&migration.test_cmd),
            ),
        ),
        ("EXISTING_COLLAB", config.existing_collab.join("\n")),
        // No host tool is configured: the sections that use these four values
        // are dropped by their conditions, but the placeholders still need a value.
        ("CLAUDE_ARCHITECT_MODEL", MODEL_UNSPECIFIED.to_owned()),
        ("CODEX_ARCHITECT_MODEL", MODEL_UNSPECIFIED.to_owned()),
        ("CLAUDE_AGENT_ROWS", String::new()),
        ("CODEX_AGENT_ROWS", String::new()),
    ];

    if let Some(language) = language {
        let style_tools = language
            .style_tools
            .as_deref()
            .filter(|style_tools| !style_tools.is_empty())
            .map_or_else(|| format!("- {PENDING}"), str::to_owned);
        let plan_routes = lines(
            language
                .plan_routes
                .iter()
                .map(|route| {
                    let mark = project_file_mark(&route.path);
                    format!("| {} | [{}]({mark}) |", route.label, route.title)
                })
                .collect(),
        );

        values.extend([
            ("LANG", language.name.clone()),
            ("LANG_ID", language.id.clone()),
            ("LANG_DIRS", dirs_text(language)),
            ("FORMAT_CMD", command_or_pending(&language.format_cmd)),
            ("LINT_CMD", command_or_pending(&language.lint_cmd)),
            ("TEST_CMD", command_or_pending(&language.test_cmd)),
            ("BUILD_CMD", command_or_pending(&language.build_cmd)),
            ("STYLE_TOOLS", style_tools),
            ("STYLE_RULES", language.style_rules.clone()),
            ("PLAN_ROUTES", plan_routes),
        ]);
    }
    values
}

/// Placeholders are replaced in one pass over the template, so a value that
/// looks like a placeholder would stay in the output unreplaced. Upstream would
/// replace it again; rejecting it keeps the two from silently diverging.
fn reject_placeholder_text(config: &WorkflowConfig) -> Result<(), String> {
    let value = serde_json::to_value(config).map_err(|e| e.to_string())?;
    match first_placeholder_in(&value) {
        Some(name) => Err(format!(
            "规范配置的值中不能出现占位符形式的文本：{PLACEHOLDER_OPEN}{name}{PLACEHOLDER_CLOSE}。"
        )),
        None => Ok(()),
    }
}

fn first_placeholder_in(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => find_placeholder(text).map(|(_, name)| name.to_owned()),
        serde_json::Value::Array(items) => items.iter().find_map(first_placeholder_in),
        serde_json::Value::Object(fields) => fields.values().find_map(first_placeholder_in),
        _ => None,
    }
}

// ---------- Rendering one template ----------

fn render_template(
    template_path: &str,
    rel_path: &str,
    values: &[(&'static str, String)],
    conditions: &[String],
) -> Result<String, String> {
    let template = templates::template(template_path)
        .ok_or_else(|| format!("缺少内置模板：{template_path}。"))?;
    let text = apply_conditions(template, template_path, conditions)?;
    substitute_placeholders(&text, rel_path, values)
        .map_err(|reason| format!("{template_path} → {rel_path}：{reason}。"))
}

/// Names listed in a line that opens a condition block, or `None` when the line
/// is not such a marker. A marker fills its line from the first column.
fn condition_block_start(line: &str) -> Option<&str> {
    let names = line
        .strip_suffix('\n')?
        .strip_prefix(COMMENT_OPEN)?
        .trim_start()
        .strip_prefix(CONDITION_KEYWORD)?
        .strip_prefix(':')?
        .strip_suffix(COMMENT_CLOSE)?
        .trim();
    (!names.is_empty()).then_some(names)
}

fn is_condition_block_end(line: &str) -> bool {
    line.strip_suffix('\n')
        .and_then(|line| line.strip_prefix(COMMENT_OPEN))
        .map(str::trim_start)
        .and_then(|line| line.strip_prefix('/'))
        .and_then(|line| line.strip_prefix(CONDITION_KEYWORD))
        .is_some_and(|line| line.trim_start() == COMMENT_CLOSE)
}

/// Tells whether `text` holds the start of a condition marker, opening or
/// closing, anywhere in it.
fn contains_condition_marker(text: &str) -> bool {
    let mut rest = text;
    while let Some(start) = rest.find(COMMENT_OPEN) {
        rest = &rest[start + COMMENT_OPEN.len()..];
        let after_comment_open = rest.trim_start();
        let keyword = after_comment_open
            .strip_prefix('/')
            .unwrap_or(after_comment_open);
        if keyword.starts_with(CONDITION_KEYWORD) {
            return true;
        }
    }
    false
}

/// A block is kept when any of its comma separated names holds. A tier may be
/// written without the `档位=` prefix after the first one, as in `档位=标准,严格`.
fn is_any_condition_met(names: &str, conditions: &[String]) -> bool {
    names.split(',').map(str::trim).any(|name| {
        has_condition(conditions, name)
            || has_condition(conditions, &format!("{TIER_CONDITION_PREFIX}{name}"))
    })
}

/// Drops the condition marker lines, and the blocks whose condition does not hold.
fn apply_conditions(
    template: &str,
    template_path: &str,
    conditions: &[String],
) -> Result<String, String> {
    let malformed = || format!("{template_path}：{MALFORMED_CONDITION_ERROR}");
    let mut output = String::with_capacity(template.len());
    // `Some` while inside a block; the value tells whether the block is kept.
    let mut open_block_is_kept: Option<bool> = None;

    for line in template.split_inclusive('\n') {
        if let Some(names) = condition_block_start(line) {
            if open_block_is_kept.is_some() {
                return Err(malformed());
            }
            open_block_is_kept = Some(is_any_condition_met(names, conditions));
        } else if is_condition_block_end(line) {
            if open_block_is_kept.take().is_none() {
                return Err(malformed());
            }
        } else if contains_condition_marker(line) {
            return Err(malformed());
        } else if open_block_is_kept.unwrap_or(true) {
            output.push_str(line);
        }
    }

    if open_block_is_kept.is_some() {
        return Err(malformed());
    }
    Ok(output)
}

/// Finds the first `{{NAME}}` in `text`, where NAME is made of uppercase ASCII
/// letters, digits and underscores. Returns its byte offset and NAME.
fn find_placeholder(text: &str) -> Option<(usize, &str)> {
    let mut search_from = 0;
    while let Some(offset) = text[search_from..].find(PLACEHOLDER_OPEN) {
        let start = search_from + offset;
        let after_open = &text[start + PLACEHOLDER_OPEN.len()..];
        let name_len = after_open
            .bytes()
            .take_while(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
            .count();
        if name_len > 0 && after_open[name_len..].starts_with(PLACEHOLDER_CLOSE) {
            return Some((start, &after_open[..name_len]));
        }
        // The braces are ASCII, so the next byte is a character boundary.
        search_from = start + 1;
    }
    None
}

/// Tells whether `text` is empty or made of spaces and tabs only.
fn is_indentation(text: &str) -> bool {
    text.bytes().all(|byte| byte == b' ' || byte == b'\t')
}

fn placeholder_len(name: &str) -> usize {
    PLACEHOLDER_OPEN.len() + name.len() + PLACEHOLDER_CLOSE.len()
}

/// Replaces every placeholder in one pass. A line that holds nothing but
/// placeholders with empty values is removed with its line break, so that an
/// empty value does not split a table in two.
fn substitute_placeholders(
    text: &str,
    rel_path: &str,
    values: &[(&'static str, String)],
) -> Result<String, String> {
    let dest_dir = parent_dir_components(rel_path);
    let mut output = String::with_capacity(text.len());
    let mut unknown_names = BTreeSet::new();

    for line in text.split_inclusive('\n') {
        let (body, line_break) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };

        let mut rendered = String::new();
        let mut has_placeholder = false;
        let mut is_removable = !line_break.is_empty();
        let mut rest = body;
        while let Some((start, name)) = find_placeholder(rest) {
            let literal = &rest[..start];
            is_removable &= is_indentation(literal);
            rendered.push_str(literal);
            rest = &rest[start + placeholder_len(name)..];
            has_placeholder = true;

            match values.iter().find(|(key, _)| *key == name) {
                Some((_, value)) => {
                    let value = resolve_link_marks(value, &dest_dir)?;
                    is_removable &= value.is_empty();
                    rendered.push_str(&value);
                }
                None => {
                    unknown_names.insert(name);
                }
            }
        }
        is_removable &= is_indentation(rest);
        rendered.push_str(rest);

        if has_placeholder && is_removable {
            continue;
        }
        output.push_str(&rendered);
        output.push_str(line_break);
    }

    if !unknown_names.is_empty() {
        let names: Vec<&str> = unknown_names.into_iter().collect();
        return Err(format!("以下占位符没有值：{}", names.join("、")));
    }
    Ok(output)
}

fn relocate_script_commands(content: String) -> String {
    RELOCATED_COMMANDS
        .iter()
        .fold(content, |content, (upstream_command, relocated_command)| {
            content.replace(upstream_command, relocated_command)
        })
}

// ---------- Paths and link marks ----------

/// Components of the directory that holds `rel_path`; empty for a file at the
/// root of the generated tree.
fn parent_dir_components(rel_path: &str) -> Vec<&str> {
    let mut components: Vec<&str> = rel_path.split('/').collect();
    components.pop();
    components
}

/// Replaces each `@@path@@` in `value` with the path from `dest_dir` to `path`.
/// Both are relative to the root of the generated tree.
fn resolve_link_marks(value: &str, dest_dir: &[&str]) -> Result<String, String> {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find(LINK_MARK) {
        let after_open = &rest[start + LINK_MARK.len()..];
        let path_len = after_open.find(['@', '\n']).unwrap_or(after_open.len());

        if path_len > 0 && after_open[path_len..].starts_with(LINK_MARK) {
            output.push_str(&rest[..start]);
            output.push_str(&relative_path(&after_open[..path_len], dest_dir)?);
            rest = &after_open[path_len + LINK_MARK.len()..];
        } else {
            // Not a complete mark: keep one `@` and look again from the next byte.
            output.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
        }
    }
    output.push_str(rest);
    Ok(output)
}

/// Path from `base_dir` to `target`, computed on the text of the paths alone.
/// `target` may start with `..` to reach files outside the generated tree.
fn relative_path(target: &str, base_dir: &[&str]) -> Result<String, String> {
    if target.starts_with('/') {
        return Err(format!("链接标记中的路径须为相对路径：{target}"));
    }

    let mut target_components: Vec<&str> = Vec::new();
    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." if target_components.last().is_some_and(|last| *last != "..") => {
                target_components.pop();
            }
            _ => target_components.push(component),
        }
    }

    let shared_len = target_components
        .iter()
        .zip(base_dir)
        .take_while(|(target_component, base_component)| target_component == base_component)
        .count();
    let mut components = vec![".."; base_dir.len() - shared_len];
    components.extend(&target_components[shared_len..]);

    if components.is_empty() {
        Ok(".".to_owned())
    } else {
        Ok(components.join("/"))
    }
}

// ---------- Checks on the rendered files ----------

/// Makes sure no template syntax is left in any file, and that every relative
/// Markdown link that stays inside the generated tree points to a generated file.
fn verify_rendered(files: &[RenderedFile]) -> Result<(), String> {
    for file in files {
        if let Some((_, name)) = find_placeholder(&file.content) {
            return Err(format!(
                "{}：残留占位符 {PLACEHOLDER_OPEN}{name}{PLACEHOLDER_CLOSE}。",
                file.rel_path
            ));
        }
        if contains_condition_marker(&file.content) {
            return Err(format!("{}：残留条件标记。", file.rel_path));
        }
    }

    let markdown_files = files
        .iter()
        .filter(|file| file.rel_path.ends_with(MARKDOWN_EXTENSION));
    for file in markdown_files {
        let dir = parent_dir_components(&file.rel_path);
        for raw_target in markdown_link_targets(&file.content) {
            let Some(path) = tree_link_path(&raw_target, &dir) else {
                continue;
            };
            if !files.iter().any(|generated| generated.rel_path == path) {
                return Err(format!(
                    "{}：链接 {raw_target} 指向的文件不在本次生成的文件中。",
                    file.rel_path
                ));
            }
        }
    }
    Ok(())
}

/// Targets of the `[text](target)` links in a Markdown document. Fenced code
/// blocks and inline code are skipped, because examples there are not links.
fn markdown_link_targets(content: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut is_in_fence = false;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            is_in_fence = !is_in_fence;
            continue;
        }
        if !is_in_fence {
            collect_link_targets(&strip_inline_code(line), &mut targets);
        }
    }
    targets
}

fn strip_inline_code(line: &str) -> String {
    let mut output = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('`') else {
            break;
        };
        output.push_str(&rest[..open]);
        rest = &after_open[close + 1..];
    }
    output.push_str(rest);
    output
}

fn collect_link_targets(line: &str, targets: &mut Vec<String>) {
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(label_len) = after_open.find(']') else {
            break;
        };
        let after_label = &after_open[label_len + 1..];
        let target = after_label.strip_prefix('(').and_then(|after_paren| {
            let target_len = after_paren.find(')')?;
            (target_len > 0).then(|| &after_paren[..target_len])
        });

        match target {
            Some(target) => {
                targets.push(target.to_owned());
                // Skip the target and the two parentheses around it.
                rest = &after_label[target.len() + 2..];
            }
            None => rest = after_open,
        }
    }
}

fn has_uri_scheme(target: &str) -> bool {
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    let mut characters = scheme.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '.' | '-')
        })
}

/// Resolves a link target found in a file under `base_dir` to a path relative
/// to the root of the generated tree. Returns `None` for targets that are not
/// checked: anchors, URLs, absolute paths and paths that leave the tree.
fn tree_link_path(raw_target: &str, base_dir: &[&str]) -> Option<String> {
    let trimmed = raw_target.trim();
    let bracketed = trimmed
        .strip_prefix('<')
        .and_then(|inner| inner.split_once('>'));
    let target = match bracketed {
        Some((inside, _)) => inside,
        // A title may follow the path, as in `(path "title")`.
        None => trimmed.split_whitespace().next()?,
    };
    if target.starts_with('#') || target.starts_with('/') || has_uri_scheme(target) {
        return None;
    }
    let path = target.split('#').next()?;

    let mut components = base_dir.to_vec();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop()?;
            }
            _ => components.push(component),
        }
    }
    Some(components.join("/"))
}
