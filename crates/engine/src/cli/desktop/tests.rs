use super::*;
use serde_json::json;

fn catalog() -> Value {
    json!({
        "current": {"workspace_id": "alpha", "session_id": "a"},
        "providers": [
            {"agent": "pi", "available": false},
            {"agent": "codex", "available": true}
        ],
        "empty_projects": [{"index": 1, "path": "/empty", "name": "Empty"}],
        "workspaces": [
            {"id": "scratch", "name": "Chats", "scratch": true, "project": "/scratch", "project_name": "Chats"},
            {"id": "alpha", "name": "A", "scratch": false, "project": "/remote", "project_name": "Project"},
            {"id": "beta", "name": "B", "scratch": false, "project": "/remote", "project_name": "Project"}
        ]
    })
}

fn row(workspace: &str, id: &str, status: &str) -> Value {
    json!({
        "id": id, "workspace_id": workspace, "name": id, "agent": "Codex",
        "provider_session_id": format!("provider-{id}"),
        "status": status, "closed": false, "draft": false, "allow_delegation": false,
        "pending_approvals": 0, "pending_questions": 0, "queue_count": 0, "unread": true
    })
}

#[test]
fn host_directory_preserves_order_and_resolves_explicit_targets() -> Result<()> {
    let mut helper = row("alpha", "b", "running");
    helper["side_chat"] = json!(true);
    helper["helper_for"] = json!("a");
    let mut desktop = project(
        catalog(),
        json!([
            row("alpha", "a", "ready"),
            helper,
            row("alpha", "c", "archived")
        ]),
    )?;
    assert!(!desktop.view.is_git && desktop.view.work_dir.is_none());
    assert!(matches!(
        desktop.providers.as_slice(),
        [ProviderName::Codex]
    ));
    assert_eq!(desktop.states["b"].session_status(), SessionStatus::Running);
    assert!(desktop.states["b"].unread);
    assert_eq!(desktop.resolve_session("provider-b")?, "b");
    assert!(desktop.resolve_session("missing").is_err());
    let library = &mut desktop.view.library;
    assert_eq!(library.selected, Some(2));
    assert!(library.projects[1].workspaces.is_empty());
    assert_eq!(library.project().unwrap().workspaces.len(), 2);
    assert_eq!(
        library
            .workspace()
            .unwrap()
            .open_tabs()
            .map(|t| t.slug.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(!select(library, Some("beta"), Some("c")));
    assert!(!select(library, Some("beta"), Some("missing")));
    assert_eq!(library.session().unwrap().slug, "a");
    assert!(select(library, None, Some("b")));
    assert_eq!(library.session().unwrap().helper_for.as_deref(), Some("a"));
    assert!(select(library, Some("scratch"), None));
    assert!(library.session().is_none());
    Ok(())
}

#[test]
fn refresh_keeps_each_selected_tab_and_closing_chooses_a_neighbor() -> Result<()> {
    let mut rows = json!([
        row("alpha", "a", "ready"),
        row("alpha", "b", "ready"),
        row("alpha", "c", "ready"),
        row("beta", "d", "ready"),
        row("beta", "e", "ready")
    ]);
    let mut original = project(catalog(), rows.clone())?;
    assert!(select(&mut original.view.library, None, Some("b")));
    assert!(select(&mut original.view.library, None, Some("d")));
    rows[1]["closed"] = json!(true);
    rows[3]["closed"] = json!(true);
    let mut refreshed = project(catalog(), rows)?;
    refreshed.retain_selection(&original.view.library);
    let library = &mut refreshed.view.library;
    assert_eq!(library.session().unwrap().slug, "d");
    assert!(select(library, Some("alpha"), None));
    assert_eq!(library.session().unwrap().slug, "b");
    close_tabs(library, &HashSet::from(["b".into()]));
    assert_eq!(library.session().unwrap().slug, "c");
    close_tabs(library, &HashSet::from(["c".into()]));
    assert_eq!(library.session().unwrap().slug, "a");
    close_tabs(library, &HashSet::from(["a".into()]));
    assert!(library.session().is_none());
    Ok(())
}
