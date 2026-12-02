use crate::project::*;
use okilum_t3::{
    stream::{NativeClient, NativeToken},
    NetworkAccess,
};

pub fn client(environment: &Environment, access: NetworkAccess) -> Arc<NativeClient> {
    let token = NativeToken::from_secret(environment, &serde_json::to_vec(&serde_json::json!({
        "origin":environment.origin(), "access_token":"offline-draft-fixture", "expires_at":4070908800u64,
        "scope":"orchestration:read orchestration:operate"
    })).unwrap()).unwrap();
    Arc::new(
        NativeClient::new(environment.clone(), token, Duration::from_secs(1))
            .unwrap()
            .with_access(access),
    )
}

pub fn view(state: &Path, window: &mut Window, cx: &mut Context<ProjectView>) -> ProjectView {
    view_with_draft(state, "", window, cx)
}

pub fn view_with_draft(
    state: &Path,
    text: &str,
    window: &mut Window,
    cx: &mut Context<ProjectView>,
) -> ProjectView {
    reader_features::enable_test_modules(cx);
    let mut view = ProjectView::empty(Some(state.to_owned()), window, cx);
    view.area = Some(state.to_owned());
    view.binding = AreaBinding::parse("t3:\n  schema_version: 1\n  environment: fixture\n  manager: {project_id: project, thread_id: thread, workspace_mode: local}\n  executor: {project_id: executors}\n  default_models:\n    manager: {instanceId: codex, model: gpt-6.1-sol}\n    executor: {instanceId: codex, model: gpt-6.1-sol}\n").unwrap();
    view.chat = Some(Conversation::new("thread"));
    view.environment = Some(Environment::new("fixture", "https://draft.invalid").unwrap());
    let native = client(view.environment.as_ref().unwrap(), NetworkAccess::new(true));
    view.native.set_detail_test_client(native);
    view.compose
        .update(cx, |input, cx| input.set_value(text, window, cx));
    view.draft_restore(window, cx);
    view
}
