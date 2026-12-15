use std::sync::Arc;

use ikit_core::{RemoteSpec, StorageOptions, StorageProvider};

use super::*;
use crate::testing::app;
use crate::{AppError, MemorySecretStore, NewStorageRequest, OrgChanges};

async fn add_local(app: &App, name: &str, root: &std::path::Path) {
    app.storage_add(NewStorageRequest {
        name: name.into(),
        provider: StorageProvider::Local,
        bucket: "local".into(),
        prefix: "ikit".into(),
        profile: None,
        options: StorageOptions {
            root: Some(root.to_path_buf()),
            ..Default::default()
        },
    })
    .await
    .unwrap();
}

async fn set_backup(app: &App, name: Option<&str>) {
    crate::org_set(
        app.paths(),
        "acme",
        OrgChanges {
            backup_storage: Some(name.map(str::to_owned)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn reopen(paths: &Paths) -> App {
    App::open(paths, "acme", Arc::new(MemorySecretStore::default()))
        .await
        .unwrap()
}

#[tokio::test]
async fn copies_only_when_state_changed_and_recover_into_a_local_org() {
    let (_a, app, _) = app().await;
    let dr = tempfile::tempdir().unwrap();
    add_local(&app, "dr", dr.path()).await;

    let err = app.org_backup_run(None, None, "x").await.unwrap_err();
    assert!(err.to_string().contains("--backup-storage"), "{err}");
    let status = app.org_backup_status(None).await.unwrap();
    assert!(status.storage.is_none() && status.head.is_none());

    set_backup(&app, Some("dr")).await;
    let app = reopen(app.paths()).await;
    let first = app.org_backup_run(None, None, "backup 1").await.unwrap();
    assert!(first.written);
    assert_eq!(first.head.generation, 1);
    assert!(dr.path().join("ikit/dr/acme/HEAD.json").exists());

    let again = app.org_backup_run(None, None, "backup 2").await.unwrap();
    assert!(!again.written, "nothing changed");
    assert_eq!(again.head.generation, 1);

    add_local(&app, "second", dr.path()).await;
    let changed = app.org_backup_run(None, Some(1), "backup 3").await.unwrap();
    assert!(changed.written);
    assert_eq!(changed.head.generation, 2);
    assert_eq!(changed.pruned, 1, "--keep 1 drops the first copy");
    let (_, history) = app.org_backup_history(None, 10).await.unwrap();
    assert_eq!(
        history.iter().map(|h| h.generation).collect::<Vec<_>>(),
        [2]
    );
    let status = app.org_backup_status(None).await.unwrap();
    assert_eq!(status.storage.as_deref(), Some("dr"));
    assert_eq!(status.head.unwrap().generation, 2);

    // Another machine, with nothing but the copy's location.
    let b = tempfile::tempdir().unwrap();
    let bob = Paths::new(b.path());
    let url = format!("local:{}/ikit/dr/acme", dr.path().display());
    let r = org_recover(&bob, RemoteSpec::parse_url(&url).unwrap(), None, false)
        .await
        .unwrap();
    assert_eq!(
        (r.org.as_str(), r.copy, r.newest.generation),
        ("acme", 2, 2)
    );
    assert!(remote_spec(&bob, "acme").unwrap().is_none(), "local-only");
    let config = org_config(&bob, "acme").unwrap();
    assert_eq!(config.backup_storage.as_deref(), Some("dr"));
    assert_eq!(config.state_storage, None);
    let names: Vec<String> = reopen(&bob)
        .await
        .storage_list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["dr", "second"]);
}

#[tokio::test]
async fn copies_of_another_org_are_refused() {
    let (_a, app, _) = app().await;
    let dr = tempfile::tempdir().unwrap();
    add_local(&app, "dr", dr.path()).await;
    let remote = Remote::open(&app.org_backup_check("dr").await.unwrap()).unwrap();
    // Same folder, written as another org's.
    let head = new_head("globex", 1, b"x", "c".into(), "x");
    remote.commit(None, &head, b"x".to_vec()).await.unwrap();
    let err = app.org_backup_run(Some("dr"), None, "x").await.unwrap_err();
    assert!(err.to_string().contains("globex"), "{err}");
}

#[tokio::test]
async fn backup_storage_is_guarded_and_is_the_default_for_database_backups() {
    let (_a, app, _) = app().await;
    let dir = tempfile::tempdir().unwrap();
    add_local(&app, "one", dir.path()).await;
    add_local(&app, "two", dir.path()).await;
    assert!(app.storage_or_default(None).await.is_err(), "two storages");

    set_backup(&app, Some("two")).await;
    let app = reopen(app.paths()).await;
    assert_eq!(app.storage_or_default(None).await.unwrap().name, "two");
    match app.storage_remove("two").await {
        Err(AppError::InUse { by, .. }) => assert!(by[0].contains("backup storage"), "{by:?}"),
        other => panic!("{other:?}"),
    }
    app.storage_remove("one").await.unwrap();

    set_backup(&app, None).await;
    app.storage_remove("two").await.unwrap();
}

#[tokio::test]
async fn backup_storage_must_work_without_the_orgs_secrets() {
    let (_a, app, _) = app().await;
    app.profile_add(crate::AddProfile {
        kind: ikit_core::ProfileKind::Aws,
        name: "keys".into(),
        values: [
            ("region".to_owned(), "eu-west-1".to_owned()),
            ("access_key_id".to_owned(), "AKIA".to_owned()),
            ("secret_access_key".to_owned(), "s".to_owned()),
        ]
        .into(),
    })
    .await
    .unwrap();
    app.storage_add(NewStorageRequest {
        name: "s3".into(),
        provider: StorageProvider::S3,
        bucket: "b".into(),
        prefix: String::new(),
        profile: Some("keys".into()),
        options: StorageOptions::default(),
    })
    .await
    .unwrap();
    let err = app.org_backup_check("s3").await.unwrap_err().to_string();
    assert!(err.contains("secrets file"), "{err}");
}

/// A bad change is copied too, so recovery must reach the copies before it.
#[tokio::test]
async fn recover_an_older_copy_after_a_bad_change() {
    let (_a, app, _) = app().await;
    let dr = tempfile::tempdir().unwrap();
    add_local(&app, "dr", dr.path()).await;
    set_backup(&app, Some("dr")).await;
    let app = reopen(app.paths()).await;
    app.org_backup_run(None, None, "good").await.unwrap();
    add_local(&app, "bad", dr.path()).await;
    app.org_backup_run(None, None, "bad").await.unwrap();

    let spec =
        RemoteSpec::parse_url(&format!("local:{}/ikit/dr/acme", dr.path().display())).unwrap();
    let copies = org_backup_copies(&spec, 10).await.unwrap();
    assert_eq!(
        copies.iter().map(|c| c.generation).collect::<Vec<_>>(),
        [2, 1]
    );

    let b = tempfile::tempdir().unwrap();
    let bob = Paths::new(b.path());
    let r = org_recover(&bob, spec.clone(), Some(1), false)
        .await
        .unwrap();
    assert_eq!((r.copy, r.newest.generation), (1, 2));
    assert!(!r.secrets_from_copy);
    assert!(remote_spec(&bob, "acme").unwrap().is_none(), "local-only");
    let names: Vec<String> = reopen(&bob)
        .await
        .storage_list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["dr"], "the state before the bad change");

    // A copy that doesn't exist leaves nothing behind.
    let c = tempfile::tempdir().unwrap();
    let carol = Paths::new(c.path());
    assert!(org_recover(&carol, spec, Some(9), false).await.is_err());
    assert!(!carol.org("acme").dir.exists());
}
