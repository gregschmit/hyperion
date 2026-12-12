use loco_rs::prelude::*;
use m8r::{app::App, models::dashboards::Model};
use serial_test::serial;

#[tokio::test]
#[serial]
async fn named_dashboards_open_once_and_keep_their_order() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    for name in [" ", "a\nb", &"x".repeat(121)] {
        assert!(Model::open(db, name).await.unwrap().is_err());
    }
    let one = Model::open(db, " Z ").await.unwrap().unwrap();
    let two = Model::open(db, "A").await.unwrap().unwrap();
    assert_eq!(Model::open(db, "Z").await.unwrap().unwrap().id, one.id);
    let list = Model::list(db).await.unwrap();
    assert_eq!((list.len(), list[0].id, list[1].id), (2, one.id, two.id));
    Model::remove(db, one.id).await.unwrap();
    assert!(Model::remove(db, one.id).await.is_err());
    assert_eq!(Model::list(db).await.unwrap(), [two]);
}
