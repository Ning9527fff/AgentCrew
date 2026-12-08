//! Workflow templates embedded from `src-tauri/workflow-templates/`, an unmodified
//! copy of the upstream generator. Their content is used as data only.

macro_rules! embedded_templates {
    ($($path:literal),* $(,)?) => {
        &[$((
            $path,
            include_str!(concat!("../../workflow-templates/templates/", $path)),
        )),*]
    };
}

/// Every template the renderer reads, keyed by its path below the upstream
/// `templates/` directory. `tools/` and `README.md` are left out: AgentCrew does
/// not generate host tool configuration, and the README only documents the
/// templates. Upstream discovers `topics/` by listing the directory, so a topic
/// added upstream must be added here as well.
const TEMPLATES: &[(&str, &str)] = embedded_templates![
    "root-entry.md",
    "lang-entry.md",
    "coding-index.md",
    "topics/autonomous-mode.md",
    "topics/business-contracts.md",
    "topics/change-and-refactoring.md",
    "topics/code-submission.md",
    "topics/design-and-dependencies.md",
    "topics/domain-checks.md",
    "topics/errors-and-state.md",
    "topics/feature-addition.md",
    "topics/high-risk-areas.md",
    "topics/migration-comparison.md",
    "topics/readability-and-naming.md",
    "topics/review-handoff.md",
    "topics/review-severity.md",
    "topics/roles-and-dispatch.md",
    "topics/spec-maintenance.md",
    "topics/style.md",
    "topics/task-contract.md",
    "topics/testing-and-verification.md",
    "topics/toolchain.md",
    "roles/coder.md",
    "review/behavior-verification.md",
    "review/code-review.md",
    "review/coordinator.md",
    "review/single-reviewer.md",
    "review/style-review.md",
    "decisions/README.md",
    "decisions/_template.md",
    "agent-record/README.md",
    "agent-record/_template.md",
    "agent-record/_contract-template.md",
    "agent-record/_autonomous-template.md",
];

const TOPIC_DIR_PREFIX: &str = "topics/";
const TEMPLATE_EXTENSION: &str = ".md";

/// Copied into the generated workflow tree unchanged.
pub(super) const SNAPSHOT_SCRIPT: &str =
    include_str!("../../workflow-templates/scripts/snapshot.sh");
/// Copied into the generated workflow tree unchanged.
pub(super) const CHECK_DOCS_SCRIPT: &str =
    include_str!("../../workflow-templates/scripts/check_docs.py");

/// Returns the template at `path`, written relative to the upstream `templates/`
/// directory, such as `topics/style.md`.
pub(super) fn template(path: &str) -> Option<&'static str> {
    TEMPLATES
        .iter()
        .find(|(template_path, _)| *template_path == path)
        .map(|(_, content)| *content)
}

/// Names of the `topics/` templates without the extension, sorted by file name.
pub(super) fn topic_names() -> Vec<&'static str> {
    let mut file_names: Vec<&str> = TEMPLATES
        .iter()
        .filter_map(|(path, _)| path.strip_prefix(TOPIC_DIR_PREFIX))
        .collect();
    file_names.sort_unstable();

    file_names
        .into_iter()
        .filter_map(|file_name| file_name.strip_suffix(TEMPLATE_EXTENSION))
        .collect()
}
