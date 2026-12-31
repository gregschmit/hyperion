use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        agent_session_turns::{self as turns, Status, M8R_STOPPED},
        agent_sessions::{self as sessions, Params, Reply},
        agents::{self, Tool},
    },
};
use serial_test::serial;

use crate::support;

/// An agent that says m8r's part first, as a new agent's form has it.
async fn agent(db: &DatabaseConnection) -> agents::Model {
    let params = agents::Params {
        name: "opus".to_string(),
        tool: "claude".to_string(),
        model: "opus".to_string(),
        prompt: "{{ m8r_prompt }}\n\nYou work in {{ repo }}.".to_string(),
        ..agents::Params::default()
    };
    agents::Model::create(db, &params).await.unwrap().unwrap()
}

async fn over(db: &DatabaseConnection, turn: turns::Model, status: Status, said: &str) {
    let turn = turn.into_active_model();
    let turn = turn.finished(db, status, said.to_string(), String::new());
    turn.await.unwrap();
}

#[test]
fn what_starts_a_session_takes_only_the_fields_that_it_knows() {
    let params: Params = serde_json::from_str(r#"{ "prompt": "Hello." }"#).unwrap();
    assert_eq!(
        (params.agent_id, params.repo_id, params.prompt.as_str()),
        (None, None, "Hello.")
    );
    // A field that m8r doesn't know is a mistake, which it says. So nobody thinks that a
    // session took a command, or a model of its own.
    for body in [
        r#"{ "prompt": "Hello.", "command": "cat" }"#,
        r#"{ "prompt": "Hello.", "model": "opus" }"#,
    ] {
        assert!(serde_json::from_str::<Params>(body).is_err(), "{body}");
    }
    assert!(serde_json::from_str::<Reply>(r#"{ "prompt": "More.", "agent_id": 2 }"#).is_err());
}

#[tokio::test]
#[serial]
async fn a_session_starts_with_the_agents_prompt_and_what_was_typed() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let agent = agent(db).await;
    let repo = support::repo(db, "group/project", "https://git.example.com/group/project").await;

    // Nothing typed starts nothing.
    let nothing = sessions::Model::start(db, &agent, None, " \n ").await;
    assert_eq!(
        nothing.unwrap().unwrap_err(),
        "Say what the agent is to do."
    );
    assert_eq!(sessions::Entity::find().count(db).await.unwrap(), 0);

    let typed = "\n  What changed in !12?  \nSay it briefly.";
    let started = sessions::Model::start(db, &agent, Some(&repo), typed).await;
    let (session, turn) = started.unwrap().unwrap();
    // Its name is the first line that says something. It keeps its agent's tool, and has no
    // name for the talk until the tool says one.
    assert_eq!(
        (
            session.name.as_str(),
            session.tool.as_str(),
            session.conversation.as_str(),
        ),
        ("What changed in !12?", "claude", "")
    );
    assert_eq!(
        (session.agent_id, session.repo_id),
        (agent.id, Some(repo.id))
    );
    assert_eq!(session.tool(), Some(Tool::Claude));
    // The turn is in progress from the start. It keeps what was typed, what the agent got,
    // and the line that m8r wrote for the agent.
    assert_eq!(
        (turn.status.as_str(), turn.prompt.as_str()),
        ("running", typed)
    );
    assert_eq!(turn.command, Tool::Claude.line("opus", "", None));
    assert!(!turn.is_over());
    assert!(turns::Model::is_running(db, turn.id).await.unwrap());
    // The agent's prompt comes first, compiled for a session: someone reads the answer and
    // can reply. Then a blank line, and what was typed, as it was typed.
    let input = &turn.input;
    assert!(input.starts_with("You are running in m8r"), "{input}");
    assert!(input.contains("they can reply"), "{input}");
    assert!(
        input.ends_with(&format!("You work in group/project.\n\n{typed}")),
        "{input}"
    );
    assert!(!input.contains("{{"), "{input}");

    // A long first line is cut for the name, by characters.
    let long = "é".repeat(200);
    let started = sessions::Model::start(db, &agent, None, &long).await;
    let (named, second) = started.unwrap().unwrap();
    assert_eq!(named.name, "é".repeat(80));
    assert_eq!(named.repo_id, None);
    // With no repo, the agent's prompt has none to name.
    assert!(second.input.ends_with(&format!("You work in .\n\n{long}")));

    // An agent's sessions, newest first, each with its last turn.
    let listed = sessions::Model::of_agent(db, agent.id, 10).await.unwrap();
    let read: Vec<_> = listed
        .iter()
        .map(|(session, turn)| (session.id, turn.as_ref().map(|turn| turn.id)))
        .collect();
    assert_eq!(
        read,
        [(named.id, Some(second.id)), (session.id, Some(turn.id))]
    );
    assert_eq!(
        sessions::Model::of_agent(db, agent.id, 1)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(sessions::Model::of_agent(db, agent.id + 1, 10)
        .await
        .unwrap()
        .is_empty());

    // A prompt of the agent's that doesn't compile starts nothing. No form saves one.
    let mut broken = agent.clone().into_active_model();
    broken.prompt = Set("{{ nope }}".to_string());
    let broken = broken.update(db).await.unwrap();
    let refused = sessions::Model::start(db, &broken, None, "Hello.").await;
    let why = refused.unwrap().unwrap_err();
    assert!(why.starts_with("The agent's prompt: "), "{why}");
    // And nor does a tool that m8r doesn't know.
    let mut old = broken.into_active_model();
    old.tool = Set("aider".to_string());
    let old = old.update(db).await.unwrap();
    let refused = sessions::Model::start(db, &old, None, "Hello.").await;
    let why = refused.unwrap().unwrap_err();
    assert!(why.starts_with("m8r doesn't know \"aider\""), "{why}");
    assert_eq!(sessions::Entity::find().count(db).await.unwrap(), 2);
}

#[tokio::test]
#[serial]
async fn a_reply_takes_the_talk_up_one_turn_at_a_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let agent = agent(db).await;
    let started = sessions::Model::start(db, &agent, None, "Look at !12.").await;
    let (session, first) = started.unwrap().unwrap();

    // The agent answers one prompt at a time.
    let early = session.reply(db, "And !13?").await.unwrap();
    assert_eq!(
        early.unwrap_err(),
        "The agent is still answering. Reply when it's done, or stop it."
    );
    let nothing = session.reply(db, "  ").await.unwrap();
    assert_eq!(nothing.unwrap_err(), "Say what the agent is to do.");
    // A session whose agent answers stays.
    assert_eq!(
        sessions::Model::remove(db, session.id)
            .await
            .unwrap()
            .unwrap_err(),
        "The agent is answering. Stop it first, or remove the session when it's done."
    );

    // The tool said its name for the talk, and the turn is over.
    sessions::Model::talk_is(db, session.id, "abc-1")
        .await
        .unwrap();
    over(db, first, Status::Done, "Looked.").await;
    let session = sessions::Model::find(db, session.id).await.unwrap();
    assert_eq!(session.conversation, "abc-1");

    // The reply takes that talk up. The tool has the agent's prompt in the talk already,
    // so the agent gets only what was typed.
    let second = session.reply(db, "And !13?").await.unwrap().unwrap();
    assert_eq!(
        (
            second.status.as_str(),
            second.prompt.as_str(),
            second.input.as_str()
        ),
        ("running", "And !13?", "And !13?")
    );
    assert_eq!(second.command, Tool::Claude.line("opus", "", Some("abc-1")));
    // The model and the effort are the agent's as it is now.
    let harder = agents::Changes {
        effort: Some("high".to_string()),
        ..agents::Changes::default()
    };
    agents::Model::change(db, agent.id, harder)
        .await
        .unwrap()
        .unwrap();
    over(db, second, Status::Stopped, "").await;
    let third = session.reply(db, "Go on.").await.unwrap().unwrap();
    assert_eq!(
        third.command,
        Tool::Claude.line("opus", "high", Some("abc-1"))
    );
    over(db, third, Status::Failed, "").await;
    let all = turns::Model::of_session(db, session.id).await.unwrap();
    let statuses: Vec<&str> = all.iter().map(|turn| turn.status.as_str()).collect();
    assert_eq!(statuses, ["done", "stopped", "failed"]);
    assert!(all.iter().all(|turn| turn.finished_at.is_some()));

    // The talk is the tool's: with another tool, the agent can't take it up.
    let other_tool = agents::Changes {
        tool: Some("codex".to_string()),
        ..agents::Changes::default()
    };
    agents::Model::change(db, agent.id, other_tool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        session.reply(db, "Go on.").await.unwrap().unwrap_err(),
        "This session began with claude, and its agent is codex now. Start a new session."
    );

    // A tool that never said the talk's name starts anew at each turn, so each turn gets
    // the agent's prompt.
    let agent = agents::Model::find(db, agent.id).await.unwrap();
    let started = sessions::Model::start(db, &agent, None, "Hello.").await;
    let (nameless, first) = started.unwrap().unwrap();
    assert_eq!(nameless.tool, "codex");
    over(db, first, Status::Done, "Hello.").await;
    let again = nameless.reply(db, "More.").await.unwrap().unwrap();
    assert!(again.input.starts_with("You are running in m8r"));
    assert!(again.input.ends_with("\n\nMore."));

    // A session that's over goes, with its turns.
    sessions::Model::remove(db, session.id)
        .await
        .unwrap()
        .unwrap();
    assert!(turns::Model::of_session(db, session.id)
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        sessions::Model::remove(db, session.id).await,
        Err(ModelError::EntityNotFound)
    ));
}

#[tokio::test]
#[serial]
async fn a_turn_that_m8r_left_in_progress_fails_when_the_pages_start() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let agent = agent(db).await;
    let started = sessions::Model::start(db, &agent, None, "One.").await;
    let (_, done) = started.unwrap().unwrap();
    over(db, done, Status::Done, "Done.").await;
    let started = sessions::Model::start(db, &agent, None, "Two.").await;
    let (session, left) = started.unwrap().unwrap();
    // The turn had said something before m8r stopped.
    let mut said = left.clone().into_active_model();
    said.output = Set("So far.".to_string());
    said.update(db).await.unwrap();
    let running = turns::Model::running(db).await.unwrap();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].id, left.id);

    turns::Model::fail_running(db).await.unwrap();

    // Whatever answered it is gone. It keeps what it said, and says why it failed.
    let failed = turns::Model::find(db, left.id).await.unwrap();
    assert_eq!(
        (
            failed.status.as_str(),
            failed.output.as_str(),
            failed.error.as_str()
        ),
        ("failed", "So far.", M8R_STOPPED)
    );
    assert!(failed.finished_at.is_some());
    assert!(turns::Model::running(db).await.unwrap().is_empty());
    // The turn that was over is as it was, and the session takes a reply again.
    let all = turns::Entity::find()
        .filter(turns::Column::Status.eq("done"))
        .count(db)
        .await
        .unwrap();
    assert_eq!(all, 1);
    assert!(session.reply(db, "Again.").await.unwrap().is_ok());
}
