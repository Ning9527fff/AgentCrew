use super::archive::{archive_project, restore_project};
use super::config::{default_config, DomainCheck, HighRiskArea, WorkflowConfig, WorkflowLanguage};
use super::materialize::materialize;
use super::render::render_workflow;
use super::scan::scan_project;
use super::store::{self, DevSessionRoles, RoleBinding};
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
    assert_eq!(schema_version, 36);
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
        coder: Some(role("deepseek", "coder-model", None)),
        reviewer: Some(role("claude", "reviewer-model", None)),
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
