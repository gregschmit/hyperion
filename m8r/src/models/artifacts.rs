pub use super::_entities::artifacts::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use sea_orm::sea_query::OnConflict;
use serde::Deserialize;
use url::Url;

use super::{dashboards, Checked};

/// Limit the number of frames and the space a single report or dashboard can take.
pub const PER_OWNER: u64 = 32;

impl ActiveModelBehavior for ActiveModel {}

/// Only the run's token can name a run. A publisher can name a dashboard instead.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
    pub name: String,
    pub dashboard: Option<String>,
    pub url: Option<String>,
    pub html: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum Owner {
    Dashboard(i64),
    Run(i64),
}

impl Owner {
    fn column(self) -> Column {
        match self {
            Self::Dashboard(_) => Column::DashboardId,
            Self::Run(_) => Column::AgentTaskRunId,
        }
    }

    fn id(self) -> i64 {
        match self {
            Self::Dashboard(id) | Self::Run(id) => id,
        }
    }

    #[must_use]
    pub fn path(self) -> String {
        match self {
            Self::Dashboard(id) => format!("/dashboards/{id}"),
            Self::Run(id) => format!("/agent_task_runs/{id}"),
        }
    }
}

fn source(url: Option<&str>, html: Option<String>) -> Checked<(String, String)> {
    match (url, html) {
        (Some(url), None) => {
            let parsed = Url::parse(url.trim()).ok().filter(|url| {
                url.scheme() == "https"
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            });
            match parsed {
                Some(link) => Ok((link.to_string(), String::new())),
                None => Err("Use an HTTPS link without a username or password.".into()),
            }
        }
        (None, Some(html)) if !html.trim().is_empty() => Ok((String::new(), html)),
        _ => Err("Supply one of url or html, and leave the other out.".into()),
    }
}

impl Model {
    /// Publish under a stable name. A run gets its id from the guard, never the body.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn publish(
        db: &DatabaseConnection,
        run: Option<i64>,
        params: Params,
    ) -> ModelResult<Checked<Self>> {
        let name = match dashboards::name(&params.name, "artifact") {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        let (url, html) = match source(params.url.as_deref(), params.html) {
            Ok(source) => source,
            Err(why) => return Ok(Err(why)),
        };
        let txn = db.begin().await?;
        let owner = match (params.dashboard, run) {
            (Some(name), _) => match dashboards::Model::open_in(&txn, &name).await? {
                Ok(dashboard) => Owner::Dashboard(dashboard.id),
                Err(why) => return Ok(Err(why)),
            },
            (None, Some(id)) => Owner::Run(id),
            (None, None) => {
                return Ok(Err("Name a dashboard when publishing outside a run.".into()))
            }
        };
        let mut row = ActiveModel::new();
        match owner {
            Owner::Dashboard(id) => row.dashboard_id = Set(Some(id)),
            Owner::Run(id) => row.agent_task_run_id = Set(Some(id)),
        }
        row.name = Set(name);
        row.url = Set(url);
        row.html = Set(html);
        row.updated_at = Set(chrono::Utc::now().into());
        let saved = Entity::insert(row)
            .on_conflict(
                OnConflict::columns([owner.column(), Column::Name])
                    .update_columns([Column::Url, Column::Html, Column::UpdatedAt])
                    .to_owned(),
            )
            .exec_with_returning(&txn)
            .await?;
        let count = Entity::find()
            .filter(owner.column().eq(owner.id()))
            .count(&txn)
            .await?;
        if count > PER_OWNER {
            return Ok(Err(format!(
                "A dashboard or run holds at most {PER_OWNER} artifacts. Reuse a name or remove one."
            )));
        }
        txn.commit().await?;
        Ok(Ok(saved))
    }

    /// List the artifacts on a page without loading their HTML and images.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn list(db: &DatabaseConnection, owner: Owner) -> ModelResult<Vec<Summary>> {
        Ok(Entity::find()
            .filter(owner.column().eq(owner.id()))
            .order_by_asc(Column::Id)
            .into_partial_model::<Summary>()
            .all(db)
            .await?)
    }

    /// # Errors
    /// When the artifact doesn't belong to this page or the query fails.
    pub async fn find(db: &DatabaseConnection, owner: Owner, id: i64) -> ModelResult<Self> {
        Entity::find_by_id(id)
            .filter(owner.column().eq(owner.id()))
            .one(db)
            .await?
            .ok_or(ModelError::EntityNotFound)
    }

    /// # Errors
    /// When the artifact doesn't belong to this page or the query fails.
    pub async fn remove(db: &DatabaseConnection, owner: Owner, id: i64) -> ModelResult<()> {
        let gone = Entity::delete_by_id(id)
            .filter(owner.column().eq(owner.id()))
            .exec(db)
            .await?;
        if gone.rows_affected == 0 {
            return Err(ModelError::EntityNotFound);
        }
        Ok(())
    }
}

#[derive(Debug, sea_orm::DerivePartialModel)]
#[sea_orm(entity = "Entity")]
pub struct Summary {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub updated_at: DateTimeWithTimeZone,
}
