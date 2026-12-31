use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        agent_session_turns::{self as turns, Status},
        agent_sessions as sessions,
        agents::{self, Changes, Params, Tool},
    },
};
use serial_test::serial;

use crate::support;

fn params(name: &str, tool: &str) -> Params {
    Params {
        name: name.to_string(),
        tool: tool.to_string(),
        ..Params::default()
    }
}

async fn create(db: &DatabaseConnection, params: Params) -> agents::Model {
    agents::Model::create(db, &params).await.unwrap().unwrap()
}

async fn refused(db: &DatabaseConnection, params: Params) -> String {
    agents::Model::create(db, &params)
        .await
        .unwrap()
        .unwrap_err()
}

#[test]
fn m8r_writes_each_tools_command_line() {
    // Each tool asks for no permission and prints a stream of JSON. Blank: the tool's own
    // model and effort.
    assert_eq!(
        Tool::Claude.line("", "", None),
        "claude -p --dangerously-skip-permissions --output-format stream-json --verbose \
         --include-partial-messages"
    );
    assert_eq!(
        Tool::Claude.line(" opus ", "high", Some("abc-1")),
        "claude -p --dangerously-skip-permissions --model opus --effort high --output-format \
         stream-json --verbose --include-partial-messages --resume abc-1"
    );
    // Codex reads its prompt from stdin when its last word is `-`.
    assert_eq!(
        Tool::Codex.line("", "", None),
        "codex exec --dangerously-bypass-approvals-and-sandbox --skip-git-repo-check --json -"
    );
    assert_eq!(
        Tool::Codex.line("gpt-5", "high", Some("t-1")),
        "codex exec resume --dangerously-bypass-approvals-and-sandbox --skip-git-repo-check \
         --json -m gpt-5 --effort high t-1 -"
    );
    // agy takes its prompt as an argument, so the shell reads stdin for it.
    assert_eq!(
        Tool::Agy.line("", "", None),
        r#"agy --dangerously-skip-permissions --output-format stream-json -p "$(cat)""#
    );
    assert_eq!(
        Tool::Agy.line("pro", "low", Some("c-1")),
        r#"agy --dangerously-skip-permissions --output-format stream-json --model pro --effort low --conversation c-1 -p "$(cat)""#
    );
    // opencode has no option for the effort: it's a variant of the model.
    assert_eq!(
        Tool::Opencode.line("", "high", None),
        "opencode run --auto --format json"
    );
    assert_eq!(
        Tool::Opencode.line("anthropic/claude", "", Some("s-1")),
        "opencode run --auto --format json -m anthropic/claude --session s-1"
    );
    assert_eq!(
        Tool::Opencode.line("anthropic/claude", "high", None),
        "opencode run --auto --format json -m 'anthropic/claude#high'"
    );

    // A value that isn't a plain word is the shell's to read as one word all the same.
    assert_eq!(
        Tool::Claude.line("o'p us", "", None),
        r"claude -p --dangerously-skip-permissions --model 'o'\''p us' --output-format stream-json --verbose --include-partial-messages"
    );
    // A talk with no name is no talk to take up.
    assert_eq!(
        Tool::Claude.line("", "", Some("")),
        Tool::Claude.line("", "", None)
    );

    // A tool goes by its name, which is its command.
    assert_eq!(Tool::parse(" codex "), Some(Tool::Codex));
    assert_eq!(Tool::parse("cat"), None);
    assert_eq!(Tool::of_line("agy --version"), Some(Tool::Agy));
    assert_eq!(Tool::of_line("sh -c claude"), None);
    assert_eq!(Tool::of_line(""), None);
    for tool in Tool::ALL {
        assert_eq!(Tool::parse(tool.as_str()), Some(tool));
        assert_eq!(Tool::of_line(&tool.line("", "", None)), Some(tool));
    }
}

#[tokio::test]
#[serial]
async fn the_first_agent_is_the_default_and_one_agent_is_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    assert!(agents::Model::default(db).await.unwrap().is_none());

    // The first one is the default, whatever it says.
    let first = create(db, params(" opus ", "claude")).await;
    assert_eq!((first.name.as_str(), first.default), ("opus", true));
    let second = create(db, params("codex", "codex")).await;
    assert!(!second.default);
    let is_default = || async { agents::Model::default(db).await.unwrap().unwrap().id };
    assert_eq!(is_default().await, first.id);

    // One that asks for it takes it from the one that had it.
    let third = Params {
        default: true,
        ..params("agy", "agy")
    };
    let third = create(db, third).await;
    assert_eq!(is_default().await, third.id);
    assert!(!agents::Model::find(db, first.id).await.unwrap().default);
    // The list has the default first, and then the others by name.
    let listed = agents::Model::list(db).await.unwrap();
    let names: Vec<&str> = listed.iter().map(|agent| agent.name.as_str()).collect();
    assert_eq!(names, ["agy", "codex", "opus"]);

    // The default stays it until another one takes it: unchecking it changes nothing.
    let unchecked = Changes {
        default: Some(false),
        ..Changes::default()
    };
    let same = agents::Model::change(db, third.id, unchecked).await;
    assert!(same.unwrap().unwrap().default);
    let checked = Changes {
        default: Some(true),
        ..Changes::default()
    };
    let moved = agents::Model::change(db, second.id, checked).await;
    assert!(moved.unwrap().unwrap().default);
    assert_eq!(is_default().await, second.id);

    // When the default goes, the oldest of the others is it.
    agents::Model::remove(db, second.id).await.unwrap().unwrap();
    assert_eq!(is_default().await, first.id);
    // The last one goes too, and then there's none.
    for agent in [first.id, third.id] {
        agents::Model::remove(db, agent).await.unwrap().unwrap();
    }
    assert!(agents::Model::default(db).await.unwrap().is_none());
    let gone = agents::Model::remove(db, third.id).await;
    assert!(matches!(gone, Err(ModelError::EntityNotFound)));
}

#[tokio::test]
#[serial]
async fn an_agent_has_a_name_a_tool_that_m8r_knows_and_a_word_for_its_model() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    assert_eq!(
        refused(db, params("  ", "claude")).await,
        "Give the agent a name."
    );
    assert_eq!(
        refused(db, params("cat", "cat")).await,
        "An agent's tool is one of: claude, codex, agy, opencode."
    );
    // The model and the effort are each one word of the command line, and no option.
    let one_word = |what: &str| {
        format!("An agent's {what} is one word, as its tool names it. Blank: the tool's own.")
    };
    for model in ["opus high", "--help", "opus\nhigh"] {
        let asked = Params {
            model: model.to_string(),
            ..params("opus", "claude")
        };
        assert_eq!(refused(db, asked).await, one_word("model"), "{model}");
    }
    let asked = Params {
        effort: "very high".to_string(),
        ..params("opus", "claude")
    };
    assert_eq!(refused(db, asked).await, one_word("effort"));
    // Its prompt is a template that compiles.
    let asked = Params {
        prompt: "{{ nope }}".to_string(),
        ..params("opus", "claude")
    };
    let why = refused(db, asked).await;
    assert!(why.contains("nope"), "{why}");
    assert_eq!(agents::Entity::find().count(db).await.unwrap(), 0);

    let asked = Params {
        model: " opus ".to_string(),
        effort: " high ".to_string(),
        prompt: "{{ m8r_prompt }}\n\nBe brief.".to_string(),
        ..params("opus", " claude ")
    };
    let agent = create(db, asked).await;
    assert_eq!(
        (
            agent.tool.as_str(),
            agent.model.as_str(),
            agent.effort.as_str()
        ),
        ("claude", "opus", "high")
    );
    assert_eq!(agent.tool(), Some(Tool::Claude));
    assert_eq!(
        agent.line(None).unwrap(),
        Tool::Claude.line("opus", "high", None)
    );
    // A new agent's form starts with m8r's part for its prompt, and with the first tool
    // that it offers.
    let starter = Params::starter(&[Tool::Codex, Tool::Claude]);
    assert_eq!(
        (starter.tool.as_str(), starter.prompt.as_str()),
        ("codex", "{{ m8r_prompt }}\n")
    );
    assert_eq!(Params::starter(&[]).tool, "");

    // A name is one agent's.
    assert_eq!(
        refused(db, params(" opus ", "codex")).await,
        "There's already an agent \"opus\"."
    );
    // A change keeps what it doesn't name, and an agent keeps its own name.
    let moved = Changes {
        name: Some("opus".to_string()),
        tool: Some("codex".to_string()),
        effort: Some(String::new()),
        ..Changes::default()
    };
    let changed = agents::Model::change(db, agent.id, moved).await;
    let changed = changed.unwrap().unwrap();
    assert_eq!(
        (
            changed.tool.as_str(),
            changed.model.as_str(),
            changed.effort.as_str(),
            changed.prompt.as_str(),
        ),
        ("codex", "opus", "", "{{ m8r_prompt }}\n\nBe brief.")
    );
    let other = create(db, params("other", "claude")).await;
    let same_name = Changes {
        name: Some("opus".to_string()),
        ..Changes::default()
    };
    let taken = agents::Model::change(db, other.id, same_name).await;
    assert_eq!(
        taken.unwrap().unwrap_err(),
        "There's already an agent \"opus\"."
    );

    // A tool that m8r no longer knows starts nothing, and the agent says which it is.
    let mut old = other.into_active_model();
    old.tool = Set("aider".to_string());
    let old = old.update(db).await.unwrap();
    assert_eq!(old.tool(), None);
    assert_eq!(
        old.line(None).unwrap_err(),
        "m8r doesn't know \"aider\", the tool of the agent \"other\". Give the agent a tool \
         that m8r knows."
    );
}

#[tokio::test]
#[serial]
async fn an_agent_that_a_task_has_stays_and_one_that_goes_takes_its_sessions() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let agent = support::agent(db).await;
    let cat = support::agent_that_runs(db, "cat").await;

    // A task's agent stays, and says whose it is.
    let review = support::unchecked(db, "review", "/srv/git/r", "cat").await;
    assert_eq!(
        agents::Model::remove(db, cat.id)
            .await
            .unwrap()
            .unwrap_err(),
        "\"runs cat\" is in use: by \"review\". Give that task another agent first."
    );
    support::unchecked(db, "deploy", "/srv/git/r", "cat").await;
    assert_eq!(
        agents::Model::remove(db, cat.id)
            .await
            .unwrap()
            .unwrap_err(),
        "\"runs cat\" is in use: by \"deploy\", \"review\". Give those tasks another agent \
         first."
    );
    // The database says the same, whoever asks.
    let forced = agents::Entity::delete_by_id(cat.id).exec(db).await;
    assert!(forced.is_err());
    assert_eq!(review.agent_id, cat.id);

    // An agent with a session goes, unless it's answering there.
    let started = sessions::Model::start(db, &agent, None, "Look at this.").await;
    let (session, turn) = started.unwrap().unwrap();
    assert_eq!(
        agents::Model::remove(db, agent.id)
            .await
            .unwrap()
            .unwrap_err(),
        "\"claude\" is answering in a session. Stop it first, or remove the agent when it's \
         done."
    );
    let over = turn.into_active_model();
    let over = over.finished(db, Status::Done, "Looked.".to_string(), String::new());
    over.await.unwrap();
    agents::Model::remove(db, agent.id).await.unwrap().unwrap();
    assert!(matches!(
        sessions::Model::find(db, session.id).await,
        Err(ModelError::EntityNotFound)
    ));
    assert_eq!(turns::Entity::find().count(db).await.unwrap(), 0);
    // The default went, so the one that's left is it.
    assert!(agents::Model::find(db, cat.id).await.unwrap().default);
}
