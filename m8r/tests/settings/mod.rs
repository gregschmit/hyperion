use loco_rs::prelude::*;
use m8r::{
    app::App,
    settings::{self, Settings},
};
use serial_test::serial;

#[tokio::test]
#[serial]
async fn a_run_reaches_the_pages_where_they_listen() {
    let boot = boot_test::<App>().await.unwrap();
    let mut ctx = boot.app_context;
    ctx.config.server.port = 5150;
    for (binding, url) in [
        ("127.0.0.1", "http://127.0.0.1:5150"),
        ("localhost", "http://localhost:5150"),
        ("10.51.50.2", "http://10.51.50.2:5150"),
        // Every address isn't one to connect to. Pages that listen there answer on loopback.
        ("0.0.0.0", "http://127.0.0.1:5150"),
    ] {
        ctx.config.server.binding = binding.to_string();
        assert_eq!(settings::local_url(&ctx), url);
    }
}

#[tokio::test]
#[serial]
async fn m8r_is_managed_only_where_its_settings_say_so() {
    let boot = boot_test::<App>().await.unwrap();
    let mut ctx = boot.app_context;
    // Not in the tests, as in development: m8r writes nowhere outside its data directory.
    assert!(!Settings::from_context(&ctx).unwrap().managed);

    // Settings that don't say are the same.
    let mut settings = ctx.config.settings.clone().unwrap();
    settings.as_object_mut().unwrap().remove("managed");
    ctx.config.settings = Some(settings.clone());
    assert!(!Settings::from_context(&ctx).unwrap().managed);

    // Its container says so.
    settings["managed"] = true.into();
    ctx.config.settings = Some(settings);
    assert!(Settings::from_context(&ctx).unwrap().managed);
}

#[tokio::test]
#[serial]
async fn m8r_has_its_own_tools_wherever_the_settings_dont_leave_them_out() {
    let boot = boot_test::<App>().await.unwrap();
    let mut ctx = boot.app_context;
    // The tests' settings leave them out: their installers come from the network.
    assert!(!Settings::from_context(&ctx).unwrap().builtin_tools);

    // Settings that don't say have them, and no other file of m8r's says.
    let mut settings = ctx.config.settings.clone().unwrap();
    settings.as_object_mut().unwrap().remove("builtin_tools");
    ctx.config.settings = Some(settings);
    assert!(Settings::from_context(&ctx).unwrap().builtin_tools);
    for file in ["config/production.yaml", "config/development.yaml"] {
        let file = std::fs::read_to_string(file).unwrap();
        assert!(!file.contains("builtin_tools"), "{file}");
    }
}
