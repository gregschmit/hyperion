//! The MCP endpoint, `/mcp`: the watchlist as tools, for an agent that isn't one of m8r's runs,
//! such as Claude Duet. It keeps the watchlist, and it reads the repos and the runs. It
//! changes nothing else: the API has the rest.
//!
//! It speaks streamable HTTP with no sessions: each POST stands alone, so a restart loses
//! nothing. The access guard lets a request in with a token (see `initializers::access`). A
//! caller sees and calls only the tools of the resources that its token covers.

use std::sync::Arc;

use axum::{http::request::Parts, routing::any_service};
use loco_rs::prelude::*;
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
        Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        session::never::NeverSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ErrorData, RoleServer, ServerHandler,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

use super::api::runs::RUNS;
use crate::{
    initializers::access::Caller,
    models::{
        repos, runs,
        watchlist_items::{self, Action, Category, Priority},
        Checked,
    },
    views::api,
};

/// What a client reads to decide whether this server is the one it needs. It says when to use
/// the tools, and gives a client no work of its own to do.
const DESCRIPTION: &str = "\
The developer's maintainer automation tool. Use it to read or change its watchlist: the issues \
and PRs/MRs that the developer follows.";

/// What every client reads first. A paragraph is one line of it.
const INSTRUCTIONS: &str = "\
m8r is the developer's maintainer automation tool. It runs their coding agents as tasks, at \
set times or when asked, in the repos that it works in, and it keeps their watchlist: the \
issues and PRs/MRs that they follow, which those agents work on. Use these tools when you need \
to change that watchlist, or to see what's on it.

A watchlist item is a URL on GitHub or GitLab. The URL identifies an issue or a PR/MR in \
one of m8r's repos. The priority can be medium (default), high or urgent. A note explains \
why the developer follows it. Closed and merged items leave the list automatically.

Set action to triage to assess an issue, review to review a PR/MR, or work to implement \
changes on either. A blank action (\"\", the default) means the automation is done for now. \
Clear the action when it is complete. At local midnight m8r removes done items from the \
watchlist without changing the forge. Setting an action does not start a run. Each task can \
select a category and an action before applying its item limit.

You can also list those repos, and read the agents' runs with what they reported. You change \
neither: the developer does, in m8r's pages.";

/// What a tool does to m8r, which the client's approval step goes by.
#[derive(Clone, Copy)]
enum Effect {
    Reads,
    /// Sets something. Twice is the same as once.
    Sets,
    Removes,
}

struct Spec {
    name: &'static str,
    title: &'static str,
    /// The resource that a token must cover (see `tokens::RESOURCES`).
    resource: &'static str,
    effect: Effect,
    description: &'static str,
}

const fn spec(
    name: &'static str,
    title: &'static str,
    resource: &'static str,
    effect: Effect,
    description: &'static str,
) -> Spec {
    Spec {
        name,
        title,
        resource,
        effect,
        description,
    }
}

const TOOLS: [Spec; 7] = [
    spec(
        "list_watchlist_items",
        "List the watchlist",
        "watchlist_items",
        Effect::Reads,
        "List the issues and PRs/MRs the developer follows. Combine filters to find a repo's \
         items, a category, a priority or an action. Each item includes its id, URL, repo, \
         category, priority, action, note and title.",
    ),
    spec(
        "add_watchlist_item",
        "Add a watchlist item",
        "watchlist_items",
        Effect::Sets,
        "Add an issue or PR/MR by its URL in a known repo. New items default to medium \
         priority and no action, so they leave the list at midnight unless you set an action. \
         For an existing URL, change only the supplied fields.",
    ),
    spec(
        "update_watchlist_item",
        "Change a watchlist item",
        "watchlist_items",
        Effect::Sets,
        "Change an item's action, priority or note. Send an empty action to mark the \
         automation done. Omitted fields stay as they are.",
    ),
    spec(
        "remove_watchlist_item",
        "Remove a watchlist item",
        "watchlist_items",
        Effect::Removes,
        "Take an item off the watchlist, when the developer no longer follows it.",
    ),
    spec(
        "list_repos",
        "List the repos",
        "repos",
        Effect::Reads,
        "List the repos that m8r works in: a watchlist item is in one of them. Each has an id, \
         its path, and the URL of its project on its forge. A path says where the clone is: \
         from repos_dir, the directory of m8r's clones in its settings, unless it starts with \
         / or ~.",
    ),
    spec(
        "list_runs",
        "List the runs",
        "runs",
        Effect::Reads,
        "List the latest runs, newest first: the queue and the history, each with its status \
         and its own prompt, which is blank when a time started it.",
    ),
    spec(
        "get_run",
        "Get a run",
        "runs",
        Effect::Reads,
        "Get one run, with its own prompt, its input (what its command got on stdin) and its \
         output (what its command printed).",
    ),
];

impl Spec {
    /// The tool as a client sees it.
    fn tool(&self) -> Tool {
        let hints = ToolAnnotations::with_title(self.title).open_world(false);
        let hints = match self.effect {
            Effect::Reads => hints.read_only(true),
            Effect::Sets => hints.read_only(false).destructive(false).idempotent(true),
            Effect::Removes => hints.read_only(false).destructive(true).idempotent(true),
        };
        Tool::new(self.name, self.description, self.input())
            .with_title(self.title)
            .with_annotations(hints)
    }

    /// The JSON schema of the tool's arguments.
    fn input(&self) -> JsonObject {
        let id = |of: &str| {
            let description = format!("The id of the {of}, as its list shows it.");
            json!({ "type": "integer", "description": description })
        };
        let text = |description: &str| json!({ "type": "string", "description": description });
        let category = json!({
            "type": "string",
            "enum": Category::ALL.map(Category::as_str),
            "description": "Only the items of this category.",
        });
        let priority = json!({
            "type": "string",
            "enum": Priority::ALL.map(Priority::as_str),
            "description": "medium: the developer cares about it. high: it matters more. \
                            urgent: it can't wait.",
        });
        let note = text("Why the developer follows it, in a few words.");
        let action = json!({
            "type": "string",
            "enum": Action::ALL.map(Action::as_str),
            "description": "triage for issues only, review for PRs/MRs only, work for either, \
                            or an empty string when done. Done items leave the list at midnight.",
        });

        let (properties, required): (Value, &[&str]) = match self.name {
            "list_watchlist_items" => (
                json!({
                    "category": category,
                    "repo_id": id("repo whose items to list"),
                    "priority": priority,
                    "action": action,
                    "q": text("Find text in the URL, label, title or note."),
                }),
                &[],
            ),
            "add_watchlist_item" => (
                json!({
                    "url": text("The URL of the issue or PR/MR."),
                    "priority": priority,
                    "note": note,
                    "action": action,
                }),
                &["url"],
            ),
            "update_watchlist_item" => (
                json!({
                    "id": id("item"),
                    "priority": priority,
                    "note": note,
                    "action": action,
                }),
                &["id"],
            ),
            "remove_watchlist_item" => (json!({ "id": id("item") }), &["id"]),
            "list_runs" => (
                json!({ "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": RUNS,
                    "description": format!("How many runs, {RUNS} at most."),
                } }),
                &[],
            ),
            "get_run" => (json!({ "id": id("run") }), &["id"]),
            _ => (json!({}), &[]),
        };
        let schema = json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        });
        match schema {
            Value::Object(schema) => schema,
            _ => JsonObject::new(),
        }
    }
}

/// The arguments of a tool that acts on one thing, by its id.
#[derive(Debug, Deserialize)]
struct Target<T> {
    id: i64,
    #[serde(flatten)]
    rest: T,
}

#[derive(Debug, Default, Deserialize)]
struct Nothing {}

#[derive(Debug, Default, Deserialize)]
struct RunFilter {
    limit: Option<u64>,
}

/// Why a tool didn't do what it was asked.
enum Refusal {
    /// The caller's to fix: the model reads it, and can try again.
    Problem(String),
    /// m8r's own failure.
    Failure(String),
}

impl From<ModelError> for Refusal {
    fn from(err: ModelError) -> Self {
        match err {
            ModelError::EntityNotFound => Self::Problem("m8r has nothing with that id.".into()),
            other => Self::Failure(other.to_string()),
        }
    }
}

fn checked<T>(checked: Checked<T>) -> std::result::Result<T, Refusal> {
    checked.map_err(Refusal::Problem)
}

/// Read a tool's arguments. What can't be read is the caller's to fix.
fn parse<T: DeserializeOwned>(arguments: Option<JsonObject>) -> std::result::Result<T, Refusal> {
    serde_json::from_value(Value::Object(arguments.unwrap_or_default()))
        .map_err(|err| Refusal::Problem(format!("m8r can't read the arguments: {err}.")))
}

/// The handler of one request: rmcp makes one for each POST.
struct Server {
    ctx: AppContext,
}

impl Server {
    /// Do what the tool `name` does, and give back what a client reads.
    async fn call(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
    ) -> std::result::Result<Value, Refusal> {
        let db = &self.ctx.db;
        Ok(match name {
            "list_watchlist_items" => {
                let criteria: watchlist_items::Criteria = parse(arguments)?;
                let items = watchlist_items::Model::list(db, checked(criteria.checked())?).await?;
                json!(items.iter().map(api::watchlist_item).collect::<Vec<_>>())
            }
            "add_watchlist_item" => {
                let params: watchlist_items::Params = parse(arguments)?;
                let item = watchlist_items::Model::create(db, &params).await?;
                api::watchlist_item(&checked(item)?)
            }
            "update_watchlist_item" => {
                let Target { id, rest } = parse::<Target<watchlist_items::Changes>>(arguments)?;
                let item = watchlist_items::Model::change(db, id, rest).await?;
                api::watchlist_item(&checked(item)?)
            }
            "remove_watchlist_item" => {
                let Target { id, .. } = parse::<Target<Nothing>>(arguments)?;
                watchlist_items::Model::remove(db, id).await?;
                json!({ "removed": id })
            }
            "list_repos" => {
                let repos = repos::Model::list(db).await?;
                json!(repos.iter().map(api::repo).collect::<Vec<_>>())
            }
            "list_runs" => {
                let filter: RunFilter = parse(arguments)?;
                let limit = filter.limit.unwrap_or(RUNS).min(RUNS);
                let listed = runs::Model::recent(db, limit).await?;
                json!(listed.iter().map(api::run).collect::<Vec<_>>())
            }
            "get_run" => {
                let Target { id, .. } = parse::<Target<Nothing>>(arguments)?;
                api::run_whole(&runs::Model::find(db, id).await?)
            }
            other => return Err(Refusal::Failure(format!("the tool {other} does nothing"))),
        })
    }
}

/// Who calls: the access guard put it in the HTTP request, and rmcp hands that request on.
fn caller(context: &RequestContext<RoleServer>) -> std::result::Result<Caller, ErrorData> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Caller>())
        .cloned()
        .ok_or_else(|| ErrorData::internal_error("the request has no caller", None))
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("m8r", env!("CARGO_PKG_VERSION"))
                    .with_title("m8r")
                    .with_description(DESCRIPTION),
            )
            .with_instructions(INSTRUCTIONS)
    }

    /// The tools of the resources that the caller's token covers.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        let caller = caller(&context)?;
        let tools = TOOLS
            .iter()
            .filter(|tool| caller.covers(tool.resource))
            .map(Spec::tool)
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let caller = caller(&context)?;
        // A tool that the token doesn't cover is no tool at all to this caller.
        let known = TOOLS
            .iter()
            .any(|tool| tool.name == request.name && caller.covers(tool.resource));
        if !known {
            let unknown = format!("Unknown tool: {}", request.name);
            return Err(ErrorData::invalid_params(unknown, None));
        }
        let result = match self.call(&request.name, request.arguments).await {
            Ok(answer) => CallToolResult::success(vec![ContentBlock::text(answer.to_string())]),
            // The model reads why, and can try again.
            Err(Refusal::Problem(why)) => CallToolResult::error(vec![ContentBlock::text(why)]),
            Err(Refusal::Failure(why)) => return Err(ErrorData::internal_error(why, None)),
        };
        Ok(result.into())
    }

    /// For rmcp's own checks, which know no caller.
    fn get_tool(&self, name: &str) -> Option<Tool> {
        let tool = TOOLS.iter().find(|tool| tool.name == name)?;
        Some(tool.tool())
    }
}

pub fn routes(ctx: &AppContext) -> Routes {
    let config = StreamableHttpServerConfig::default()
        // No sessions: nothing is kept between two requests.
        .with_legacy_session_mode(false)
        // An answer is JSON, not a stream of one event.
        .with_json_response(true)
        // rmcp's Host check is for a server that lets anyone in. This one wants a token first.
        .disable_allowed_hosts();
    let ctx = ctx.clone();
    let service = StreamableHttpService::new(
        move || Ok(Server { ctx: ctx.clone() }),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    Routes::new().add("/mcp", any_service(service))
}
