use super::*;
use std::{cell::RefCell, collections::BTreeMap};

#[derive(Default)]
struct Providers {
    sessions: RefCell<BTreeMap<String, Value>>,
    starts: RefCell<Vec<String>>,
    stops: RefCell<Vec<String>>,
}

impl Providers {
    fn snapshot(&self, task: &Task) -> Result<Value, String> {
        Ok(self.sessions.borrow().get(&task.current_agent).cloned().unwrap_or(Value::Null))
    }
    fn send(&self, store: &Store, task: &Task, prompt: &str) -> Result<(), String> {
        assert!(!self.snapshot(task)?["status"].as_str().is_some_and(codex::active));
        self.starts.borrow_mut().push(task.current_agent.clone());
        self.sessions.borrow_mut().insert(task.current_agent.clone(), json!({"thread_id":format!("thread-{}",task.current_agent),"turn_id":uuid::Uuid::new_v4().to_string(),"status":"running"}));
        store.connect()?.execute("INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'assignment',?3,?4)",params![task.conversation_id,uuid::Uuid::new_v4().to_string(),prompt,task.current_agent]).unwrap();
        Ok(())
    }
    fn cancel(&self, task: &Task) -> Result<(), String> {
        self.stops.borrow_mut().push(task.current_agent.clone());
        if let Some(session) = self.sessions.borrow_mut().get_mut(&task.current_agent) { session["status"] = json!("cancelled"); }
        Ok(())
    }
    fn tick(&self, store: &Store) -> bool {
        tick_with(store,"task",&|t|self.snapshot(t),&|t,p|self.send(store,t,p),&|t|self.cancel(t)).unwrap()
    }
    fn finish(&self, store: &Store, group: &str, agent: &str, text: &str) {
        store.connect().unwrap().execute("INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'assistant',?3,?4)",params![group,uuid::Uuid::new_v4().to_string(),text,agent]).unwrap();
        self.sessions.borrow_mut().get_mut(agent).unwrap()["status"] = json!("completed");
    }
}

fn fixture() -> (tempfile::TempDir, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("test.sqlite")).unwrap();
    let group = store.create_group_in("parallel",vec!["codex".into(),"deepseek".into()],None,&dir.path().join("groups")).unwrap();
    store.connect().unwrap().execute("INSERT INTO group_tasks(id,conversation_id,objective,status,current_agent,codex_model,deepseek_model,pending_prompt,max_turns) VALUES('task',?1,'parallel','running','codex','model','model','',?2)",params![&group.id, dispatch::DEFAULT_DISCUSSION_ROUNDS]).unwrap();
    for agent in ["codex","deepseek"] {
        store.connect().unwrap().execute("INSERT INTO group_task_members(task_id,agent) VALUES('task',?1)",[agent]).unwrap();
        enqueue(&store,agent,"first");
    }
    (dir,store,group.id)
}

fn enqueue(store: &Store, agent: &str, message: &str) {
    store.connect().unwrap().execute("INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task',?1,?2,'model','user request')",params![message,agent]).unwrap();
}

#[test]
fn recipient_selection_broadcasts_by_default_and_respects_explicit_mentions() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("test.sqlite")).unwrap();
    store
        .connect()
        .unwrap()
        .execute_batch(
            "INSERT OR IGNORE INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source)
             VALUES('gemini','Gemini','gemini','gemini-cli-acp','active','ready',1,'auto'),
                   ('claude','Claude Code','claude','claude-code-cli','active','ready',1,'auto'),
                   ('antigravity','Antigravity','antigravity','antigravity-acp','active','ready',1,'auto'),
                   ('trae','Trae','trae','trae-agent','active','ready',1,'auto');",
        )
        .unwrap();
    let cases: Value = serde_json::from_str(include_str!("../../../tests/fixtures/group-routing.json")).unwrap();
    for (idx, case) in cases.as_array().unwrap().iter().enumerate() {
        let members: Vec<String> = serde_json::from_value(case["members"].clone()).unwrap();
        let group = store
            .create_group_in(
                &format!("routing-{idx}"),
                members,
                None,
                &dir.path().join("groups"),
            )
            .unwrap();
        let actual = message_recipients_with(&store, &group.id, case["text"].as_str().unwrap()).unwrap();
        assert_eq!(json!(actual), case["expected"], "{}", case["text"]);
    }
}

#[test]
fn unaddressed_request_starts_both_and_single_mention_cannot_wake_the_other() {
    for text in ["你们协调完成这个任务", "请 @DeepSeek 独立处理"] {
        let (_dir,store,group) = fixture();
        store.connect().unwrap().execute("DELETE FROM group_task_inputs",[]).unwrap();
        let recipients = message_recipients(text,&store.group(&group).unwrap().members);
        for agent in &recipients { enqueue(&store,agent,"request"); }
        store.connect().unwrap().execute("UPDATE group_task_inputs SET text=?1",[text]).unwrap();
        let providers = Providers::default();
        assert!(providers.tick(&store));
        assert_eq!(*providers.starts.borrow(),recipients);
        let current = member_task(&store,"task","deepseek").unwrap();
        if recipients.len() == 1 {
            assert!(current.pending_prompt.contains("正文中普通 @ 不会唤醒对方"));
            providers.finish(&store,&group,"deepseek","@Codex 请继续");
            assert!(!providers.tick(&store));
            assert_eq!(*providers.starts.borrow(),["deepseek"]);
            assert_eq!(latest(&store,&group).unwrap().unwrap().queued_count,0);
        } else {
            assert!(current.pending_prompt.contains("已同时投递给群内所有成员"));
            assert!(latest(&store,&group).unwrap().unwrap().members.iter().all(|member|member.status == "running"));
        }
    }
}

#[test]
fn both_members_launch_before_either_finishes_and_archive_independently() {
    let (_dir,store,group) = fixture();
    let providers = Providers::default();
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(),["codex","deepseek"]);
    let current = latest(&store,&group).unwrap().unwrap();
    assert!(current.members.iter().all(|m|m.status == "running"));
    assert_eq!(current.turn_count,2);
    assert_eq!(current.queued_count,0);
    providers.finish(&store,&group,"codex","codex done");
    assert!(providers.tick(&store));
    assert_eq!(member_task(&store,"task","codex").unwrap().status,"completed");
    assert_eq!(member_task(&store,"task","deepseek").unwrap().status,"running");
    let data = task_results::result(&store,&group,"task").unwrap();
    assert_eq!(data["steps"][0]["status"],"completed");
    assert_eq!(data["steps"][1]["status"],"running");
    assert_eq!(data["steps"][0]["messages"][0]["text"],"codex done");
    providers.finish(&store,&group,"deepseek","deepseek done");
    assert!(!providers.tick(&store));
    assert_eq!(task(&store,"task").unwrap().status,"idle");
    let data = task_results::result(&store,&group,"task").unwrap();
    assert_eq!(data["steps"][1]["messages"][0]["text"],"deepseek done");
}

#[test]
fn a_member_can_take_its_next_message_while_the_other_is_still_running() {
    let (_dir,store,group) = fixture();
    let providers = Providers::default();
    providers.tick(&store);
    enqueue(&store,"codex","second");
    enqueue(&store,"deepseek","second");
    assert!(providers.tick(&store));
    assert_eq!(providers.starts.borrow().len(),2);
    providers.finish(&store,&group,"deepseek","first done");
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(),["codex","deepseek","deepseek"]);
    assert_eq!(member_task(&store,"task","codex").unwrap().queued_count,0);
    assert_eq!(latest(&store,&group).unwrap().unwrap().queued_count,1);
}

#[test]
fn failure_of_one_member_does_not_stop_the_other() {
    let (_dir,store,group) = fixture();
    let providers = Providers::default();
    providers.tick(&store);
    providers.sessions.borrow_mut().get_mut("codex").unwrap()["status"] = json!("interrupted");
    assert!(providers.tick(&store));
    assert_eq!(member_task(&store,"task","codex").unwrap().status,"blocked");
    assert_eq!(member_task(&store,"task","deepseek").unwrap().status,"running");
    providers.finish(&store,&group,"deepseek","done");
    assert!(!providers.tick(&store));
    assert_eq!(task(&store,"task").unwrap().status,"blocked");
}

#[test]
fn handoff_waits_only_for_its_recipient_and_does_not_duplicate() {
    let (_dir,store,group) = fixture();
    let providers = Providers::default();
    providers.tick(&store);
    providers.finish(&store,&group,"codex","@DeepSeek please review");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(providers.starts.borrow().len(),2);
    assert_eq!(latest(&store,&group).unwrap().unwrap().queued_count,1);
    providers.finish(&store,&group,"deepseek","first done");
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(),["codex","deepseek","deepseek"]);
    let data = task_results::result(&store,&group,"task").unwrap();
    assert_eq!(data["inputs"].as_array().unwrap().len(),2);
    assert_eq!(data["steps"][2]["source_agent"],"codex");
    let mut current = member_task(&store,"task","deepseek").unwrap();
    let resume_prompt = build_prompt(&store,&current,&task_results::capture(&store.conversation_root(&group).unwrap())).unwrap();
    assert!(resume_prompt.contains("延续当前会话"));
    assert!(resume_prompt.contains("please review"));
    current.thread_id = None;
    let prompt = build_prompt(&store,&current,&task_results::capture(&store.conversation_root(&group).unwrap())).unwrap();
    let owner_section = prompt.split("本次用户亲自发送的新消息").nth(1).unwrap().split("本轮投递内容").next().unwrap();
    assert!(!owner_section.contains("please review"));
    assert!(!prompt.contains("DeepSeek 当前不能用终端"));
    assert!(prompt.contains("问候、闲聊、询问是否在线时只简短回应"));
    assert!(prompt.contains("不预设哪位只能写文件"));
}

#[test]
fn quoted_history_does_not_dispatch_a_second_reply() {
    let (_dir,store,group) = fixture();
    let providers = Providers::default();
    providers.tick(&store);
    providers.finish(&store,&group,"deepseek","最初那句「@Codex @DeepSeek 你们俩在不？」是打招呼，没有新任务。");
    providers.finish(&store,&group,"codex","你刚才说了两次「你们好」。");
    assert!(!providers.tick(&store));
    assert_eq!(*providers.starts.borrow(),["codex","deepseek"]);
    assert_eq!(latest(&store,&group).unwrap().unwrap().queued_count,0);
    for text in ["「@Codex」", "『@Codex』", "“@Codex”", "‘@Codex’", "\"@Codex\"", "'@Codex'", "`@Codex`"] {
        assert!(mentions(text).is_empty(),"{text}");
    }
    assert_eq!(mentions("历史「@DeepSeek 你好」。@Codex 请检查实际文件。"),["codex"]);
}

#[test]
fn pause_allows_completion_but_delays_new_starts_and_stop_cancels_both() {
    let (_dir,store,group) = fixture();
    let providers = Providers::default();
    providers.tick(&store);
    enqueue(&store,"codex","second");
    change(&store,&task(&store,"task").unwrap(),"paused","paused").unwrap();
    providers.finish(&store,&group,"codex","done");
    assert!(providers.tick(&store));
    assert_eq!(providers.starts.borrow().len(),2);
    change(&store,&task(&store,"task").unwrap(),"running","resume").unwrap();
    assert!(providers.tick(&store));
    assert_eq!(providers.starts.borrow().len(),3);
    enqueue(&store,"deepseek","second");
    change(&store,&task(&store,"task").unwrap(),"cancelling","stop").unwrap();
    stop_members_with(&store,"task",&|t|providers.cancel(t)).unwrap();
    change(&store,&task(&store,"task").unwrap(),"cancelled","stopped").unwrap();
    assert_eq!(*providers.stops.borrow(),["codex","deepseek"]);
    assert!(!providers.tick(&store));
    assert_eq!(latest(&store,&group).unwrap().unwrap().queued_count,0);
    assert!(latest(&store,&group).unwrap().unwrap().members.iter().all(|m|m.status == "cancelled"));
}

#[test]
fn a_failed_cancel_still_attempts_the_other_member_and_recovery_clears_both() {
    let (_dir,store,group) = fixture();
    let providers = Providers::default();
    providers.tick(&store);
    let stops = RefCell::new(Vec::new());
    assert!(stop_members_with(&store,"task",&|t| {
        stops.borrow_mut().push(t.current_agent.clone());
        if t.current_agent == "codex" {Err("stop failed".into())} else {Ok(())}
    }).is_err());
    assert_eq!(*stops.borrow(),["codex","deepseek"]);
    recover(&store).unwrap();
    assert_eq!(task(&store,"task").unwrap().status,"interrupted");
    assert!(latest(&store,&group).unwrap().unwrap().members.iter().all(|m|m.status != "running"));
}

#[test]
fn version_eleven_upgrade_backs_up_history_and_creates_member_records() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("v11.sqlite");
    let group_root = dir.path().join("groups").join("g1");
    std::fs::create_dir_all(&group_root).unwrap();
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        connection.pragma_update(None, "foreign_keys", true).unwrap();
        for migration in &crate::storage::MIGRATIONS[..11] {
            connection.execute_batch(migration).unwrap();
        }
        assert_eq!(
            connection.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0)).unwrap(),
            11
        );
        connection.execute(
            "INSERT INTO conversations(id,workspace_path) VALUES('g1',?1)",
            [group_root.to_str().unwrap()],
        ).unwrap();
        connection.execute(
            "INSERT INTO chat_groups(conversation_id,name,members) VALUES('g1','parallel','[\"codex\",\"deepseek\"]')",
            [],
        ).unwrap();
        connection.execute(
            "INSERT INTO group_tasks(id,conversation_id,objective,status,current_agent,codex_model,deepseek_model,pending_prompt) VALUES('task','g1','parallel','running','codex','model','model','')",
            [],
        ).unwrap();
        for agent in ["codex", "deepseek"] {
            connection.execute(
                "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task','first',?1,'model','user request')",
                [agent],
            ).unwrap();
        }
    }
    let upgraded = Store::open(db_path).unwrap();
    let current = latest(&upgraded,"g1").unwrap().unwrap();
    assert_eq!(current.members.len(),2);
    assert_eq!(current.queued_count,2);
    let backup = std::fs::read_dir(dir.path()).unwrap().map(|p|p.unwrap().path()).find(|p|p.file_name().unwrap().to_string_lossy().contains("v11-")).unwrap();
    let backup = rusqlite::Connection::open(backup).unwrap();
    assert_eq!(backup.query_row("PRAGMA user_version",[],|r|r.get::<_,u32>(0)).unwrap(),11);
    recover(&upgraded).unwrap();
    assert_eq!(task(&upgraded,"task").unwrap().status,"running");
    assert_eq!(latest(&upgraded,"g1").unwrap().unwrap().queued_count,2);
}

#[test]
#[ignore = "Uses two real model turns in a temporary group to verify overlapping provider execution"]
fn installed_providers_execute_in_parallel() {
    let (_dir,store,group) = fixture();
    let codex_runtime = codex::Runtime::default();
    let deepseek_runtime = deepseek::Runtime::default();
    let result = (|| -> Result<(),String> {
        let codex_probe = codex_runtime.probe(&store)?;
        let deepseek_probe = deepseek_runtime.probe(&store)?;
        let models = codex_probe["models"].as_array().ok_or("Codex models missing")?;
        let codex_model = models.iter().find(|m|m["isDefault"] == true).unwrap_or(&models[0])["model"].as_str().ok_or("Codex model missing")?;
        let deepseek_model = deepseek_probe["models"][0]["model"].as_str().ok_or("DeepSeek model missing")?;
        let request = "这是并行调度测试。不要使用工具，不要提及或呼叫另一位成员，不要启动子代理。请直接写一篇约800字的中文短文，解释如何把大任务拆成互不依赖的小任务。最后单独写 PARALLEL_OK。";
        store.connect()?.execute("UPDATE group_tasks SET objective=?1,codex_model=?2,deepseek_model=?3 WHERE id='task'",params![request,codex_model,deepseek_model]).map_err(|e|e.to_string())?;
        store.connect()?.execute("UPDATE group_task_inputs SET text=?1,model=CASE WHEN target_agent='codex' THEN ?2 ELSE ?3 END WHERE task_id='task'",params![request,codex_model,deepseek_model]).map_err(|e|e.to_string())?;
        let snapshot = |t: &Task| if t.current_agent == "codex" {Ok(codex_runtime.snapshot(&store,&group)?["session"].clone())} else {deepseek::session(&store,&group)};
        let send = |t: &Task,p: &str| {
            if t.current_agent == "codex" {codex_runtime.send_recorded(&store,&group,&t.codex_model,p,"assignment")?;} else {deepseek_runtime.send_recorded(&store,&group,&t.deepseek_model,p,"assignment")?;}
            Ok(())
        };
        let cancel = |t: &Task| {
            if snapshot(t)?["status"].as_str().is_some_and(codex::active) {
                if t.current_agent == "codex" {codex_runtime.cancel(&store,&group)?;} else {deepseek_runtime.cancel_in(&store,&group)?;}
            }
            Ok(())
        };
        tick_with(&store,"task",&snapshot,&send,&cancel)?;
        for agent in ["codex","deepseek"] {
            let session = snapshot(&member_task(&store,"task",agent)?)?;
            if !session["status"].as_str().is_some_and(codex::active) {return Err(format!("{agent} was not active at overlap check: {}",session["status"]));}
        }
        println!("Both real providers are active before either finishes.");
        let deadline = std::time::Instant::now()+Duration::from_secs(180);
        while tick_with(&store,"task",&snapshot,&send,&cancel)? {
            if std::time::Instant::now() > deadline {return Err("Parallel integration timed out".into());}
            std::thread::sleep(Duration::from_millis(200));
        }
        if task(&store,"task")?.status != "idle" {return Err("Parallel task did not finish normally".into());}
        let data = task_results::result(&store,&group,"task")?;
        for step in data["steps"].as_array().ok_or("steps missing")? {
            if step["status"] != "completed" || !step["messages"].to_string().contains("PARALLEL_OK") {return Err("A provider did not return the test marker".into());}
        }
        println!("Both providers completed and their replies were archived separately.");
        Ok(())
    })();
    codex_runtime.shutdown();
    deepseek_runtime.shutdown();
    result.unwrap();
}

#[test]
fn structured_dispatch_routes_to_worker_and_returns_to_lead() {
    let (_dir, store, group) = fixture();
    store.connect().unwrap().execute("DELETE FROM group_task_inputs", []).unwrap();
    store.connect().unwrap().execute("UPDATE group_task_members SET model='model'", []).unwrap();
    let text = "请 @DeepSeek 统筹改成折线图";
    let recipients = message_recipients(text, &store.group(&group).unwrap().members);
    assert_eq!(recipients, ["deepseek"]);
    for agent in &recipients {
        enqueue(&store, agent, "req-1");
    }
    store.connect().unwrap().execute("UPDATE group_task_inputs SET text=?1", [text]).unwrap();
    let providers = Providers::default();
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek"]);

    // Lead dispatches to codex with structured block; prose @Codex is ignored unless dispatched.
    providers.finish(
        &store,
        &group,
        "deepseek",
        "我先出方案。\n```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"修改 UsageDashboard.tsx 为折线图\",\"return_to_sender\":true}\n```",
    );
    let ticked = providers.tick(&store);
    let t = task(&store, "task").unwrap();
    let m = member_task(&store, "task", "deepseek").unwrap();
    assert!(ticked, "status={}, error={:?}, member_error={:?}", t.status, t.error, m.error);
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek", "codex"]);
    let codex_task = member_task(&store, "task", "codex").unwrap();
    assert!(codex_task.pending_prompt.contains("修改 UsageDashboard.tsx 为折线图"));
    assert!(!codex_task.pending_prompt.contains("[[dispatch:return_to="));

    // Worker finishes WITHOUT @-mentioning anyone; system automatically returns receipt to Lead (deepseek).
    providers.finish(&store, &group, "codex", "已修改 UsageDashboard.tsx。");
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek", "codex", "deepseek"]);
    let lead_review = member_task(&store, "task", "deepseek").unwrap();
    assert!(lead_review.pending_prompt.contains("【执行/讨论回执】codex 已完成你派发的任务"));

    // Lead accepts without dispatching again -> task naturally finishes to idle.
    providers.finish(&store, &group, "deepseek", "已验收通过，折线图修改正确。");
    assert!(!providers.tick(&store));
    assert_eq!(task(&store, "task").unwrap().status, "idle");
    assert_eq!(latest(&store, &group).unwrap().unwrap().queued_count, 0);
}

#[test]
fn structured_dispatch_enters_closing_turn_at_round_budget_and_completes() {
    let (_dir, store, group) = fixture();
    store.connect().unwrap().execute("DELETE FROM group_task_inputs", []).unwrap();
    store.connect().unwrap().execute("UPDATE group_task_members SET model='model'", []).unwrap();
    enqueue(&store, "deepseek", "req-loop");
    store.connect().unwrap().execute("UPDATE group_task_inputs SET text='@DeepSeek 开始'", []).unwrap();
    let providers = Providers::default();
    assert!(providers.tick(&store));

    assert_eq!(dispatch::DEFAULT_DISCUSSION_ROUNDS, 5);
    assert_eq!(dispatch::DEFAULT_EXECUTION_ROUNDS, 10);
    // Run 1 real round trip, then seed remaining rounds up to DEFAULT_DISCUSSION_ROUNDS to verify budget enforcement.
    providers.finish(
        &store,
        &group,
        "deepseek",
        "```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"继续讨论\",\"mode\":\"read_only\",\"return_to_sender\":true}\n```",
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    providers.finish(&store, &group, "codex", "讨论完第一轮。");
    assert!(providers.tick(&store));
    {
        let conn = store.connect().unwrap();
        for i in 2..=dispatch::DEFAULT_DISCUSSION_ROUNDS {
            conn.execute(
                "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation)
                 VALUES('task',?1,'codex','model','seed','deepseek','delivered',(SELECT generation FROM group_tasks WHERE id='task'))",
                [format!("seed-round-{i}")],
            )
            .unwrap();
        }
    }
    // Exceeding round budget should inject a closing turn instead of dispatching or pausing.
    providers.finish(
        &store,
        &group,
        "deepseek",
        "```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"再讨论一次\",\"mode\":\"read_only\",\"return_to_sender\":true}\n```",
    );
    assert!(providers.tick(&store));
    let closing_member = member_task(&store, "task", "deepseek").unwrap();
    assert!(
        closing_member
            .pending_source_message
            .as_deref()
            .is_some_and(|id| id.starts_with("closing:")),
        "budget exhaustion must enqueue a closing turn"
    );
    assert!(closing_member.pending_prompt.contains("【收口轮】"));

    // Even if the model outputs a dispatch block during the closing turn, dispatch must reject it and complete the task.
    providers.finish(
        &store,
        &group,
        "deepseek",
        "最终结论：采用方案 A。\n```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"再确认一次\",\"mode\":\"read_only\",\"return_to_sender\":true}\n```",
    );
    assert!(!providers.tick(&store));
    assert_eq!(task(&store, "task").unwrap().status, "completed");
    assert_eq!(latest(&store, &group).unwrap().unwrap().queued_count, 0);
}

#[test]
fn retryable_startup_errors_cover_all_providers() {
    assert!(is_retryable_startup_error("无法启动 Codex App Server：ENOENT"));
    assert!(is_retryable_startup_error("无法启动 DeepSeek Harness SDK"));
    assert!(is_retryable_startup_error("无法启动 Gemini CLI ACP：timeout"));
    assert!(is_retryable_startup_error(
        "无法启动 Gemini / Antigravity ACP：请检查本机安装及权限。"
    ));
    assert!(is_retryable_startup_error("启动 Claude Code 失败：permission denied"));
    assert!(!is_retryable_startup_error("模型返回参数错误"));
}

#[test]
fn stop_command_and_review_counterparty_support_all_group_members() {
    let (dir, store, _group) = fixture();
    store
        .connect()
        .unwrap()
        .execute_batch(
            "INSERT OR IGNORE INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source,runtime_version,executable_path,capabilities,error)
             VALUES('claude','Claude Code','claude','cli','active','available',1,'auto','','','',''),
                   ('gemini','Gemini','gemini','acp','active','available',1,'auto','','','','');
             UPDATE agents SET enabled=1,registration_state='active' WHERE id IN ('claude','gemini');",
        )
        .unwrap();
    let multi = store
        .create_group_in(
            "多厂商群",
            vec![
                "claude".to_owned(),
                "gemini".to_owned(),
                "codex".to_owned(),
            ],
            None,
            &dir.path().join("groups"),
        )
        .unwrap();
    assert!(is_stop_command(&store, &multi.id, "停止"));
    assert!(is_stop_command(&store, &multi.id, "@Claude Code 停止"));
    assert!(is_stop_command(&store, &multi.id, "@claude 停止"));
    assert!(is_stop_command(&store, &multi.id, "@Gemini 停止协作！"));
    assert!(is_stop_command(&store, &multi.id, "@Codex cancel."));
    assert!(!is_stop_command(&store, &multi.id, "@Claude 请停止旧服务的日志输出"));

    let label = review_counterparty_label(&store, &multi.id, "claude");
    assert!(!label.contains("claude") && !label.contains("Claude"));
    assert!(label.contains("Gemini") || label.contains("gemini"));
    assert!(label.contains("Codex") || label.contains("codex"));
}

#[test]
fn liveness_check_detects_startup_timeout_and_running_stall_without_false_positives() {
    let base = Instant::now();
    let mut watch = MemberRunWatch {
        started_at: base,
        last_activity_at: base,
        last_seen_seq: 10,
        stall_warned: false,
    };
    // Within startup timeout -> still active.
    assert_eq!(
        check_member_liveness(
            base + Duration::from_secs(30),
            &mut watch,
            Some("starting"),
            false,
            10
        ),
        LivenessDecision::Active
    );
    // Past startup timeout without thread_id -> StartupTimeout.
    assert_eq!(
        check_member_liveness(
            base + STARTING_TIMEOUT,
            &mut watch,
            Some("starting"),
            false,
            10
        ),
        LivenessDecision::StartupTimeout
    );

    // Waiting for user approval should never trigger stall warning.
    let mut running_watch = MemberRunWatch {
        started_at: base,
        last_activity_at: base,
        last_seen_seq: 10,
        stall_warned: false,
    };
    assert_eq!(
        check_member_liveness(
            base + RUNNING_STALL_WARN_AFTER + Duration::from_secs(120),
            &mut running_watch,
            Some("waiting_approval"),
            true,
            10
        ),
        LivenessDecision::Active
    );

    // Running silently past threshold warns once, then stays Active until new output resets it.
    let after_approval = running_watch.last_activity_at;
    assert_eq!(
        check_member_liveness(
            after_approval + RUNNING_STALL_WARN_AFTER,
            &mut running_watch,
            Some("running"),
            true,
            10
        ),
        LivenessDecision::WarnStalled
    );
    assert_eq!(
        check_member_liveness(
            after_approval + RUNNING_STALL_WARN_AFTER + Duration::from_secs(30),
            &mut running_watch,
            Some("running"),
            true,
            10
        ),
        LivenessDecision::Active
    );
    // New output resets activity timestamp and allows future warnings if it stalls again.
    let resumed_at = after_approval + RUNNING_STALL_WARN_AFTER + Duration::from_secs(60);
    assert_eq!(
        check_member_liveness(resumed_at, &mut running_watch, Some("running"), true, 11),
        LivenessDecision::Active
    );
    assert!(!running_watch.stall_warned);
    assert_eq!(
        check_member_liveness(
            resumed_at + RUNNING_STALL_WARN_AFTER,
            &mut running_watch,
            Some("running"),
            true,
            11
        ),
        LivenessDecision::WarnStalled
    );
}

#[test]
fn concurrent_write_tasks_in_same_workspace_serialize_while_readonly_stays_parallel() {
    let (_dir, store, group) = fixture();
    let root = store.conversation_root(&group).unwrap();
    store
        .connect()
        .unwrap()
        .execute_batch(&format!(
            "DELETE FROM group_task_inputs;
             UPDATE group_tasks SET workspace_path='{}' WHERE id='task';
             UPDATE group_task_members SET model='model';",
            root.replace('\'', "''")
        ))
        .unwrap();
    // Both members receive explicit code-modification tasks in the same workspace.
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task','write-1','codex','model','请修改 src/App.tsx 修复按钮样式')",
            [],
        )
        .unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task','write-2','deepseek','model','请修改 src/Workbench.tsx 重构侧边栏')",
            [],
        )
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    // Only codex should launch first; deepseek must wait to avoid workspace write conflicts.
    assert_eq!(*providers.starts.borrow(), ["codex"]);
    assert_eq!(member_task(&store, "task", "codex").unwrap().status, "running");
    assert_eq!(member_task(&store, "task", "deepseek").unwrap().status, "starting");

    // Once codex finishes, the next tick immediately launches deepseek.
    providers.finish(&store, &group, "codex", "已修改 src/App.tsx。");
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["codex", "deepseek"]);
    assert_eq!(member_task(&store, "task", "deepseek").unwrap().status, "running");

    // While deepseek is running a write task, a read-only review task for codex runs in parallel without waiting.
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task','ro-1','codex','model','请只读复核当前架构方案，不要修改文件')",
            [],
        )
        .unwrap();
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["codex", "deepseek", "codex"]);

    // Verify dispatch mode parsing as well.
    let parsed = dispatch::parse_dispatch_blocks(
        "```agentcrew-dispatch\n[{\"to\":\"codex\",\"instruction\":\"检查问题\",\"mode\":\"read_only\"},{\"to\":\"deepseek\",\"instruction\":\"处理一下\",\"mode\":\"write\"}]\n```",
    );
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].mode.as_deref(), Some("read_only"));
    assert_eq!(parsed[1].mode.as_deref(), Some("write"));
}

#[test]
fn parse_dispatch_blocks_supports_multiple_ndjson_objects_in_single_block() {
    let ndjson = concat!(
        "开场说明\n",
        "```agentcrew-dispatch\n",
        "{\"to\":\"codex\",\"instruction\":\"正方立论\",\"return_to_sender\":true}\n",
        "{\"to\":\"gemini\",\"instruction\":\"反方立论\",\"return_to_sender\":true}\n",
        "```\n",
    );
    let parsed = dispatch::parse_dispatch_blocks(ndjson);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].to, "codex");
    assert_eq!(parsed[0].instruction, "正方立论");
    assert!(parsed[0].return_to_sender);
    assert_eq!(parsed[1].to, "gemini");
    assert_eq!(parsed[1].instruction, "反方立论");
    assert!(parsed[1].return_to_sender);
}

fn three_member_fixture() -> (tempfile::TempDir, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("test.sqlite")).unwrap();
    store
        .connect()
        .unwrap()
        .execute_batch(
            "INSERT OR IGNORE INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source,runtime_version,executable_path,capabilities,error)
             VALUES('gemini','Gemini','gemini','acp','active','available',1,'auto','','','','');
             UPDATE agents SET enabled=1,registration_state='active' WHERE id='gemini';",
        )
        .unwrap();
    let group = store
        .create_group_in(
            "debate",
            vec!["codex".into(), "deepseek".into(), "gemini".into()],
            None,
            &dir.path().join("groups"),
        )
        .unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO group_tasks(id,conversation_id,objective,status,current_agent,codex_model,deepseek_model,pending_prompt) VALUES('task',?1,'debate','running','deepseek','model','model','')",
            [&group.id],
        )
        .unwrap();
    for agent in ["codex", "deepseek", "gemini"] {
        store
            .connect()
            .unwrap()
            .execute(
                "INSERT INTO group_task_members(task_id,agent,model) VALUES('task',?1,'model')",
                [agent],
            )
            .unwrap();
    }
    (dir, store, group.id)
}

#[test]
fn parallel_dispatch_waits_for_all_siblings_before_returning_merged_receipt() {
    let (_dir, store, group) = three_member_fixture();
    enqueue(&store, "deepseek", "req-debate");
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_inputs SET text='@DeepSeek 主持辩论'", [])
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek"]);

    // DeepSeek dispatches to Codex and Gemini simultaneously using NDJSON in a single block.
    providers.finish(
        &store,
        &group,
        "deepseek",
        concat!(
            "第1轮开始。\n",
            "```agentcrew-dispatch\n",
            "{\"to\":\"codex\",\"instruction\":\"正方请立论，不要修改文件\",\"return_to_sender\":true,\"mode\":\"read_only\"}\n",
            "{\"to\":\"gemini\",\"instruction\":\"反方请立论，不要修改文件\",\"return_to_sender\":true,\"mode\":\"read_only\"}\n",
            "```",
        ),
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek", "gemini", "codex"]);

    // Codex finishes while Gemini is still running: DeepSeek MUST NOT wake up early.
    providers.finish(&store, &group, "codex", "正方立论：1+1=2 是公理定义。");
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek", "gemini", "codex"]);
    assert_eq!(member_task(&store, "task", "deepseek").unwrap().status, "completed");

    // Once Gemini also finishes, DeepSeek wakes up ONCE with a merged receipt containing both replies.
    providers.finish(&store, &group, "gemini", "反方立论：协同效应下 1+1=3。");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "gemini", "codex", "deepseek"]
    );
    let lead_review = member_task(&store, "task", "deepseek").unwrap();
    assert!(
        lead_review.pending_prompt.contains("正方立论：1+1=2 是公理定义。"),
        "merged receipt missing codex reply: {}",
        lead_review.pending_prompt
    );
    assert!(
        lead_review.pending_prompt.contains("反方立论：协同效应下 1+1=3。"),
        "merged receipt missing gemini reply: {}",
        lead_review.pending_prompt
    );

    providers.finish(&store, &group, "deepseek", "第1轮点评完毕，辩论结束。");
    assert!(!providers.tick(&store));
    assert_eq!(task(&store, "task").unwrap().status, "idle");
}

#[test]
fn parallel_dispatch_flushes_merged_receipt_when_remaining_sibling_fails() {
    let (_dir, store, group) = three_member_fixture();
    enqueue(&store, "deepseek", "req-debate-fail");
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_inputs SET text='@DeepSeek 主持辩论'", [])
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    providers.finish(
        &store,
        &group,
        "deepseek",
        concat!(
            "```agentcrew-dispatch\n",
            "[{\"to\":\"codex\",\"instruction\":\"正方请立论\",\"return_to_sender\":true,\"mode\":\"read_only\"},",
            "{\"to\":\"gemini\",\"instruction\":\"反方请立论\",\"return_to_sender\":true,\"mode\":\"read_only\"}]\n",
            "```",
        ),
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));

    // Codex finishes first and waits for Gemini.
    providers.finish(&store, &group, "codex", "正方已提交观点。");
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek", "gemini", "codex"]);

    // Gemini fails instead of completing: DeepSeek should still be unblocked with Codex's reply + Gemini failure note.
    providers.sessions.borrow_mut().get_mut("gemini").unwrap()["status"] = json!("failed");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "gemini", "codex", "deepseek"]
    );
    let lead_review = member_task(&store, "task", "deepseek").unwrap();
    assert!(lead_review.pending_prompt.contains("正方已提交观点。"));
    assert!(lead_review.pending_prompt.contains("gemini（未完成）"));
}

#[test]
fn parallel_dispatch_flushes_receipt_when_sibling_fails_during_launch() {
    let (_dir, store, group) = three_member_fixture();
    enqueue(&store, "deepseek", "req-debate-launch-fail");
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_inputs SET text='@DeepSeek 主持辩论'", [])
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    providers.finish(
        &store,
        &group,
        "deepseek",
        concat!(
            "```agentcrew-dispatch\n",
            "[{\"to\":\"codex\",\"instruction\":\"正方请立论\",\"return_to_sender\":true,\"mode\":\"read_only\"},",
            "{\"to\":\"gemini\",\"instruction\":\"反方请立论\",\"return_to_sender\":true,\"mode\":\"read_only\"}]\n",
            "```",
        ),
    );
    // Delay gemini's first pickup so codex finishes and waits at the barrier first,
    // reproducing the exact #10 scenario where sibling C fails during launch after B finished.
    let delayed = std::cell::Cell::new(false);
    let tick1 = tick_with(
        &store,
        "task",
        &|current| providers.snapshot(current),
        &|current, prompt| {
            if current.current_agent == "gemini" && !delayed.get() {
                delayed.set(true);
                return Err("无法启动 Gemini CLI ACP：临时失败".into());
            }
            providers.send(&store, current, prompt)
        },
        &|current| providers.cancel(current),
    )
    .unwrap();
    assert!(tick1);
    assert!(delayed.get());
    store
        .connect()
        .unwrap()
        .execute(
            "UPDATE group_task_inputs SET next_attempt_at=unixepoch()+3600 WHERE task_id='task' AND target_agent='gemini' AND status='queued'",
            [],
        )
        .unwrap();

    // Codex launches and finishes while gemini is waiting to retry.
    assert!(providers.tick(&store));
    providers.finish(&store, &group, "codex", "正方已提交观点。");
    assert!(providers.tick(&store));
    assert_eq!(member_task(&store, "task", "deepseek").unwrap().status, "completed");

    // Make gemini eligible immediately, then fail fatally during launch.
    store
        .connect()
        .unwrap()
        .execute(
            "UPDATE group_task_inputs SET next_attempt_at=0 WHERE task_id='task' AND target_agent='gemini' AND status='queued'",
            [],
        )
        .unwrap();
    let launch_attempts = std::cell::Cell::new(0usize);
    let tick_fail = tick_with(
        &store,
        "task",
        &|current| providers.snapshot(current),
        &|current, prompt| {
            if current.current_agent == "gemini" {
                launch_attempts.set(launch_attempts.get() + 1);
                return Err("fatal gemini launch failure".into());
            }
            providers.send(&store, current, prompt)
        },
        &|current| providers.cancel(current),
    )
    .unwrap();
    assert!(tick_fail);
    assert_eq!(launch_attempts.get(), 1);

    // The failed gemini attempt created by prepare_input must be marked interrupted_unknown.
    let gemini_attempt_phase: String = store
        .connect()
        .unwrap()
        .query_row(
            "SELECT a.phase FROM agent_attempts a
             JOIN group_task_inputs i ON i.attempt_id = a.id
             WHERE i.task_id='task' AND i.target_agent='gemini'
             ORDER BY i.id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(gemini_attempt_phase, "interrupted_unknown");

    // Deepseek must now wake up with codex's completed reply and gemini's failure notice.
    assert!(providers.tick(&store));
    let lead_review = member_task(&store, "task", "deepseek").unwrap();
    assert!(lead_review.pending_prompt.contains("正方已提交观点。"));
    assert!(lead_review.pending_prompt.contains("gemini（未完成）"));
}

#[test]
fn cancelled_task_during_launch_does_not_start_or_overwrite_cancelled_state() {
    // Case A: cancel happens before send acquires ExecutionGate and launch_still_valid rejects it.
    let (_dir, store, _group) = fixture();
    store
        .connect()
        .unwrap()
        .execute("DELETE FROM group_task_inputs", [])
        .unwrap();
    enqueue(&store, "codex", "msg-stale-before-send");
    let launched = std::cell::Cell::new(false);
    let _ = tick_with(
        &store,
        "task",
        &|_| Ok(Value::Null),
        &|current, _| {
            // Simulate user clicking Stop right before send checks launch_still_valid.
            change(&store, &task(&store, "task").unwrap(), "cancelled", "用户已停止")?;
            if !launch_still_valid(&store, current)? {
                return Err(STALE_LAUNCH_ERR.to_owned());
            }
            launched.set(true);
            Ok(())
        },
        &|_| Ok(()),
    )
    .unwrap();
    assert!(!launched.get());
    assert_eq!(task(&store, "task").unwrap().status, "cancelled");
    assert_ne!(member_task(&store, "task", "codex").unwrap().status, "running");
    assert_ne!(member_task(&store, "task", "codex").unwrap().status, "blocked");
    let input_status: String = store
        .connect()
        .unwrap()
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='msg-stale-before-send'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(input_status, "cancelled");

    // Case B: cancel happens after send returns Ok(()) but before post-launch DB commit.
    let (_dir2, store2, _group2) = fixture();
    store2
        .connect()
        .unwrap()
        .execute("DELETE FROM group_task_inputs", [])
        .unwrap();
    enqueue(&store2, "codex", "msg-stale-after-send");
    let _ = tick_with(
        &store2,
        "task",
        &|_| Ok(json!({"thread_id":"th-late","turn_id":"turn-late","status":"running"})),
        &|_, _| {
            change(&store2, &task(&store2, "task").unwrap(), "cancelled", "用户已停止")?;
            Ok(())
        },
        &|_| Ok(()),
    )
    .unwrap();
    assert_eq!(task(&store2, "task").unwrap().status, "cancelled");
    assert_ne!(member_task(&store2, "task", "codex").unwrap().status, "running");
    let input_status2: String = store2
        .connect()
        .unwrap()
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='msg-stale-after-send'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(input_status2, "cancelled");
}

#[test]
fn finalize_if_quiescent_checks_and_updates_atomically() {
    let (_dir, store, _group) = fixture();
    store
        .connect()
        .unwrap()
        .execute("DELETE FROM group_task_inputs", [])
        .unwrap();
    // With a queued input present, task stays running.
    enqueue(&store, "codex", "msg-pending");
    assert!(finalize_if_quiescent(&store, "task").unwrap());
    assert_eq!(task(&store, "task").unwrap().status, "running");

    // Once no queued/selected inputs or starting/running members remain, transitions to idle.
    store
        .connect()
        .unwrap()
        .execute(
            "UPDATE group_task_inputs SET status='delivered' WHERE task_id='task'",
            [],
        )
        .unwrap();
    assert!(!finalize_if_quiescent(&store, "task").unwrap());
    assert_eq!(task(&store, "task").unwrap().status, "idle");

    // A cancelled task is never overwritten back to idle.
    change(&store, &task(&store, "task").unwrap(), "cancelled", "已停止").unwrap();
    assert!(!finalize_if_quiescent(&store, "task").unwrap());
    assert_eq!(task(&store, "task").unwrap().status, "cancelled");
}

#[test]
fn continuation_prompt_uses_live_provider_thread_and_incremental_group_messages() {
    let (_dir, store, group) = fixture();
    store
        .connect()
        .unwrap()
        .execute("DELETE FROM group_task_inputs", [])
        .unwrap();

    // Seed an older group message before Turn 1.
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'old-msg','user','旧背景讨论内容','codex')",
            [&group],
        )
        .unwrap();
    enqueue(&store, "codex", "turn-1-msg");

    let captured_prompts: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let providers = Providers::default();
    let run_tick = || {
        tick_with(
            &store,
            "task",
            &|t| providers.snapshot(t),
            &|t, p| {
                captured_prompts.borrow_mut().push(p.to_owned());
                providers.send(&store, t, p)?;
                // Persist provider thread_id just like real codex runtime does.
                store
                    .connect()
                    .unwrap()
                    .execute(
                        "INSERT INTO codex_sessions(conversation_id,thread_id,model,runtime_version,provider,status,turn_id)
                         VALUES(?1,'th-codex-live','model','1.0','openai','running','turn-1')
                         ON CONFLICT(conversation_id) DO UPDATE SET thread_id=excluded.thread_id,status='running'",
                        [&t.conversation_id],
                    )
                    .unwrap();
                Ok(())
            },
            &|t| providers.cancel(t),
        )
        .unwrap()
    };

    // Turn 1: no live provider thread yet -> full bootstrap prompt.
    assert!(run_tick());
    assert_eq!(captured_prompts.borrow().len(), 1);
    assert!(captured_prompts.borrow()[0].contains("本次最初目标："));
    assert!(captured_prompts.borrow()[0].contains("旧背景讨论内容"));

    // Finish Turn 1 (member_status clears group_task_members.thread_id = NULL,
    // while codex_sessions retains thread_id='th-codex-live').
    providers.finish(&store, &group, "codex", "Codex 第一轮自己的回复");
    store
        .connect()
        .unwrap()
        .execute(
            "UPDATE codex_sessions SET status='completed' WHERE conversation_id=?1",
            [&group],
        )
        .unwrap();
    // Another member speaks while/after Codex finishes.
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'ds-reply-1','assistant','DeepSeek 提出的新观点：采用增量游标','deepseek')",
            [&group],
        )
        .unwrap();
    assert!(!run_tick());
    assert!(member_task(&store, "task", "codex").unwrap().thread_id.is_none());

    // Turn 2: enqueue follow-up user message and resume task.
    store
        .connect()
        .unwrap()
        .execute(
            "UPDATE group_tasks SET status='running' WHERE id='task'",
            [],
        )
        .unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'turn-2-msg','user','请基于 DeepSeek 观点细化实现','codex')",
            [&group],
        )
        .unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task','turn-2-msg','codex','model','请基于 DeepSeek 观点细化实现')",
            [],
        )
        .unwrap();
    assert!(run_tick());
    assert_eq!(captured_prompts.borrow().len(), 2);
    let turn2 = captured_prompts.borrow()[1].clone();
    assert!(turn2.contains("延续当前会话"), "expected slim continuation prompt, got: {turn2}");
    assert!(!turn2.contains("本次最初目标："), "continuation prompt should not repeat bootstrap objective");
    assert!(!turn2.contains("旧背景讨论内容"), "continuation prompt should not repeat pre-turn-1 history");
    assert!(!turn2.contains("Codex 第一轮自己的回复"), "continuation prompt should skip member's own previous reply");
    assert!(turn2.contains("DeepSeek 提出的新观点：采用增量游标"), "continuation prompt must include incremental peer messages");

    // Turn 3: simulate rollover deleting codex_sessions -> automatically falls back to full bootstrap.
    providers.finish(&store, &group, "codex", "Codex 第二轮回复");
    store
        .connect()
        .unwrap()
        .execute("DELETE FROM codex_sessions WHERE conversation_id=?1", [&group])
        .unwrap();
    assert!(!run_tick());
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_tasks SET status='running' WHERE id='task'", [])
        .unwrap();
    enqueue(&store, "codex", "turn-3-after-rollover");
    assert!(run_tick());
    assert_eq!(captured_prompts.borrow().len(), 3);
    let turn3 = captured_prompts.borrow()[2].clone();
    assert!(turn3.contains("本次最初目标："), "after rollover, prompt must fall back to full bootstrap");
}

#[test]
fn plain_mention_handoff_enters_closing_without_enqueueing_after_repeats() {
    let (_dir, store, group) = fixture();
    let conn = store.connect().unwrap();
    conn.execute("DELETE FROM group_task_inputs", []).unwrap();
    conn.execute("UPDATE group_task_members SET model='model'", []).unwrap();
    let repeated = "@DeepSeek 请帮我继续确认这个方案";
    for idx in 1..=3 {
        conn.execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'assistant',?3,'codex')",
            params![group, format!("codex-rep-{idx}"), repeated],
        )
        .unwrap();
    }
    let current = member_task(&store, "task", "codex").unwrap();
    dispatch::queue_handoff(&store, &current).unwrap();

    let queued_for_deepseek: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND target_agent='deepseek'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        queued_for_deepseek, 0,
        "repeated replies must not enqueue another @mention handoff"
    );
    let closing_for_codex: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND target_agent='codex' AND message_id LIKE 'closing:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(closing_for_codex, 1, "repeated replies must trigger a closing turn");
}

#[test]
fn plain_mention_handoff_enforces_round_budget() {
    let (_dir, store, group) = fixture();
    let conn = store.connect().unwrap();
    conn.execute("DELETE FROM group_task_inputs", []).unwrap();
    conn.execute("UPDATE group_task_members SET model='model'", []).unwrap();
    for idx in 0..dispatch::DEFAULT_DISCUSSION_ROUNDS {
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation) VALUES('task',?1,'deepseek','model','round','codex','delivered',0)",
            params![format!("round-{idx}")],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'codex-round-overflow','assistant','@DeepSeek 再来一轮讨论','codex')",
        [&group],
    )
    .unwrap();
    let current = member_task(&store, "task", "codex").unwrap();
    dispatch::queue_handoff(&store, &current).unwrap();

    let total_non_closing_rounds = dispatch::dispatch_round_count(&conn, "task").unwrap();
    assert_eq!(
        total_non_closing_rounds,
        dispatch::DEFAULT_DISCUSSION_ROUNDS,
        "plain @mention handoff must stop enqueueing once round budget is reached"
    );
    let closing_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND message_id LIKE 'closing:%' AND status='queued'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(closing_count, 1, "round budget exhaustion must enqueue a closing turn");
}

fn four_member_fixture() -> (tempfile::TempDir, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("test.sqlite")).unwrap();
    store
        .connect()
        .unwrap()
        .execute_batch(
            "INSERT OR IGNORE INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source,runtime_version,executable_path,capabilities,error)
             VALUES('gemini','Gemini','gemini','acp','active','available',1,'auto','','','','');
             INSERT OR IGNORE INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source,runtime_version,executable_path,capabilities,error)
             VALUES('claude','Claude','claude','cli','active','available',1,'auto','','','','');
             UPDATE agents SET enabled=1,registration_state='active' WHERE id IN ('gemini','claude');",
        )
        .unwrap();
    let group = store
        .create_group_in(
            "nested-dispatch",
            vec!["codex".into(), "deepseek".into(), "gemini".into(), "claude".into()],
            None,
            &dir.path().join("groups"),
        )
        .unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO group_tasks(id,conversation_id,objective,status,current_agent,codex_model,deepseek_model,pending_prompt) VALUES('task',?1,'nested','running','deepseek','model','model','')",
            [&group.id],
        )
        .unwrap();
    for agent in ["codex", "deepseek", "gemini", "claude"] {
        store
            .connect()
            .unwrap()
            .execute(
                "INSERT INTO group_task_members(task_id,agent,model) VALUES('task',?1,'model')",
                [agent],
            )
            .unwrap();
    }
    (dir, store, group.id)
}

#[test]
fn nested_sub_dispatch_blocks_parent_barrier_and_propagates_final_reply_upstream() {
    let (_dir, store, group) = four_member_fixture();
    enqueue(&store, "deepseek", "req-nested");
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_inputs SET text='@DeepSeek 统筹调研'", [])
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek"]);

    // DeepSeek dispatches to Codex and Gemini in parallel.
    providers.finish(
        &store,
        &group,
        "deepseek",
        concat!(
            "```agentcrew-dispatch\n",
            "[{\"to\":\"codex\",\"instruction\":\"评估架构\",\"return_to_sender\":true,\"mode\":\"read_only\"},",
            "{\"to\":\"gemini\",\"instruction\":\"评估测试\",\"return_to_sender\":true,\"mode\":\"read_only\"}]\n",
            "```",
        ),
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "gemini", "codex"]
    );

    // Codex sub-dispatches to Claude before completing its own conclusion.
    providers.finish(
        &store,
        &group,
        "codex",
        concat!(
            "我先请 Claude 帮查一下边界细节。\n",
            "```agentcrew-dispatch\n",
            "{\"to\":\"claude\",\"instruction\":\"检查边界条件\",\"return_to_sender\":true,\"mode\":\"read_only\"}\n",
            "```",
        ),
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "gemini", "codex", "claude"]
    );

    // Gemini finishes while Claude is still running: DeepSeek's fan-in barrier MUST NOT fire early!
    providers.finish(&store, &group, "gemini", "Gemini 测试评估完成：建议补充回归用例。");
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "gemini", "codex", "claude"],
        "parent barrier must wait for codex's sub-dispatch to claude before waking deepseek"
    );

    // Claude finishes -> receipt returns to Codex (still not DeepSeek).
    providers.finish(&store, &group, "claude", "Claude 核查完毕：边界无竞态。");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "gemini", "codex", "claude", "codex"]
    );

    // Codex now produces its final answer -> parent barrier releases and merges Codex's FINAL answer + Gemini's answer to DeepSeek!
    providers.finish(&store, &group, "codex", "Codex 最终架构结论：结合 Claude 核查结果，方案可行。");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "gemini", "codex", "claude", "codex", "deepseek"]
    );
    let lead_prompt = member_task(&store, "task", "deepseek").unwrap().pending_prompt;
    assert!(
        lead_prompt.contains("Codex 最终架构结论：结合 Claude 核查结果，方案可行。"),
        "merged receipt should carry Codex's final reply, got: {lead_prompt}"
    );
    assert!(
        lead_prompt.contains("Gemini 测试评估完成：建议补充回归用例。"),
        "merged receipt should carry Gemini's reply, got: {lead_prompt}"
    );
}

#[test]
fn three_level_dispatch_chain_returns_all_the_way_to_root_lead() {
    let (_dir, store, group) = three_member_fixture();
    enqueue(&store, "deepseek", "req-chain");
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_inputs SET text='@DeepSeek 负责总控'", [])
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    // Level 1: DeepSeek -> Codex
    providers.finish(
        &store,
        &group,
        "deepseek",
        "```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"分析实现\",\"return_to_sender\":true,\"mode\":\"read_only\"}\n```",
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    // Level 2: Codex -> Gemini
    providers.finish(
        &store,
        &group,
        "codex",
        "```agentcrew-dispatch\n{\"to\":\"gemini\",\"instruction\":\"查资料\",\"return_to_sender\":true,\"mode\":\"read_only\"}\n```",
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    // Gemini returns to Codex
    providers.finish(&store, &group, "gemini", "Gemini 资料核实结果：API 支持批量接口。");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "codex", "gemini", "codex"]
    );
    // Codex concludes and MUST automatically return upstream to DeepSeek
    providers.finish(&store, &group, "codex", "Codex 汇总完毕：可直接采用批量接口。");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["deepseek", "codex", "gemini", "codex", "deepseek"]
    );
    let root_prompt = member_task(&store, "task", "deepseek").unwrap().pending_prompt;
    assert!(
        root_prompt.contains("Codex 汇总完毕：可直接采用批量接口。"),
        "root lead should receive Codex's final upstream receipt, got: {root_prompt}"
    );
}

#[test]
fn user_interjection_targeting_one_member_preserves_inflight_return_receipts() {
    let (_dir, store, group) = three_member_fixture();
    enqueue(&store, "deepseek", "req-interject");
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_inputs SET text='@DeepSeek 主持方案评审'", [])
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    providers.finish(
        &store,
        &group,
        "deepseek",
        concat!(
            "```agentcrew-dispatch\n",
            "[{\"to\":\"codex\",\"instruction\":\"评审方案可行性\",\"return_to_sender\":true,\"mode\":\"read_only\"},",
            "{\"to\":\"gemini\",\"instruction\":\"评审边界风险\",\"return_to_sender\":true,\"mode\":\"read_only\"}]\n",
            "```",
        ),
    );
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek", "gemini", "codex"]);

    // While both Codex and Gemini are in-flight, user interjects targeting only Gemini.
    let interject_text = "@Gemini 顺便评估下性能瓶颈";
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'user-interject-1','user',?2,'user')",
            params![group, interject_text],
        )
        .unwrap();
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent) VALUES('task','user-interject-1','gemini','model',?1,'user')",
            [interject_text],
        )
        .unwrap();

    // Both in-flight turns finish; their return_to_sender receipts must NOT be swallowed.
    providers.finish(&store, &group, "codex", "Codex 评审：整体架构可行。");
    assert!(providers.tick(&store));
    providers.finish(&store, &group, "gemini", "Gemini 评审：需关注并发写锁。");
    assert!(providers.tick(&store));
    assert!(providers.tick(&store));

    let starts = providers.starts.borrow().clone();
    assert!(
        starts.iter().filter(|a| a.as_str() == "deepseek").count() >= 2,
        "lead deepseek must receive merged return receipt despite mid-turn @Gemini interjection, starts={starts:?}"
    );
    let lead_prompt = member_task(&store, "task", "deepseek").unwrap().pending_prompt;
    assert!(
        lead_prompt.contains("Codex 评审：整体架构可行。"),
        "merged receipt missing Codex output: {lead_prompt}"
    );
    assert!(
        lead_prompt.contains("Gemini 评审：需关注并发写锁。"),
        "merged receipt missing Gemini output: {lead_prompt}"
    );
}

#[test]
fn write_intent_classification_respects_mode_strong_readonly_and_write_tasks() {
    let readonly_dispatched =
        "[[dispatch:return_to=deepseek]]\n来自 deepseek 的派发任务（消息 m1）。\n[mode:read_only] 本次派发为只读任务，请勿修改任何文件。\n\n重构登录模块并评估风险";
    assert!(!is_write_intent_text(readonly_dispatched));
    assert!(!is_write_intent_text("讨论一下登录模块怎么重构"));
    assert!(is_write_intent_text("把登录模块重构成 xxx"));
    assert!(is_write_intent_text("修复 bug 并检查是否要补测试"));
}

#[test]
fn agent_without_file_tools_never_blocks_or_is_blocked_by_workspace_write_lock() {
    let (_dir, store, group) = fixture();
    let conn = store.connect().unwrap();
    conn.execute(
        "UPDATE agents SET capabilities='{\"tools\":false}' WHERE id='deepseek'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_tasks SET workspace_path='/tmp/ws-lock-test' WHERE id='task'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_task_inputs SET text='把登录模块重构成新架构' WHERE task_id='task'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_task_members SET status='running', source_message='first' WHERE task_id='task' AND agent='codex'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_task_members SET status='idle', source_message='first' WHERE task_id='task' AND agent='deepseek'",
        [],
    )
    .unwrap();

    // DeepSeek has tools=false -> must not be blocked by Codex holding the write lock.
    let ds_task = member_task(&store, "task", "deepseek").unwrap();
    assert_eq!(
        workspace_write_conflict_holder(&store, &ds_task, "/tmp/ws-lock-test").unwrap(),
        None
    );

    // Flip roles: DeepSeek running with tools=false must not block Codex either.
    conn.execute(
        "UPDATE group_task_members SET status='running' WHERE task_id='task' AND agent='deepseek'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_task_members SET status='idle' WHERE task_id='task' AND agent='codex'",
        [],
    )
    .unwrap();
    let codex_task = member_task(&store, "task", "codex").unwrap();
    assert_eq!(
        workspace_write_conflict_holder(&store, &codex_task, "/tmp/ws-lock-test").unwrap(),
        None
    );
    let _ = group;
}

#[test]
fn parallel_batch_receipt_reports_partial_and_total_failures_clearly() {
    // Case 1: 3-member batch where 2 succeed and 1 fails -> "部分完成" + failed member + guidance.
    {
        let (_dir, store, group) = four_member_fixture();
        enqueue(&store, "deepseek", "req-partial-fail");
        store
            .connect()
            .unwrap()
            .execute("UPDATE group_task_inputs SET text='@DeepSeek 统筹评审'", [])
            .unwrap();

        let providers = Providers::default();
        assert!(providers.tick(&store));
        providers.finish(
            &store,
            &group,
            "deepseek",
            concat!(
                "```agentcrew-dispatch\n",
                "[{\"to\":\"codex\",\"instruction\":\"评审A\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                "{\"to\":\"gemini\",\"instruction\":\"评审B\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                "{\"to\":\"claude\",\"instruction\":\"评审C\",\"mode\":\"read_only\",\"return_to_sender\":true}]\n",
                "```",
            ),
        );
        assert!(providers.tick(&store));
        assert!(providers.tick(&store));

        providers.finish(&store, &group, "codex", "Codex 评审完成");
        providers.finish(&store, &group, "gemini", "Gemini 评审完成");
        providers.sessions.borrow_mut().get_mut("claude").unwrap()["status"] = json!("failed");
        assert!(providers.tick(&store));
        assert!(providers.tick(&store));

        let lead_prompt = member_task(&store, "task", "deepseek").unwrap().pending_prompt;
        assert!(
            lead_prompt.contains("部分完成"),
            "expected partial completion header, got: {lead_prompt}"
        );
        assert!(
            lead_prompt.contains("claude"),
            "expected failed member name in receipt, got: {lead_prompt}"
        );
        assert!(
            lead_prompt.contains("失败成员的工作没有完成"),
            "expected failure guidance in receipt, got: {lead_prompt}"
        );
    }

    // Case 2: All 3 members fail -> Lead still receives a single "全部失败" receipt.
    {
        let (_dir, store, group) = four_member_fixture();
        enqueue(&store, "deepseek", "req-all-fail");
        store
            .connect()
            .unwrap()
            .execute("UPDATE group_task_inputs SET text='@DeepSeek 统筹评审'", [])
            .unwrap();

        let providers = Providers::default();
        assert!(providers.tick(&store));
        providers.finish(
            &store,
            &group,
            "deepseek",
            concat!(
                "```agentcrew-dispatch\n",
                "[{\"to\":\"codex\",\"instruction\":\"评审A\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                "{\"to\":\"gemini\",\"instruction\":\"评审B\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                "{\"to\":\"claude\",\"instruction\":\"评审C\",\"mode\":\"read_only\",\"return_to_sender\":true}]\n",
                "```",
            ),
        );
        assert!(providers.tick(&store));
        assert!(providers.tick(&store));

        for member in ["codex", "gemini", "claude"] {
            providers.sessions.borrow_mut().get_mut(member).unwrap()["status"] = json!("failed");
        }
        assert!(providers.tick(&store));
        assert!(providers.tick(&store));

        let lead_prompt = member_task(&store, "task", "deepseek").unwrap().pending_prompt;
        assert!(
            lead_prompt.contains("全部失败"),
            "expected all-failed header, got: {lead_prompt}"
        );
        assert!(lead_prompt.contains("codex") && lead_prompt.contains("gemini") && lead_prompt.contains("claude"));
        assert!(lead_prompt.contains("失败成员的工作没有完成"));

        let receipt_count: i64 = store
            .connect()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND target_agent='deepseek' AND message_id LIKE 'batch-receipt:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(receipt_count, 1, "all-failed batch should enqueue exactly one receipt");
    }
}

#[test]
fn batch_dispatch_is_atomic_on_json_error_missing_model_and_succeeds_when_all_valid() {
    // Case 1: 3 dispatches where item #2 has malformed JSON -> 0 enqueued + system error note.
    {
        let (_dir, store, group) = four_member_fixture();
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'ds-bad-json','assistant',?2,'deepseek')",
            params![
                group,
                concat!(
                    "```agentcrew-dispatch\n",
                    "{\"to\":\"codex\",\"instruction\":\"检查A\",\"mode\":\"read_only\",\"return_to_sender\":true}\n",
                    "{\"to\":\"gemini\",\"instruction\": broken}\n",
                    "{\"to\":\"claude\",\"instruction\":\"检查C\",\"mode\":\"read_only\",\"return_to_sender\":true}\n",
                    "```",
                )
            ],
        )
        .unwrap();
        let current = member_task(&store, "task", "deepseek").unwrap();
        dispatch::queue_handoff(&store, &current).unwrap();

        let enqueued: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND source_agent='deepseek'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(enqueued, 0, "malformed JSON in batch must reject entire batch");

        let note_text: String = conn
            .query_row(
                "SELECT text FROM codex_messages WHERE conversation_id=?1 AND role='system' ORDER BY sequence DESC LIMIT 1",
                [&group],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            note_text.contains("第 2 条") && note_text.contains("JSON 格式错误"),
            "expected system error note mentioning item #2 JSON error, got: {note_text}"
        );
    }

    // Case 2: One target has no selected model -> 0 enqueued + system error note.
    {
        let (_dir, store, group) = four_member_fixture();
        let conn = store.connect().unwrap();
        conn.execute(
            "UPDATE group_task_members SET model='' WHERE task_id='task' AND agent='claude'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'ds-missing-model','assistant',?2,'deepseek')",
            params![
                group,
                concat!(
                    "```agentcrew-dispatch\n",
                    "[{\"to\":\"codex\",\"instruction\":\"检查A\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                    "{\"to\":\"gemini\",\"instruction\":\"检查B\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                    "{\"to\":\"claude\",\"instruction\":\"检查C\",\"mode\":\"read_only\",\"return_to_sender\":true}]\n",
                    "```",
                )
            ],
        )
        .unwrap();
        let current = member_task(&store, "task", "deepseek").unwrap();
        dispatch::queue_handoff(&store, &current).unwrap();

        let enqueued: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND source_agent='deepseek'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(enqueued, 0, "missing model on one target must reject entire batch");
    }

    // Case 3: All 3 valid -> all 3 enqueued.
    {
        let (_dir, store, group) = four_member_fixture();
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'ds-all-valid','assistant',?2,'deepseek')",
            params![
                group,
                concat!(
                    "```agentcrew-dispatch\n",
                    "[{\"to\":\"codex\",\"instruction\":\"检查A\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                    "{\"to\":\"gemini\",\"instruction\":\"检查B\",\"mode\":\"read_only\",\"return_to_sender\":true},",
                    "{\"to\":\"claude\",\"instruction\":\"检查C\",\"mode\":\"read_only\",\"return_to_sender\":true}]\n",
                    "```",
                )
            ],
        )
        .unwrap();
        let current = member_task(&store, "task", "deepseek").unwrap();
        dispatch::queue_handoff(&store, &current).unwrap();

        let enqueued: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND source_agent='deepseek'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(enqueued, 3, "all 3 valid dispatches should be enqueued atomically");
    }
}

#[test]
fn parse_dispatch_blocks_ignores_nested_fences_and_blockquotes() {
    // 1. Nested inside a 4-backtick example fence -> ignored.
    let nested_example = concat!(
        "示例格式如下：\n",
        "````markdown\n",
        "```agentcrew-dispatch\n",
        "{\"to\":\"deepseek\",\"instruction\":\"示例代码不要执行\",\"mode\":\"read_only\"}\n",
        "```\n",
        "````\n",
    );
    let (nested_reqs, nested_errs) = dispatch::parse_dispatch_blocks_detailed(nested_example);
    assert!(nested_reqs.is_empty() && nested_errs.is_empty());

    // 2. Inside a '>' blockquote -> ignored.
    let quoted = concat!(
        "> ```agentcrew-dispatch\n",
        "> {\"to\":\"deepseek\",\"instruction\":\"引用块不要执行\",\"mode\":\"read_only\"}\n",
        "> ```\n",
    );
    let (quoted_reqs, quoted_errs) = dispatch::parse_dispatch_blocks_detailed(quoted);
    assert!(quoted_reqs.is_empty() && quoted_errs.is_empty());

    // 3. Normal top-level dispatch block -> parsed normally.
    let top_level = concat!(
        "```agentcrew-dispatch\n",
        "{\"to\":\"codex\",\"instruction\":\"执行顶层任务\",\"mode\":\"write\",\"return_to_sender\":true}\n",
        "```\n",
    );
    let (top_reqs, top_errs) = dispatch::parse_dispatch_blocks_detailed(top_level);
    assert!(top_errs.is_empty());
    assert_eq!(top_reqs.len(), 1);
    assert_eq!(top_reqs[0].to, "codex");
    assert_eq!(top_reqs[0].instruction, "执行顶层任务");

    // 4. Example first, real dispatch second -> only the real dispatch is parsed.
    let mixed = concat!(
        "先展示协议示例：\n",
        "````markdown\n",
        "```agentcrew-dispatch\n",
        "{\"to\":\"deepseek\",\"instruction\":\"假示例\",\"mode\":\"read_only\"}\n",
        "```\n",
        "````\n",
        "> ```agentcrew-dispatch\n",
        "> {\"to\":\"claude\",\"instruction\":\"假引用\",\"mode\":\"read_only\"}\n",
        "> ```\n",
        "下面是正式派发：\n",
        "```agentcrew-dispatch\n",
        "{\"to\":\"gemini\",\"instruction\":\"真正的派发任务\",\"mode\":\"read_only\",\"return_to_sender\":true}\n",
        "```\n",
    );
    let (mixed_reqs, mixed_errs) = dispatch::parse_dispatch_blocks_detailed(mixed);
    assert!(mixed_errs.is_empty());
    assert_eq!(mixed_reqs.len(), 1);
    assert_eq!(mixed_reqs[0].to, "gemini");
    assert_eq!(mixed_reqs[0].instruction, "真正的派发任务");
}

#[test]
fn interjection_mentioning_gemini_cancels_only_gemini_queued_dispatches() {
    let (_dir, store, group) = three_member_fixture();
    let models: BTreeMap<String, String> = [
        ("codex".into(), "model".into()),
        ("deepseek".into(), "model".into()),
        ("gemini".into(), "model".into()),
    ]
    .into_iter()
    .collect();
    {
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,parent_input_id) VALUES('task','d-1','gemini','model','旧派发给 gemini','deepseek','queued',1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,parent_input_id) VALUES('task','d-1','codex','model','旧派发给 codex','deepseek','queued',1)",
            [],
        )
        .unwrap();
    }

    let prev = latest(&store, &group).unwrap();
    enqueue_group_user_message(
        &store,
        &group,
        "model",
        "model",
        "@Gemini 换个方向先看性能",
        &models,
        None,
        prev,
    )
    .unwrap();

    let conn = store.connect().unwrap();
    let gemini_status: String = conn
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='d-1' AND target_agent='gemini'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let codex_status: String = conn
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='d-1' AND target_agent='codex'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(gemini_status, "cancelled");
    assert_eq!(codex_status, "queued");

    let note_text: String = conn
        .query_row(
            "SELECT text FROM codex_messages WHERE conversation_id=?1 AND role='system' ORDER BY sequence DESC LIMIT 1",
            [&group],
            |r| r.get(0),
        )
        .unwrap();
    assert!(note_text.contains("已作废插话前尚未开始的 1 条旧派发（gemini）"));
    assert!(!note_text.contains("codex"));
}

#[test]
fn broadcast_interjection_cancels_all_queued_dispatches_and_skips_note_when_zero() {
    let (_dir, store, group) = three_member_fixture();
    let models: BTreeMap<String, String> = [
        ("codex".into(), "model".into()),
        ("deepseek".into(), "model".into()),
        ("gemini".into(), "model".into()),
    ]
    .into_iter()
    .collect();
    {
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,parent_input_id) VALUES('task','d-1','gemini','model','旧派发给 gemini','deepseek','queued',1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status) VALUES('task','d-2','codex','model','接力给 codex','deepseek','queued')",
            [],
        )
        .unwrap();
    }

    let prev = latest(&store, &group).unwrap();
    enqueue_group_user_message(
        &store,
        &group,
        "model",
        "model",
        "大家先暂停旧方案，改成新方向",
        &models,
        None,
        prev,
    )
    .unwrap();

    let conn = store.connect().unwrap();
    let remaining_queued_agent_dispatches: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND source_agent!='user' AND status='queued'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining_queued_agent_dispatches, 0);

    let note_text: String = conn
        .query_row(
            "SELECT text FROM codex_messages WHERE conversation_id=?1 AND role='system' ORDER BY sequence DESC LIMIT 1",
            [&group],
            |r| r.get(0),
        )
        .unwrap();
    assert!(note_text.contains("已作废插话前尚未开始的 2 条旧派发"));
    assert!(note_text.contains("codex"));
    assert!(note_text.contains("gemini"));
    assert!(!note_text.contains("deepseek"));

    // A second interjection when there are 0 queued agent dispatches must not emit another system note.
    let system_count_before: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM codex_messages WHERE conversation_id=?1 AND role='system'",
            [&group],
            |r| r.get(0),
        )
        .unwrap();
    let prev2 = latest(&store, &group).unwrap();
    enqueue_group_user_message(
        &store,
        &group,
        "model",
        "model",
        "补充说明一下细节",
        &models,
        None,
        prev2,
    )
    .unwrap();
    let system_count_after: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM codex_messages WHERE conversation_id=?1 AND role='system'",
            [&group],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(system_count_after, system_count_before);
}

#[test]
fn interjection_preserves_selected_delivered_and_queued_receipts_and_annotates_stale_receipt() {
    let (_dir, store, group) = three_member_fixture();
    let models: BTreeMap<String, String> = [
        ("codex".into(), "model".into()),
        ("deepseek".into(), "model".into()),
        ("gemini".into(), "model".into()),
    ]
    .into_iter()
    .collect();

    let lead_origin_input_id: i64;
    {
        let conn = store.connect().unwrap();
        // Original user input to lead deepseek
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status) VALUES('task','u-origin','deepseek','model','原任务','user','delivered')",
            [],
        )
        .unwrap();
        lead_origin_input_id = conn.last_insert_rowid();
        // selected row on codex
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status) VALUES('task','d-sel','codex','model','selected dispatch','deepseek','selected')",
            [],
        )
        .unwrap();
        // delivered row on gemini
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status) VALUES('task','d-del','gemini','model','delivered dispatch','deepseek','delivered')",
            [],
        )
        .unwrap();
        // queued return receipt for lead deepseek (has resume_input_id)
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,resume_input_id) VALUES('task','r-1','deepseek','model','【执行/讨论回执】gemini 已完成任务','gemini','queued',?1)",
            [lead_origin_input_id],
        )
        .unwrap();
    }

    // User interjects targeting only @Gemini
    let prev = latest(&store, &group).unwrap();
    enqueue_group_user_message(
        &store,
        &group,
        "model",
        "model",
        "@Gemini 请改为优先检查并发安全",
        &models,
        None,
        prev,
    )
    .unwrap();

    let conn = store.connect().unwrap();
    let sel_status: String = conn
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='d-sel'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let del_status: String = conn
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='d-del'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let receipt_status: String = conn
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='r-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sel_status, "selected");
    assert_eq!(del_status, "delivered");
    assert_eq!(receipt_status, "queued");

    // Lead picks up the queued receipt via prepare_input -> must carry the stale-receipt warning
    let lead_task = member_task(&store, "task", "deepseek").unwrap();
    assert!(prepare_input(&store, &lead_task).unwrap());
    let updated_lead = member_task(&store, "task", "deepseek").unwrap();
    assert!(
        updated_lead
            .pending_prompt
            .starts_with("【注意】这份回执对应用户插话之前"),
        "expected stale receipt prefix, got: {}",
        updated_lead.pending_prompt
    );
    assert!(
        updated_lead.pending_prompt.contains("gemini"),
        "expected recipient mention in warning, got: {}",
        updated_lead.pending_prompt
    );
    assert!(
        updated_lead
            .pending_prompt
            .contains("@Gemini 请改为优先检查并发安全"),
        "expected interjection excerpt in warning, got: {}",
        updated_lead.pending_prompt
    );
    assert!(updated_lead
        .pending_prompt
        .contains("【执行/讨论回执】gemini 已完成任务"));
}

#[test]
fn readonly_turn_uses_light_snapshot_and_write_turn_uses_full_snapshot() {
    let (_dir, store, group) = fixture();
    {
        let conn = store.connect().unwrap();
        conn.execute("DELETE FROM group_task_inputs", []).unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task','m-ro','codex','model','请只读复核方案')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text) VALUES('task','m-rw','deepseek','model','请修改 src/App.tsx')",
            [],
        )
        .unwrap();
    }
    let providers = Providers::default();
    assert!(providers.tick(&store));

    let data = task_results::result(&store, &group, "task").unwrap();
    let steps = data["steps"].as_array().unwrap();
    let ro_step = steps.iter().find(|s| s["agent"] == "codex").unwrap();
    let rw_step = steps.iter().find(|s| s["agent"] == "deepseek").unwrap();

    assert_eq!(ro_step["before"]["light"], json!(true));
    assert_eq!(ro_step["before"]["diff"], json!(""));
    assert_eq!(rw_step["before"]["light"], json!(false));

    // When readonly step finishes, after snapshot should also remain light.
    providers.finish(&store, &group, "codex", "复核完成");
    assert!(providers.tick(&store));
    let after_data = task_results::result(&store, &group, "task").unwrap();
    let ro_done = after_data["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent"] == "codex")
        .unwrap();
    assert_eq!(ro_done["after"]["light"], json!(true));
    assert_eq!(ro_done["after"]["diff"], json!(""));
}

#[test]
fn legacy_workspace_evidence_json_without_light_field_deserializes() {
    let legacy_json = json!({
        "root": "/tmp/demo",
        "captured_at_ms": 1700000000000u64,
        "head": "abc123",
        "git_status": "",
        "diff": "",
        "files": [],
        "limitations": []
    })
    .to_string();
    let parsed: task_results::WorkspaceEvidence = serde_json::from_str(&legacy_json).unwrap();
    assert!(!parsed.light);
}

#[test]
fn broadcast_interjection_cancels_receipts_bumps_generation_and_blocks_stale_handoff() {
    let (_dir, store, group) = three_member_fixture();
    let models: BTreeMap<String, String> = [
        ("codex".into(), "model".into()),
        ("deepseek".into(), "model".into()),
        ("gemini".into(), "model".into()),
    ]
    .into_iter()
    .collect();

    let lead_origin_id: i64;
    {
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation) VALUES('task','u-0','gemini','model','开始辩论','user','delivered',0)",
            [],
        )
        .unwrap();
        lead_origin_id = conn.last_insert_rowid();
        // Queued receipt with resume_input_id waiting for gemini
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation,resume_input_id) VALUES('task','r-old','gemini','model','【执行/讨论回执】deepseek 已完成','deepseek','queued',0,?1)",
            [lead_origin_id],
        )
        .unwrap();
        // Simulate codex currently running an old-generation dispatch
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation,parent_input_id) VALUES('task','d-running','codex','model','[[dispatch:return_to=gemini]]\n继续辩论','gemini','delivered',0,?1)",
            [lead_origin_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE group_task_members SET status='running', source_agent='gemini', source_message='d-running' WHERE task_id='task' AND agent='codex'",
            [],
        )
        .unwrap();
    }

    let stale_codex = member_task(&store, "task", "codex").unwrap();
    assert_eq!(stale_codex.generation, 0);

    // User broadcasts a stop/redirect message to the whole group.
    let prev = latest(&store, &group).unwrap();
    enqueue_group_user_message(
        &store,
        &group,
        "model",
        "model",
        "可以了不要讨论了，1+1=2 的赢了",
        &models,
        None,
        prev,
    )
    .unwrap();

    let conn = store.connect().unwrap();
    // Generation must have incremented, and the old queued receipt must be cancelled.
    assert_eq!(task(&store, "task").unwrap().generation, 1);
    let receipt_status: String = conn
        .query_row(
            "SELECT status FROM group_task_inputs WHERE task_id='task' AND message_id='r-old'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(receipt_status, "cancelled");

    // When the already-running old-generation codex turn finishes and tries to hand off / return a receipt,
    // generation mismatch must silently reject it with zero new agent inputs enqueued.
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'codex-stale-reply','assistant','这是旧轮次的回复。\n```agentcrew-dispatch\n{\"to\":\"deepseek\",\"instruction\":\"继续反驳\",\"mode\":\"read_only\",\"return_to_sender\":true}\n```','codex')",
        [&group],
    )
    .unwrap();
    dispatch::queue_handoff(&store, &stale_codex).unwrap();

    let new_agent_inputs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND generation=1 AND source_agent!='user'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        new_agent_inputs, 0,
        "stale generation turn must not enqueue any dispatch or receipt after broadcast interjection"
    );
}

#[test]
fn write_mode_dispatch_expands_budget_and_prompt_shows_remaining_rounds() {
    let (_dir, store, group) = fixture();
    store.connect().unwrap().execute("DELETE FROM group_task_inputs", []).unwrap();
    store.connect().unwrap().execute("UPDATE group_task_members SET model='model'", []).unwrap();
    enqueue(&store, "deepseek", "req-write");
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_inputs SET text='@DeepSeek 实现这个功能'", [])
        .unwrap();

    let providers = Providers::default();
    assert!(providers.tick(&store));
    let lead = member_task(&store, "task", "deepseek").unwrap();
    let evidence = task_results::capture(lead.workspace_path.as_deref().unwrap_or(""));
    let first_prompt = prompt::build_prompt(&store, &lead, &evidence).unwrap();
    assert!(
        first_prompt.contains("本任务自动协作预算共 5 轮，已用 0 轮，剩余 5 轮"),
        "prompt must display visible round budget: {first_prompt}"
    );

    // Dispatching with mode="write" should automatically expand max_turns to DEFAULT_EXECUTION_ROUNDS (10).
    providers.finish(
        &store,
        &group,
        "deepseek",
        "```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"修改 main.rs\",\"mode\":\"write\",\"return_to_sender\":true}\n```",
    );
    assert!(providers.tick(&store));
    let conn = store.connect().unwrap();
    assert_eq!(
        dispatch::task_round_budget(&conn, "task").unwrap(),
        dispatch::DEFAULT_EXECUTION_ROUNDS
    );
    assert_eq!(dispatch::dispatch_round_count(&conn, "task").unwrap(), 1);
}

#[test]
fn structured_dispatch_converges_into_closing_turn_on_similar_repeats_without_tools() {
    let (_dir, store, group) = fixture();
    let conn = store.connect().unwrap();
    conn.execute("DELETE FROM group_task_inputs", []).unwrap();
    conn.execute("UPDATE group_task_members SET model='model'", []).unwrap();
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'u-1','user','@DeepSeek 讨论一下方案','deepseek')",
        [&group],
    )
    .unwrap();
    let user_seq: i64 = conn
        .query_row(
            "SELECT MAX(sequence) FROM codex_messages WHERE conversation_id=?1",
            [&group],
            |r| r.get(0),
        )
        .unwrap();
    let reply_1 = "我们继续核对一下第三条边界条件的表述是否严谨，请再确认一次细节。\n```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"复核第三条\",\"mode\":\"read_only\",\"return_to_sender\":true}\n```";
    let reply_2 = "我们继续核对一下第三条边界条件的表述是否严谨，请再确认一次细节！\n```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"再复核第三条\",\"mode\":\"read_only\",\"return_to_sender\":true}\n```";
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'d-1','assistant',?2,'deepseek')",
        params![&group, reply_1],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'d-2','assistant',?2,'deepseek')",
        params![&group, reply_2],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_task_members SET sequence_start=?1 WHERE task_id='task' AND agent='deepseek'",
        [user_seq],
    )
    .unwrap();

    let current = member_task(&store, "task", "deepseek").unwrap();
    dispatch::queue_handoff(&store, &current).unwrap();

    let queued_for_codex: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND target_agent='codex'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        queued_for_codex, 0,
        "similar repeated dispatches without tool evidence must not keep dispatching"
    );
    let closing_for_deepseek: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND target_agent='deepseek' AND message_id LIKE 'closing:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        closing_for_deepseek, 1,
        "convergence detection must enqueue a closing turn for the lead"
    );
}

#[test]
fn closing_turn_completion_preserves_new_user_message_arriving_mid_turn() {
    let (_dir, store, group) = fixture();
    let models: BTreeMap<String, String> = [
        ("codex".into(), "model".into()),
        ("deepseek".into(), "model".into()),
    ]
    .into_iter()
    .collect();
    store.connect().unwrap().execute("DELETE FROM group_task_inputs", []).unwrap();
    store.connect().unwrap().execute("UPDATE group_task_members SET model='model'", []).unwrap();
    {
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation)
             VALUES('task','closing:0:0','deepseek','model','[[dispatch:closing]]\n【收口轮】请总结。','system','queued',0)",
            [],
        )
        .unwrap();
    }

    let providers = Providers::default();
    assert!(providers.tick(&store));
    assert_eq!(*providers.starts.borrow(), ["deepseek"]);

    // While deepseek is generating the closing turn, user sends a new targeted message to @Codex.
    let prev = latest(&store, &group).unwrap();
    enqueue_group_user_message(
        &store,
        &group,
        "model",
        "model",
        "@Codex 顺便帮我查一下日志",
        &models,
        None,
        prev,
    )
    .unwrap();

    // Closing turn finishes; task must NOT transition to completed or cancel the newly queued user input.
    providers.finish(&store, &group, "deepseek", "收口总结完成。");
    assert!(providers.tick(&store));
    assert_eq!(task(&store, "task").unwrap().status, "running");
    assert_eq!(*providers.starts.borrow(), ["deepseek", "codex"]);

    // Once codex replies to the new user message, task settles to idle cleanly.
    providers.finish(&store, &group, "codex", "日志已查完。");
    assert!(!providers.tick(&store));
    assert_eq!(task(&store, "task").unwrap().status, "idle");
}

#[test]
fn write_mode_dispatch_is_not_blocked_by_discussion_repetition_convergence() {
    let (_dir, store, group) = fixture();
    let conn = store.connect().unwrap();
    conn.execute("DELETE FROM group_task_inputs", []).unwrap();
    conn.execute("UPDATE group_task_members SET model='model'", []).unwrap();
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'u-w1','user','@DeepSeek 继续推进代码修改','deepseek')",
        [&group],
    )
    .unwrap();
    let user_seq: i64 = conn
        .query_row(
            "SELECT MAX(sequence) FROM codex_messages WHERE conversation_id=?1",
            [&group],
            |r| r.get(0),
        )
        .unwrap();
    let reply_1 = "请继续按约定补齐错误处理与测试，然后回传结果。\n```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"修改 src/a.rs\",\"mode\":\"write\",\"return_to_sender\":true}\n```";
    let reply_2 = "请继续按约定补齐错误处理与测试，然后回传结果！\n```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"修改 src/b.rs\",\"mode\":\"write\",\"return_to_sender\":true}\n```";
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'dw-1','assistant',?2,'deepseek')",
        params![&group, reply_1],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'dw-2','assistant',?2,'deepseek')",
        params![&group, reply_2],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_task_members SET sequence_start=?1 WHERE task_id='task' AND agent='deepseek'",
        [user_seq],
    )
    .unwrap();

    let current = member_task(&store, "task", "deepseek").unwrap();
    dispatch::queue_handoff(&store, &current).unwrap();

    let queued_for_codex: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND target_agent='codex' AND status='queued'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        queued_for_codex, 1,
        "mode=write dispatch must not be swallowed by read-only repetition convergence"
    );
    let closing_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND message_id LIKE 'closing:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(closing_count, 0);
}

#[test]
fn closing_turn_enqueue_is_idempotent_within_same_window() {
    let (_dir, store, group) = fixture();
    let conn = store.connect().unwrap();
    conn.execute("DELETE FROM group_task_inputs", []).unwrap();
    conn.execute("UPDATE group_task_members SET model='model'", []).unwrap();
    for idx in 0..dispatch::DEFAULT_DISCUSSION_ROUNDS {
        conn.execute(
            "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation) VALUES('task',?1,'deepseek','model','round','codex','delivered',0)",
            params![format!("round-idem-{idx}")],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'codex-over-1','assistant','@DeepSeek 继续一','codex')",
        [&group],
    )
    .unwrap();
    let codex_cur = member_task(&store, "task", "codex").unwrap();
    dispatch::queue_handoff(&store, &codex_cur).unwrap();

    // A second agent hitting budget exhaustion in the same window must not enqueue a duplicate closing turn.
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'deepseek-over-2','assistant','@Codex 继续二','deepseek')",
        [&group],
    )
    .unwrap();
    let deepseek_cur = member_task(&store, "task", "deepseek").unwrap();
    dispatch::queue_handoff(&store, &deepseek_cur).unwrap();

    let closing_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM group_task_inputs WHERE task_id='task' AND message_id LIKE 'closing:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        closing_count, 1,
        "at most one closing turn may be enqueued per (generation, user_window)"
    );
}

#[test]
fn retry_member_requeues_only_failed_member_and_respects_project_busy_guard() {
    let (dir, store, group) = fixture();
    store
        .connect()
        .unwrap()
        .execute("UPDATE group_task_members SET model='model'", [])
        .unwrap();
    let providers = Providers::default();
    assert!(providers.tick(&store));

    // Codex fails (interrupted -> blocked), while DeepSeek completes cleanly.
    providers
        .sessions
        .borrow_mut()
        .get_mut("codex")
        .unwrap()["status"] = json!("interrupted");
    providers.finish(&store, &group, "deepseek", "deepseek 已完成自己的部分");
    assert!(!providers.tick(&store));
    assert_eq!(task(&store, "task").unwrap().status, "blocked");
    assert_eq!(member_task(&store, "task", "codex").unwrap().status, "blocked");
    assert_eq!(
        member_task(&store, "task", "deepseek").unwrap().status,
        "completed"
    );

    // Retrying a completed member is rejected.
    assert!(retry_member(&store, &group, "task", "deepseek").is_err());

    // Bind the group to a project with a running coder -> retry_member must be blocked.
    let project_dir = dir.path().join("retry-project");
    std::fs::create_dir(&project_dir).unwrap();
    let project = store.add_project(project_dir.to_str().unwrap()).unwrap();
    crate::dev_workflow::dev_project_list; // ensure module linked
    {
        let conn = store.connect().unwrap();
        conn.execute(
            "UPDATE chat_groups SET project_id=?2 WHERE conversation_id=?1",
            params![&group, &project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_projects(project_id) VALUES(?1)",
            [&project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversations(id,workspace_path) VALUES('dev-s1',?1)",
            [&project.primary_root],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_sessions(conversation_id,project_id,name,role_mode,architect_agent,architect_model,coder_agent,coder_model)
             VALUES('dev-s1',?1,'dev','dual','codex','model','deepseek','model')",
            [&project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_contracts(id,session_id,project_id,code,title,contract_rel_path,status)
             VALUES('ct-busy','dev-s1',?1,'T1','busy','.agents/agentRecord/T1.md','running_coder')",
            [&project.id],
        )
        .unwrap();
    }
    let busy_err = retry_member(&store, &group, "task", "codex").unwrap_err();
    assert!(busy_err.contains("\"blocked\":true"));

    // Clear running_coder and retry the failed member `codex`.
    store
        .connect()
        .unwrap()
        .execute("UPDATE dev_contracts SET status='completed' WHERE id='ct-busy'", [])
        .unwrap();
    retry_member(&store, &group, "task", "codex").unwrap();

    let after_retry = latest(&store, &group).unwrap().unwrap();
    assert_eq!(after_retry.status, "running");
    assert_eq!(
        member_task(&store, "task", "codex").unwrap().status,
        "idle"
    );
    assert_eq!(
        member_task(&store, "task", "deepseek").unwrap().status,
        "completed"
    );

    // Next tick launches only codex; deepseek stays completed.
    assert!(providers.tick(&store));
    assert_eq!(
        *providers.starts.borrow(),
        ["codex", "deepseek", "codex"]
    );
    providers.finish(&store, &group, "codex", "codex 重试成功");
    assert!(!providers.tick(&store));
    assert_eq!(task(&store, "task").unwrap().status, "idle");
    assert_eq!(
        member_task(&store, "task", "codex").unwrap().status,
        "completed"
    );
}

#[test]
fn group_context_orders_chronologically_labels_user_speakers_sanitizes_control_blocks_and_deduplicates_current_message() {
    let (_dir, store, group) = fixture();
    let conn = store.connect().unwrap();
    conn.execute("DELETE FROM codex_messages WHERE conversation_id=?1", [&group])
        .unwrap();
    conn.execute("DELETE FROM group_task_inputs", []).unwrap();

    // 1. Earliest user message addressed to codex (agent='codex').
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'msg-u1','user','@Codex 第一条用户需求','codex')",
        [&group],
    )
    .unwrap();
    // 2. Assistant reply containing a closed agentcrew-dispatch block and an unclosed agentcrew-contract block.
    let reply_with_blocks = "已完成初步排查。\n```agentcrew-dispatch\n{\"to\":\"deepseek\",\"instruction\":\"旧派发指令\",\"mode\":\"read_only\"}\n```\n后续补充说明。\n````agentcrew-contract\n{\"code\":\"T1\"}";
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'msg-a1','assistant',?2,'codex')",
        params![&group, reply_with_blocks],
    )
    .unwrap();
    // 3. Second user message (the one currently being delivered in this turn).
    conn.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,'msg-u2','user','@DeepSeek 当前轮正在投递的用户消息','deepseek')",
        [&group],
    )
    .unwrap();

    let ctx = crate::group_context::build_excluding(&store, &group, "排查", Some("msg-u2")).unwrap();

    // Chronological order: msg-u1 appears before msg-a1.
    let pos_u1 = ctx.find("消息 msg-u1").expect("msg-u1 in context");
    let pos_a1 = ctx.find("消息 msg-a1").expect("msg-a1 in context");
    assert!(pos_u1 < pos_a1, "context must be in chronological order: {ctx}");
    assert!(ctx.contains("最近聊天（按时间正序，最早 → 最新）："));

    // Speaker labels: user message is labeled [用户], never `user / codex`; assistant is labeled [Agent @codex].
    assert!(ctx.contains("[用户] / 消息 msg-u1"));
    assert!(!ctx.contains("user / codex"));
    assert!(ctx.contains("[Agent @codex] / 消息 msg-a1"));

    // Control blocks are replaced with [历史结构化控制块已省略] in context, while DB row remains intact.
    assert!(ctx.contains("[历史结构化控制块已省略]"));
    assert!(!ctx.contains("旧派发指令"));
    assert!(!ctx.contains("agentcrew-dispatch"));
    assert!(!ctx.contains("agentcrew-contract"));
    let stored_raw: String = conn
        .query_row(
            "SELECT text FROM codex_messages WHERE conversation_id=?1 AND item_id='msg-a1'",
            [&group],
            |r| r.get(0),
        )
        .unwrap();
    assert!(stored_raw.contains("agentcrew-dispatch"));

    // Excluded current item `msg-u2` does not appear in the history block.
    assert!(!ctx.contains("msg-u2"));
    assert!(!ctx.contains("当前轮正在投递的用户消息"));

    // Verify `prompt::build_prompt` deduplicates the current user message from `owner_messages` and `group_context`.
    conn.execute(
        "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation)
         VALUES('task','msg-u1','codex','model','@Codex 第一条用户需求','user','delivered',0)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation)
         VALUES('task','msg-u2','deepseek','model','@DeepSeek 当前轮正在投递的用户消息','user','selected',0)",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE group_task_members SET status='starting',pending_prompt='本轮处理：@DeepSeek 当前轮正在投递的用户消息',source_agent='user',source_message='msg-u2' WHERE task_id='task' AND agent='deepseek'",
        [],
    )
    .unwrap();
    let mut current = member_task(&store, "task", "deepseek").unwrap();
    current.thread_id = None;
    current.sequence_start = 0;
    conn.execute("DELETE FROM group_task_inputs WHERE target_agent='deepseek' AND status='delivered'", [])
        .unwrap();
    let evidence = task_results::capture_light(&store.conversation_root(&group).unwrap());
    let prompt_text = prompt::build_prompt(&store, &current, &evidence).unwrap();
    assert_eq!(
        prompt_text.matches("当前轮正在投递的用户消息").count(),
        1,
        "current user message should appear only once (in 本轮投递内容): {prompt_text}"
    );
}
