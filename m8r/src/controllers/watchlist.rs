#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    initializers::access::Caller,
    models::{
        repos,
        watchlist_items::{self, Action, Category, Changes, Filter, Params, Priority},
    },
    views,
};

/// Which part of the watchlist the page shows: what its address says after the `?`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Shown {
    pub category: String,
    pub repo_id: String,
    pub priority: String,
    /// Blank is done. The form sends "all" to show every action.
    pub action: Option<String>,
    pub q: String,
}

impl Shown {
    fn filter(&self) -> Filter {
        let category = Category::parse(self.category.trim());
        let action = self
            .action
            .as_deref()
            .and_then(Action::parse)
            .filter(|action| category.is_none_or(|kind| action.allowed(kind)));
        Filter {
            category,
            repo_id: self.repo_id.trim().parse().ok(),
            priority: Priority::parse(&self.priority),
            action,
            q: self.q.trim().to_string(),
        }
    }

    fn redirect(&self) -> Result<Response> {
        let filter = self.filter();
        format::redirect(&format!("/watchlist{}", query(&filter, filter.category)))
    }
}

/// A tab or an edit keeps the filters that apply to its category.
fn query(filter: &Filter, category: Option<Category>) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(category) = category {
        query.append_pair("category", category.as_str());
    }
    if let Some(id) = filter.repo_id {
        query.append_pair("repo_id", &id.to_string());
    }
    if let Some(priority) = filter.priority {
        query.append_pair("priority", priority.as_str());
    }
    if let Some(action) = filter
        .action
        .filter(|action| category.is_none_or(|kind| action.allowed(kind)))
    {
        query.append_pair("action", action.as_str());
    }
    if !filter.q.is_empty() {
        query.append_pair("q", &filter.q);
    }
    let query = query.finish();
    if query.is_empty() {
        query
    } else {
        format!("?{query}")
    }
}

/// The watchlist's page, with `form` in its form for a new item, and what's wrong, if
/// something is.
async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    shown: &Shown,
    form: &Params,
    problem: Option<String>,
) -> Result<Response> {
    let filter = shown.filter();
    let items: Vec<_> = watchlist_items::Model::list(&ctx.db, filter.clone())
        .await?
        .iter()
        .map(views::watchlist_item)
        .collect();
    let tab = |category| {
        let name = match category {
            None => "All",
            Some(Category::Issues) => "Issues",
            Some(Category::Requests) => "PRs/MRs",
        };
        let href = format!("/watchlist{}", query(&filter, category));
        json!({ "name": name, "href": href, "current": category == filter.category })
    };
    let tabs: Vec<Value> = std::iter::once(None)
        .chain(Category::ALL.map(Some))
        .map(tab)
        .collect();
    let repos: Vec<Value> = repos::Model::list(&ctx.db)
        .await?
        .iter()
        .map(|repo| {
            let shown = Some(repo.id) == filter.repo_id;
            json!({ "id": repo.id, "path": repo.path, "shown": shown })
        })
        .collect();
    let data = json!({
        "items": items,
        "tabs": tabs,
        "repos": repos,
        "query": query(&filter, filter.category),
        "reset": format!("/watchlist{}", query(&Filter::default(), filter.category)),
        "category": filter.category.map(Category::as_str).unwrap_or_default(),
        "priority": filter.priority.map(Priority::as_str).unwrap_or_default(),
        "action": filter.action.map_or("all", Action::as_str),
        "q": filter.q,
        "priorities": Priority::ALL.map(Priority::as_str),
        "actions": Action::choices(filter.category).collect::<Vec<_>>(),
        "all_actions": Action::ALL.map(Action::as_str),
        "form": {
            "url": form.url,
            "priority": form.changes.priority.as_deref().unwrap_or(Priority::Medium.as_str()),
            "action": form.changes.action.as_deref().unwrap_or_default(),
            "note": form.changes.note.as_deref().unwrap_or_default(),
        },
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(v, ctx, caller, "watchlist/index.html", "watchlist", data).await
}

/// The watchlist: the issues and PRs/MRs that you follow, each in one of m8r's repos.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Query(shown): Query<Shown>,
) -> Result<Response> {
    page(&v, &ctx, &caller, &shown, &Params::default(), None).await
}

#[debug_handler]
pub async fn add(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Query(shown): Query<Shown>,
    Form(params): Form<Params>,
) -> Result<Response> {
    match watchlist_items::Model::create(&ctx.db, &params).await? {
        Ok(_) => shown.redirect(),
        Err(problem) => page(&v, &ctx, &caller, &shown, &params, Some(problem)).await,
    }
}

#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(shown): Query<Shown>,
    Form(changes): Form<Changes>,
) -> Result<Response> {
    match watchlist_items::Model::change(&ctx.db, id, changes).await? {
        Ok(_) => shown.redirect(),
        Err(problem) => page(&v, &ctx, &caller, &shown, &Params::default(), Some(problem)).await,
    }
}

#[debug_handler]
pub async fn remove(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(shown): Query<Shown>,
) -> Result<Response> {
    watchlist_items::Model::remove(&ctx.db, id).await?;
    shown.redirect()
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/watchlist")
        .add("/", get(index))
        .add("/", post(add))
        .add("/{id}", post(update))
        .add("/{id}/remove", post(remove))
}
