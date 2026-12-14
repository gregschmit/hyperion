//! What a run's command gets on stdin: its schedule's prompt.
//!
//! A prompt is a Tera template. This is what it can use, and how m8r compiles it.

use loco_rs::prelude::*;
use serde_json::{json, Value};

use crate::models::{
    repos,
    schedules::Items,
    watchlist_items::{self, Action, Category},
    Checked,
};

/// m8r's own part of a prompt: where the agent is, that its answer is its report, and how it
/// changes the watchlist and publishes artifacts. The API address and token are in the
/// environment (see `tasks::tick`), so the prompt holds neither.
///
/// A paragraph is one line of the prompt, for its reader to wrap. A line here that ends with
/// `\` goes on in the next one, whose indent doesn't count.
const M8R_PROMPT: &str = "\
You are running in m8r, a maintainer automation tool. Nobody is here to answer questions, so \
decide for yourself. Your answer is your report: m8r shows what you print to the developer, as \
markdown. If you made something on the forge, such as a comment or a PR/MR, put its link in \
your answer.

## How to use m8r's watchlist

m8r keeps the issues and PRs/MRs the developer follows. Each item has an id, a priority \
(medium, high or urgent), a note and an action. An action after the priority is the next \
task for automation. Follow your schedule's instructions about which actions to handle.

- triage (issues only) means assess the issue and recommend next steps.
- review (PRs/MRs only) means review the changes.
- work (either) means implement the issue or make changes to the PR/MR.
- A blank action (\"\", the default, omitted from watchlist lines) means automation is done \
for now. m8r removes done items from the watchlist at local midnight. This leaves the forge \
unchanged.

You can change the watchlist while you work, through m8r's API. Its address is in $M8R_URL, and \
$M8R_TOKEN lets you in until this run ends. Both are in your environment.

List your repo's items (category and action filters apply when set, without the item limit):

    curl -sS \"$M8R_URL/api/watchlist_items{of_repo}\" -H \"Authorization: Bearer $M8R_TOKEN\"

Add a PR/MR for review. An existing URL keeps the fields you omit. A new item without an \
action leaves the list at midnight.

    curl -sS \"$M8R_URL/api/watchlist_items\" -H \"Authorization: Bearer $M8R_TOKEN\" --json \
      '{\"url\": \"URL\", \"action\": \"review\", \"priority\": \"medium\", \"note\": \"Why the developer follows it\"}'

Change an item by id. For example, clear its action after completing the task.

    curl -sS -X PATCH \"$M8R_URL/api/watchlist_items/NUMBER\" \
      -H \"Authorization: Bearer $M8R_TOKEN\" --json '{\"action\": \"\"}'

Remove an item, by its number:

    curl -sS -X DELETE \"$M8R_URL/api/watchlist_items/NUMBER\" \
      -H \"Authorization: Bearer $M8R_TOKEN\"

- Remove an item when its issue or PR/MR is closed or merged, or when nothing is left to follow.
- Add an item when you make something that the developer must follow, such as a PR/MR that \
  waits for a review. Its URL says which repo it's in, and m8r takes it only for a repo that it \
  works in.
- Set action to triage, review or work when instructed to flag the next task. Setting it \
does not start a run.
- Clear only the action you completed. Leave unfinished actions for the next run.
- Leave the other items' priorities and notes as they are: they are the developer's.

## Artifacts

Use \"$M8R_ARTIFACT\" for a design, diagram or report that belongs with this run. \
Use --dashboard for a recurring report on the developer's home page. A dashboard is created \
by name. Reuse the same dashboard and artifact names to refresh the report. When several \
repos publish to one dashboard, include the repo in the artifact name.

    \"$M8R_ARTIFACT\" 'Design' design.html

    \"$M8R_ARTIFACT\" 'Open reviews' report/ --dashboard 'Daily'

The source can also be an HTTPS link the developer can open. For a static page use UTF-8 HTML \
or a directory with index.html, relative img sources and stylesheets under it, up to 8 MiB \
bundled. Inline CSS assets as data URLs. Use absolute HTTPS links to open issues and PRs in \
new tabs. Scripts and network assets are blocked. Publish only the intended files. Anyone \
with a share link to this run can see its prompt, output and all its attached artifacts. \
Keep sensitive content and private links out of both the report and the attachments.
";

/// What a new schedule's prompt starts as: m8r's part, and the watchlist. After them, you say
/// what to do.
pub const STARTER: &str = "\
{{ m8r_prompt }}

The watchlist now:
{{ watchlist }}

";

/// What a prompt can use, for the pages to say.
pub const VARIABLES: [(&str, &str); 8] = [
    (
        "{{ m8r_prompt }}",
        "m8r's own part: where the agent is, that its answer is its report, and how it adds, \
         changes and removes watchlist items and publishes artifacts.",
    ),
    (
        "{{ watchlist }}",
        "Items in the run's repo matching the category and action, one per line. Pending items \
         come first, in priority order. Max items limits this list.",
    ),
    ("{{ repo }}", "The run's repo: the path of its clone."),
    (
        "{{ repo_url }}",
        "The repo's project on its forge. Blank if m8r doesn't know it.",
    ),
    (
        "{{ category }}",
        "The schedule's category: all, issues or pull/merge requests. Blank: the run gets no \
         items.",
    ),
    (
        "{{ action }}",
        "The action filter is all, triage, review or work. Blank means done.",
    ),
    (
        "{{ max_items }}",
        "The schedule's max items: how many items the run gets at most. 0: all of them.",
    ),
    (
        "{% for item in watchlist_items %}…{% endfor %}",
        "The same items, to write the lines yourself. Each has id, url, category, priority, \
         note and action.",
    ),
];

/// Preview and execution use the same watchlist filters and item limit.
///
/// # Errors
/// When the watchlist query fails.
pub async fn compile(
    db: &DatabaseConnection,
    repo: Option<&repos::Model>,
    items: Items,
    action: &str,
    max_items: u32,
    prompt: &str,
) -> ModelResult<Checked<String>> {
    let action = match items.action(action) {
        Ok(action) => action,
        Err(reason) => return Ok(Err(reason)),
    };
    let context = Context::load(db, repo, items, action, max_items).await?;
    Ok(context.compile(prompt))
}

/// What a prompt is compiled with.
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// The items that the run gets: its repo's, of its schedule's category, in the order that
    /// a run works them in. None with no repo, or for a schedule that takes none.
    pub watchlist: Vec<watchlist_items::Model>,
    /// The schedule's category: which items its runs get. Blank with none.
    pub category: String,
    /// None includes every action, including done.
    pub action: Option<Action>,
    /// The schedule's max items: how many items a run gets at most. 0: all of them.
    pub max_items: u32,
    /// The run's repo. None when no run is at hand, and no repo is chosen yet.
    pub repo: Option<repos::Model>,
}

impl Context {
    /// What a prompt gets now, for a run in `repo` of a schedule that takes `items`, and
    /// `max_items` of them at most (0: all of them).
    ///
    /// # Errors
    /// When a query fails.
    pub async fn load(
        db: &DatabaseConnection,
        repo: Option<&repos::Model>,
        items: Items,
        action: Option<Action>,
        max_items: u32,
    ) -> ModelResult<Self> {
        let category = match items {
            Items::None => None,
            Items::All => Some(None),
            Items::Of(category) => Some(Some(category)),
        };
        let watchlist = match (repo, category) {
            (Some(repo), Some(category)) => {
                watchlist_items::Model::of_repo(db, repo.id, category, action, max_items.into())
                    .await?
            }
            _ => Vec::new(),
        };
        Ok(Self {
            watchlist,
            category: items.as_str().to_string(),
            action,
            max_items,
            repo: repo.cloned(),
        })
    }

    /// Compile `prompt`, which says where m8r's part and the watchlist go.
    ///
    /// # Errors
    /// Tera's message, when the prompt doesn't compile.
    pub fn compile(&self, prompt: &str) -> std::result::Result<String, String> {
        // Not HTML: nothing in a prompt is escaped.
        let autoescape = false;
        let (repo, repo_url) = self
            .repo
            .as_ref()
            .map(|repo| (repo.path.as_str(), repo.url.as_str()))
            .unwrap_or_default();
        let mut context = tera::Context::new();
        context.insert("watchlist_items", &items(self.watchlist.iter()));
        context.insert("watchlist", &lines(self.watchlist.iter()));
        context.insert("action", self.action.map_or("all", Action::as_str));
        context.insert("category", &self.category);
        context.insert("max_items", &self.max_items);
        context.insert("repo", repo);
        context.insert("repo_url", repo_url);
        context.insert("m8r_prompt", self.m8r_prompt().trim_end());
        tera::Tera::one_off(prompt, &context, autoescape)
            .map_err(|err| format!("The prompt doesn't compile.\n{err}"))
    }

    /// m8r's part, with the run's repo for the list of items.
    #[must_use]
    pub fn m8r_prompt(&self) -> String {
        let mut of_repo = String::new();
        if let Some(repo) = &self.repo {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.append_pair("repo_id", &repo.id.to_string());
            if let Some(category) = Category::parse(&self.category) {
                query.append_pair("category", category.as_str());
            }
            if let Some(action) = self.action {
                query.append_pair("action", action.as_str());
            }
            of_repo = format!("?{}", query.finish());
        }
        M8R_PROMPT.replace("{of_repo}", &of_repo)
    }
}

/// Items as a template loops over them.
fn items<'a>(items: impl Iterator<Item = &'a watchlist_items::Model>) -> Vec<Value> {
    items
        .map(|item| {
            json!({
                "id": item.id,
                "url": item.url,
                "category": item.category,
                "priority": item.priority,
                "note": item.note,
                "action": item.action,
            })
        })
        .collect()
}

/// Items as a prompt shows them: one to a line. The URL says which repo an item is in, and
/// whether it's an issue or a PR/MR.
fn lines<'a>(items: impl Iterator<Item = &'a watchlist_items::Model>) -> String {
    let lines: Vec<String> = items
        .map(|item| {
            let separator = if item.action.is_empty() { "" } else { ", " };
            let line = format!(
                "- item {} ({}{separator}{}): {} {}",
                item.id, item.priority, item.action, item.url, item.note
            );
            line.trim_end().to_string()
        })
        .collect();
    if lines.is_empty() {
        return "(nothing)".to_string();
    }
    lines.join("\n")
}
