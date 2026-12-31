//! A task as Linear tells it.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{
    Nodes,
    milestones::{Place, Placed, There},
};
use crate::tasks::{Priority, Status};

/// The connections of an issue have so many entries in a list. An issue with more is read again alone.
pub const FEW: u32 = 30;
pub const MANY: u32 = 250;

/// The fields of [`Issue`]. `$connected` is [`FEW`] or [`MANY`].
pub const FIELDS: &str = "
    fragment Fields on Issue {
        id identifier url title description priority createdAt updatedAt completedAt canceledAt trashed
        state { id name type }
        team { id }
        project { id }
        parent { id }
        projectMilestone { id name description targetDate sortOrder }
        labels(first: 30) { nodes { name } }
        comments(first: $connected) {
            nodes { createdAt body user { name } botActor { name } }
            pageInfo { hasNextPage endCursor }
        }
        relations(first: $connected) { nodes { type relatedIssue { id } } pageInfo { hasNextPage endCursor } }
        inverseRelations(first: $connected) { nodes { type issue { id } } pageInfo { hasNextPage endCursor } }
    }";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub nodes: Vec<T>,
    pub page_info: PageInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub id: String,
    pub identifier: String,
    pub url: String,
    pub title: String,
    pub description: Option<String>,
    /// 0 is none, 1 is urgent and 4 is low.
    priority: f64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    completed_at: Option<Timestamp>,
    canceled_at: Option<Timestamp>,
    trashed: Option<bool>,
    pub state: State,
    pub team: Known,
    pub project: Option<Known>,
    parent: Option<Known>,
    pub project_milestone: Option<There>,
    labels: Nodes<Named>,
    pub comments: Page<Comment>,
    relations: Page<Relation>,
    inverse_relations: Page<InverseRelation>,
}

#[derive(Deserialize)]
pub struct State {
    id: String,
    pub name: String,
    #[serde(rename = "type")]
    kind: String,
}

/// The fields that the copy writes.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Content {
    pub title: String,
    pub description: Option<String>,
    pub priority: f64,
    pub state: StateId,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct StateId {
    pub id: String,
}

/// What Linear had when it was the same as the task, and the values of the task for which Linear has other ones.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InStep {
    pub linear: Content,
    pub status: Status,
    pub priority: Priority,
    /// Nothing if a host from before the milestones wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed: Option<Placed>,
}

#[derive(Deserialize)]
pub struct Known {
    pub id: String,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub created_at: Timestamp,
    pub body: String,
    user: Option<Named>,
    bot_actor: Option<Named>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Relation {
    #[serde(rename = "type")]
    kind: String,
    related_issue: Known,
}

#[derive(Deserialize)]
struct InverseRelation {
    #[serde(rename = "type")]
    kind: String,
    issue: Known,
}

impl Comment {
    pub fn author(&self) -> &str {
        self.user.as_ref().or(self.bot_actor.as_ref()).map_or("Linear", |person| &person.name)
    }
}

impl Issue {
    pub fn is_trashed(&self) -> bool {
        self.trashed == Some(true)
    }

    pub fn is_whole(&self) -> bool {
        let pages = [&self.comments.page_info, &self.relations.page_info, &self.inverse_relations.page_info];
        pages.into_iter().all(|page| !page.has_next_page)
    }

    /// No agent of Circus works on it yet, so a started one is next.
    pub fn status(&self) -> Status {
        match self.state.kind.as_str() {
            "backlog" | "triage" => Status::Backlog,
            "completed" => Status::Done,
            "canceled" | "duplicate" => Status::Canceled,
            _ => Status::Next,
        }
    }

    pub fn ended(&self) -> Option<Timestamp> {
        if self.status().is_open() { None } else { self.completed_at.or(self.canceled_at).or(Some(self.updated_at)) }
    }

    pub fn priority(&self) -> Priority {
        match self.priority {
            1.0 => Priority::Urgent,
            2.0 => Priority::High,
            4.0 => Priority::Low,
            _ => Priority::Medium,
        }
    }

    pub fn in_step(&self) -> InStep {
        let linear = Content {
            title: self.title.clone(),
            description: self.description.clone(),
            priority: self.priority,
            state: StateId { id: self.state.id.clone() },
        };
        InStep { linear, status: self.status(), priority: self.priority(), placed: None }
    }

    pub fn place(&self) -> Place {
        Place {
            parent: self.parent.as_ref().map(|parent| parent.id.clone()),
            milestone: self.project_milestone.as_ref().map(|milestone| milestone.id.clone()),
        }
    }

    pub fn labels(&self) -> Vec<&str> {
        self.labels.nodes.iter().map(|label| label.name.as_str()).collect()
    }

    /// The issues that wait for this one.
    pub fn blocks(&self) -> impl Iterator<Item = &str> {
        let relations = self.relations.nodes.iter().filter(|relation| relation.kind == "blocks");
        relations.map(|relation| relation.related_issue.id.as_str())
    }

    pub fn blocked_by(&self) -> impl Iterator<Item = &str> {
        let relations = self.inverse_relations.nodes.iter().filter(|relation| relation.kind == "blocks");
        relations.map(|relation| relation.issue.id.as_str())
    }

    /// Also the duplicates: Circus has only one kind of link for them.
    pub fn related(&self) -> impl Iterator<Item = &str> {
        let ahead = self.relations.nodes.iter().map(|relation| (&relation.kind, &relation.related_issue));
        let back = self.inverse_relations.nodes.iter().map(|relation| (&relation.kind, &relation.issue));
        ahead.chain(back).filter(|(kind, _)| *kind != "blocks").map(|(_, issue)| issue.id.as_str())
    }
}
