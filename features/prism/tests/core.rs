use prism::actions::*;
use prism::model::*;
use prism::store::Store;
use prism_core::graph::GraphLayout;
use std::collections::{BTreeMap, BTreeSet};

fn key(conversation: &str) -> WorkspaceKey {
    WorkspaceKey {
        project: "/project".into(),
        agent: AgentKind::Codex,
        conversation: conversation.into(),
    }
}

fn publication() -> PublishRequest {
    let a = Id::new_v4();
    let b = Id::new_v4();
    PublishRequest {
        request_id: Id::new_v4(),
        document_id: None,
        expected_revision: None,
        title: "Flow".into(),
        elements: vec![
            ElementInput {
                id: a,
                title: "Source".into(),
                body: "Original".into(),
                kind: ElementKind::Step,
                source: None,
            },
            ElementInput {
                id: b,
                title: "Sink".into(),
                body: String::new(),
                kind: ElementKind::Text,
                source: None,
            },
        ],
        relationships: vec![RelationshipInput {
            id: Id::new_v4(),
            from: a,
            to: b,
            label: "flows".into(),
            direction: Direction::Directed,
            manual: false,
        }],
        groups: vec![GroupInput {
            id: Id::new_v4(),
            title: "Both".into(),
            members: [a, b].into_iter().collect(),
        }],
        lanes: None,
    }
}

fn setup() -> (Store, Id, PublishRequest, PublishResult) {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let request = publication();
    let result = store.publish(workspace, &request).unwrap();
    (store, workspace, request, result)
}

#[test]
fn schema_one_migration_preserves_existing_content() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let published = store.publish(workspace, &publication()).unwrap();
    let before = store.document(workspace, published.document_id).unwrap();
    drop(store);
    // Removing the sole schema-2 table reconstructs the schema-1 database layout.
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch("DROP TABLE private_ui; PRAGMA user_version=1;")
        .unwrap();
    drop(connection);
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.document(workspace, published.document_id).unwrap(),
        before
    );
    drop(store);
    let connection = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        2
    );
    // Schema 2 keeps the table an older binary expects, though nothing uses it any more.
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM private_ui", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    connection.pragma_update(None, "user_version", 3).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::SchemaVersion(3))));
}

fn edit(request: &PublishRequest, result: &PublishResult, revision: u64) -> PublishRequest {
    let mut update = request.clone();
    update.request_id = Id::new_v4();
    update.document_id = Some(result.document_id);
    update.expected_revision = Some(revision);
    update
}

#[test]
fn publication_replays_after_later_edits_and_rejects_payload_reuse() {
    let (mut store, workspace, request, result) = setup();
    let mut update = edit(&request, &result, 1);
    update.elements[0].body = "Changed".into();
    store.publish(workspace, &update).unwrap();
    assert_eq!(store.publish(workspace, &request).unwrap(), result);
    let mut changed = request.clone();
    changed.title = "Changed payload".into();
    assert!(matches!(
        store.publish(workspace, &changed),
        Err(Error::RequestConflict)
    ));
    assert_eq!(
        store
            .document(workspace, result.document_id)
            .unwrap()
            .revision,
        2
    );
}

#[test]
fn stale_revision_and_invalid_refs_roll_back_without_consuming_request() {
    let (mut store, workspace, request, result) = setup();
    let mut update = edit(&request, &result, 0);
    assert!(matches!(
        store.publish(workspace, &update),
        Err(Error::Conflict { current: 1 })
    ));
    update.expected_revision = Some(1);
    update.relationships[0].to = Id::new_v4();
    update.elements[0].body = "Must roll back".into();
    assert!(matches!(
        store.publish(workspace, &update),
        Err(Error::Invalid(_))
    ));
    let current = store.document(workspace, result.document_id).unwrap();
    assert_eq!(current.elements[&request.elements[0].id].body, "Original");
    assert_eq!(current.revision, 1);
    update.relationships[0].to = request.elements[1].id;
    assert_eq!(store.publish(workspace, &update).unwrap().revision, 2);
}

#[test]
fn acceptance_tracks_semantics_and_undo_preserves_unrelated_edits() {
    let (mut store, workspace, request, result) = setup();
    let id = request.elements[0].id;
    let accepted = store
        .apply(
            workspace,
            result.document_id,
            1,
            &ContentAction::Accept { ids: vec![id] },
        )
        .unwrap();
    let mut update = edit(&request, &result, 2);
    update.elements = vec![request.elements[1].clone()];
    update.elements[0].body = "Unrelated edit".into();
    update.relationships.clear();
    update.groups.clear();
    store.publish(workspace, &update).unwrap();
    let restored = store
        .undo(workspace, result.document_id, 3, accepted.undo_id)
        .unwrap();
    assert_eq!(restored.elements[&id].accepted_revision, None);
    assert_eq!(
        restored.elements[&request.elements[1].id].body,
        "Unrelated edit"
    );
    store
        .apply(
            workspace,
            result.document_id,
            4,
            &ContentAction::Accept { ids: vec![id] },
        )
        .unwrap();
    let mut update = edit(&request, &result, 5);
    update.elements[0].body = "New semantics".into();
    store.publish(workspace, &update).unwrap();
    let current = store.document(workspace, result.document_id).unwrap();
    assert_eq!(current.elements[&id].accepted_revision, Some(1));
    assert_eq!(current.elements[&id].semantic_revision, 6);
}

#[test]
fn conflicting_undo_does_not_overwrite_agent_edit() {
    let (mut store, workspace, request, result) = setup();
    let id = request.elements[0].id;
    let accepted = store
        .apply(
            workspace,
            result.document_id,
            1,
            &ContentAction::Accept { ids: vec![id] },
        )
        .unwrap();
    let mut update = edit(&request, &result, 2);
    update.elements[0].title = "Changed".into();
    store.publish(workspace, &update).unwrap();
    assert!(matches!(
        store.undo(workspace, result.document_id, 3, accepted.undo_id),
        Err(Error::UndoConflict)
    ));
    assert_eq!(
        store
            .document(workspace, result.document_id)
            .unwrap()
            .elements[&id]
            .title,
        "Changed"
    );
}

#[test]
fn archive_cascades_edges_and_undo_restores_prior_acceptance() {
    let (mut store, workspace, request, result) = setup();
    let id = request.elements[0].id;
    let edge = request.relationships[0].id;
    store
        .apply(
            workspace,
            result.document_id,
            1,
            &ContentAction::Accept {
                ids: vec![id, edge],
            },
        )
        .unwrap();
    let archived = store
        .apply(
            workspace,
            result.document_id,
            2,
            &ContentAction::Archive { ids: vec![id] },
        )
        .unwrap();
    let document = store.document(workspace, result.document_id).unwrap();
    assert!(document.elements[&id].archived);
    assert!(document.relationships[&edge].archived);
    assert!(!document.elements[&request.elements[1].id].archived);
    assert!(!document.groups[&request.groups[0].id].archived);
    let update = edit(&request, &result, 3);
    assert!(matches!(
        store.publish(workspace, &update),
        Err(Error::Invalid(_))
    ));
    let restored = store
        .undo(workspace, result.document_id, 3, archived.undo_id)
        .unwrap();
    assert!(!restored.elements[&id].archived);
    assert!(!restored.relationships[&edge].archived);
    assert_eq!(restored.elements[&id].accepted_revision, Some(1));
    assert_eq!(restored.relationships[&edge].accepted_revision, Some(1));
}

#[test]
fn archiving_group_changes_only_group_record() {
    let (mut store, workspace, request, result) = setup();
    store
        .apply(
            workspace,
            result.document_id,
            1,
            &ContentAction::Archive {
                ids: vec![request.groups[0].id],
            },
        )
        .unwrap();
    let document = store.document(workspace, result.document_id).unwrap();
    assert!(document.groups[&request.groups[0].id].archived);
    assert!(document.elements.values().all(|v| !v.archived));
    assert!(document.relationships.values().all(|v| !v.archived));
}

#[test]
fn identical_conversation_ids_under_different_agents_are_separate_workspaces() {
    let mut store = Store::open(":memory:").unwrap();
    let conversation = Id::new_v4().to_string();
    let codex = store.workspace(&key(&conversation)).unwrap().id;
    let mut claude_key = key(&conversation);
    claude_key.agent = AgentKind::Claude;
    let claude = store.workspace(&claude_key).unwrap().id;
    assert_ne!(codex, claude);
    let result = store.publish(codex, &publication()).unwrap();
    assert!(store.documents(claude).unwrap().is_empty());
    assert!(store.document(claude, result.document_id).is_err());
    assert_eq!(store.workspace(&claude_key).unwrap().id, claude);
}

#[test]
fn workspace_identity_survives_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("exact-thread")).unwrap().id;
    let request = publication();
    let result = store.publish(workspace, &request).unwrap();
    let other = store.workspace(&key("other-thread")).unwrap().id;
    let mut other_agent_key = key("exact-thread");
    other_agent_key.agent = AgentKind::Claude;
    assert_ne!(store.workspace(&other_agent_key).unwrap().id, workspace);
    let mut other_project_key = key("exact-thread");
    other_project_key.project = "/other-project".into();
    assert_ne!(store.workspace(&other_project_key).unwrap().id, workspace);
    assert!(store.document(other, result.document_id).is_err());
    store
        .publish(workspace, &edit(&request, &result, 1))
        .unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.workspace(&key("exact-thread")).unwrap().id, workspace);
    assert_eq!(
        store
            .document(workspace, result.document_id)
            .unwrap()
            .revision,
        2
    );
}

#[test]
fn question_snapshot_and_delivery_persist_without_resend() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread")).unwrap().id;
    let publication = publication();
    let result = store.publish(workspace, &publication).unwrap();
    let request = PrepareQuestion {
        request_id: Id::new_v4(),
        generation: 7,
        selection: Selection {
            document_id: result.document_id,
            revision: 1,
            ids: vec![publication.relationships[0].id],
        },
        text: "Explain this flow".into(),
        mode: DeliveryMode::Start,
        intent: None,
        quoted: None,
    };
    let prepared = store.prepare_question(workspace, &request).unwrap();
    assert_eq!(prepared.snapshot.elements.len(), 2);
    let mut edit = edit(&publication, &result, 1);
    edit.elements[0].body = "Changed later".into();
    store.publish(workspace, &edit).unwrap();
    assert_eq!(
        store.prepare_question(workspace, &request).unwrap(),
        prepared
    );
    store
        .update_delivery(
            workspace,
            request.request_id,
            7,
            &DeliveryOutcome::Pending,
            DeliveryOutcome::Submitted,
        )
        .unwrap();
    assert!(
        store
            .update_delivery(
                workspace,
                request.request_id,
                7,
                &DeliveryOutcome::Pending,
                DeliveryOutcome::Submitted
            )
            .is_err()
    );
    assert_eq!(
        store
            .invalidate_generation(workspace, 7, "disconnected")
            .unwrap(),
        1
    );
    drop(store);
    let store = Store::open(&path).unwrap();
    let question = store.question(workspace, request.request_id).unwrap();
    assert_eq!(
        question.snapshot.elements[&publication.elements[0].id].body,
        "Original"
    );
    assert!(matches!(question.outcome, DeliveryOutcome::Unknown { .. }));
    assert_eq!(store.questions(workspace).unwrap().len(), 1);
}

#[test]
fn shared_questions_survive_retirement_and_resume() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("shared-thread")).unwrap().id;
    let publication = publication();
    let result = store.publish(workspace, &publication).unwrap();
    let mut request = PrepareQuestion {
        request_id: Id::new_v4(),
        generation: 1,
        selection: Selection {
            document_id: result.document_id,
            revision: 1,
            ids: vec![publication.elements[0].id],
        },
        text: "Explain the selected content".into(),
        mode: DeliveryMode::Share,
        intent: None,
        quoted: None,
    };
    let shared = store.prepare_question(workspace, &request).unwrap();
    request.request_id = Id::new_v4();
    request.mode = DeliveryMode::Start;
    let native = store.prepare_question(workspace, &request).unwrap();
    assert_eq!(
        store
            .invalidate_generation(workspace, 1, "disconnected")
            .unwrap(),
        1
    );
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(
        store.workspace(&key("shared-thread")).unwrap().id,
        workspace
    );
    assert_eq!(
        store.question(workspace, shared.request_id).unwrap(),
        shared
    );
    assert!(matches!(
        store
            .question(workspace, native.request_id)
            .unwrap()
            .outcome,
        DeliveryOutcome::Failed { .. }
    ));
}

#[test]
fn stale_selection_wrong_generation_and_illegal_delivery_transition_fail() {
    let (mut store, workspace, publication, result) = setup();
    let mut request = PrepareQuestion {
        request_id: Id::new_v4(),
        generation: 1,
        selection: Selection {
            document_id: result.document_id,
            revision: 0,
            ids: vec![publication.elements[0].id],
        },
        text: "Why?".into(),
        mode: DeliveryMode::Queue,
        intent: None,
        quoted: None,
    };
    assert!(matches!(
        store.prepare_question(workspace, &request),
        Err(Error::Conflict { current: 1 })
    ));
    request.selection.revision = 1;
    store.prepare_question(workspace, &request).unwrap();
    request.text = "Different payload".into();
    assert!(matches!(
        store.prepare_question(workspace, &request),
        Err(Error::RequestConflict)
    ));
    assert!(
        store
            .update_delivery(
                workspace,
                request.request_id,
                2,
                &DeliveryOutcome::Pending,
                DeliveryOutcome::Submitted
            )
            .is_err()
    );
    assert!(
        store
            .update_delivery(
                workspace,
                request.request_id,
                1,
                &DeliveryOutcome::Pending,
                DeliveryOutcome::Started {
                    turn_id: "turn".into()
                }
            )
            .is_err()
    );
    store
        .update_delivery(
            workspace,
            request.request_id,
            1,
            &DeliveryOutcome::Pending,
            DeliveryOutcome::Submitted,
        )
        .unwrap();
    let queued = DeliveryOutcome::Queued {
        reason: Some("native queue receipt".into()),
    };
    store
        .update_delivery(
            workspace,
            request.request_id,
            1,
            &DeliveryOutcome::Submitted,
            queued.clone(),
        )
        .unwrap();
    store
        .update_delivery(
            workspace,
            request.request_id,
            1,
            &queued,
            DeliveryOutcome::Started {
                turn_id: "native-turn".into(),
            },
        )
        .unwrap();
    assert_eq!(
        store.invalidate_generation(workspace, 1, "switch").unwrap(),
        0
    );
}

#[test]
fn concurrent_connections_reject_stale_writes_and_share_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut first = Store::open(&path).unwrap();
    let mut second = Store::open(&path).unwrap();
    let workspace = first.workspace(&key("thread")).unwrap().id;
    let request = publication();
    let result = first.publish(workspace, &request).unwrap();
    assert_eq!(second.publish(workspace, &request).unwrap(), result);
    let mut update = edit(&request, &result, 1);
    first.publish(workspace, &update).unwrap();
    update.request_id = Id::new_v4();
    assert!(matches!(
        second.publish(workspace, &update),
        Err(Error::Conflict { current: 2 })
    ));
    assert_eq!(
        second
            .document(workspace, result.document_id)
            .unwrap()
            .revision,
        2
    );
}

#[test]
fn bounds_duplicate_ids_and_terminal_controls_are_handled() {
    let (mut store, workspace, request, result) = setup();
    let mut update = edit(&request, &result, 1);
    update.elements[0].body = "x".repeat(MAX_TEXT_BYTES + 1);
    assert!(matches!(
        store.publish(workspace, &update),
        Err(Error::Invalid(_))
    ));
    update.elements[0].body.clear();
    update.elements.push(update.elements[0].clone());
    assert!(matches!(
        store.publish(workspace, &update),
        Err(Error::Invalid(_))
    ));
    assert_eq!(terminal_safe("a\x1b[2J\r\nb"), "a\\u{1b}[2J\\u{d}\nb");
    assert_eq!(
        store
            .document(workspace, result.document_id)
            .unwrap()
            .revision,
        1
    );
}

#[test]
fn publication_result_failure_rolls_back_content_transaction() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread")).unwrap().id;
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute_batch("CREATE TRIGGER fail_result BEFORE INSERT ON publications BEGIN SELECT RAISE(ABORT, 'injected publication result failure'); END;").unwrap();
    let request = publication();
    assert!(matches!(
        store.publish(workspace, &request),
        Err(Error::Sql(_))
    ));
    assert!(store.documents(workspace).unwrap().is_empty());
    connection
        .execute_batch("DROP TRIGGER fail_result")
        .unwrap();
    assert_eq!(store.publish(workspace, &request).unwrap().revision, 1);
}

#[test]
fn simultaneous_writers_commit_exactly_one_expected_revision() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread")).unwrap().id;
    let request = publication();
    let result = store.publish(workspace, &request).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|index| {
            let barrier = barrier.clone();
            let path = path.clone();
            let mut update = edit(&request, &result, 1);
            update.elements[0].body = format!("Writer {index}");
            std::thread::spawn(move || {
                let mut store = Store::open(path).unwrap();
                barrier.wait();
                store.publish(workspace, &update)
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(Error::Conflict { current: 2 })))
            .count(),
        1
    );
    assert_eq!(
        store
            .document(workspace, result.document_id)
            .unwrap()
            .revision,
        2
    );
}

#[test]
fn unknown_delivery_requires_new_request_for_retry() {
    let (mut store, workspace, publication, result) = setup();
    let mut request = PrepareQuestion {
        request_id: Id::new_v4(),
        generation: 1,
        selection: Selection {
            document_id: result.document_id,
            revision: 1,
            ids: vec![publication.elements[0].id],
        },
        text: "Explain".into(),
        mode: DeliveryMode::Start,
        intent: None,
        quoted: None,
    };
    store.prepare_question(workspace, &request).unwrap();
    store
        .update_delivery(
            workspace,
            request.request_id,
            1,
            &DeliveryOutcome::Pending,
            DeliveryOutcome::Submitted,
        )
        .unwrap();
    let unknown = DeliveryOutcome::Unknown {
        reason: "timeout".into(),
    };
    store
        .update_delivery(
            workspace,
            request.request_id,
            1,
            &DeliveryOutcome::Submitted,
            unknown.clone(),
        )
        .unwrap();
    assert!(
        store
            .update_delivery(
                workspace,
                request.request_id,
                1,
                &unknown,
                DeliveryOutcome::Pending
            )
            .is_err()
    );
    assert!(
        store
            .update_delivery(
                workspace,
                request.request_id,
                1,
                &unknown,
                DeliveryOutcome::Submitted
            )
            .is_err()
    );
    let original_id = request.request_id;
    request.request_id = Id::new_v4();
    request.generation = 2;
    assert_eq!(
        store.prepare_question(workspace, &request).unwrap().outcome,
        DeliveryOutcome::Pending
    );
    assert_eq!(
        store.question(workspace, original_id).unwrap().outcome,
        unknown
    );
}

fn element_input(title: &str) -> ElementInput {
    ElementInput {
        id: Id::new_v4(),
        title: title.into(),
        body: String::new(),
        kind: ElementKind::Step,
        source: None,
    }
}

fn link_input(from: Id, to: Id) -> RelationshipInput {
    RelationshipInput {
        id: Id::new_v4(),
        from,
        to,
        label: "next".into(),
        direction: Direction::Directed,
        manual: false,
    }
}

/// Record IDs in the order the list and the diagram number them.
fn numbered(store: &Store, workspace: Id, document: Id) -> Vec<Id> {
    store.document(workspace, document).unwrap().list_order()
}

/// Three elements, a link and a group: numbered in that order on the first publication.
fn three_steps(store: &mut Store, workspace: Id) -> (PublishRequest, PublishResult, Vec<Id>) {
    let mut request = publication();
    request.elements = ["First", "Second", "Third"]
        .into_iter()
        .map(element_input)
        .collect();
    let ids: Vec<Id> = request.elements.iter().map(|item| item.id).collect();
    request.relationships = vec![link_input(ids[0], ids[1])];
    request.groups[0].members = ids.iter().copied().collect();
    let result = store.publish(workspace, &request).unwrap();
    let mut published = ids;
    published.push(request.relationships[0].id);
    published.push(request.groups[0].id);
    assert_eq!(numbered(store, workspace, result.document_id), published);
    (request, result, published)
}

#[test]
fn publishing_never_renumbers_existing_records() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (request, result, published) = three_steps(&mut store, workspace);
    let document = result.document_id;
    let first = request.elements[0].id;
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![first] },
        )
        .unwrap();

    // Revising only the second element keeps it in its place.
    let mut revision = edit(&request, &result, 2);
    revision.elements = vec![request.elements[1].clone()];
    revision.relationships.clear();
    revision.groups.clear();
    revision.elements[0].body = "Revised".into();
    store.publish(workspace, &revision).unwrap();
    assert_eq!(numbered(&store, workspace, document), published);

    // Sending everything in reverse order renumbers nothing and keeps acceptance.
    let mut reversed = edit(&request, &result, 3);
    reversed.elements.reverse();
    store.publish(workspace, &reversed).unwrap();
    assert_eq!(numbered(&store, workspace, document), published);
    let stored = store.document(workspace, document).unwrap();
    assert_eq!(stored.elements[&first].accepted_revision, Some(1));
    assert_eq!(stored.elements[&first].semantic_revision, 1);

    // A new element in the middle of a request and a new link go after the last element or
    // link; the group, which the list does not show, is numbered after them.
    let mut added = edit(&request, &result, 4);
    let new = element_input("New");
    added.elements.insert(1, new.clone());
    let new_link = link_input(new.id, request.elements[0].id);
    added.relationships.insert(0, new_link.clone());
    store.publish(workspace, &added).unwrap();
    let mut expected = published.clone();
    let group = expected.pop().unwrap();
    assert_eq!(group, request.groups[0].id);
    expected.extend([new.id, new_link.id, group]);
    assert_eq!(numbered(&store, workspace, document), expected);
}

#[test]
fn a_new_element_after_an_archived_last_one_takes_a_new_position() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (request, result, published) = three_steps(&mut store, workspace);
    let document = result.document_id;
    let group = request.groups[0].id;
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Archive { ids: vec![group] },
        )
        .unwrap();
    let archived = store.document(workspace, document).unwrap().groups[&group].order;

    let mut added = edit(&request, &result, 2);
    let new = element_input("New");
    added.elements = vec![new.clone()];
    added.relationships.clear();
    added.groups.clear();
    store.publish(workspace, &added).unwrap();
    let stored = store.document(workspace, document).unwrap();
    assert!(Some(stored.elements[&new.id].order) > archived);
    // Numbered before the group all the same: groups come after every element and link.
    let mut expected = published;
    assert_eq!(expected.pop(), Some(group));
    expected.extend([new.id, group]);
    assert_eq!(stored.list_order(), expected);
}

#[test]
fn a_document_stored_before_positions_keeps_its_numbering_and_appends() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (request, result, _) = three_steps(&mut store, workspace);
    let document = result.document_id;
    drop(store);

    // As stored before: no position on links and groups, every element at the default 0.
    let connection = rusqlite::Connection::open(&path).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM documents WHERE id=?1",
            [document.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let mut stored: serde_json::Value = serde_json::from_str(&content).unwrap();
    for records in ["relationships", "groups"] {
        for record in stored[records].as_object_mut().unwrap().values_mut() {
            record.as_object_mut().unwrap().remove("order");
        }
    }
    for record in stored["elements"].as_object_mut().unwrap().values_mut() {
        record["order"] = 0.into();
    }
    connection
        .execute(
            "UPDATE documents SET content=?2 WHERE id=?1",
            rusqlite::params![document.to_string(), stored.to_string()],
        )
        .unwrap();
    drop(connection);

    // Today's numbering: elements by order and ID, then links by ID, then groups by ID.
    let mut store = Store::open(&path).unwrap();
    let before = store.document(workspace, document).unwrap();
    let mut today: Vec<Id> = before.elements.keys().copied().collect();
    today.push(request.relationships[0].id);
    today.push(request.groups[0].id);
    assert_eq!(before.list_order(), today);

    let mut added = edit(&request, &result, 1);
    let new = element_input("New");
    added.elements = vec![new.clone()];
    added.relationships = vec![link_input(new.id, request.elements[0].id)];
    added.groups.clear();
    store.publish(workspace, &added).unwrap();
    // What it adds follows the last link; the group stays after every element and link.
    assert_eq!(today.pop(), Some(request.groups[0].id));
    today.extend([new.id, added.relationships[0].id, request.groups[0].id]);
    assert_eq!(numbered(&store, workspace, document), today);
}

/// Every record's ID with the revision that first published it.
fn created_revisions(document: &Document) -> BTreeMap<Id, Option<u64>> {
    document
        .elements
        .values()
        .map(|item| (item.id, item.created_revision))
        .chain(
            document
                .relationships
                .values()
                .map(|item| (item.id, item.created_revision)),
        )
        .chain(
            document
                .groups
                .values()
                .map(|item| (item.id, item.created_revision)),
        )
        .collect()
}

#[test]
fn created_revision_is_set_at_the_first_publication_and_never_changed() {
    let (mut store, workspace, request, result) = setup();
    let document = result.document_id;
    let first = request.elements[0].id;
    let created = created_revisions(&store.document(workspace, document).unwrap());
    assert!(created.values().all(|revision| *revision == Some(1)));

    // Revising every record keeps it; a record added by the revision gets the revision.
    let mut revision = edit(&request, &result, 1);
    revision.elements[0].body = "Revised".into();
    revision.relationships[0].label = "revised".into();
    revision.groups[0].title = "Revised".into();
    let new = element_input("New");
    revision.elements.push(new.clone());
    store.publish(workspace, &revision).unwrap();
    let stored = store.document(workspace, document).unwrap();
    assert_eq!(stored.elements[&first].semantic_revision, 2);
    assert_eq!(stored.elements[&new.id].created_revision, Some(2));
    let mut expected = created;
    expected.insert(new.id, Some(2));
    assert_eq!(created_revisions(&stored), expected);

    // Accept, drop, undo, close and reopen keep it too.
    store
        .apply(
            workspace,
            document,
            2,
            &ContentAction::Accept { ids: vec![first] },
        )
        .unwrap();
    let dropped = store
        .apply(
            workspace,
            document,
            3,
            &ContentAction::Archive { ids: vec![first] },
        )
        .unwrap();
    assert_eq!(
        created_revisions(&store.document(workspace, document).unwrap()),
        expected
    );
    store.undo(workspace, document, 4, dropped.undo_id).unwrap();
    store
        .apply(workspace, document, 5, &ContentAction::Close {})
        .unwrap();
    store
        .apply(workspace, document, 6, &ContentAction::Reopen {})
        .unwrap();
    assert_eq!(
        created_revisions(&store.document(workspace, document).unwrap()),
        expected
    );
}

#[test]
fn a_document_stored_before_created_revisions_loads_without_them() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let request = publication();
    let result = store.publish(workspace, &request).unwrap();
    let document = result.document_id;
    drop(store);

    // As stored before: no record has a created revision.
    let connection = rusqlite::Connection::open(&path).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM documents WHERE id=?1",
            [document.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let mut stored: serde_json::Value = serde_json::from_str(&content).unwrap();
    for records in ["elements", "relationships", "groups"] {
        for record in stored[records].as_object_mut().unwrap().values_mut() {
            assert!(
                record
                    .as_object_mut()
                    .unwrap()
                    .remove("created_revision")
                    .is_some()
            );
        }
    }
    connection
        .execute(
            "UPDATE documents SET content=?2 WHERE id=?1",
            rusqlite::params![document.to_string(), stored.to_string()],
        )
        .unwrap();
    drop(connection);

    // The records stored before stay without one, also when revised; a new one gets one.
    let mut store = Store::open(&path).unwrap();
    let loaded = store.document(workspace, document).unwrap();
    assert!(
        created_revisions(&loaded)
            .iter()
            .all(|(_, revision)| revision.is_none())
    );
    let mut revision = edit(&request, &result, 1);
    revision.elements[0].body = "Revised".into();
    let new = element_input("New");
    revision.elements.push(new.clone());
    store.publish(workspace, &revision).unwrap();
    let stored = store.document(workspace, document).unwrap();
    assert_eq!(
        stored.elements[&request.elements[0].id].created_revision,
        None
    );
    assert_eq!(stored.elements[&new.id].created_revision, Some(2));
}

#[test]
fn undo_records_are_listed_in_order_and_conflicts_discard_them() {
    let (mut store, workspace, request, result) = setup();
    let id = request.elements[0].id;
    let document = result.document_id;
    let first = store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![id] },
        )
        .unwrap();
    let second = store
        .apply(
            workspace,
            document,
            2,
            &ContentAction::Archive { ids: vec![id] },
        )
        .unwrap();
    assert_eq!(
        store.undo_records(workspace, document).unwrap(),
        vec![first.undo_id, second.undo_id]
    );
    store.undo(workspace, document, 3, second.undo_id).unwrap();
    assert_eq!(
        store.undo_records(workspace, document).unwrap(),
        vec![first.undo_id]
    );
    let mut update = edit(&request, &result, 4);
    update.elements[0].title = "Changed".into();
    store.publish(workspace, &update).unwrap();
    assert!(matches!(
        store.undo(workspace, document, 5, first.undo_id),
        Err(Error::UndoConflict)
    ));
    // A record that can never apply again is discarded so it cannot block later undo.
    assert!(store.undo_records(workspace, document).unwrap().is_empty());
}

#[test]
fn close_and_reopen_check_the_revision_and_undo_reopens() {
    let (mut store, workspace, _, result) = setup();
    let document = result.document_id;
    assert!(matches!(
        store.apply(workspace, document, 0, &ContentAction::Close {}),
        Err(Error::Conflict { current: 1 })
    ));
    let closed = store
        .apply(workspace, document, 1, &ContentAction::Close {})
        .unwrap();
    assert_eq!(closed.revision, 2);
    assert!(store.is_closed(workspace, document).unwrap());
    assert_eq!(store.closed_documents(workspace).unwrap(), vec![document]);
    // The content stays in the store and in the listing.
    assert_eq!(store.documents(workspace).unwrap().len(), 1);
    assert!(matches!(
        store.apply(workspace, document, 2, &ContentAction::Close {}),
        Err(Error::Invalid(message)) if message == "document is already closed"
    ));

    let undone = store.undo_latest(workspace, document, 2).unwrap();
    assert_eq!(undone.revision, 3);
    assert!(!store.is_closed(workspace, document).unwrap());
    assert!(store.closed_documents(workspace).unwrap().is_empty());
    assert!(matches!(
        store.apply(workspace, document, 3, &ContentAction::Reopen {}),
        Err(Error::Invalid(message)) if message == "document is already open"
    ));

    store
        .apply(workspace, document, 3, &ContentAction::Close {})
        .unwrap();
    store
        .apply(workspace, document, 4, &ContentAction::Reopen {})
        .unwrap();
    assert!(!store.is_closed(workspace, document).unwrap());
    // Undoing the reopen closes the document again.
    store.undo_latest(workspace, document, 5).unwrap();
    assert!(store.is_closed(workspace, document).unwrap());
}

#[test]
fn publishing_to_a_closed_document_reopens_it_and_consumes_the_close_undo() {
    let (mut store, workspace, request, result) = setup();
    let document = result.document_id;
    let element = request.elements[0].id;
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![element] },
        )
        .unwrap();
    store
        .apply(workspace, document, 2, &ContentAction::Close {})
        .unwrap();
    let revised = store
        .publish(workspace, &edit(&request, &result, 3))
        .unwrap();
    assert_eq!(revised.revision, 4);
    assert!(!store.is_closed(workspace, document).unwrap());
    // The close can no longer be undone: one undo reaches the acceptance before it.
    assert_eq!(store.undo_records(workspace, document).unwrap().len(), 1);
    let undone = store.undo_latest(workspace, document, 4).unwrap();
    assert_eq!(undone.elements[&element].accepted_revision, None);
    assert!(!store.is_closed(workspace, document).unwrap());
}

#[test]
fn undo_records_written_before_documents_could_close_still_undo() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let request = publication();
    let result = store.publish(workspace, &request).unwrap();
    let element = request.elements[0].id;
    store
        .apply(
            workspace,
            result.document_id,
            1,
            &ContentAction::Archive { ids: vec![element] },
        )
        .unwrap();
    drop(store);
    // The record as an older binary wrote it: no closed state before and after.
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "UPDATE undo_records SET content=json_remove(content, '$.before_closed', '$.after_closed');",
        )
        .unwrap();
    let content: String = connection
        .query_row("SELECT content FROM undo_records", [], |row| row.get(0))
        .unwrap();
    assert!(!content.contains("closed"), "{content}");
    drop(connection);
    let mut store = Store::open(&path).unwrap();
    let undone = store.undo_latest(workspace, result.document_id, 2).unwrap();
    assert!(!undone.elements[&element].archived);
    assert!(!store.is_closed(workspace, result.document_id).unwrap());
}

#[test]
fn questions_and_answers_on_a_closed_document_stay_and_return_on_reopen() {
    let (mut store, workspace, request, result) = setup();
    let document = result.document_id;
    let question = PrepareQuestion {
        request_id: Id::new_v4(),
        generation: 1,
        selection: Selection {
            document_id: document,
            revision: 1,
            ids: vec![request.elements[0].id],
        },
        text: "Why this source?".into(),
        mode: DeliveryMode::Share,
        intent: None,
        quoted: None,
    };
    store.prepare_question(workspace, &question).unwrap();
    store
        .apply(workspace, document, 1, &ContentAction::Close {})
        .unwrap();
    store
        .answer_question(workspace, question.request_id, "It is stable.")
        .unwrap();
    store
        .apply(workspace, document, 2, &ContentAction::Reopen {})
        .unwrap();
    let shared = store.shared_questions(workspace).unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].answer.as_deref(), Some("It is stable."));
}

#[test]
fn closed_column_is_added_to_an_older_store_and_kept_by_older_writes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let published = store.publish(workspace, &publication()).unwrap();
    drop(store);
    // A schema-2 store an older binary created has no `closed` column.
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch("ALTER TABLE documents DROP COLUMN closed;")
        .unwrap();
    drop(connection);
    let mut store = Store::open(&path).unwrap();
    assert!(!store.is_closed(workspace, published.document_id).unwrap());
    store
        .apply(
            workspace,
            published.document_id,
            1,
            &ContentAction::Close {},
        )
        .unwrap();
    drop(store);
    // An older binary's write: its upsert names only the columns it knows.
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute(
            "INSERT INTO documents(workspace_id, id, revision, content)
             SELECT workspace_id, id, revision + 1, content FROM documents WHERE true
             ON CONFLICT(workspace_id, id) DO UPDATE SET revision=excluded.revision, content=excluded.content",
            [],
        )
        .unwrap();
    assert_eq!(
        connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        2
    );
    drop(connection);
    let store = Store::open(&path).unwrap();
    assert!(store.is_closed(workspace, published.document_id).unwrap());
}

#[test]
fn the_lane_orientation_is_chosen_at_the_first_publication_with_two_lanes_and_kept() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let request = publication();
    let result = store.publish(workspace, &request).unwrap();
    let stored = |store: &Store| store.document(workspace, result.document_id).unwrap();
    assert_eq!(
        stored(&store).lanes,
        None,
        "one lane: nothing to choose yet"
    );

    // The second lane brings the automatic choice, stored with the document.
    let mut split = edit(&request, &result, 1);
    let (a, b) = (request.elements[0].id, request.elements[1].id);
    split.groups[0].members = [a].into_iter().collect();
    split.groups.push(GroupInput {
        id: Id::new_v4(),
        title: "Sink side".into(),
        members: [b].into_iter().collect(),
    });
    store.publish(workspace, &split).unwrap();
    let chosen = stored(&store).lanes;
    assert!(chosen.is_some());
    let mut document = stored(&store);
    document.lanes = None;
    assert_eq!(GraphLayout::automatic_lanes(&document), chosen);

    // Omitted (or null) keeps it, whatever the content does; `auto` chooses again; rows and
    // columns set it.
    let other = match chosen.unwrap() {
        Lanes::Rows => Lanes::Columns,
        Lanes::Columns => Lanes::Rows,
    };
    let mut set = edit(&split, &result, 2);
    set.lanes = Some(match other {
        Lanes::Rows => LaneChoice::Rows,
        Lanes::Columns => LaneChoice::Columns,
    });
    store.publish(workspace, &set).unwrap();
    assert_eq!(stored(&store).lanes, Some(other));
    let mut kept = edit(&split, &result, 3);
    kept.elements[0].body = "Changed".into();
    store.publish(workspace, &kept).unwrap();
    assert_eq!(stored(&store).lanes, Some(other));
    let mut null = serde_json::to_value(edit(&split, &result, 4)).unwrap();
    null["lanes"] = serde_json::Value::Null;
    let null: PublishRequest = serde_json::from_value(null).unwrap();
    assert_eq!(null.lanes, None);
    store.publish(workspace, &null).unwrap();
    assert_eq!(stored(&store).lanes, Some(other));
    let mut auto = edit(&split, &result, 5);
    auto.lanes = Some(LaneChoice::Auto);
    store.publish(workspace, &auto).unwrap();
    assert_eq!(stored(&store).lanes, chosen);
    assert_eq!(
        serde_json::to_value(LaneChoice::Auto).unwrap(),
        serde_json::json!("auto")
    );

    // Absent, it is not written: documents and requests from before it read and hash the same.
    let request_json = serde_json::to_value(&request).unwrap();
    assert!(request_json.get("lanes").is_none());
    let (store, workspace, _, result) = setup();
    let document = store.document(workspace, result.document_id).unwrap();
    let json = serde_json::to_value(&document).unwrap();
    assert!(json.get("lanes").is_none());
    assert_eq!(serde_json::from_value::<Document>(json).unwrap(), document);
    let mut columns = serde_json::to_value(&document).unwrap();
    columns["lanes"] = "columns".into();
    let read: Document = serde_json::from_value(columns).unwrap();
    assert_eq!(read.lanes, Some(Lanes::Columns));
}

#[test]
fn a_diagram_built_arrow_by_arrow_keeps_its_lane_orientation() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let mut seed: u64 = 7;
    let mut pick = |below: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below
    };
    for _ in 0..25 {
        // Three lanes of one to three steps, then up to nine arrows, one publication each.
        let sizes: Vec<usize> = (0..3).map(|_| 1 + pick(3)).collect();
        let elements: Vec<ElementInput> = (0..sizes.iter().sum::<usize>())
            .map(|index| ElementInput {
                id: Id::new_v4(),
                title: format!("Step {index}"),
                body: "Does a thing".into(),
                kind: ElementKind::Step,
                source: None,
            })
            .collect();
        let mut start = 0;
        let groups = sizes
            .iter()
            .map(|size| {
                let members = elements[start..start + size]
                    .iter()
                    .map(|item| item.id)
                    .collect();
                start += size;
                GroupInput {
                    id: Id::new_v4(),
                    title: format!("Lane {start}"),
                    members,
                }
            })
            .collect();
        let mut request = PublishRequest {
            request_id: Id::new_v4(),
            document_id: None,
            expected_revision: None,
            title: "Built".into(),
            elements: elements.clone(),
            relationships: vec![],
            groups,
            lanes: None,
        };
        let result = store.publish(workspace, &request).unwrap();
        let first = store.document(workspace, result.document_id).unwrap().lanes;
        assert!(first.is_some(), "three lanes: chosen at once");
        let mut ends = BTreeSet::new();
        for revision in 1..=9 {
            let (from, to) = (pick(elements.len()), pick(elements.len()));
            if from == to || !ends.insert((from, to)) {
                continue;
            }
            request.request_id = Id::new_v4();
            request.document_id = Some(result.document_id);
            request.expected_revision = Some(
                store
                    .document(workspace, result.document_id)
                    .unwrap()
                    .revision,
            );
            request.relationships.push(RelationshipInput {
                id: Id::new_v4(),
                from: elements[from].id,
                to: elements[to].id,
                label: "next".into(),
                direction: Direction::Directed,
                manual: false,
            });
            store.publish(workspace, &request).unwrap();
            let document = store.document(workspace, result.document_id).unwrap();
            assert_eq!(document.lanes, first, "revision {revision}");
            // Shown with items hidden, the diagram keeps it too.
            let visible: BTreeSet<Id> = document
                .elements
                .keys()
                .chain(document.relationships.keys())
                .chain(document.groups.keys())
                .copied()
                .filter(|_| pick(10) > 2)
                .collect();
            let layout =
                GraphLayout::new(&document, &visible, prism_core::graph::Detail::Subtitles);
            assert_eq!(Some(layout.orientation), first);
        }
    }
}

#[test]
fn questions_stored_before_intents_load_and_explain_requests_keep_theirs() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread")).unwrap().id;
    let publication = publication();
    let result = store.publish(workspace, &publication).unwrap();
    let ask = PrepareQuestion {
        request_id: Id::new_v4(),
        generation: 1,
        selection: Selection {
            document_id: result.document_id,
            revision: 1,
            ids: vec![publication.elements[0].id],
        },
        text: "Item 1: Source".into(),
        mode: DeliveryMode::Share,
        intent: None,
        quoted: None,
    };
    let explain = PrepareQuestion {
        request_id: Id::new_v4(),
        text: "Item 1: Source\nExplain".into(),
        intent: Some(Intent::Explain),
        ..ask.clone()
    };
    store.prepare_question(workspace, &ask).unwrap();
    store.prepare_question(workspace, &explain).unwrap();
    // A resend with the same request ID but another intent is another request.
    for changed in [
        PrepareQuestion {
            intent: Some(Intent::Explain),
            ..ask.clone()
        },
        PrepareQuestion {
            intent: None,
            ..explain.clone()
        },
    ] {
        assert!(matches!(
            store.prepare_question(workspace, &changed),
            Err(Error::RequestConflict)
        ));
    }

    // An ordinary question is stored as before; the explain request stores its intent.
    let connection = rusqlite::Connection::open(&path).unwrap();
    let content = |request: Id| -> String {
        connection
            .query_row(
                "SELECT content FROM questions WHERE request_id=?1",
                [request.to_string()],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!(!content(ask.request_id).contains("intent"));
    assert!(content(explain.request_id).contains(r#""intent":"explain""#));
    // A question an older binary wrote, without intent and answer, loads as an ordinary ask.
    let mut older: serde_json::Value = serde_json::from_str(&content(ask.request_id)).unwrap();
    older.as_object_mut().unwrap().remove("answer");
    connection
        .execute(
            "UPDATE questions SET content=?2 WHERE request_id=?1",
            [ask.request_id.to_string(), older.to_string()],
        )
        .unwrap();
    drop(connection);
    let store = Store::open(&path).unwrap();
    let loaded = store.question(workspace, ask.request_id).unwrap();
    assert_eq!((loaded.intent, loaded.answer), (None, None));
    assert_eq!(
        store
            .question(workspace, explain.request_id)
            .unwrap()
            .intent,
        Some(Intent::Explain)
    );
}

fn bookmark(ids: Vec<Id>, quote: Option<&str>) -> ContentAction {
    ContentAction::Bookmark {
        ids,
        quote: quote.map(str::to_owned),
    }
}

/// The document's bookmarks as (item, quote, order), in the order they were made.
fn bookmarks(store: &Store, workspace: Id, document: Id) -> Vec<(Id, Option<String>, u64)> {
    let mut marks: Vec<_> = store
        .document(workspace, document)
        .unwrap()
        .bookmarks
        .into_values()
        .map(|mark| (mark.item, mark.quote, mark.order))
        .collect();
    marks.sort_by_key(|(_, _, order)| *order);
    marks
}

#[test]
fn bookmarks_mark_items_and_selections_at_the_expected_revision() {
    let (mut store, workspace, request, result) = setup();
    let document = result.document_id;
    let [source, sink] = [request.elements[0].id, request.elements[1].id];
    let link = request.relationships[0].id;
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Archive { ids: vec![sink] },
        )
        .unwrap();
    assert!(matches!(
        store.apply(workspace, document, 1, &bookmark(vec![source], None)),
        Err(Error::Conflict { current: 2 })
    ));

    // A dropped item and an arrow can be bookmarked too; each mark is a new revision.
    let marked = store
        .apply(
            workspace,
            document,
            2,
            &bookmark(vec![source, sink, link], None),
        )
        .unwrap();
    assert_eq!(marked.revision, 3);
    store
        .apply(
            workspace,
            document,
            3,
            &bookmark(vec![source], Some("Orig")),
        )
        .unwrap();
    store
        .apply(
            workspace,
            document,
            4,
            &bookmark(vec![source], Some("inal")),
        )
        .unwrap();
    assert_eq!(
        bookmarks(&store, workspace, document),
        vec![
            (source, None, 0),
            (sink, None, 1),
            (link, None, 2),
            (source, Some("Orig".into()), 3),
            (source, Some("inal".into()), 4),
        ]
    );

    // Refused, and nothing changes: a mark made already, a quote for several items or
    // without text, an unknown item, an ID that is no bookmark.
    for (action, message) in [
        (bookmark(vec![source], None), "item is already bookmarked"),
        (
            bookmark(vec![source], Some("Orig")),
            "text is already bookmarked",
        ),
        (
            bookmark(vec![source, sink], Some("Orig")),
            "a bookmark with a quote marks one item and needs the selected text",
        ),
        (
            bookmark(vec![source], Some("  ")),
            "a bookmark with a quote marks one item and needs the selected text",
        ),
        (
            bookmark(vec![Id::new_v4()], None),
            "bookmark of missing content",
        ),
        (
            ContentAction::Unbookmark {
                ids: vec![Id::new_v4()],
            },
            "no bookmark with this ID, nor on the whole item",
        ),
    ] {
        assert!(
            matches!(store.apply(workspace, document, 5, &action), Err(Error::Invalid(ref text)) if text == message),
            "{action:?}"
        );
    }
    assert_eq!(store.document(workspace, document).unwrap().revision, 5);

    // An item's ID removes its mark on the whole item; a bookmark's ID that bookmark.
    let quoted = store
        .document(workspace, document)
        .unwrap()
        .bookmarks
        .into_values()
        .find(|mark| mark.quote.as_deref() == Some("Orig"))
        .unwrap()
        .id;
    store
        .apply(
            workspace,
            document,
            5,
            &ContentAction::Unbookmark {
                ids: vec![source, quoted],
            },
        )
        .unwrap();
    assert_eq!(
        bookmarks(&store, workspace, document),
        vec![
            (sink, None, 1),
            (link, None, 2),
            (source, Some("inal".into()), 4)
        ]
    );
    // A new mark goes after the highest position.
    store
        .apply(workspace, document, 6, &bookmark(vec![source], None))
        .unwrap();
    assert_eq!(bookmarks(&store, workspace, document)[3], (source, None, 5));
}

#[test]
fn undo_takes_back_the_latest_bookmark_change_and_leaves_other_ones() {
    let (mut store, workspace, request, result) = setup();
    let document = result.document_id;
    let source = request.elements[0].id;
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![source] },
        )
        .unwrap();
    store
        .apply(workspace, document, 2, &bookmark(vec![source], None))
        .unwrap();
    store
        .apply(
            workspace,
            document,
            3,
            &bookmark(vec![source], Some("Original")),
        )
        .unwrap();
    store
        .apply(
            workspace,
            document,
            4,
            &ContentAction::Unbookmark { ids: vec![source] },
        )
        .unwrap();

    // Undoing the removal brings the mark back with its position; undoing an addition removes it.
    let undone = store.undo_latest(workspace, document, 5).unwrap();
    assert_eq!(undone.revision, 6);
    assert_eq!(
        bookmarks(&store, workspace, document),
        vec![(source, None, 0), (source, Some("Original".into()), 1)]
    );
    store.undo_latest(workspace, document, 6).unwrap();
    assert_eq!(
        bookmarks(&store, workspace, document),
        vec![(source, None, 0)]
    );
    // The acceptance before them is undone without touching the bookmark made after it.
    store.undo_latest(workspace, document, 7).unwrap();
    store.undo_latest(workspace, document, 8).unwrap();
    let document_now = store.document(workspace, document).unwrap();
    assert!(document_now.bookmarks.is_empty());
    assert_eq!(document_now.elements[&source].accepted_revision, None);

    // A bookmark removed since cannot be removed by an undo: the undo conflicts.
    store
        .apply(workspace, document, 9, &bookmark(vec![source], None))
        .unwrap();
    let marked = store.undo_records(workspace, document).unwrap();
    store
        .apply(
            workspace,
            document,
            10,
            &ContentAction::Unbookmark { ids: vec![source] },
        )
        .unwrap();
    assert!(matches!(
        store.undo(workspace, document, 11, *marked.last().unwrap()),
        Err(Error::UndoConflict)
    ));
}

#[test]
fn bookmarks_survive_publish_close_reopen_and_restart_and_are_ordered_across_documents() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let request = publication();
    let first = store.publish(workspace, &request).unwrap();
    let second = store.publish(workspace, &publication()).unwrap();
    let source = request.elements[0].id;
    store
        .apply(
            workspace,
            first.document_id,
            1,
            &bookmark(vec![source], Some("Original")),
        )
        .unwrap();
    // The next bookmark of the conversation, in another document, comes after it.
    let other = store
        .document(workspace, second.document_id)
        .unwrap()
        .elements
        .into_keys()
        .next()
        .unwrap();
    store
        .apply(
            workspace,
            second.document_id,
            1,
            &bookmark(vec![other], None),
        )
        .unwrap();
    assert_eq!(
        bookmarks(&store, workspace, second.document_id),
        vec![(other, None, 1)]
    );

    // The agent revises the text: the quote stays as it was bookmarked.
    let mut revised = edit(&request, &first, 2);
    revised.elements[0].body = "Rewritten".into();
    store.publish(workspace, &revised).unwrap();
    store
        .apply(workspace, first.document_id, 3, &ContentAction::Close {})
        .unwrap();
    assert_eq!(
        bookmarks(&store, workspace, first.document_id),
        vec![(source, Some("Original".into()), 0)]
    );
    store
        .apply(workspace, first.document_id, 4, &ContentAction::Reopen {})
        .unwrap();
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(
        bookmarks(&store, workspace, first.document_id),
        vec![(source, Some("Original".into()), 0)]
    );
    let listed = store.documents(workspace).unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|document| document.bookmarks.len())
            .sum::<usize>(),
        2
    );
}

#[test]
fn bookmarks_column_is_added_to_an_older_store_and_kept_by_older_writes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let request = publication();
    let published = store.publish(workspace, &request).unwrap();
    drop(store);
    // A store an older binary wrote has no `bookmarks` column; its documents load without them.
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch("ALTER TABLE documents DROP COLUMN bookmarks;")
        .unwrap();
    drop(connection);
    let mut store = Store::open(&path).unwrap();
    let loaded = store.document(workspace, published.document_id).unwrap();
    assert!(loaded.bookmarks.is_empty());
    assert_eq!(loaded.revision, 1);
    store
        .apply(
            workspace,
            published.document_id,
            1,
            &bookmark(vec![request.elements[0].id], None),
        )
        .unwrap();
    drop(store);

    // `content` keeps only what an older binary knows; its upsert names only those columns,
    // and an older binary's parse of `content` sees a document as before.
    let connection = rusqlite::Connection::open(&path).unwrap();
    let content: String = connection
        .query_row("SELECT content FROM documents", [], |row| row.get(0))
        .unwrap();
    assert!(!content.contains("bookmarks"), "{content}");
    connection
        .execute(
            "INSERT INTO documents(workspace_id, id, revision, content)
             SELECT workspace_id, id, revision + 1, content FROM documents WHERE true
             ON CONFLICT(workspace_id, id) DO UPDATE SET revision=excluded.revision, content=excluded.content",
            [],
        )
        .unwrap();
    drop(connection);
    let store = Store::open(&path).unwrap();
    assert_eq!(
        bookmarks(&store, workspace, published.document_id),
        vec![(request.elements[0].id, None, 0)]
    );
}

#[test]
fn undo_records_written_before_bookmarks_still_undo_and_keep_them() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let request = publication();
    let result = store.publish(workspace, &request).unwrap();
    let [source, sink] = [request.elements[0].id, request.elements[1].id];
    store
        .apply(
            workspace,
            result.document_id,
            1,
            &bookmark(vec![source], None),
        )
        .unwrap();
    store
        .apply(
            workspace,
            result.document_id,
            2,
            &ContentAction::Archive { ids: vec![sink] },
        )
        .unwrap();
    drop(store);
    // The archive's record as an older binary wrote it: documents without bookmarks.
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute(
            "UPDATE undo_records SET content=json_remove(content, '$.before.bookmarks', '$.after.bookmarks')
             WHERE rowid=(SELECT MAX(rowid) FROM undo_records)",
            [],
        )
        .unwrap();
    drop(connection);
    let mut store = Store::open(&path).unwrap();
    let undone = store.undo_latest(workspace, result.document_id, 3).unwrap();
    assert!(!undone.elements[&sink].archived);
    assert_eq!(
        bookmarks(&store, workspace, result.document_id),
        vec![(source, None, 0)]
    );
}

#[test]
fn bookmarks_are_bounded_per_document() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let mut request = publication();
    request.relationships.clear();
    request.groups.clear();
    request.elements = (0..MAX_BOOKMARKS)
        .map(|index| ElementInput {
            id: Id::new_v4(),
            title: format!("Item {index}"),
            body: String::new(),
            kind: ElementKind::Text,
            source: None,
        })
        .collect();
    let result = store.publish(workspace, &request).unwrap();
    let document = result.document_id;
    let ids: Vec<Id> = request.elements.iter().map(|item| item.id).collect();

    // At the limit, then refused: one more is invalid and nothing changes.
    store
        .apply(workspace, document, 1, &bookmark(ids.clone(), None))
        .unwrap();
    assert_eq!(
        store.document(workspace, document).unwrap().bookmarks.len(),
        MAX_BOOKMARKS
    );
    assert!(matches!(
        store.apply(workspace, document, 2, &bookmark(vec![ids[0]], Some("more"))),
        Err(Error::Invalid(message)) if message == format!("a document holds at most {MAX_BOOKMARKS} bookmarks")
    ));
    assert_eq!(store.document(workspace, document).unwrap().revision, 2);
}

#[test]
fn bookmark_quotes_are_bounded_and_the_document_stays_one_snapshot_record() {
    let (mut store, workspace, request, result) = setup();
    let document = result.document_id;
    let source = request.elements[0].id;
    let over = "q".repeat(MAX_QUOTE_BYTES + 1);
    assert!(matches!(
        store.apply(workspace, document, 1, &bookmark(vec![source], Some(&over))),
        Err(Error::Invalid(message)) if message == format!("bookmark quote exceeds {MAX_QUOTE_BYTES} bytes")
    ));

    // Quotes at their limit until the document, bookmarks included, would outgrow a record.
    let mut revision = 1;
    let refused = loop {
        let quote = format!("{revision:05}{}", "q".repeat(MAX_QUOTE_BYTES - 5));
        match store.apply(
            workspace,
            document,
            revision,
            &bookmark(vec![source], Some(&quote)),
        ) {
            Ok(done) => revision = done.revision,
            Err(error) => break error,
        }
    };
    assert!(
        matches!(&refused, Error::Invalid(message) if message == &format!("payload exceeds {MAX_PAYLOAD_BYTES} bytes")),
        "{refused}"
    );
    let stored = store.document(workspace, document).unwrap();
    assert_eq!(stored.revision, revision);
    let frames = prism_core::protocol::snapshot_frames(vec![stored], vec![], vec![]);
    assert!(frames.is_ok(), "the app can still load the conversation");
}

#[test]
fn bookmark_positions_are_never_given_out_twice() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let first_request = publication();
    let second_request = publication();
    let first = store
        .publish(workspace, &first_request)
        .unwrap()
        .document_id;
    let second = store
        .publish(workspace, &second_request)
        .unwrap()
        .document_id;
    let [a, b] = [first_request.elements[0].id, second_request.elements[0].id];
    store
        .apply(workspace, first, 1, &bookmark(vec![a], None))
        .unwrap();
    store
        .apply(workspace, second, 1, &bookmark(vec![b], None))
        .unwrap();
    // Removing the latest one leaves its position given out: the next bookmark takes a new one.
    store
        .apply(
            workspace,
            second,
            2,
            &ContentAction::Unbookmark { ids: vec![b] },
        )
        .unwrap();
    let c = first_request.elements[1].id;
    store
        .apply(workspace, first, 2, &bookmark(vec![c], None))
        .unwrap();
    // Undoing the removal brings the bookmark back with its own position: no two share one.
    store.undo_latest(workspace, second, 3).unwrap();
    let mut orders: Vec<u64> = [first, second]
        .into_iter()
        .flat_map(|document| bookmarks(&store, workspace, document))
        .map(|(_, _, order)| order)
        .collect();
    orders.sort();
    assert_eq!(orders, vec![0, 1, 2]);
    assert_eq!(bookmarks(&store, workspace, second), vec![(b, None, 1)]);
    assert_eq!(bookmarks(&store, workspace, first)[1], (c, None, 2));
}

#[test]
fn the_same_quote_with_other_whitespace_is_the_same_bookmark() {
    let (mut store, workspace, request, result) = setup();
    let source = request.elements[0].id;
    store
        .apply(
            workspace,
            result.document_id,
            1,
            &bookmark(vec![source], Some("First line\n\nsecond  line")),
        )
        .unwrap();
    assert!(matches!(
        store.apply(workspace, result.document_id, 2, &bookmark(vec![source], Some(" First line second line "))),
        Err(Error::Invalid(message)) if message == "text is already bookmarked"
    ));
    // The quote is kept as written, paragraphs included.
    assert_eq!(
        bookmarks(&store, workspace, result.document_id),
        vec![(source, Some("First line\n\nsecond  line".into()), 0)]
    );
}

fn element_patch(id: Id) -> ElementPatch {
    ElementPatch {
        id,
        title: None,
        body: None,
        kind: None,
        source: None,
    }
}

fn retitle(id: Id, title: &str) -> ElementPatch {
    ElementPatch {
        title: Some(title.into()),
        ..element_patch(id)
    }
}

fn patch(document: Id, revision: u64, elements: Vec<ElementPatch>) -> PatchRequest {
    PatchRequest {
        document_id: document,
        expected_revision: revision,
        elements,
    }
}

/// Three steps with a body and a source each, a link and a group, at revision 1.
fn sourced_steps(store: &mut Store, workspace: Id) -> (Id, Vec<Id>) {
    let mut request = publication();
    request.elements = ["First", "Second", "Third"]
        .into_iter()
        .map(|title| ElementInput {
            body: format!("{title} body"),
            source: Some(format!("src/{title}.rs")),
            ..element_input(title)
        })
        .collect();
    let ids: Vec<Id> = request.elements.iter().map(|item| item.id).collect();
    request.relationships = vec![link_input(ids[0], ids[1])];
    request.groups[0].members = ids.iter().copied().collect();
    let result = store.publish(workspace, &request).unwrap();
    (result.document_id, ids)
}

#[test]
fn a_patch_changes_only_the_given_fields_of_the_named_elements() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids) = sourced_steps(&mut store, workspace);
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![ids[0]] },
        )
        .unwrap();
    store
        .apply(workspace, document, 2, &bookmark(vec![ids[1]], None))
        .unwrap();
    let before = store.document(workspace, document).unwrap();

    let result = store
        .patch(
            workspace,
            &patch(
                document,
                3,
                vec![retitle(ids[2], "Last"), retitle(ids[0], "Start")],
            ),
        )
        .unwrap();
    assert_eq!(
        result,
        PatchResult {
            document_id: document,
            revision: 4,
            element_ids: vec![ids[2], ids[0]],
        }
    );

    // Only the two titles, their semantic revisions and the document revision differ: body,
    // kind, source, position, acceptance, the link, the group and the bookmark are as before.
    let mut expected = before.clone();
    expected.revision = 4;
    for (id, title) in [(ids[0], "Start"), (ids[2], "Last")] {
        let item = expected.elements.get_mut(&id).unwrap();
        item.title = title.into();
        item.semantic_revision = 4;
    }
    let after = store.document(workspace, document).unwrap();
    assert_eq!(after, expected);
    assert_eq!(after.list_order(), before.list_order());
    assert_eq!(after.elements[&ids[0]].accepted_revision, Some(1));
    assert_eq!(after.elements[&ids[1]].title, "Second");
    assert_eq!(after.elements[&ids[2]].body, "Third body");
}

#[test]
fn a_patch_clears_the_source_with_null_and_keeps_an_omitted_one() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids) = sourced_steps(&mut store, workspace);
    let arguments = serde_json::json!({"document_id": document, "expected_revision": 1, "elements": [
        {"id": ids[0], "source": null},
        {"id": ids[1], "body": "Changed"},
        {"id": ids[2], "source": "src/new.rs", "kind": "finding"},
    ]});
    let request: PatchRequest = serde_json::from_value(arguments.clone()).unwrap();
    assert_eq!(request.elements[0].source, Some(None));
    assert_eq!(request.elements[1].source, None);
    // The bridge call carries the request as JSON again: null stays null, absent stays absent.
    assert_eq!(serde_json::to_value(&request).unwrap(), arguments);

    store.patch(workspace, &request).unwrap();
    let after = store.document(workspace, document).unwrap();
    assert_eq!(after.elements[&ids[0]].source, None);
    assert_eq!(after.elements[&ids[0]].body, "First body");
    assert_eq!(
        after.elements[&ids[1]].source.as_deref(),
        Some("src/Second.rs")
    );
    assert_eq!(after.elements[&ids[1]].body, "Changed");
    assert_eq!(
        after.elements[&ids[2]].source.as_deref(),
        Some("src/new.rs")
    );
    assert_eq!(after.elements[&ids[2]].kind, ElementKind::Finding);
    assert_eq!(after.elements[&ids[2]].title, "Third");

    // Only the source is nullable, and no other field is accepted.
    for element in [
        serde_json::json!({"id": ids[0], "title": null}),
        serde_json::json!({"id": ids[0], "body": null}),
        serde_json::json!({"id": ids[0], "kind": null}),
        serde_json::json!({"id": ids[0], "title": "Kept", "archived": true}),
        serde_json::json!({"title": "No ID"}),
    ] {
        let arguments = serde_json::json!({"document_id": document, "expected_revision": 2, "elements": [element]});
        assert!(
            serde_json::from_value::<PatchRequest>(arguments.clone()).is_err(),
            "{arguments}"
        );
    }
}

#[test]
fn a_patch_moves_the_semantic_revision_only_of_changed_elements() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids) = sourced_steps(&mut store, workspace);
    let same_source = ElementPatch {
        source: Some(Some("src/Third.rs".into())),
        ..element_patch(ids[2])
    };
    store
        .patch(
            workspace,
            &patch(
                document,
                1,
                vec![
                    retitle(ids[0], "First"),
                    retitle(ids[1], "Renamed"),
                    same_source,
                ],
            ),
        )
        .unwrap();
    let after = store.document(workspace, document).unwrap();
    assert_eq!(after.revision, 2);
    let semantic: Vec<u64> = ids
        .iter()
        .map(|id| after.elements[id].semantic_revision)
        .collect();
    assert_eq!(semantic, vec![1, 2, 1]);
    assert!(
        after
            .elements
            .values()
            .all(|item| item.created_revision == Some(1))
    );
}

#[test]
fn a_refused_patch_entry_leaves_the_document_unchanged() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids) = sourced_steps(&mut store, workspace);
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Archive { ids: vec![ids[2]] },
        )
        .unwrap();
    let before = store.document(workspace, document).unwrap();
    let link = *before.relationships.keys().next().unwrap();
    // Every refused patch but the empty one first names a valid change, which must not apply.
    let refused = |store: &mut Store, entries: Vec<ElementPatch>| {
        let mut elements = vec![retitle(ids[0], "Must not apply")];
        elements.extend(entries);
        let error = store
            .patch(workspace, &patch(document, 2, elements))
            .unwrap_err();
        assert_eq!(store.document(workspace, document).unwrap(), before);
        error
    };

    for missing in [Id::new_v4(), link] {
        assert!(matches!(
            refused(&mut store, vec![retitle(missing, "Unknown")]),
            Error::NotFound(what) if what == "element"
        ));
    }
    assert!(matches!(
        refused(&mut store, vec![retitle(ids[2], "Archived")]),
        Error::Invalid(message) if message.contains("archived")
    ));
    assert!(matches!(
        refused(&mut store, vec![retitle(ids[0], "Twice")]),
        Error::Invalid(message) if message == "duplicate input ID"
    ));
    assert!(matches!(
        refused(&mut store, vec![element_patch(ids[1])]),
        Error::Invalid(message) if message == "patch entry names no field besides id"
    ));
    assert!(matches!(
        refused(
            &mut store,
            vec![retitle(ids[1], &"x".repeat(MAX_TITLE_BYTES + 1))]
        ),
        Error::Invalid(_)
    ));
    let too_many = (0..MAX_ELEMENTS)
        .map(|_| retitle(Id::new_v4(), "Many"))
        .collect();
    assert!(matches!(
        refused(&mut store, too_many),
        Error::Invalid(message) if message.starts_with("a patch names 1 to")
    ));

    assert!(matches!(
        store.patch(workspace, &patch(document, 2, vec![])),
        Err(Error::Invalid(message)) if message.starts_with("a patch names 1 to")
    ));
    assert!(matches!(
        store.patch(workspace, &patch(Id::new_v4(), 2, vec![retitle(ids[0], "Elsewhere")])),
        Err(Error::NotFound(what)) if what == "document"
    ));
    let other = store.workspace(&key("thread-2")).unwrap().id;
    assert!(matches!(
        store.patch(other, &patch(document, 2, vec![retitle(ids[0], "Elsewhere")])),
        Err(Error::NotFound(what)) if what == "document"
    ));
    assert_eq!(store.document(workspace, document).unwrap(), before);
}

#[test]
fn a_patch_checks_the_revision_and_its_retry_conflicts() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids) = sourced_steps(&mut store, workspace);
    let before = store.document(workspace, document).unwrap();
    assert!(matches!(
        store.patch(
            workspace,
            &patch(document, 0, vec![retitle(ids[0], "Stale")])
        ),
        Err(Error::Conflict { current: 1 })
    ));
    assert_eq!(store.document(workspace, document).unwrap(), before);

    let request = patch(document, 1, vec![retitle(ids[0], "Renamed")]);
    assert_eq!(store.patch(workspace, &request).unwrap().revision, 2);
    // No request ID replays it: the same patch sent again finds the revision moved on.
    assert!(matches!(
        store.patch(workspace, &request),
        Err(Error::Conflict { current: 2 })
    ));
    assert_eq!(
        store.document(workspace, document).unwrap().elements[&ids[0]].title,
        "Renamed"
    );
    // A patch writes no undo record, as a publish writes none.
    assert!(store.undo_records(workspace, document).unwrap().is_empty());
}

#[test]
fn patching_a_closed_document_reopens_it_and_consumes_the_close_undo() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids) = sourced_steps(&mut store, workspace);
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![ids[0]] },
        )
        .unwrap();
    store
        .apply(workspace, document, 2, &ContentAction::Close {})
        .unwrap();
    assert!(store.is_closed(workspace, document).unwrap());
    // A refused patch leaves it closed.
    assert!(
        store
            .patch(workspace, &patch(document, 3, vec![element_patch(ids[1])]))
            .is_err()
    );
    assert!(store.is_closed(workspace, document).unwrap());

    let patched = store
        .patch(
            workspace,
            &patch(document, 3, vec![retitle(ids[1], "Renamed")]),
        )
        .unwrap();
    assert_eq!(patched.revision, 4);
    assert!(!store.is_closed(workspace, document).unwrap());
    // The close can no longer be undone: one undo reaches the acceptance before it.
    assert_eq!(store.undo_records(workspace, document).unwrap().len(), 1);
    let undone = store.undo_latest(workspace, document, 4).unwrap();
    assert_eq!(undone.elements[&ids[0]].accepted_revision, None);
    assert_eq!(undone.elements[&ids[1]].title, "Renamed");
    assert!(!store.is_closed(workspace, document).unwrap());
}

fn reorder(document: Id, revision: u64, ids: Vec<Id>) -> ReorderRequest {
    ReorderRequest {
        document_id: document,
        expected_revision: revision,
        ids,
    }
}

/// Four steps at positions 0 to 3, then a link and a group, at revision 1: the document and
/// the steps' IDs, then the link's and the group's.
fn four_steps(store: &mut Store, workspace: Id) -> (Id, Vec<Id>, Id, Id) {
    let mut request = publication();
    request.elements = ["A", "B", "C", "D"]
        .into_iter()
        .map(element_input)
        .collect();
    let ids: Vec<Id> = request.elements.iter().map(|item| item.id).collect();
    request.relationships = vec![link_input(ids[0], ids[1])];
    request.groups[0].members = ids.iter().copied().collect();
    let result = store.publish(workspace, &request).unwrap();
    let (link, group) = (request.relationships[0].id, request.groups[0].id);
    (result.document_id, ids, link, group)
}

/// The positions of the elements `ids`, in that order.
fn orders(document: &Document, ids: &[Id]) -> Vec<u64> {
    ids.iter().map(|id| document.elements[id].order).collect()
}

#[test]
fn a_reorder_listing_every_element_sorts_the_whole_list() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, link, group) = four_steps(&mut store, workspace);
    let (a, b, c, d) = (ids[0], ids[1], ids[2], ids[3]);
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![a] },
        )
        .unwrap();
    store
        .apply(workspace, document, 2, &bookmark(vec![c], None))
        .unwrap();
    let before = store.document(workspace, document).unwrap();
    assert_eq!(before.list_order(), vec![a, b, c, d, link, group]);

    let sorted = vec![c, a, d, b];
    let result = store
        .reorder(workspace, &reorder(document, 3, sorted.clone()))
        .unwrap();
    assert_eq!(
        result,
        ReorderResult {
            document_id: document,
            revision: 4,
            element_ids: sorted.clone(),
        }
    );

    // Only the elements' positions and the document revision differ: content, semantic and
    // accepted revisions, the link, the group and the bookmark are as before.
    let mut expected = before.clone();
    expected.revision = 4;
    for (position, id) in sorted.iter().enumerate() {
        expected.elements.get_mut(id).unwrap().order = position as u64;
    }
    let after = store.document(workspace, document).unwrap();
    assert_eq!(after, expected);
    assert_eq!(after.list_order(), vec![c, a, d, b, link, group]);
    assert_eq!(after.elements[&a].accepted_revision, Some(1));
    for id in &ids {
        assert_eq!(after.elements[id].semantic_revision, 1);
        assert_eq!(after.elements[id].created_revision, Some(1));
    }
}

#[test]
fn a_reorder_of_some_elements_exchanges_only_the_positions_they_hold() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, link, group) = four_steps(&mut store, workspace);
    let (a, b, c, d) = (ids[0], ids[1], ids[2], ids[3]);
    let before = store.document(workspace, document).unwrap();
    assert_eq!(orders(&before, &ids), vec![0, 1, 2, 3]);

    // B and D hold positions 1 and 3: D, listed first, takes 1 and B takes 3.
    store
        .reorder(workspace, &reorder(document, 1, vec![d, b]))
        .unwrap();
    let after = store.document(workspace, document).unwrap();
    assert_eq!(orders(&after, &ids), vec![0, 3, 2, 1]);
    assert_eq!(after.list_order(), vec![a, d, c, b, link, group]);
    assert_eq!(after.relationships, before.relationships);
    assert_eq!(after.groups, before.groups);

    // A later publish revising B and adding E keeps the positions and adds after the last
    // record; E is numbered before the group, which comes after every element and link.
    let new = element_input("E");
    let revised = ElementInput {
        id: b,
        body: "Revised".into(),
        ..element_input("B")
    };
    let mut added = publication();
    added.document_id = Some(document);
    added.expected_revision = Some(2);
    added.elements = vec![new.clone(), revised];
    added.relationships.clear();
    added.groups.clear();
    store.publish(workspace, &added).unwrap();
    assert_eq!(
        numbered(&store, workspace, document),
        vec![a, d, c, b, link, new.id, group]
    );
    let after = store.document(workspace, document).unwrap();
    assert!(Some(after.elements[&new.id].order) > after.groups[&group].order);
}

#[test]
fn a_reorder_moves_archived_elements_too() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, link, group) = four_steps(&mut store, workspace);
    let (a, b, c, d) = (ids[0], ids[1], ids[2], ids[3]);
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Archive { ids: vec![c] },
        )
        .unwrap();

    // A dropped item keeps showing in the list with a number, so it can be listed.
    store
        .reorder(workspace, &reorder(document, 2, vec![c, a]))
        .unwrap();
    let after = store.document(workspace, document).unwrap();
    assert_eq!(after.list_order(), vec![c, b, a, d, link, group]);
    assert!(after.elements[&c].archived);
    assert!(!after.elements[&a].archived);
}

#[test]
fn a_refused_reorder_leaves_the_document_unchanged() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, link, group) = four_steps(&mut store, workspace);
    let before = store.document(workspace, document).unwrap();
    let refused = |store: &mut Store, document_id: Id, revision: u64, listed: Vec<Id>| {
        let error = store
            .reorder(workspace, &reorder(document_id, revision, listed))
            .unwrap_err();
        assert_eq!(store.document(workspace, document).unwrap(), before);
        error
    };

    // Each refused list first names two elements in a new order, which must not move.
    for missing in [link, group, Id::new_v4()] {
        assert!(matches!(
            refused(&mut store, document, 1, vec![ids[1], ids[0], missing]),
            Error::NotFound(what) if what == "element"
        ));
    }
    assert!(matches!(
        refused(&mut store, document, 1, vec![ids[1], ids[0], ids[1]]),
        Error::Invalid(message) if message == "duplicate input ID"
    ));
    let too_many = (0..=MAX_ELEMENTS).map(|_| Id::new_v4()).collect();
    for listed in [vec![], vec![ids[1]], too_many] {
        assert!(matches!(
            refused(&mut store, document, 1, listed),
            Error::Invalid(message) if message.starts_with("a reorder names 2 to")
        ));
    }
    assert!(matches!(
        refused(&mut store, document, 0, vec![ids[1], ids[0]]),
        Error::Conflict { current: 1 }
    ));
    assert!(matches!(
        refused(&mut store, Id::new_v4(), 1, vec![ids[1], ids[0]]),
        Error::NotFound(what) if what == "document"
    ));
    let other = store.workspace(&key("thread-2")).unwrap().id;
    assert!(matches!(
        store.reorder(other, &reorder(document, 1, vec![ids[1], ids[0]])),
        Err(Error::NotFound(what)) if what == "document"
    ));
    assert_eq!(store.document(workspace, document).unwrap(), before);
}

#[test]
fn elements_stored_before_positions_share_one_and_are_not_reordered() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let mut store = Store::open(&path).unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, ..) = four_steps(&mut store, workspace);
    drop(store);

    // As stored before: every element at the default 0, so the list shows them by ID.
    let connection = rusqlite::Connection::open(&path).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM documents WHERE id=?1",
            [document.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let mut stored: serde_json::Value = serde_json::from_str(&content).unwrap();
    for record in stored["elements"].as_object_mut().unwrap().values_mut() {
        record["order"] = 0.into();
    }
    connection
        .execute(
            "UPDATE documents SET content=?2 WHERE id=?1",
            rusqlite::params![document.to_string(), stored.to_string()],
        )
        .unwrap();
    drop(connection);

    // A publish since gave one more element a position of its own.
    let mut store = Store::open(&path).unwrap();
    let new = element_input("E");
    let mut added = publication();
    added.document_id = Some(document);
    added.expected_revision = Some(1);
    added.elements = vec![new.clone()];
    added.relationships.clear();
    added.groups.clear();
    store.publish(workspace, &added).unwrap();

    // The shared position is no place in the list, so no listed element may hold it: neither
    // two of the old elements nor an old one with the new one.
    let before = store.document(workspace, document).unwrap();
    for listed in [vec![ids[1], ids[0]], vec![new.id, ids[0]]] {
        assert!(matches!(
            store.reorder(workspace, &reorder(document, 2, listed)),
            Err(Error::Invalid(message)) if message == "elements sharing a position cannot be reordered"
        ));
    }
    assert_eq!(store.document(workspace, document).unwrap(), before);
}

#[test]
fn a_reorder_checks_the_revision_and_its_retry_conflicts() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, ..) = four_steps(&mut store, workspace);

    let request = reorder(document, 1, vec![ids[1], ids[0]]);
    assert_eq!(store.reorder(workspace, &request).unwrap().revision, 2);
    // No request ID replays it: the same reorder sent again finds the revision moved on.
    assert!(matches!(
        store.reorder(workspace, &request),
        Err(Error::Conflict { current: 2 })
    ));
    let after = store.document(workspace, document).unwrap();
    assert_eq!(orders(&after, &ids), vec![1, 0, 2, 3]);
    // A reorder writes no undo record, as a publish and a patch write none.
    assert!(store.undo_records(workspace, document).unwrap().is_empty());
}

#[test]
fn reordering_a_closed_document_reopens_it_and_consumes_the_close_undo() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, ..) = four_steps(&mut store, workspace);
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![ids[0]] },
        )
        .unwrap();
    store
        .apply(workspace, document, 2, &ContentAction::Close {})
        .unwrap();
    assert!(store.is_closed(workspace, document).unwrap());
    // A refused reorder leaves it closed.
    assert!(
        store
            .reorder(workspace, &reorder(document, 3, vec![ids[1]]))
            .is_err()
    );
    assert!(store.is_closed(workspace, document).unwrap());

    let reordered = store
        .reorder(workspace, &reorder(document, 3, vec![ids[1], ids[0]]))
        .unwrap();
    assert_eq!(reordered.revision, 4);
    assert!(!store.is_closed(workspace, document).unwrap());
    // The close can no longer be undone: one undo reaches the acceptance before it.
    assert_eq!(store.undo_records(workspace, document).unwrap().len(), 1);
    let undone = store.undo_latest(workspace, document, 4).unwrap();
    assert_eq!(undone.elements[&ids[0]].accepted_revision, None);
    assert_eq!(orders(&undone, &ids), vec![1, 0, 2, 3]);
    assert!(!store.is_closed(workspace, document).unwrap());
}

#[test]
fn undoing_a_drop_or_accept_made_before_a_reorder_keeps_the_new_positions() {
    let mut store = Store::open(":memory:").unwrap();
    let workspace = store.workspace(&key("thread-1")).unwrap().id;
    let (document, ids, link, group) = four_steps(&mut store, workspace);
    let (a, b, c, d) = (ids[0], ids[1], ids[2], ids[3]);
    store
        .apply(
            workspace,
            document,
            1,
            &ContentAction::Accept { ids: vec![d] },
        )
        .unwrap();
    // Dropping A drops its link to B with it.
    store
        .apply(
            workspace,
            document,
            2,
            &ContentAction::Archive { ids: vec![a] },
        )
        .unwrap();
    store
        .reorder(workspace, &reorder(document, 3, vec![d, c, b, a]))
        .unwrap();
    let reordered = vec![d, c, b, a, link, group];
    assert_eq!(numbered(&store, workspace, document), reordered);

    // The drop comes back at the element's new position, and its link with it.
    let undone = store.undo_latest(workspace, document, 4).unwrap();
    assert_eq!(undone.revision, 5);
    assert!(!undone.elements[&a].archived);
    assert!(!undone.relationships[&link].archived);
    assert_eq!(undone.list_order(), reordered);
    assert_eq!(undone.elements[&d].accepted_revision, Some(1));

    // So does the acceptance before it.
    let undone = store.undo_latest(workspace, document, 5).unwrap();
    assert_eq!(undone.elements[&d].accepted_revision, None);
    assert_eq!(undone.list_order(), reordered);
    assert_eq!(orders(&undone, &ids), vec![3, 2, 1, 0]);
    assert!(store.undo_records(workspace, document).unwrap().is_empty());
}
