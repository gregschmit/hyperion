use loco_rs::prelude::*;

use crate::{models::sign_in_codes, settings::Settings};

pub struct Code;
#[async_trait]
impl Task for Code {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "code".to_string(),
            detail: format!(
                "Make a sign-in code, and print it. It shows this one time.\nType it on the \
                 sign-in page of a device that has no passkey yet. It works one time, for {} \
                 minutes.",
                sign_in_codes::LIFETIME.num_minutes()
            ),
        }
    }

    async fn run(&self, ctx: &AppContext, _vars: &task::Vars) -> Result<()> {
        let secret = &ctx.config.get_jwt_config()?.secret;
        let code = sign_in_codes::Model::create(&ctx.db, secret, None).await?;
        println!("{}", printed(&code, &Settings::from_context(ctx)?.url));
        Ok(())
    }
}

/// What the task prints for `code`, where m8r's pages are at `url`: the code, how long it
/// works, and the sign-in page's address. The second address is the Passkeys page's, where
/// a code leads, with the code after its `#`. A browser keeps that part to itself, so the
/// code gets into no server's log, and what only fetches the address spends nothing: the
/// sign-in page's script types the code in, and the person sends it. The script takes the
/// code out of the address, in a browser that's signed in too.
#[must_use]
pub fn printed(code: &str, url: &str) -> String {
    let url = url.trim_end_matches('/');
    let minutes = sign_in_codes::LIFETIME.num_minutes();
    format!(
        "{code}\n\nIt works one time, for {minutes} minutes. Type it on the sign-in page:\n\
         {url}\nOr open this address, which types it for you:\n{url}/passkeys#code={code}"
    )
}
