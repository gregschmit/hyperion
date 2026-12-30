//! m8r's own tools (`src/builtin.toml`), which the tests' settings leave out and these
//! tests bring back. The sandbox has stand-ins for the tools and for `curl`, so nothing here
//! reaches the network and nothing installs anything.

use std::fs;

use loco_rs::prelude::*;
use m8r::{
    app::App,
    dotfiles::{self, Account, File},
    models::{errors, settings as record, tools as rows},
    settings::Settings,
};
use serial_test::serial;

use super::{account, alone, names, open, read, row, settle, tool, update, Origin};
use crate::support::Sandbox;

/// The sandbox's account, where m8r brings its own tools.
fn with_own(sandbox: &Sandbox, ctx: &AppContext) -> Account {
    let account = account(sandbox, ctx, true);
    Account {
        settings: Settings {
            builtin_tools: true,
            ..account.settings
        },
        home: account.home,
    }
}

/// Stand-ins for what m8r's own tools run. `claude` and `gh` are installed, and `gh` is the
/// newest. `codex` isn't installed, and its installer installs nothing. `glab` is an older
/// one, and no newer one can be had. `glab` takes a token.
fn stand_ins(sandbox: &Sandbox) {
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    sandbox.tool(
        "curl",
        &format!(
            "case \"$*\" in\n\
             *url_effective*) printf 'https://example.com/releases/v9.9.9' ;;\n\
             *install.sh*) echo \"echo an installer ran >> {at}/installers\" ;;\n\
             *) exit 22 ;;\nesac"
        ),
    );
    sandbox.tool(
        "claude",
        &format!(
            "case \"$1 $2\" in\n\
             '--version '*) echo '9.9.9 (Claude Code)' ;;\n\
             'update '*) echo update >> {at}/claude.log ;;\n\
             'auth status') echo 'Not logged in'; exit 1 ;;\n\
             *) exit 2 ;;\nesac"
        ),
    );
    sandbox.tool(
        "gh",
        "case \"$1 $2\" in\n\
         '--version '*) echo 'gh version 9.9.9 (2026-12-01)' ;;\n\
         'auth status') echo 'Logged in to github.com' ;;\n\
         *) exit 2 ;;\nesac",
    );
    sandbox.tool(
        "glab",
        &format!(
            "case \"$1 $2\" in\n\
             '--version '*) echo 'glab 1.0.0 (abc)' ;;\n\
             'auth status') test -e {at}/glab.token && echo 'Logged in' ;;\n\
             'auth login')\n\
               if test -e {at}/refuse; then echo \"no: $(cat)\" >&2; exit 1; fi\n\
               echo \"$* for $M8R_HOST\" > {at}/glab.args\n\
               cat > {at}/glab.token ;;\n\
             *) exit 2 ;;\nesac"
        ),
    );
}

#[tokio::test]
#[serial]
async fn the_files_tool_takes_from_m8rs_own_what_it_leaves_out() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("builtin-merge");
    let own = dotfiles::builtin(&with_own(&sandbox, &boot.app_context).settings);
    let names: Vec<&str> = own.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["claude", "codex", "gh", "glab"]);
    // Each one says all that m8r needs to look after it, and to sign it in.
    for tool in &own {
        assert!(tool.install.is_some() && tool.version.is_some(), "{tool:?}");
        assert!(tool.login.is_some() && tool.status.is_some(), "{tool:?}");
    }
    let takes_a_token = |name: &str| {
        own.iter()
            .any(|tool| tool.name == name && tool.token.is_some())
    };
    assert!(takes_a_token("glab") && takes_a_token("gh"));
    // Off, m8r brings none.
    let off = account(&sandbox, &boot.app_context, true);
    assert_eq!(dotfiles::builtin(&off.settings), []);

    let file = File::parse(
        "[[tools]]\nname = \"uv\"\ninstall = \"install_tool uv\"\n\n\
         [[tools]]\nname = \"gh\"\ninstall = \"mise install gh\"\nupdate = \"mise upgrade gh\"\n\
         login = \"gh auth login\"\n",
    );
    let file = file.unwrap().with(own.clone());
    // The file's tools keep their places, and the rest of m8r's own come after.
    let names: Vec<&str> = file.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["uv", "gh", "claude", "codex", "glab"]);
    let gh = file.tool("gh").unwrap();
    let builtin = own.iter().find(|tool| tool.name == "gh").unwrap();
    assert_eq!(gh.install.as_deref(), Some("mise install gh"));
    assert_eq!(gh.update.as_deref(), Some("mise upgrade gh"));
    assert_eq!(gh.login.as_deref(), Some("gh auth login"));
    assert_eq!(gh.version, builtin.version);
    assert_eq!(gh.token, builtin.token);
    assert_eq!(gh.status, builtin.status);
    assert_eq!(
        file.tool("claude"),
        own.iter().find(|tool| tool.name == "claude")
    );
}

#[tokio::test]
#[serial]
async fn with_no_dotfiles_repo_m8r_looks_after_its_own_tools() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("builtin-alone");
    // The shell of a dotfiles test: a home of its own. No repo is in the settings yet.
    let origin = Origin::new(&sandbox);
    stand_ins(&sandbox);
    let plain = account(&sandbox, &boot.app_context, true);
    let account = with_own(&sandbox, &boot.app_context);

    // With no dotfiles repo and no tools of m8r's own, there's nothing to update.
    let refused = dotfiles::update(db, &plain, alone()).await.unwrap();
    assert_eq!(
        refused.unwrap_err(),
        "The settings name no dotfiles repo, so there's nothing to update."
    );
    dotfiles::look(db, &plain, true).await.unwrap();
    assert_eq!((names(db).await, open(db).await), (vec![], vec![]));
    let record = record::Model::get(db).await.unwrap();
    assert!(!dotfiles::updates(&record, &plain));
    assert!(dotfiles::updates(&record, &account));

    // With them, a look keeps a row for each, and says how each one is.
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(names(db).await, ["claude", "codex", "gh", "glab"]);
    assert_eq!(
        open(db).await,
        [
            (
                "tool claude".to_string(),
                "It's signed out: its status command fails.".to_string()
            ),
            (
                "tool codex".to_string(),
                "It isn't installed: its version command fails.".to_string()
            ),
            (
                "tool glab".to_string(),
                "It's signed out: its status command fails.".to_string()
            ),
        ]
    );
    assert_eq!(row(db, "claude").await.version, "9.9.9 (Claude Code)");
    assert_eq!(row(db, "gh").await.signed_in, Some(true));
    let file = dotfiles::file(&record, &account).await.unwrap();
    assert_eq!(file.tools.len(), 4);
    // No look installs anything.
    assert_eq!(read(&sandbox, "marks/installers"), "");

    // An update is of the tools alone: it clones nothing and pulls nothing. A tool that's
    // there gets its `update`, or its `install` again, and one that isn't gets its
    // `install`.
    let outcome = update(db, &account).await;
    let output = read(&sandbox, "data/update.out");
    assert!(!output.contains("git "), "{output}");
    assert_eq!(read(&sandbox, "marks/claude.log"), "update\n");
    assert_eq!(read(&sandbox, "marks/installers"), "an installer ran\n");
    assert!(output.contains("gh 9.9.9 is the newest"), "{output}");
    // No newer glab can be had here, which is that tool's error, and the others went on.
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let failed = "glab: Its install command failed at the last update of the tools: it exited";
    assert!(outcome.problems[0].starts_with(failed), "{outcome:?}");
    let glab = row(db, "glab").await;
    assert!(
        glab.error.starts_with("Its install command failed"),
        "{glab:?}"
    );
    assert_eq!((glab.installed, glab.signed_in), (Some(true), Some(false)));
    let record = record::Model::get(db).await.unwrap();
    assert!(record.tools_updated_at.is_some());
    for subject in [errors::DOTFILES, errors::FILE, errors::INSTALL] {
        assert_eq!(errors::Model::open_of(db, subject).await.unwrap(), None);
    }

    // A dotfiles repo that comes later adds its tools, and changes m8r's own by their names.
    let marks = sandbox.path("marks");
    let file = format!(
        "{}[[tools]]\nname = \"claude\"\nupdate = \"echo from the file >> {}/claude.log\"\n",
        tool(&marks, "alpha"),
        marks.display()
    );
    origin.commit(&[("m8r.toml", &file)]);
    settle(db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;
    update(db, &account).await;
    assert_eq!(names(db).await, ["alpha", "claude", "codex", "gh", "glab"]);
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    assert_eq!(
        read(&sandbox, "marks/claude.log"),
        "update\nfrom the file\n"
    );
}

#[tokio::test]
#[serial]
async fn a_tool_signs_in_with_a_token_that_m8r_keeps_nowhere() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("builtin-token");
    let _origin = Origin::new(&sandbox);
    stand_ins(&sandbox);
    let account = with_own(&sandbox, &boot.app_context);
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(row(db, "glab").await.signed_in, Some(false));
    let secret = "glpat-not-a-real-token";
    let sign_in = |name: &'static str, host: &'static str, token: &'static str| {
        let account = &account;
        async move {
            let signed = dotfiles::sign_in(db, account, name, host, token).await;
            signed.unwrap()
        }
    };

    // What m8r can't use, before the tool gets anything.
    for host in [
        "",
        "https://gitlab.com",
        "gitlab.com/group",
        "-o",
        "a b",
        "$(id)",
    ] {
        let why = sign_in("glab", host, secret).await.unwrap_err();
        assert!(why.starts_with("Give the host's name"), "{host}: {why}");
    }
    assert_eq!(
        sign_in("glab", "gitlab.com", "  ").await.unwrap_err(),
        "Paste the token."
    );
    assert_eq!(
        sign_in("claude", "claude.ai", secret).await.unwrap_err(),
        "The tool claude takes no token."
    );
    assert_eq!(
        sign_in("nothing", "gitlab.com", secret).await.unwrap_err(),
        "m8r has no tool nothing."
    );
    assert_eq!(read(&sandbox, "marks/glab.token"), "");

    // The tool refuses the token, and prints it. What m8r says of that has no token in it.
    fs::write(sandbox.path("marks/refuse"), "").unwrap();
    let why = sign_in("glab", "gitlab.example.com", secret).await;
    let why = why.unwrap_err();
    assert_eq!(
        why,
        "glab didn't take the token for gitlab.example.com: no: (the token)"
    );
    assert_eq!(row(db, "glab").await.signed_in, Some(false));
    fs::remove_file(sandbox.path("marks/refuse")).unwrap();

    // The tool takes it: the host is in its environment, the token is on its stdin, and
    // neither is on its command line. m8r asks the tool again at once.
    assert_eq!(
        sign_in("glab", " gitlab.example.com ", secret).await,
        Ok(())
    );
    assert_eq!(read(&sandbox, "marks/glab.token"), secret);
    assert_eq!(
        read(&sandbox, "marks/glab.args"),
        "auth login --hostname gitlab.example.com --stdin for gitlab.example.com\n"
    );
    let glab = row(db, "glab").await;
    assert_eq!(
        (glab.signed_in, glab.status.as_str()),
        (Some(true), "Logged in")
    );
    let open = open(db).await;
    assert!(
        !open.iter().any(|(subject, _)| subject == "tool glab"),
        "{open:?}"
    );
    // Nothing that m8r keeps has the token: no row, and no file of its data.
    let rows = rows::Model::list(db).await.unwrap();
    assert!(!format!("{rows:?}").contains(secret));
    for file in fs::read_dir(sandbox.path("data"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let text = fs::read(file.path()).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        assert!(!text.contains(secret), "{:?}", file.path());
    }
}

#[tokio::test]
#[serial]
async fn m8r_looks_after_its_own_tools_while_the_dotfiles_repo_has_no_clone() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("builtin-no-clone");
    stand_ins(&sandbox);
    let account = with_own(&sandbox, &boot.app_context);
    // The settings name a repo that nothing can clone.
    let none = sandbox.path("origin/none.git");
    let none = none.to_string_lossy().into_owned();
    settle(db, &none, &sandbox.path("git")).await;

    // A look says nothing of a repo that isn't cloned yet, and keeps m8r's own tools.
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(names(db).await, ["claude", "codex", "gh", "glab"]);
    assert_eq!(
        errors::Model::open_of(db, errors::DOTFILES).await.unwrap(),
        None
    );

    // The update can't clone it, which is the repo's error. It goes on to m8r's own tools:
    // a new account gets them before its key is at the forge.
    let outcome = update(db, &account).await;
    let cloned = format!("m8r couldn't clone the dotfiles repo {none}: ");
    assert!(outcome.problems[0].starts_with(&cloned), "{outcome:?}");
    assert_eq!(read(&sandbox, "marks/claude.log"), "update\n");
    assert_eq!(read(&sandbox, "marks/installers"), "an installer ran\n");
    assert_eq!(names(db).await, ["claude", "codex", "gh", "glab"]);
    let said = errors::Model::open_of(db, errors::DOTFILES).await.unwrap();
    assert!(said.unwrap().message.starts_with(&cloned));
}
