use super::archive::{archive_project, restore_project};
use super::blocks::{self, CoderResultBlock, ContractBlock};
use super::config::{default_config, DomainCheck, HighRiskArea, WorkflowConfig, WorkflowLanguage};
use super::contracts::{self, ContractChange, ContractScan, DevContract, NewContract};
use super::materialize::materialize;
use super::orchestrator::{
    self, coder_first_prompt, coder_rework_prompt, coder_turn_outcome, prompt_text,
    review_turn_outcome, reviewer_prompt, TurnEnd, TurnOutcome, TurnReply,
};
use super::render::{render_workflow, role_skill_paths};
use super::scan::scan_project;
use super::snapshot::{self, RestoreReport};
use super::store::{self, DevSessionRoles, RoleBinding};
use crate::agents;
use crate::storage::Store;
use std::path::Path;

/// When set, the smoke test writes every rendered file below this directory so
/// the output can be compared with the upstream generator's.
const RENDER_DUMP_ENV: &str = "AGENTCREW_WORKFLOW_RENDER_DUMP";

fn role(agent: &str, model: &str, effort: Option<&str>) -> RoleBinding {
    RoleBinding {
        agent: agent.to_owned(),
        model: model.to_owned(),
        effort: effort.map(str::to_owned),
    }
}

#[test]
fn dev_session_applies_dynamic_roles_stays_out_of_project_sessions_and_can_be_archived() {
    let temp = tempfile::tempdir().unwrap();
    let project_dir = temp.path().join("project");
    std::fs::create_dir(&project_dir).unwrap();
    let store = Store::open(temp.path().join("test.sqlite")).unwrap();
    let project = store.add_project(project_dir.to_str().unwrap()).unwrap();

    let dev_project = store::add_project(&store, &project.id, None).unwrap();
    assert_eq!(dev_project.tier, store::TIER_STANDARD);
    assert_eq!(
        dev_project.workflow_status,
        store::WORKFLOW_STATUS_BOOTSTRAPPING
    );

    let plan = store::role_plan(&store, &project.id, None).unwrap();
    assert_eq!(plan.role_mode, store::ROLE_MODE_DUAL);
    assert_eq!(plan.candidate_agents, vec!["codex", "deepseek"]);

    let roles = DevSessionRoles {
        architect: role("codex", "architect-model", Some("high")),
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: None,
    };
    let created = store::create_session(&store, &project.id, "首个开发会话", &roles, None).unwrap();

    let sessions = store::list_sessions(&store, &project.id).unwrap();
    assert_eq!(sessions.len(), 1);
    let listed = &sessions[0];
    assert_eq!(listed.id, created.id);
    assert_eq!(listed.roles.architect, roles.architect);
    assert_eq!(listed.roles.coder, roles.coder);
    assert_eq!(listed.roles.reviewer, roles.reviewer);
    assert!(!listed.archived);

    let duplicate_dual_roles = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("codex", "coder-model", None)),
        reviewer: None,
    };
    let duplicate_dual_error = store::create_session(
        &store,
        &project.id,
        "双 Agent 重复角色",
        &duplicate_dual_roles,
        None,
    )
    .unwrap_err();
    assert_eq!(
        duplicate_dual_error,
        "双 Agent 模式下规划者与开发测试须指定不同的 Agent。"
    );

    let connection = store.connect().unwrap();
    let workspace_path: String = connection
        .query_row(
            "SELECT workspace_path FROM conversations WHERE id=?1",
            [&created.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(workspace_path, project.primary_root);
    let project_session_rows: u32 = connection
        .query_row(
            "SELECT COUNT(*) FROM project_sessions WHERE conversation_id=?1",
            [&created.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(project_session_rows, 0);
    let schema_version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(schema_version, 38);
    let invalid_id = uuid::Uuid::new_v4().to_string();
    connection
        .execute(
            "INSERT INTO conversations(id,workspace_path) VALUES(?1,?2)",
            rusqlite::params![invalid_id, project.primary_root],
        )
        .unwrap();
    let invalid_role_insert = connection.execute(
        "INSERT INTO dev_sessions(conversation_id,project_id,name,role_mode,
            architect_agent,architect_model,coder_agent,coder_model)
         VALUES(?1,?2,'非法组合','single','codex','model','deepseek','model')",
        rusqlite::params![invalid_id, project.id],
    );
    assert!(invalid_role_insert.is_err());
    connection
        .execute("DELETE FROM conversations WHERE id=?1", [&invalid_id])
        .unwrap();
    drop(connection);

    let archived =
        store::update_session(&store, &project.id, &created.id, &created.name, true).unwrap();
    assert!(archived.archived);

    let connection = store.connect().unwrap();
    connection
        .execute("UPDATE agents SET enabled=0 WHERE id='deepseek'", [])
        .unwrap();
    drop(connection);
    let single_plan = store::role_plan(&store, &project.id, None).unwrap();
    assert_eq!(single_plan.role_mode, store::ROLE_MODE_SINGLE);
    let single_roles = DevSessionRoles {
        architect: role("codex", "single-model", None),
        coder: None,
        reviewer: None,
    };
    let single =
        store::create_session(&store, &project.id, "单 Agent 会话", &single_roles, None).unwrap();
    assert_eq!(single.role_mode, store::ROLE_MODE_SINGLE);

    let connection = store.connect().unwrap();
    connection
        .execute("UPDATE agents SET enabled=1 WHERE id='deepseek'", [])
        .unwrap();
    connection
        .execute(
            "INSERT INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,source)
             VALUES('claude','Claude','claude','claude-code-cli','active','test')",
            [],
        )
        .unwrap();
    drop(connection);
    let group = store
        .create_group_in(
            "开发三角色",
            vec!["codex".into(), "deepseek".into(), "claude".into()],
            Some(project.id.clone()),
            &temp.path().join("groups"),
        )
        .unwrap();
    let group_plan = store::role_plan(&store, &project.id, Some(&group.id)).unwrap();
    assert_eq!(group_plan.role_mode, store::ROLE_MODE_TRIPLE);
    assert_eq!(
        group_plan.candidate_agents,
        vec!["claude", "codex", "deepseek"]
    );

    // A session of the group resolves to the group itself, which is what the
    // dev session stores.
    let group_session = store.create_group_session(&group.id, "子会话").unwrap();
    let group_session_plan =
        store::role_plan(&store, &project.id, Some(&group_session.id)).unwrap();
    assert_eq!(group_session_plan, group_plan);

    let triple_roles = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("deepseek", "coder-model", Some("medium"))),
        reviewer: Some(role("claude", "reviewer-model", Some("high"))),
    };
    let triple = store::create_session(
        &store,
        &project.id,
        "三角色会话",
        &triple_roles,
        Some(&group_session.id),
    )
    .unwrap();
    assert_eq!(triple.group_id, Some(group.id.clone()));
    assert_eq!(triple.role_mode, store::ROLE_MODE_TRIPLE);
    assert_eq!(triple.roles, triple_roles);

    // The pool is the group's members, not the machine's agents: smaller groups
    // get the smaller modes while three agents are enabled.
    for (members, expected_mode) in [
        (vec!["codex"], store::ROLE_MODE_SINGLE),
        (vec!["codex", "deepseek"], store::ROLE_MODE_DUAL),
    ] {
        let small_group = store
            .create_group_in(
                "开发小群",
                members.iter().map(|member| (*member).to_owned()).collect(),
                None,
                &temp.path().join("groups"),
            )
            .unwrap();
        let small_group_plan =
            store::role_plan(&store, &project.id, Some(&small_group.id)).unwrap();
        assert_eq!(small_group_plan.role_mode, expected_mode);
        assert_eq!(small_group_plan.candidate_agents, members);
    }

    // Three agents are enabled on this machine now, so a session without a group
    // is in triple mode too and needs all three roles.
    let local_triple_plan = store::role_plan(&store, &project.id, None).unwrap();
    assert_eq!(local_triple_plan.role_mode, store::ROLE_MODE_TRIPLE);
    let roles_without_reviewer = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: None,
    };
    let missing_reviewer_error = store::create_session(
        &store,
        &project.id,
        "缺少审查者",
        &roles_without_reviewer,
        None,
    )
    .unwrap_err();
    assert_eq!(
        missing_reviewer_error,
        "三角色模式请显式指定规划者、实现者与审查者三个角色。"
    );

    store.delete_group(&group.id).unwrap();
    let after_group_delete = store::list_sessions(&store, &project.id)
        .unwrap()
        .into_iter()
        .find(|session| session.id == triple.id)
        .unwrap();
    assert_eq!(after_group_delete.group_id, None);
}

fn language(name: &str, id: &str, dirs: &[&str], test_cmd: Option<&str>) -> WorkflowLanguage {
    WorkflowLanguage {
        name: name.to_owned(),
        id: id.to_owned(),
        dirs: dirs.iter().map(|dir| (*dir).to_owned()).collect(),
        format_cmd: None,
        lint_cmd: None,
        test_cmd: test_cmd.map(str::to_owned),
        build_cmd: None,
        style_tools: None,
        style_rules: format!("### {name} 示例规则\n\n新代码沿用周围文件的写法。\n\n来源：测试配置"),
        plan_routes: Vec::new(),
    }
}

#[test]
fn standard_tier_workflow_with_two_languages_renders_every_expected_file_and_no_host_tool_files() {
    let config = WorkflowConfig {
        project: "demo-app".to_owned(),
        tier: "标准".to_owned(),
        gate: "每批任务完成独立审查后".to_owned(),
        style_review: "必改".to_owned(),
        style_review_tests: true,
        languages: vec![
            language(
                "TypeScript",
                "typescript",
                &["src", "tests"],
                Some("`npm test`"),
            ),
            language("Rust", "rust", &["src-tauri/src"], None),
        ],
        contract_docs: Vec::new(),
        high_risk_areas: vec![HighRiskArea {
            area: "数据迁移".to_owned(),
            code: "`src-tauri/migrations`".to_owned(),
            invariants: "已发布的迁移文件不修改".to_owned(),
            source: "测试配置".to_owned(),
        }],
        domain_checks: vec![DomainCheck {
            capability: "会话归档".to_owned(),
            checks: "归档前确认没有运行中的任务".to_owned(),
            source: "测试配置".to_owned(),
        }],
        migration: None,
        existing_collab: vec!["- 项目已有 `AGENTS.md`：保留。".to_owned()],
    };

    let files = render_workflow(&config).unwrap();

    let has_file = |rel_path: &str| files.iter().any(|file| file.rel_path == rel_path);
    for expected in [
        "AGENTS.md",
        ".agents/typescript/entry.md",
        ".agents/rust/entry.md",
        ".agents/references/high-risk-areas.md",
        ".agents/references/domain-checks.md",
        ".agents/skills/demo-app-coder/SKILL.md",
        ".agents/skills/demo-app-code-review/SKILL.md",
        ".agents/skills/demo-app-behavior-verification/SKILL.md",
        ".agents/skills/demo-app-review-coordinator/SKILL.md",
    ] {
        assert!(has_file(expected), "missing {expected}");
    }
    assert!(!has_file("CLAUDE.md"));

    let dump_dir = std::env::var_os(RENDER_DUMP_ENV).filter(|value| !value.is_empty());
    if let Some(dump_dir) = dump_dir {
        for file in &files {
            let path = Path::new(&dump_dir).join(&file.rel_path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, &file.content).unwrap();
        }
    }
}

/// Number of files below `dir`, directories not counted.
fn count_files_below(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                count_files_below(&path)
            } else {
                1
            }
        })
        .sum()
}

#[test]
fn materialize_mirrors_the_workflow_and_archive_rebuilds_it_after_a_manifest_check() {
    let temp = tempfile::tempdir().unwrap();
    let project_dir = temp.path().join("project");
    std::fs::create_dir_all(project_dir.join(".git/info")).unwrap();
    let user_exclude_line = "node_modules/";
    std::fs::write(
        project_dir.join(".git/info/exclude"),
        format!("{user_exclude_line}\n"),
    )
    .unwrap();
    let sentinel = temp.path().join("sentinel.txt");
    std::fs::write(&sentinel, "keep").unwrap();

    let store = Store::open(temp.path().join("test.sqlite")).unwrap();
    let project = store.add_project(project_dir.to_str().unwrap()).unwrap();
    store::add_project(&store, &project.id, None).unwrap();
    let workflow_dir = project_dir.join(".agentcrew/workflow");

    // Materialize: the tree is written, excluded, mirrored and marked ready.
    let report = materialize(&store, &project.id, false).unwrap();
    assert!(!report.written.is_empty());
    assert!(workflow_dir.join("AGENTS.md").is_file());
    assert!(workflow_dir.join("manifest.json").is_file());

    let exclude = std::fs::read_to_string(project_dir.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(user_exclude_line));
    assert!(exclude.contains("# >>> agentcrew workflow (managed by AgentCrew)"));
    assert!(exclude.contains("/.agentcrew/"));

    let scan = scan_project(&project_dir).unwrap();
    let config = default_config(&project.name, "standard", &scan).unwrap();
    let rendered_count = render_workflow(&config).unwrap().len();
    let artifacts = store::list_artifacts(&store, &project.id).unwrap();
    assert_eq!(artifacts.len(), rendered_count + 1);
    let dev_project = store::get_project(&store, &project.id).unwrap();
    assert_eq!(dev_project.workflow_status, store::WORKFLOW_STATUS_READY);

    // A second run finds everything in place.
    let second = materialize(&store, &project.id, false).unwrap();
    assert!(second.written.is_empty());

    // The manifest records the hash each file was rendered with. A file whose
    // disk content still matches that record is written again, which is the path
    // a template upgrade takes; anything else is a local edit.
    let tracked_rel_path = ".agents/general/style.md";
    let style_content = std::fs::read_to_string(workflow_dir.join(tracked_rel_path)).unwrap();
    let manifest_on_disk = std::fs::read_to_string(workflow_dir.join("manifest.json")).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_str(&manifest_on_disk).unwrap();
    let rendered_hashes = manifest["rendered"].as_object().unwrap();
    assert_eq!(
        rendered_hashes.len(),
        manifest["files"].as_array().unwrap().len()
    );
    assert!(rendered_hashes.get(tracked_rel_path).is_some());

    let outdated = "# 旧模板输出\n";
    std::fs::write(workflow_dir.join(tracked_rel_path), outdated).unwrap();
    manifest["rendered"][tracked_rel_path] =
        serde_json::json!(super::fs_guard::sha256_hex(outdated.as_bytes()));
    std::fs::write(
        workflow_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap() + "\n",
    )
    .unwrap();
    let upgrade = materialize(&store, &project.id, false).unwrap();
    assert!(upgrade
        .written
        .iter()
        .any(|rel_path| rel_path == tracked_rel_path));
    assert_eq!(
        std::fs::read_to_string(workflow_dir.join(tracked_rel_path)).unwrap(),
        style_content
    );

    // 5a: a local edit stays across materializations because the baseline is the
    // previous render, not the mirror.
    let edited_agents = format!(
        "{}本地修订：补充项目说明。\n",
        std::fs::read_to_string(workflow_dir.join("AGENTS.md")).unwrap()
    );
    std::fs::write(workflow_dir.join("AGENTS.md"), &edited_agents).unwrap();
    for _ in 0..2 {
        let report = materialize(&store, &project.id, false).unwrap();
        assert!(report
            .kept_local
            .iter()
            .any(|rel_path| rel_path == "AGENTS.md"));
        assert_eq!(
            std::fs::read_to_string(workflow_dir.join("AGENTS.md")).unwrap(),
            edited_agents
        );
    }

    // An archive refuses a tree whose manifest names another project, and
    // deletes nothing.
    let record_rel_path = ".agents/agentRecord/2026-12-08-测试-T1.md";
    let record_content = "# 测试契约\n";
    let record_path = workflow_dir.join(record_rel_path);
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    std::fs::write(&record_path, record_content).unwrap();

    let manifest_path = workflow_dir.join("manifest.json");
    let original_manifest = std::fs::read_to_string(&manifest_path).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_str(&original_manifest).unwrap();
    manifest["project_id"] = serde_json::json!("another-project");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap() + "\n",
    )
    .unwrap();

    let files_before = count_files_below(&project_dir.join(".agentcrew"));
    assert!(archive_project(&store, &project.id).is_err());
    assert_eq!(
        count_files_below(&project_dir.join(".agentcrew")),
        files_before
    );

    // With the manifest restored, the archive mirrors the agent's new file and
    // deletes the tree while leaving everything else in place.
    std::fs::write(&manifest_path, &original_manifest).unwrap();
    let rel_paths_before_archive: Vec<String> = store::list_artifacts(&store, &project.id)
        .unwrap()
        .into_iter()
        .map(|artifact| artifact.rel_path)
        .collect();
    let archived = archive_project(&store, &project.id).unwrap();
    assert!(archived.archived);
    assert!(!project_dir.join(".agentcrew").exists());
    assert!(sentinel.is_file());

    // 5c: every row the archive found is still in the mirror after it ran.
    let rel_paths_after_archive: Vec<String> = store::list_artifacts(&store, &project.id)
        .unwrap()
        .into_iter()
        .map(|artifact| artifact.rel_path)
        .collect();
    for rel_path in &rel_paths_before_archive {
        assert!(rel_paths_after_archive.contains(rel_path));
    }

    let exclude = std::fs::read_to_string(project_dir.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(user_exclude_line));
    assert!(!exclude.contains("agentcrew workflow"));
    assert_eq!(
        store::artifact_content(&store, &project.id, record_rel_path).unwrap(),
        Some(record_content.to_owned())
    );

    // Restoring rebuilds the tree from the mirror.
    let restored = restore_project(&store, &project.id).unwrap();
    assert!(!restored.archived);
    assert_eq!(
        std::fs::read_to_string(workflow_dir.join("AGENTS.md")).unwrap(),
        edited_agents
    );
    assert_eq!(
        std::fs::read_to_string(record_path).unwrap(),
        record_content
    );
    let exclude = std::fs::read_to_string(project_dir.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains("# >>> agentcrew workflow (managed by AgentCrew)"));

    // 5a: after the restore, a materialization still keeps the local edit.
    let report = materialize(&store, &project.id, false).unwrap();
    assert!(report
        .kept_local
        .iter()
        .any(|rel_path| rel_path == "AGENTS.md"));
    assert_eq!(
        std::fs::read_to_string(workflow_dir.join("AGENTS.md")).unwrap(),
        edited_agents
    );

    // 5b: two projects of one repository get one pattern line each, and
    // archiving one keeps the other's line.
    let repo_dir = temp.path().join("shared-repo");
    std::fs::create_dir_all(repo_dir.join(".git/info")).unwrap();
    let first_dir = repo_dir.join("first");
    let second_dir = repo_dir.join("second");
    std::fs::create_dir(&first_dir).unwrap();
    std::fs::create_dir(&second_dir).unwrap();
    let first_project = store.add_project(first_dir.to_str().unwrap()).unwrap();
    let second_project = store.add_project(second_dir.to_str().unwrap()).unwrap();
    store::add_project(&store, &first_project.id, None).unwrap();
    store::add_project(&store, &second_project.id, None).unwrap();
    assert!(
        materialize(&store, &first_project.id, false)
            .unwrap()
            .git_exclude
    );
    assert!(
        materialize(&store, &second_project.id, false)
            .unwrap()
            .git_exclude
    );

    let exclude = std::fs::read_to_string(repo_dir.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains("/first/.agentcrew/"));
    assert!(exclude.contains("/second/.agentcrew/"));

    archive_project(&store, &first_project.id).unwrap();
    let exclude = std::fs::read_to_string(repo_dir.join(".git/info/exclude")).unwrap();
    assert!(!exclude.contains("/first/.agentcrew/"));
    assert!(exclude.contains("/second/.agentcrew/"));
    assert!(exclude.contains("# >>> agentcrew workflow (managed by AgentCrew)"));

    // 5b: a `.git` that is a link is not a Git repository for materializing.
    #[cfg(unix)]
    {
        let linked_repo_dir = temp.path().join("linked-repo");
        std::fs::create_dir_all(linked_repo_dir.join(".git-store/info")).unwrap();
        let linked_project_dir = linked_repo_dir.join("project");
        std::fs::create_dir(&linked_project_dir).unwrap();
        std::os::unix::fs::symlink(
            linked_repo_dir.join(".git-store"),
            linked_repo_dir.join(".git"),
        )
        .unwrap();
        let linked_project = store
            .add_project(linked_project_dir.to_str().unwrap())
            .unwrap();
        store::add_project(&store, &linked_project.id, None).unwrap();
        let report = materialize(&store, &linked_project.id, false).unwrap();
        assert!(!report.git_exclude);
    }

    // 5b: a `.git` file that points nowhere is not a Git repository, and nothing
    // outside the project directory is created.
    let broken_repo_dir = temp.path().join("broken-repo");
    std::fs::create_dir_all(&broken_repo_dir).unwrap();
    std::fs::write(broken_repo_dir.join(".git"), "gitdir: ../missing.git\n").unwrap();
    let broken_project_dir = broken_repo_dir.join("project");
    std::fs::create_dir(&broken_project_dir).unwrap();
    let broken_project = store
        .add_project(broken_project_dir.to_str().unwrap())
        .unwrap();
    store::add_project(&store, &broken_project.id, None).unwrap();
    let report = materialize(&store, &broken_project.id, false).unwrap();
    assert!(!report.git_exclude);
    assert!(!temp.path().join("missing.git").exists());

    let broken_manifest =
        std::fs::read_to_string(broken_project_dir.join(".agentcrew/workflow/manifest.json"))
            .unwrap();
    let broken_manifest: serde_json::Value = serde_json::from_str(&broken_manifest).unwrap();
    assert_eq!(broken_manifest["git_exclude"], serde_json::json!(false));
}

/// Moves a contract along a transition that is expected to apply.
fn advance(store: &Store, id: &str, from: &str, to: &str) -> DevContract {
    let change = ContractChange {
        reason: "test",
        ..Default::default()
    };
    contracts::transition(store, id, from, to, &change)
        .unwrap()
        .unwrap()
}

#[test]
fn contracts_start_as_drafts_follow_the_transition_table_and_keep_one_writer_per_project() {
    let temp = tempfile::tempdir().unwrap();
    let project_dir = temp.path().join("project");
    std::fs::create_dir(&project_dir).unwrap();
    let store = Store::open(temp.path().join("test.sqlite")).unwrap();
    let project = store.add_project(project_dir.to_str().unwrap()).unwrap();
    store::add_project(&store, &project.id, None).unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,source)
             VALUES('claude','Claude','claude','claude-code-cli','active','test')",
            [],
        )
        .unwrap();

    let roles = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: Some(role("claude", "reviewer-model", None)),
    };
    let first_session =
        store::create_session(&store, &project.id, "第一个会话", &roles, None).unwrap();
    let second_session =
        store::create_session(&store, &project.id, "第二个会话", &roles, None).unwrap();
    assert_eq!(first_session.role_mode, store::ROLE_MODE_TRIPLE);
    assert_eq!(second_session.role_mode, store::ROLE_MODE_TRIPLE);

    // A new contract is a draft, and a draft cannot start a coder directly.
    let allowed_paths = vec!["src-tauri/src/dev_workflow".to_owned()];
    let first_new = NewContract {
        code: "T1",
        title: "契约状态存储层",
        contract_rel_path: ".agents/agentRecord/2026-12-09-demo-T1.md",
        allowed_paths: &allowed_paths,
    };
    let second_new = NewContract {
        code: "T2",
        title: "编排器",
        contract_rel_path: ".agents/agentRecord/2026-12-09-demo-T2.md",
        allowed_paths: &allowed_paths,
    };
    let first = contracts::create_contract(&store, &first_session.id, &first_new, None).unwrap();
    let second = contracts::create_contract(&store, &second_session.id, &second_new, None).unwrap();
    for contract in [&first, &second] {
        assert_eq!(contract.status, contracts::STATUS_DRAFT);
        assert_eq!(contract.rework_count, 0);
        assert_eq!(contract.max_reworks, 2);
    }
    let draft_to_running_error = contracts::transition(
        &store,
        &first.id,
        contracts::STATUS_DRAFT,
        contracts::STATUS_RUNNING_CODER,
        &ContractChange::default(),
    )
    .unwrap_err();
    assert_eq!(draft_to_running_error, "契约状态迁移无效。");

    // While the first contract writes, the second one of the same project cannot.
    advance(
        &store,
        &first.id,
        contracts::STATUS_DRAFT,
        contracts::STATUS_QUEUED_CODER,
    );
    advance(
        &store,
        &first.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
    );
    advance(
        &store,
        &second.id,
        contracts::STATUS_DRAFT,
        contracts::STATUS_QUEUED_CODER,
    );
    let second_writer_error = contracts::transition(
        &store,
        &second.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
        &ContractChange::default(),
    )
    .unwrap_err();
    assert_eq!(second_writer_error, "同一项目已有正在写入的契约。");

    let archive_error = store::update_session(
        &store,
        &project.id,
        &first_session.id,
        &first_session.name,
        true,
    )
    .unwrap_err();
    assert_eq!(archive_error, "请先完成或停止本会话的任务，再归档。");

    // A transition from a status the contract has already left changes nothing,
    // and one that is not in the table is refused.
    let stale_transition = contracts::transition(
        &store,
        &first.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
        &ContractChange::default(),
    )
    .unwrap();
    assert_eq!(stale_transition, None);
    let unlisted_transition_error = contracts::transition(
        &store,
        &first.id,
        contracts::STATUS_RUNNING_CODER,
        contracts::STATUS_APPROVED,
        &ContractChange::default(),
    )
    .unwrap_err();
    assert_eq!(unlisted_transition_error, "契约状态迁移无效。");

    // One review round that asks for changes sends the contract back to the coder.
    advance(
        &store,
        &first.id,
        contracts::STATUS_RUNNING_CODER,
        contracts::STATUS_QUEUED_REVIEWER,
    );
    advance(
        &store,
        &first.id,
        contracts::STATUS_QUEUED_REVIEWER,
        contracts::STATUS_RUNNING_REVIEWER,
    );
    advance(
        &store,
        &first.id,
        contracts::STATUS_RUNNING_REVIEWER,
        contracts::STATUS_CHANGES_REQUESTED,
    );
    let reworked = advance(
        &store,
        &first.id,
        contracts::STATUS_CHANGES_REQUESTED,
        contracts::STATUS_QUEUED_CODER,
    );
    assert_eq!(reworked.rework_count, 1);

    // Creating the contract and each of its six transitions logged one event.
    let logged_statuses: Vec<String> = contracts::list_events(&store, &first.id)
        .unwrap()
        .into_iter()
        .map(|event| event.to_status)
        .collect();
    assert_eq!(
        logged_statuses,
        [
            contracts::STATUS_DRAFT,
            contracts::STATUS_QUEUED_CODER,
            contracts::STATUS_RUNNING_CODER,
            contracts::STATUS_QUEUED_REVIEWER,
            contracts::STATUS_RUNNING_REVIEWER,
            contracts::STATUS_CHANGES_REQUESTED,
            contracts::STATUS_QUEUED_CODER,
        ]
    );

    // A restart interrupts the running contract and leaves the queued one alone.
    advance(
        &store,
        &second.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
    );
    assert_eq!(contracts::interrupt_running(&store).unwrap(), 1);
    let interrupted = contracts::get_contract(&store, &second.id).unwrap();
    assert_eq!(interrupted.status, contracts::STATUS_INTERRUPTED);
    let restart_event = contracts::list_events(&store, &second.id)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(
        restart_event.from_status.as_deref(),
        Some(contracts::STATUS_RUNNING_CODER)
    );
    assert_eq!(restart_event.to_status, contracts::STATUS_INTERRUPTED);
    assert_eq!(restart_event.reason, "restart");
    let still_queued = contracts::get_contract(&store, &first.id).unwrap();
    assert_eq!(still_queued.status, contracts::STATUS_QUEUED_CODER);

    let unknown_status_insert = store.connect().unwrap().execute(
        "INSERT INTO dev_contracts(id,session_id,project_id,code,title,contract_rel_path,status)
         VALUES('ct-unknown-status',?1,?2,'T9','非法状态','.agents/agentRecord/demo-T9.md','paused')",
        rusqlite::params![first_session.id, project.id],
    );
    assert!(unknown_status_insert.is_err());

    // Revising a contract that waits on an objection makes it a draft again,
    // clears the rework count and moves the scan cursor.
    advance(
        &store,
        &first.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
    );
    advance(
        &store,
        &first.id,
        contracts::STATUS_RUNNING_CODER,
        contracts::STATUS_OBJECTION,
    );
    let revised = contracts::revise_contract(&store, &first_session.id, &first_new, Some(7))
        .unwrap()
        .unwrap();
    assert_eq!(revised.status, contracts::STATUS_DRAFT);
    assert_eq!(revised.rework_count, 0);
    let first_scan = contracts::scan_state(&store, &first_session.id).unwrap();
    assert_eq!(first_scan.last_sequence, 7);

    // A running contract is not revised, and its session's cursor stays put.
    advance(
        &store,
        &second.id,
        contracts::STATUS_INTERRUPTED,
        contracts::STATUS_QUEUED_CODER,
    );
    advance(
        &store,
        &second.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
    );
    let running_revision =
        contracts::revise_contract(&store, &second_session.id, &second_new, Some(9)).unwrap();
    assert_eq!(running_revision, None);
    let second_scan = contracts::scan_state(&store, &second_session.id).unwrap();
    assert_eq!(
        second_scan,
        ContractScan {
            last_sequence: 0,
            last_error: None,
        }
    );
}

#[test]
fn reply_blocks_parse_the_last_closed_block_and_reject_truncated_or_invalid_ones() {
    // The contract example sits inside another block, so only the trailing block counts.
    let architect_reply = r#"契约已经写好，摘要如下。

```text
```agentcrew-contract
{"code":"T0","title":"示例","contract_rel_path":"example.md"}
```

请确认后派发。

```agentcrew-contract
{
  "code": " T6 ",
  "title": "结构化块解析",
  "contract_rel_path": ".agents/agentRecord/demo-T6.md",
  "allowed_paths": ["src-tauri/src/dev_workflow/blocks.rs", " src-tauri/src/dev_workflow/mod.rs "]
}
```
"#;
    let contract = blocks::parse_contract(architect_reply).unwrap();
    assert_eq!(
        contract,
        Some(ContractBlock {
            code: "T6".to_owned(),
            title: "结构化块解析".to_owned(),
            contract_rel_path: ".agents/agentRecord/demo-T6.md".to_owned(),
            allowed_paths: vec![
                "src-tauri/src/dev_workflow/blocks.rs".to_owned(),
                "src-tauri/src/dev_workflow/mod.rs".to_owned(),
            ],
        })
    );
    assert_eq!(blocks::parse_coder_result(architect_reply), Ok(None));
    assert_eq!(blocks::parse_review_result(architect_reply), Ok(None));

    let two_coder_results = r#"```agentcrew-coder-result
{"status":"objection","summary":"第一版","objection_reason":"契约缺少接口定义"}
```

修订后重新执行。

```agentcrew-coder-result
{"status":"completed","summary":"已实现并通过验证","objection_reason":"不再适用"}
```
"#;
    assert_eq!(
        blocks::parse_coder_result(two_coder_results),
        Ok(Some(CoderResultBlock {
            status: blocks::CODER_STATUS_COMPLETED.to_owned(),
            summary: "已实现并通过验证".to_owned(),
            objection_reason: None,
        }))
    );

    let objection_without_reason = r#"```agentcrew-coder-result
{"status":"objection","summary":"无法继续"}
```
"#;
    assert_eq!(
        blocks::parse_coder_result(objection_without_reason),
        Err("agentcrew-coder-result 块的字段 objection_reason 无效。".to_owned())
    );

    let unclosed_review_result = r#"审查结论如下。

```agentcrew-review-result
{"verdict":"approved","summary":"通过"}
"#;
    assert_eq!(
        blocks::parse_review_result(unclosed_review_result),
        Err("agentcrew-review-result 块没有结束。".to_owned())
    );

    let unknown_verdict = r#"```agentcrew-review-result
{"verdict":"looks_good","summary":"通过"}
```
"#;
    assert_eq!(
        blocks::parse_review_result(unknown_verdict),
        Err("agentcrew-review-result 块的字段 verdict 无效。".to_owned())
    );

    // Three bytes per character, so the limit falls inside a character.
    let long_summary = "审".repeat(blocks::MAX_SUMMARY_BYTES / 3 + 10);
    let oversized_review_result = format!(
        "```agentcrew-review-result\n{}\n```\n",
        serde_json::json!({ "verdict": "changes_requested", "summary": long_summary })
    );
    let review = blocks::parse_review_result(&oversized_review_result)
        .unwrap()
        .unwrap();
    assert_eq!(review.verdict, blocks::VERDICT_CHANGES_REQUESTED);
    assert_eq!(review.summary, "审".repeat(blocks::MAX_SUMMARY_BYTES / 3));
    assert!(review.summary.len() <= blocks::MAX_SUMMARY_BYTES);
}

/// The outcome a finished turn is expected to lead to.
fn turn_outcome(
    to: &'static str,
    reason: &str,
    last_verdict: Option<&str>,
    note: Option<&str>,
) -> TurnOutcome {
    TurnOutcome {
        to,
        reason: reason.to_owned(),
        last_verdict: last_verdict.map(str::to_owned),
        note: note.map(str::to_owned),
    }
}

#[test]
fn orchestrator_accepts_each_contract_reply_once_judges_finished_turns_and_builds_role_prompts() {
    let temp = tempfile::tempdir().unwrap();
    let project_dir = temp.path().join("project");
    std::fs::create_dir(&project_dir).unwrap();
    let store = Store::open(temp.path().join("test.sqlite")).unwrap();
    let project = store.add_project(project_dir.to_str().unwrap()).unwrap();
    store::add_project(&store, &project.id, None).unwrap();

    let roles = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: None,
    };
    let session = store::create_session(&store, &project.id, "编排会话", &roles, None).unwrap();
    assert_eq!(session.role_mode, store::ROLE_MODE_DUAL);

    // Writes one message and returns its sequence.
    let insert_message = |conversation: &str, message_role: &str, text: &str| -> i64 {
        let connection = store.connect().unwrap();
        connection
            .execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text) VALUES(?1,?2,?3,?4)",
                rusqlite::params![
                    conversation,
                    uuid::Uuid::new_v4().to_string(),
                    message_role,
                    text
                ],
            )
            .unwrap();
        connection.last_insert_rowid()
    };
    let main_is_idle = || Ok(false);
    let main_is_running = || Ok(true);
    let scan = || contracts::scan_state(&store, &session.id).unwrap();
    let contract_count = || {
        contracts::list_contracts(&store, &session.id)
            .unwrap()
            .len()
    };

    // A reply with a contract block becomes one draft, and the cursor moves past it.
    let contract_reply = r#"契约已写好，请确认。

```agentcrew-contract
{"code":"T1","title":"编排器","contract_rel_path":".agents/agentRecord/demo-T1.md","allowed_paths":["src"]}
```
"#;
    let contract_sequence = insert_message(&session.id, "assistant", contract_reply);

    // While the main conversation is still running the reply is left alone.
    let looked_at =
        orchestrator::process_main_replies(&store, &session.id, main_is_running).unwrap();
    assert_eq!(looked_at, 0);
    assert_eq!(scan().last_sequence, 0);
    assert_eq!(contract_count(), 0);

    let looked_at = orchestrator::process_main_replies(&store, &session.id, main_is_idle).unwrap();
    assert_eq!(looked_at, 1);
    let accepted = contracts::list_contracts(&store, &session.id).unwrap();
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].code, "T1");
    assert_eq!(accepted[0].status, contracts::STATUS_DRAFT);
    assert_eq!(
        scan(),
        ContractScan {
            last_sequence: contract_sequence,
            last_error: None,
        }
    );

    // The same reply is not looked at twice.
    let looked_at = orchestrator::process_main_replies(&store, &session.id, main_is_idle).unwrap();
    assert_eq!(looked_at, 0);
    assert_eq!(contract_count(), 1);

    // A truncated block and a path that is not a contract file only leave an error.
    let truncated_reply = "```agentcrew-contract\n{\"code\":\"T2\"";
    let truncated_sequence = insert_message(&session.id, "assistant", truncated_reply);
    orchestrator::process_main_replies(&store, &session.id, main_is_idle).unwrap();
    let after_truncated = scan();
    assert_eq!(after_truncated.last_sequence, truncated_sequence);
    assert_eq!(
        after_truncated.last_error.as_deref(),
        Some("契约块无法解析：agentcrew-contract 块没有结束。")
    );
    assert_eq!(contract_count(), 1);

    let report_path_reply = r#"```agentcrew-contract
{"code":"T2","title":"记录","contract_rel_path":".agents/agentRecord/demo.md"}
```
"#;
    let report_path_sequence = insert_message(&session.id, "assistant", report_path_reply);
    orchestrator::process_main_replies(&store, &session.id, main_is_idle).unwrap();
    let after_report_path = scan();
    assert_eq!(after_report_path.last_sequence, report_path_sequence);
    assert_eq!(
        after_report_path.last_error.as_deref(),
        Some("契约文件路径应指向任务契约文件（…-T<数字>.md）。")
    );
    assert_eq!(contract_count(), 1);

    // The coder judgment table, row by row.
    let coder_reply =
        |block: &str| format!("本轮结束。\n\n```agentcrew-coder-result\n{block}\n```\n");
    let failed = TurnEnd::ProviderStatus("failed".to_owned());
    let completed_reply = coder_reply(r#"{"status":"completed","summary":"已实现"}"#);
    let objection_reply =
        coder_reply(r#"{"status":"objection","summary":"无法继续","objection_reason":"缺接口"}"#);
    let unknown_status_reply = coder_reply(r#"{"status":"done","summary":"已实现"}"#);
    let damaged_coder_reply = "本轮结束。\n\n```agentcrew-coder-result\n{\"status\":";
    for role_mode in [store::ROLE_MODE_DUAL, store::ROLE_MODE_TRIPLE] {
        // Only the single reply of the turn is parsed, as the poll does it.
        let judge = |end: &TurnEnd, reply: Option<&str>| {
            let reply = TurnReply::from_reply(reply, blocks::parse_coder_result);
            coder_turn_outcome(role_mode, end, &reply)
        };
        assert_eq!(
            judge(&failed, None),
            turn_outcome(contracts::STATUS_INTERRUPTED, "provider_failed", None, None)
        );
        assert_eq!(
            judge(&TurnEnd::Unknown, None),
            turn_outcome(
                contracts::STATUS_INTERRUPTED,
                "provider_status_unknown",
                None,
                None
            )
        );
        assert_eq!(
            judge(&TurnEnd::Completed, None),
            turn_outcome(contracts::STATUS_INTERRUPTED, "no_reply", None, None)
        );
        assert_eq!(
            judge(&TurnEnd::Completed, Some("做完了，没有结果块。")),
            turn_outcome(
                contracts::STATUS_ESCALATED,
                "coder_result_missing",
                None,
                None
            )
        );
        for invalid_reply in [unknown_status_reply.as_str(), damaged_coder_reply] {
            assert_eq!(
                judge(&TurnEnd::Completed, Some(invalid_reply)),
                turn_outcome(
                    contracts::STATUS_ESCALATED,
                    "coder_result_invalid",
                    None,
                    None
                )
            );
        }
        assert_eq!(
            judge(&TurnEnd::Completed, Some(&objection_reply)),
            turn_outcome(
                contracts::STATUS_OBJECTION,
                "objection",
                Some(blocks::CODER_STATUS_OBJECTION),
                Some("缺接口")
            )
        );

        // Only a triple session has a reviewer turn to queue.
        let after_completed = if role_mode == store::ROLE_MODE_TRIPLE {
            contracts::STATUS_QUEUED_REVIEWER
        } else {
            contracts::STATUS_COMPLETED
        };
        assert_eq!(
            judge(&TurnEnd::Completed, Some(&completed_reply)),
            turn_outcome(
                after_completed,
                "coder_completed",
                Some(blocks::CODER_STATUS_COMPLETED),
                None
            )
        );
    }

    // The reviewer judgment table, row by row.
    let review_reply = |verdict: &str| {
        format!(
            "审查结束。\n\n```agentcrew-review-result\n{{\"verdict\":\"{verdict}\",\"summary\":\"依据\"}}\n```\n"
        )
    };
    let damaged_review_reply = "审查结束。\n\n```agentcrew-review-result\n{\"verdict\":";
    let judge_review = |end: &TurnEnd, reply: Option<&str>| {
        let reply = TurnReply::from_reply(reply, blocks::parse_review_result);
        review_turn_outcome(end, &reply)
    };
    let cancelled = TurnEnd::ProviderStatus("cancelled".to_owned());
    assert_eq!(
        judge_review(&cancelled, None),
        turn_outcome(
            contracts::STATUS_INTERRUPTED,
            "provider_cancelled",
            None,
            None
        )
    );
    assert_eq!(
        judge_review(&TurnEnd::Unknown, None),
        turn_outcome(
            contracts::STATUS_INTERRUPTED,
            "provider_status_unknown",
            None,
            None
        )
    );
    assert_eq!(
        judge_review(&TurnEnd::Completed, None),
        turn_outcome(contracts::STATUS_INTERRUPTED, "no_reply", None, None)
    );
    assert_eq!(
        judge_review(&TurnEnd::Completed, Some("看过了，没有结果块。")),
        turn_outcome(
            contracts::STATUS_ESCALATED,
            "review_result_missing",
            None,
            None
        )
    );
    let unknown_verdict_reply = review_reply("looks_good");
    for invalid_reply in [unknown_verdict_reply.as_str(), damaged_review_reply] {
        assert_eq!(
            judge_review(&TurnEnd::Completed, Some(invalid_reply)),
            turn_outcome(
                contracts::STATUS_ESCALATED,
                "review_result_invalid",
                None,
                None
            )
        );
    }
    for (verdict, to, reason) in [
        (
            blocks::VERDICT_APPROVED,
            contracts::STATUS_APPROVED,
            "review_approved",
        ),
        (
            blocks::VERDICT_CHANGES_REQUESTED,
            contracts::STATUS_CHANGES_REQUESTED,
            "review_changes_requested",
        ),
        (
            blocks::VERDICT_EVIDENCE_INSUFFICIENT,
            contracts::STATUS_ESCALATED,
            "evidence_insufficient",
        ),
    ] {
        assert_eq!(
            judge_review(&TurnEnd::Completed, Some(&review_reply(verdict))),
            turn_outcome(to, reason, Some(verdict), None)
        );
    }

    // Only replies after the start of the turn count, and a blank one is skipped.
    let coder_conversation = "dev-coder-smoke";
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO conversations(id,workspace_path) VALUES(?1,?2)",
            rusqlite::params![coder_conversation, project.primary_root],
        )
        .unwrap();
    let previous_turn_sequence = insert_message(coder_conversation, "assistant", "上一轮的回复");
    insert_message(coder_conversation, "user", "返工提示词");
    let this_turn_sequence = insert_message(coder_conversation, "assistant", "本轮的回复");
    insert_message(coder_conversation, "assistant", "  \n");
    assert_eq!(
        orchestrator::last_turn_reply(&store, coder_conversation, previous_turn_sequence).unwrap(),
        Some("本轮的回复".to_owned())
    );
    assert_eq!(
        orchestrator::last_turn_reply(&store, coder_conversation, this_turn_sequence).unwrap(),
        None
    );

    // An interrupted contract whose coder conversation is still active keeps
    // the project busy, so no other coder starts in the same directory.
    let contract_id = &accepted[0].id;
    advance(
        &store,
        contract_id,
        contracts::STATUS_DRAFT,
        contracts::STATUS_QUEUED_CODER,
    );
    let claim = ContractChange {
        reason: "test",
        coder_conversation_id: Some(coder_conversation),
        ..Default::default()
    };
    contracts::transition(
        &store,
        contract_id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
        &claim,
    )
    .unwrap()
    .unwrap();
    let interrupted = advance(
        &store,
        contract_id,
        contracts::STATUS_RUNNING_CODER,
        contracts::STATUS_INTERRUPTED,
    );
    assert_eq!(
        interrupted.coder_conversation_id.as_deref(),
        Some(coder_conversation)
    );

    let is_project_busy = || orchestrator::is_project_busy(&store, &project.id).unwrap();
    let set_coder_session_status = |status: &str| {
        store
            .connect()
            .unwrap()
            .execute(
                "INSERT INTO deepseek_sessions(conversation_id,thread_id,model,runtime_version,workspace_path,status)
                 VALUES(?1,'coder-thread','coder-model','test',?2,?3)
                 ON CONFLICT(conversation_id) DO UPDATE SET status=excluded.status",
                rusqlite::params![coder_conversation, project.primary_root, status],
            )
            .unwrap();
    };
    assert!(!is_project_busy());
    set_coder_session_status("running");
    assert!(is_project_busy());
    set_coder_session_status("cancelled");
    assert!(!is_project_busy());

    // A built-in deepseek conversation needs the binding row the launch writes
    // before claiming a turn; a built-in codex conversation needs none.
    let deepseek_conversation = "dev-coder-builtin";
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO conversations(id,workspace_path) VALUES(?1,?2)",
            rusqlite::params![deepseek_conversation, project.primary_root],
        )
        .unwrap();
    assert_eq!(
        agents::logical_identity(&store, deepseek_conversation).unwrap(),
        None
    );
    orchestrator::bind_builtin_agent(
        &store,
        "deepseek",
        deepseek_conversation,
        &project.primary_root,
    )
    .unwrap();
    assert_eq!(
        agents::logical_identity(&store, deepseek_conversation).unwrap(),
        Some(("deepseek".to_owned(), deepseek_conversation.to_owned()))
    );
    assert_eq!(
        agents::binding(&store, "codex", coder_conversation).unwrap(),
        coder_conversation
    );

    // A contract reply is checked for field errors before the write, so a field
    // error can be told apart from a storage error and refused for good.
    let contract_rel_path = ".agents/agentRecord/demo-T1.md";
    assert_eq!(
        contracts::validate_contract(&NewContract {
            code: "T1",
            title: "编排器",
            contract_rel_path,
            allowed_paths: &[],
        }),
        Ok(())
    );
    for new in [
        NewContract {
            code: "T12345",
            title: "编排器",
            contract_rel_path,
            allowed_paths: &[],
        },
        NewContract {
            code: "T1",
            title: "  ",
            contract_rel_path,
            allowed_paths: &[],
        },
        NewContract {
            code: "T1",
            title: "编排器",
            contract_rel_path: "src/main.rs",
            allowed_paths: &[],
        },
    ] {
        assert!(contracts::validate_contract(&new).is_err());
    }

    // The standard tier points the reviewer at two skills, never at the coordinator.
    let scanned = scan_project(&project_dir).unwrap();
    let config = default_config(&project.name, "standard", &scanned).unwrap();
    let skills = role_skill_paths(&config);
    let skill_path = |suffix: &str| format!(".agents/skills/{}-{suffix}/SKILL.md", config.project);
    assert_eq!(skills.coder, skill_path("coder"));
    assert_eq!(
        skills.reviewer,
        [
            skill_path("code-review"),
            skill_path("behavior-verification")
        ]
    );

    let contract_path = "/work/project/.agentcrew/workflow/.agents/agentRecord/demo-T1.md";
    let coder_skill = format!("/work/project/.agentcrew/workflow/{}", skills.coder);
    let reviewer_skills: Vec<String> = skills
        .reviewer
        .iter()
        .map(|skill| format!("/work/project/.agentcrew/workflow/{skill}"))
        .collect();
    let first_prompt = coder_first_prompt(contract_path, &coder_skill);
    let rework_prompt = coder_rework_prompt(contract_path, &coder_skill, 2, "请补上错误处理。");
    let review_prompt = reviewer_prompt(contract_path, &reviewer_skills, "已实现并通过验证");
    for prompt in [&first_prompt, &rework_prompt, &review_prompt] {
        assert!(prompt.contains(contract_path));
        assert!(prompt.contains("````"));
        assert!(prompt.contains("块放在回复的最后"));
        assert!(prompt.contains("不要出现重复字段"));
    }
    for prompt in [&first_prompt, &rework_prompt] {
        assert!(prompt.contains(&coder_skill));
        assert!(prompt.contains(blocks::CODER_RESULT_BLOCK));
        // The example sits in a four-backtick fence, so it is not read as a result.
        assert_eq!(blocks::parse_coder_result(prompt), Ok(None));
    }
    assert!(rework_prompt.contains("第 2 轮返工"));
    assert!(rework_prompt.contains("请补上错误处理。"));
    for reviewer_skill in &reviewer_skills {
        assert!(review_prompt.contains(reviewer_skill));
    }
    assert!(review_prompt.contains(blocks::REVIEW_RESULT_BLOCK));
    assert!(review_prompt.contains("已实现并通过验证"));
    assert!(review_prompt.contains("不修改任何文件"));
    assert_eq!(blocks::parse_review_result(&review_prompt), Ok(None));

    // Control characters go, line feeds and tabs stay, and a cut falls between characters.
    assert_eq!(
        prompt_text("a\u{0}b\u{1b}[31mc\u{7f}\n\td", 64),
        "ab[31mc\n\td"
    );
    assert_eq!(prompt_text(&"审".repeat(10), 10), "审审…");
}

#[test]
fn snapshot_blocks_out_of_scope_coder_edits_and_restores_only_violating_files() {
    let temp = tempfile::tempdir().unwrap();
    let project_dir = temp.path().join("project");
    std::fs::create_dir_all(project_dir.join("src")).unwrap();
    let root = project_dir.to_str().unwrap();

    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&project_dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
    };
    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(
        project_dir.join("src/allowed.rs"),
        "fn allowed() -> u32 { 1 }\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.join("src/forbidden.rs"),
        "fn forbidden() -> u32 { 1 }\n",
    )
    .unwrap();
    std::fs::write(project_dir.join("README.md"), "# Demo\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    // User has an uncommitted edit before the coder turn starts.
    std::fs::write(
        project_dir.join("README.md"),
        "# Demo (user uncommitted edit)\n",
    )
    .unwrap();

    let store = Store::open(temp.path().join("test.sqlite")).unwrap();
    let project = store.add_project(root).unwrap();
    store::add_project(&store, &project.id, None).unwrap();
    let roles = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: None,
    };
    let session = store::create_session(&store, &project.id, "阻断测试会话", &roles, None).unwrap();

    let allowed_paths = vec!["src/allowed.rs".to_owned()];
    let created = contracts::create_contract(
        &store,
        &session.id,
        &NewContract {
            code: "T1",
            title: "越界阻断",
            contract_rel_path: ".agents/agentRecord/2026-12-10-demo-T1.md",
            allowed_paths: &allowed_paths,
        },
        None,
    )
    .unwrap();
    advance(
        &store,
        &created.id,
        contracts::STATUS_DRAFT,
        contracts::STATUS_QUEUED_CODER,
    );

    // Before the coder turn starts, capture the workspace tree snapshot.
    let baseline_tree = snapshot::get_tree(root).unwrap();
    let running = contracts::transition(
        &store,
        &created.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
        &ContractChange {
            reason: "launch",
            baseline_tree: Some(&baseline_tree),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();

    // Coder modifies an allowed file, modifies a forbidden file, and adds an unallowed file.
    std::fs::write(
        project_dir.join("src/allowed.rs"),
        "fn allowed() -> u32 { 2 }\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.join("src/forbidden.rs"),
        "fn forbidden() -> u32 { 99 }\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.join("src/extra.rs"),
        "pub const EXTRA: bool = true;\n",
    )
    .unwrap();

    let completed_reply =
        "本轮结束。\n\n```agentcrew-coder-result\n{\"status\":\"completed\",\"summary\":\"完成\"}\n```\n";
    let reply = TurnReply::from_reply(Some(completed_reply), blocks::parse_coder_result);
    let outcome = coder_turn_outcome(&session.role_mode, &TurnEnd::Completed, &reply);
    assert_eq!(outcome.to, contracts::STATUS_COMPLETED);

    // Orchestrator checks the snapshot after the turn and blocks the contract.
    orchestrator::finish_completed_turn(&store, &running, root, true, outcome).unwrap();
    let blocked = contracts::get_contract(&store, &created.id).unwrap();
    assert_eq!(blocked.status, contracts::STATUS_BLOCKED);
    assert_eq!(
        blocked.violations,
        vec!["src/extra.rs".to_owned(), "src/forbidden.rs".to_owned()]
    );
    assert!(blocked.latest_tree.is_some());
    assert!(!contracts::has_pending_contract(&store, &session.id).unwrap());
    let last_event = contracts::list_events(&store, &created.id)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(last_event.to_status, contracts::STATUS_BLOCKED);
    assert_eq!(last_event.reason, snapshot::REASON_CODER_OUT_OF_SCOPE);

    // Selective restoration reverts only the violating files, preserving both
    // the allowed coder edit and the user's pre-existing uncommitted edit.
    let latest_tree = blocked.latest_tree.as_deref().unwrap();
    let report =
        snapshot::restore_files(root, &baseline_tree, latest_tree, &blocked.violations).unwrap();
    assert_eq!(
        report,
        RestoreReport {
            restored: vec!["src/extra.rs".to_owned(), "src/forbidden.rs".to_owned()],
            conflicted: Vec::new(),
        }
    );
    assert!(!project_dir.join("src/extra.rs").exists());
    assert_eq!(
        std::fs::read_to_string(project_dir.join("src/forbidden.rs")).unwrap(),
        "fn forbidden() -> u32 { 1 }\n"
    );
    assert_eq!(
        std::fs::read_to_string(project_dir.join("src/allowed.rs")).unwrap(),
        "fn allowed() -> u32 { 2 }\n"
    );
    assert_eq!(
        std::fs::read_to_string(project_dir.join("README.md")).unwrap(),
        "# Demo (user uncommitted edit)\n"
    );
}

#[test]
fn test_coder_run_blocks_main_session_and_group_writes() {
    let temp = tempfile::tempdir().unwrap();
    let project_dir = temp.path().join("project");
    let other_dir = temp.path().join("other-project");
    std::fs::create_dir(&project_dir).unwrap();
    std::fs::create_dir(&other_dir).unwrap();

    let store = Store::open(temp.path().join("test.sqlite")).unwrap();
    let project = store.add_project(project_dir.to_str().unwrap()).unwrap();
    let other_project = store.add_project(other_dir.to_str().unwrap()).unwrap();
    store::add_project(&store, &project.id, None).unwrap();
    store::add_project(&store, &other_project.id, None).unwrap();

    let roles = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: None,
    };
    let dev_session =
        store::create_session(&store, &project.id, "开发主会话", &roles, None).unwrap();
    let archived_dev_session =
        store::create_session(&store, &project.id, "已归档开发会话", &roles, None).unwrap();
    store::update_session(
        &store,
        &project.id,
        &archived_dev_session.id,
        &archived_dev_session.name,
        true,
    )
    .unwrap();

    let plain_project_session = store
        .create_project_session(&project.id, "普通项目会话")
        .unwrap();
    let bound_group = store
        .create_group_in(
            "项目群聊",
            vec!["codex".into(), "deepseek".into()],
            Some(project.id.clone()),
            &temp.path().join("groups"),
        )
        .unwrap();
    let bound_group_session = store
        .create_group_session(&bound_group.id, "项目群子会话")
        .unwrap();
    let unbound_group = store
        .create_group_in(
            "未绑定群聊",
            vec!["codex".into()],
            None,
            &temp.path().join("groups"),
        )
        .unwrap();
    let other_project_group = store
        .create_group_in(
            "其他项目群聊",
            vec!["codex".into()],
            Some(other_project.id.clone()),
            &temp.path().join("groups"),
        )
        .unwrap();

    // Archived dev session writes are always rejected, whether with or without project_id.
    let archived_err = crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&project.id),
        Some(&archived_dev_session.id),
    )
    .unwrap_err();
    assert!(archived_err.contains("已归档"));
    let archived_without_project_err = crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        None,
        Some(&archived_dev_session.id),
    )
    .unwrap_err();
    assert!(archived_without_project_err.contains("已归档"));

    // Cross-project binding mismatch is rejected.
    let mismatch_err = crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&other_project.id),
        Some(&dev_session.id),
    )
    .unwrap_err();
    assert!(mismatch_err.contains("不属于当前项目"));

    // Before coder runs, project is not busy and writes pass the guard.
    assert!(!contracts::is_project_busy(&store, &project.id));
    assert!(crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&project.id),
        Some(&dev_session.id),
    )
    .is_ok());
    assert!(crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&project.id),
        Some(&plain_project_session.id),
    )
    .is_ok());
    assert!(crate::agent_commands::check_agent_group_send_guard(&store, &bound_group.id).is_ok());

    // Transition a contract to `running_coder`.
    let allowed_paths = vec!["src".to_owned()];
    let contract = contracts::create_contract(
        &store,
        &dev_session.id,
        &NewContract {
            code: "T1",
            title: "运行时写阻断",
            contract_rel_path: ".agents/agentRecord/2026-12-10-demo-T1.md",
            allowed_paths: &allowed_paths,
        },
        None,
    )
    .unwrap();
    advance(
        &store,
        &contract.id,
        contracts::STATUS_DRAFT,
        contracts::STATUS_QUEUED_CODER,
    );
    advance(
        &store,
        &contract.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
    );
    assert!(contracts::is_project_busy(&store, &project.id));
    assert!(!contracts::is_project_busy(&store, &other_project.id));

    let assert_blocked_json = |err: &str| {
        let parsed: serde_json::Value = serde_json::from_str(err).unwrap();
        assert_eq!(parsed["status"], "blocked");
        assert_eq!(parsed["blocked"], true);
        assert_eq!(parsed["project_id"], project.id);
        assert!(parsed["reason"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(parsed["suggested_command"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
    };

    // Concurrent writes to the dev main session (with or without explicit project_id),
    // default project session, plain project session, bound group, and bound group sub-session
    // are all blocked with structured JSON.
    let main_err = crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&project.id),
        Some(&dev_session.id),
    )
    .unwrap_err();
    assert_blocked_json(&main_err);

    let main_no_pid_err =
        crate::agent_commands::check_agent_send_guard(&store, "codex", None, Some(&dev_session.id))
            .unwrap_err();
    assert_blocked_json(&main_no_pid_err);

    let default_proj_err =
        crate::agent_commands::check_agent_send_guard(&store, "codex", Some(&project.id), None)
            .unwrap_err();
    assert_blocked_json(&default_proj_err);

    let plain_proj_err = crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&project.id),
        Some(&plain_project_session.id),
    )
    .unwrap_err();
    assert_blocked_json(&plain_proj_err);

    let group_err =
        crate::agent_commands::check_agent_group_send_guard(&store, &bound_group.id).unwrap_err();
    assert_blocked_json(&group_err);

    let group_sub_err =
        crate::agent_commands::check_agent_group_send_guard(&store, &bound_group_session.id)
            .unwrap_err();
    assert_blocked_json(&group_sub_err);

    // Unbound groups and other projects remain unaffected.
    assert!(crate::agent_commands::check_agent_group_send_guard(&store, &unbound_group.id).is_ok());
    assert!(
        crate::agent_commands::check_agent_group_send_guard(&store, &other_project_group.id)
            .is_ok()
    );
    assert!(crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&other_project.id),
        None,
    )
    .is_ok());

    // Once the coder finishes, writes to the project and bound group are unblocked.
    advance(
        &store,
        &contract.id,
        contracts::STATUS_RUNNING_CODER,
        contracts::STATUS_COMPLETED,
    );
    assert!(!contracts::is_project_busy(&store, &project.id));
    assert!(crate::agent_commands::check_agent_send_guard(
        &store,
        "codex",
        Some(&project.id),
        Some(&dev_session.id),
    )
    .is_ok());
    assert!(crate::agent_commands::check_agent_group_send_guard(&store, &bound_group.id).is_ok());
}

#[test]
fn retry_interrupted_contract_restores_previous_coder_or_reviewer_queue_stage() {
    let temp = tempfile::tempdir().unwrap();
    let project_dir = temp.path().join("project");
    std::fs::create_dir(&project_dir).unwrap();
    let store = Store::open(temp.path().join("test.sqlite")).unwrap();
    let project = store.add_project(project_dir.to_str().unwrap()).unwrap();
    store::add_project(&store, &project.id, None).unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,source)
             VALUES('claude','Claude','claude','claude-code-cli','active','test')",
            [],
        )
        .unwrap();

    let roles = DevSessionRoles {
        architect: role("codex", "architect-model", None),
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: Some(role("claude", "reviewer-model", None)),
    };
    let dev_session =
        store::create_session(&store, &project.id, "三角色重试会话", &roles, None).unwrap();
    let allowed_paths = vec!["src".to_owned()];
    let contract = contracts::create_contract(
        &store,
        &dev_session.id,
        &NewContract {
            code: "T1",
            title: "中断重试测试",
            contract_rel_path: ".agents/agentRecord/2026-12-10-retry-T1.md",
            allowed_paths: &allowed_paths,
        },
        None,
    )
    .unwrap();

    // Non-interrupted contract cannot be retried.
    assert!(contracts::retry_interrupted_contract(&store, &contract.id).is_err());

    // Case 1: interrupted from running_coder -> returns to queued_coder.
    advance(
        &store,
        &contract.id,
        contracts::STATUS_DRAFT,
        contracts::STATUS_QUEUED_CODER,
    );
    advance(
        &store,
        &contract.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
    );
    advance(
        &store,
        &contract.id,
        contracts::STATUS_RUNNING_CODER,
        contracts::STATUS_INTERRUPTED,
    );
    let retried_coder = contracts::retry_interrupted_contract(&store, &contract.id).unwrap();
    assert_eq!(retried_coder.status, contracts::STATUS_QUEUED_CODER);

    // Case 2: interrupted from running_reviewer -> returns to queued_reviewer.
    advance(
        &store,
        &contract.id,
        contracts::STATUS_QUEUED_CODER,
        contracts::STATUS_RUNNING_CODER,
    );
    advance(
        &store,
        &contract.id,
        contracts::STATUS_RUNNING_CODER,
        contracts::STATUS_QUEUED_REVIEWER,
    );
    advance(
        &store,
        &contract.id,
        contracts::STATUS_QUEUED_REVIEWER,
        contracts::STATUS_RUNNING_REVIEWER,
    );
    advance(
        &store,
        &contract.id,
        contracts::STATUS_RUNNING_REVIEWER,
        contracts::STATUS_INTERRUPTED,
    );
    let retried_reviewer = contracts::retry_interrupted_contract(&store, &contract.id).unwrap();
    assert_eq!(retried_reviewer.status, contracts::STATUS_QUEUED_REVIEWER);
}
