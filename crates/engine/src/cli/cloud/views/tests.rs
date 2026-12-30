use super::*;
use serde_json::json;

const ID: &str = "chat-11111111111111111111111111111111";

fn view(method: &str, path: &str, body: Option<Value>) -> View {
    View {
        method: method.to_owned(),
        path: path.to_owned(),
        body,
    }
}

#[test]
fn subscriptions_follow_view_scope_and_history() -> Result<()> {
    let directory = view("GET", "/v1/workspaces", None);
    assert!(matches!(
        subscription(None, &directory)?,
        Session::WatchList {
            workspace: None,
            archived: false,
            all: false
        }
    ));
    assert!(matches!(subscription(Some("one"), &directory)?,
        Session::WatchList { workspace: Some(id), archived: false, all: false } if id == "one"
    ));
    let archived = view("GET", "/v1/workspaces/one/archived", None);
    assert!(matches!(subscription(Some("one"), &archived)?,
        Session::WatchList { workspace: Some(id), archived: true, all: false } if id == "one"
    ));
    let path = format!("/v1/workspaces/one/sessions/{ID}");
    for (suffix, history) in [("", true), ("/tasks", false), ("/config", false)] {
        let page = view("GET", &format!("{path}{suffix}"), None);
        assert!(matches!(subscription(Some("one"), &page)?,
            Session::Watch { id, history: include } if id == ID && include == history
        ));
        assert_eq!(
            CommandError::from_error(&subscription(Some("two"), &page).err().unwrap()).code,
            ErrorCode::WorkspaceNotFound
        );
    }
    assert!(subscription(None, &view("GET", "/v1/providers", None)).is_err());
    assert!(
        subscription(
            None,
            &view("POST", &format!("{path}/tasks"), Some(json!({})))
        )
        .is_err()
    );
    assert!(subscription(None, &view("GET", &path, Some(json!({})))).is_err());
    Ok(())
}

#[tokio::test]
async fn viewer_writes_and_scope_violations_fail_before_ipc() {
    let dir = Path::new("unused-view-test-directory");
    let path = format!("/v1/workspaces/one/sessions/{ID}");
    for suffix in ["/archive", "/config", "/messages", "/read", "/tasks"] {
        let request = view("POST", &format!("{path}{suffix}"), Some(json!({})));
        let error = call(dir, Role::Viewer, Some("one"), &request)
            .await
            .unwrap_err();
        assert_eq!(CommandError::from_error(&error).code, ErrorCode::Forbidden);
        let error = call(dir, Role::Operator, Some("two"), &request)
            .await
            .unwrap_err();
        assert_eq!(
            CommandError::from_error(&error).code,
            ErrorCode::WorkspaceNotFound
        );
    }
    let create = view(
        "POST",
        "/v1/workspaces/one/sessions",
        Some(json!({"agent": "codex"})),
    );
    let error = call(dir, Role::Viewer, Some("one"), &create)
        .await
        .unwrap_err();
    assert_eq!(CommandError::from_error(&error).code, ErrorCode::Forbidden);
    for path in [
        "/v1/workspaces/one/sessions/--help",
        "/v1/workspaces/one%2Ftwo",
    ] {
        let error = call(dir, Role::Owner, None, &view("GET", path, None))
            .await
            .unwrap_err();
        assert!(matches!(
            CommandError::from_error(&error).code,
            ErrorCode::SessionNotFound | ErrorCode::WorkspaceNotFound
        ));
    }
}

#[test]
fn session_control_is_exclusive_and_released_on_drop() {
    let first = controls::Control::acquire("first").unwrap();
    assert!(controls::Control::acquire("first").is_none());
    assert!(controls::Control::acquire("second").is_some());
    drop(first);
    assert!(controls::Control::acquire("first").is_some());
}
