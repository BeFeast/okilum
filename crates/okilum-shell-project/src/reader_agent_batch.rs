//! «Send batch» of the agent edit queue (#3961): the T3 connection behind
//! `okilum_t3::edit_batch`. The app crate only shows the outcome.
use crate::prelude::*;
use crate::reader_project_navigation::t3_picker::{picker_gateway, picker_origin};
use okilum_core::agent_edit_queue::BatchPacket;
use okilum_t3::edit_batch::{self, BatchRecord, SendError};
use okilum_t3::{Environment, NetworkAccess};

/// Sends `packet` to a new session in the vault's T3 project. `Ok` carries
/// T3's receipt; `Err` says whether T3 may have the edits. `beside` lists the
/// sessions the user chose to leave behind, from [`SendError::NeedsChoice`].
pub fn send(
    vault: PathBuf,
    state: Option<PathBuf>,
    packet: BatchPacket,
    beside: Vec<String>,
    cx: &App,
) -> Task<Result<BatchRecord, SendError>> {
    let access = reader_features::access(reader_features::Feature::Agents, cx);
    cx.spawn(async move |cx| {
        let Some(state) = state else {
            return Err(anyhow::anyhow!("Okilum has no state folder to keep the batch in").into());
        };
        let (kept, batch) = (state.clone(), packet.clone());
        match deliver(vault, state, packet, beside, access, cx).await {
            Ok(sent) => sent,
            Err(error) => Err(SendError::before_sending(&kept, &batch, &error)),
        }
    })
}

/// The outer error is a failure on the way to the T3 project of the vault.
async fn deliver(
    vault: PathBuf,
    state: PathBuf,
    packet: BatchPacket,
    beside: Vec<String>,
    access: NetworkAccess,
    cx: &mut AsyncApp,
) -> anyhow::Result<Result<BatchRecord, SendError>> {
    anyhow::ensure!(
        access.allowed(),
        "Agents is off. Turn it on in Settings to send to T3"
    );
    let (root, note, connections) = (vault.clone(), packet.path.clone(), state.clone());
    let (environment, bound) = cx
        .background_executor()
        .spawn(async move { connection(&root, &note, &connections) })
        .await?;
    let origin = environment.origin();
    let gateway = cx
        .update(|cx| picker_gateway(environment, None, access, cx))
        .await?;
    cx.background_executor()
        .spawn(async move {
            let projects = gateway.list_projects()?;
            let project = edit_batch::vault_project(&projects, &vault, bound.as_deref())?;
            let project = &project.id;
            Ok(edit_batch::dispatch(
                &state, &origin, project, &packet, &beside, &*gateway,
            ))
        })
        .await
}

/// The T3 server for `note`: the one its own project names, else the app's.
/// Also the T3 project that project's Manager is bound to.
fn connection(
    vault: &Path,
    note: &str,
    state: &Path,
) -> anyhow::Result<(Environment, Option<String>)> {
    let Some(project) = edit_batch::note_project(vault, note)? else {
        return Ok((picker_origin(Some(state))?, None));
    };
    let alias = project.environment.as_deref().unwrap_or_default();
    let environment = match project::prefill_browser_origin(&project.folder, alias, Some(state))? {
        Some(origin) => Environment::new(alias, &origin)?,
        None => picker_origin(Some(state))?,
    };
    Ok((environment, project.manager_project))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::fixture::Fake;
    use ::core::prelude::v1::test;
    use okilum_core::agent_edit_queue::DocumentQueue;

    const ORIGIN: &str = "https://batch.example.test";

    fn vault() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let (vault, state) = (temp.path().join("vault"), temp.path().join("state"));
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        (temp, vault, state)
    }

    fn packet() -> BatchPacket {
        let mut queue = DocumentQueue::default();
        queue
            .push_anchor("n.md", 0..3, "one".into(), "Say uno".into())
            .unwrap();
        queue.checked_batch("n.md", Some(b"one two")).unwrap()
    }

    fn connect(gateway: &Arc<Fake>, state: &Path, cx: &mut TestAppContext) {
        let environment = Environment::new("app", ORIGIN).unwrap();
        project::save_browser_environment(state, &environment).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            reader_t3_settings::fixture_connection(&environment, gateway.clone(), cx);
        });
    }

    fn fake(vault: &Path) -> Arc<Fake> {
        let fake = Fake::default();
        *fake.batch_sessions.lock().unwrap() = Some(Vec::new());
        *fake.local_projects.lock().unwrap() = Some(vec![okilum_t3::Project {
            id: "brain".into(),
            title: "Brain".into(),
            workspace_root: vault.display().to_string(),
            ..Default::default()
        }]);
        Arc::new(fake)
    }

    #[gpui::test]
    async fn a_batch_reaches_a_new_session_of_the_vault_project(cx: &mut TestAppContext) {
        let (_temp, vault, state) = vault();
        let gateway = fake(&vault);
        connect(&gateway, &state, cx);
        let sent = cx
            .update(|cx| send(vault, Some(state), packet(), vec![], cx))
            .await
            .unwrap();
        assert_eq!(sent.receipt.unwrap().message_id, "message-sent");
        assert_eq!(
            *gateway.batch_sessions.lock().unwrap(),
            Some(vec![("brain".to_owned(), "Edits: n".to_owned())])
        );
        let sends = gateway.sends.lock().unwrap();
        assert_eq!(sends.len(), 1);
        assert_eq!(Some(&sends[0].thread_id), sent.thread_id.as_ref());
        assert!(sends[0].text.contains("Say uno"));
    }

    #[gpui::test]
    async fn a_manager_bound_to_another_workspace_gets_no_batch(cx: &mut TestAppContext) {
        let (temp, vault, state) = vault();
        std::fs::create_dir_all(vault.join("ops")).unwrap();
        std::fs::write(
            vault.join("ops/project.yaml"),
            "name: Notes\nt3:\n  environment: app\n  manager: {project_id: brain, thread_id: null}\n",
        )
        .unwrap();
        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        // The bound project is listed and visible, but works in `other`.
        let gateway = fake(&other);
        connect(&gateway, &state, cx);
        let (_, bound) = connection(&vault, "n.md", &state).unwrap();
        assert_eq!(bound.as_deref(), Some("brain"));
        let error = cx
            .update(|cx| send(vault, Some(state), packet(), vec![], cx))
            .await
            .unwrap_err();
        assert!(
            matches!(&error, SendError::NotSent(text) if text.contains("no project for the vault"))
        );
        assert_eq!(*gateway.batch_sessions.lock().unwrap(), Some(Vec::new()));
        assert!(gateway.sends.lock().unwrap().is_empty());
    }

    #[gpui::test]
    async fn a_lost_reply_is_unconfirmed_and_a_repeat_keeps_the_session(cx: &mut TestAppContext) {
        let (_temp, vault, state) = vault();
        let mut gateway = fake(&vault);
        Arc::get_mut(&mut gateway).unwrap().fail_first = true;
        connect(&gateway, &state, cx);
        let packet = packet();
        let error = cx
            .update(|cx| {
                send(
                    vault.clone(),
                    Some(state.clone()),
                    packet.clone(),
                    vec![],
                    cx,
                )
            })
            .await
            .unwrap_err();
        let named = |error: &SendError| match error {
            SendError::Unconfirmed { sessions, .. } => sessions[0].thread_id.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(named(&error), "mcp:fixture-batch");
        assert!(error.to_string().contains("mcp:fixture-batch"), "{error}");
        // T3 goes away before the repeat: the edits are still not «not sent».
        cx.update(|cx| reader_features::set_enabled(reader_features::Feature::Agents, false, cx));
        let error = cx
            .update(|cx| {
                send(
                    vault.clone(),
                    Some(state.clone()),
                    packet.clone(),
                    vec![],
                    cx,
                )
            })
            .await
            .unwrap_err();
        assert_eq!(named(&error), "mcp:fixture-batch");
        cx.update(|cx| reader_features::set_enabled(reader_features::Feature::Agents, true, cx));
        cx.update(|cx| send(vault, Some(state), packet, vec![], cx))
            .await
            .unwrap();
        let sessions = gateway.batch_sessions.lock().unwrap();
        assert_eq!(sessions.as_ref().unwrap().len(), 1);
    }

    #[gpui::test]
    async fn without_a_connection_the_error_names_the_setting(cx: &mut TestAppContext) {
        let (_temp, vault, state) = vault();
        cx.update(crate::test_init);
        let error = cx
            .update(|cx| send(vault.clone(), Some(state.clone()), packet(), vec![], cx))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Settings"), "{error}");
        cx.update(|cx| reader_features::set_enabled(reader_features::Feature::Agents, false, cx));
        let error = cx
            .update(|cx| send(vault, Some(state), packet(), vec![], cx))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Agents is off"), "{error}");
    }
}
