use loco_rs::prelude::*;
use m8r::{app::App, models::passkeys};
use serial_test::serial;

#[tokio::test]
#[serial]
async fn each_credential_is_unique_and_can_be_removed_separately() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let add = |id: &'static str| async move {
        let mut row = passkeys::ActiveModel::new();
        row.name = Set("Laptop".into());
        row.credential_id = Set(id.into());
        row.credential = Set("key".into());
        row.insert(db).await
    };
    let first = add("a").await.unwrap();
    let second = add("b").await.unwrap();
    assert!(add("a").await.is_err());
    passkeys::Model::remove(db, first.id).await.unwrap();
    assert!(passkeys::Model::remove(db, first.id).await.is_err());
    assert_eq!(passkeys::Model::list(db).await.unwrap(), vec![second]);
}
