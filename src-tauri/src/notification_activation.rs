//! One activation path for native notification callbacks and Windows toast links.
use crate::{lifecycle, storage::Store};
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::sync::Mutex;
use tauri::{Emitter, Manager};
use tauri_plugin_deep_link::DeepLinkExt;

pub const EVENT: &str = "agentcrew:notification-open";
#[derive(Default)]
pub struct PendingActivation(Mutex<Option<Activation>>);

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Activation {
    pub conversation_id: Option<String>,
}

pub fn notification_url(conversation_id: Option<&str>) -> String {
    let mut url = url::Url::parse("agentcrew://notification").unwrap();
    if let Some(id) = conversation_id {
        url.query_pairs_mut().append_pair("conversation_id", id);
    }
    url.into()
}

fn parse_activation(raw: &str) -> Option<Activation> {
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "agentcrew"
        || url.host_str() != Some("notification")
        || !matches!(url.path(), "" | "/")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let pairs: Vec<_> = url.query_pairs().collect();
    let conversation_id = match pairs.as_slice() {
        [] => None,
        [(key, value)] if key == "conversation_id" && !value.is_empty() && value.len() <= 512 => {
            Some(value.to_string())
        }
        _ => return None,
    };
    Some(Activation { conversation_id })
}

pub fn open_url(app: &tauri::AppHandle, raw: &str) {
    if let Some(activation) = parse_activation(raw) {
        // Keep the latest click until the frontend is listening and has loaded its data.
        *app.state::<PendingActivation>()
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(activation);
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || lifecycle::show_main_window(&handle));
        let _ = app.emit(EVENT, ());
    }
}

pub fn init(app: &tauri::AppHandle) {
    let handle = app.clone();
    app.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            open_url(&handle, url.as_str());
        }
    });
    if let Ok(Some(urls)) = app.deep_link().get_current() {
        for url in urls {
            open_url(app, url.as_str());
        }
    }
}

#[tauri::command]
pub fn notification_take_activation(
    state: tauri::State<'_, PendingActivation>,
) -> Option<Activation> {
    state.0.lock().unwrap_or_else(|e| e.into_inner()).take()
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ConversationTarget {
    pub kind: String,
    pub owner_id: String,
    pub conversation_id: String,
}

fn resolve(store: &Store, id: &str) -> Result<ConversationTarget, String> {
    store
        .connect()?
        .query_row(
            "SELECT 'group', group_id FROM group_sessions WHERE conversation_id=?1
         UNION ALL SELECT 'project', project_id FROM project_sessions WHERE conversation_id=?1
         UNION ALL SELECT 'agent', agent_id FROM private_sessions WHERE conversation_id=?1 LIMIT 1",
            [id],
            |row| {
                Ok(ConversationTarget {
                    kind: row.get(0)?,
                    owner_id: row.get(1)?,
                    conversation_id: id.to_owned(),
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "通知对应的会话已删除或不存在。".to_owned())
}

#[tauri::command]
pub fn notification_resolve_target(
    store: tauri::State<'_, Store>,
    conversation_id: String,
) -> Result<ConversationTarget, String> {
    resolve(&store, &conversation_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn activation_urls_roundtrip_without_interpreting_ids() {
        for id in ["private:a", "群聊 & ?/#'\"", "project-session"] {
            assert_eq!(
                parse_activation(&notification_url(Some(id))),
                Some(Activation {
                    conversation_id: Some(id.into())
                })
            );
        }
        assert_eq!(
            parse_activation(&notification_url(None)),
            Some(Activation {
                conversation_id: None
            })
        );
    }
    #[test]
    fn rejects_unrelated_or_ambiguous_links() {
        for raw in [
            "https://notification",
            "agentcrew://other",
            "agentcrew://notification/exec",
            "agentcrew://notification?command=run",
            "agentcrew://notification?conversation_id=",
            "agentcrew://notification?conversation_id=a&conversation_id=b",
            "agentcrew://user@notification",
            "agentcrew://notification#x",
        ] {
            assert_eq!(parse_activation(raw), None, "{raw}");
        }
    }
    #[test]
    fn resolves_each_session_kind_including_archived_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("targets.sqlite")).unwrap();
        store.connect().unwrap().execute_batch(
            "INSERT INTO projects(id,name,primary_root) VALUES('p','Project','/tmp/p');
             INSERT INTO conversations(id,workspace_path) VALUES('private','/tmp'),('project','/tmp'),('group','/tmp'),('child','/tmp');
             INSERT INTO private_sessions(conversation_id,agent_id,name,archived) VALUES('private','claude','Archived',1);
             INSERT INTO project_sessions(conversation_id,project_id,name) VALUES('project','p','Project session');
             INSERT INTO chat_groups(conversation_id,name,members) VALUES('group','Group','[]');
             INSERT INTO chat_groups(conversation_id,name,members,parent_group_id) VALUES('child','Child','[]','group');
             INSERT INTO group_sessions(conversation_id,group_id,name) VALUES('child','group','Group session');"
        ).unwrap();
        for (id, kind, owner) in [
            ("private", "agent", "claude"),
            ("project", "project", "p"),
            ("child", "group", "group"),
        ] {
            assert_eq!(
                resolve(&store, id).unwrap(),
                ConversationTarget {
                    kind: kind.into(),
                    owner_id: owner.into(),
                    conversation_id: id.into()
                }
            );
        }
    }

    #[test]
    fn missing_target_is_an_error_not_a_default_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("activation.sqlite")).unwrap();
        assert!(resolve(&store, "missing").unwrap_err().contains("不存在"));
    }
}
