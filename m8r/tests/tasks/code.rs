use chrono::{Duration, Utc};
use loco_rs::{boot::run_task, prelude::*, task};
use m8r::{
    app::App,
    models::sign_in_codes::{self, LIFETIME, LIVE},
    tasks::code::printed,
};
use serial_test::serial;

async fn task(ctx: &AppContext, name: &str) -> loco_rs::Result<()> {
    let vars = task::Vars::from_cli_args(Vec::new());
    run_task::<App>(ctx, Some(&name.to_string()), &vars).await
}

#[tokio::test]
#[serial]
async fn makes_a_code_that_works_for_ten_minutes() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let now = Utc::now();

    assert!(task(ctx, "code").await.is_ok());

    let rows = sign_in_codes::Entity::find().all(&ctx.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].used_at.is_none());
    let lasts = rows[0].expires_at.to_utc() - now;
    assert!(lasts <= LIFETIME + Duration::seconds(10) && lasts > LIFETIME - Duration::seconds(10));

    // A new code ends none that was made before, until ten work. Then the task makes one
    // more all the same, and the oldest ends for it: whoever is at the box gets a code.
    for _ in 1..LIVE {
        assert!(task(ctx, "code").await.is_ok());
    }
    let oldest = rows[0].id;
    assert!(task(ctx, "code").await.is_ok());
    let rows = sign_in_codes::Entity::find().all(&ctx.db).await.unwrap();
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().all(|row| row.id != oldest));

    // No task makes a link that signs in.
    assert!(task(ctx, "link").await.is_err());
}

#[test]
fn prints_the_code_how_long_it_works_and_where_to_type_it() {
    // A trailing slash of the configured address makes no second one.
    for url in ["https://m8r.example.com", "https://m8r.example.com/"] {
        assert_eq!(
            printed("kfmt-wrpx", url),
            "kfmt-wrpx\n\n\
             It works one time, for 10 minutes. Type it on the sign-in page:\n\
             https://m8r.example.com\n\
             Or open this address, which types it for you:\n\
             https://m8r.example.com/passkeys#code=kfmt-wrpx"
        );
    }
    // No address has the code where a server reads it: a browser sends nothing of what
    // comes after the `#`.
    let said = printed("kfmt-wrpx", "https://m8r.example.com");
    let before_the_hash: Vec<&str> = said
        .lines()
        .filter(|line| line.starts_with("https://"))
        .map(|line| line.split('#').next().unwrap())
        .collect();
    assert_eq!(
        before_the_hash,
        [
            "https://m8r.example.com",
            "https://m8r.example.com/passkeys"
        ]
    );
}
