//! Pure filtering, sorting and paging of the query results gathered from every host.
use std::cmp::Ordering;

use cove_proto::{Project, ProjectId, SessionId, SessionInfo, SessionStatus};
use serde::{Deserialize, Serialize};

/// Page size when the caller gives none, and the largest it may ask for.
pub const LIMIT_DEFAULT: usize = 50;
pub const LIMIT_MAX: usize = 500;

/// A project with the host it lives on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectEntry {
    pub host: String,
    #[serde(flatten)]
    pub project: Project,
}

/// A session with its address and the name of its project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionEntry {
    /// `<host>/<session>`: what `send`, `status` and the other session tools take.
    pub address: String,
    pub host: String,
    pub project_name: String,
    #[serde(flatten)]
    pub session: SessionInfo,
}

/// A host whose query failed; the other hosts' items are still returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostFailure {
    pub host: String,
    pub error: String,
}

/// One page of a query over every host.
#[derive(Debug, Clone, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Items matching the filters, over all pages.
    pub total: usize,
    /// Pass back as `cursor` for the next page; `None` on the last one.
    pub next_cursor: Option<String>,
    pub failed_hosts: Vec<HostFailure>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSort {
    #[default]
    Host,
    Name,
    Path,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSort {
    #[default]
    CreatedAt,
    Title,
    Status,
    Host,
}

/// Which sessions `archived` keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Archived {
    #[default]
    Exclude,
    Only,
    Include,
}

/// Which page to return.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageRequest {
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectQuery {
    /// Case-insensitive substring of the name or the path.
    pub text: Option<String>,
    pub sort: ProjectSort,
    /// `None`: ascending.
    pub order: Option<Order>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionQuery {
    /// Empty: every project.
    pub projects: Vec<ProjectId>,
    /// Empty: every status.
    pub status: Vec<SessionStatus>,
    pub archived: Archived,
    /// Case-insensitive substring of the title or the project name.
    pub text: Option<String>,
    /// `None`: top-level sessions, as the sidebar lists them. `Some`: only that session's direct children.
    pub parent: Option<SessionId>,
    pub sort: SessionSort,
    /// `None`: newest first for `created_at`, ascending otherwise.
    pub order: Option<Order>,
}

fn contains(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Active sessions first when ascending.
fn status_rank(s: SessionStatus) -> u8 {
    match s {
        SessionStatus::Running => 0,
        SessionStatus::WaitingForUser => 1,
        SessionStatus::Idle => 2,
        SessionStatus::Stopped => 3,
    }
}

fn timestamp(s: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
}

fn directed(o: Ordering, order: Order) -> Ordering {
    match order {
        Order::Asc => o,
        Order::Desc => o.reverse(),
    }
}

/// Cuts `items` to the page `req` names. The cursor is the offset of the page's first item.
pub fn page<T>(
    items: Vec<T>,
    req: &PageRequest,
) -> Result<(Vec<T>, usize, Option<String>), String> {
    let total = items.len();
    let start = match &req.cursor {
        None => 0,
        Some(c) => c
            .parse::<usize>()
            .map_err(|_| format!("cursor {c:?} is not one this tool returned"))?,
    };
    let limit = req.limit.unwrap_or(LIMIT_DEFAULT).clamp(1, LIMIT_MAX);
    let end = start.saturating_add(limit).min(total);
    let next = (end < total).then(|| end.to_string());
    let items = items.into_iter().skip(start).take(limit).collect();
    Ok((items, total, next))
}

/// Keeps the projects `q` matches, in its order.
#[must_use]
pub fn projects(mut all: Vec<ProjectEntry>, q: &ProjectQuery) -> Vec<ProjectEntry> {
    if let Some(t) = &q.text {
        all.retain(|p| contains(&p.project.name, t) || contains(&p.project.path, t));
    }
    let order = q.order.unwrap_or_default();
    all.sort_by(|a, b| {
        let key = match q.sort {
            ProjectSort::Host => a
                .host
                .cmp(&b.host)
                .then_with(|| a.project.name.cmp(&b.project.name)),
            ProjectSort::Name => a
                .project
                .name
                .to_lowercase()
                .cmp(&b.project.name.to_lowercase()),
            ProjectSort::Path => a.project.path.cmp(&b.project.path),
        };
        directed(key, order)
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| a.project.id.0.cmp(&b.project.id.0))
    });
    all
}

/// Keeps the sessions `q` matches, in its order.
#[must_use]
pub fn sessions(mut all: Vec<SessionEntry>, q: &SessionQuery) -> Vec<SessionEntry> {
    all.retain(|s| {
        let i = &s.session;
        (q.projects.is_empty() || q.projects.contains(&i.project_id))
            && (q.status.is_empty() || q.status.contains(&i.status))
            && match q.archived {
                Archived::Exclude => !i.archived,
                Archived::Only => i.archived,
                Archived::Include => true,
            }
            && q.text
                .as_ref()
                .is_none_or(|t| contains(&i.title, t) || contains(&s.project_name, t))
            && i.parent.as_ref().map(|p| &p.session) == q.parent.as_ref()
    });
    let order = q.order.unwrap_or(match q.sort {
        SessionSort::CreatedAt => Order::Desc,
        _ => Order::Asc,
    });
    all.sort_by(|a, b| {
        let (x, y) = (&a.session, &b.session);
        let key = match q.sort {
            SessionSort::CreatedAt => timestamp(&x.created_at)
                .cmp(&timestamp(&y.created_at))
                .then_with(|| x.created_at.cmp(&y.created_at)),
            SessionSort::Title => x.title.to_lowercase().cmp(&y.title.to_lowercase()),
            SessionSort::Status => status_rank(x.status).cmp(&status_rank(y.status)),
            SessionSort::Host => a.host.cmp(&b.host),
        };
        directed(key, order)
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| x.id.0.cmp(&y.id.0))
    });
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use cove_proto::{PermissionMode, SessionId, TitleSource};

    fn project(host: &str, id: &str, name: &str, path: &str) -> ProjectEntry {
        ProjectEntry {
            host: host.into(),
            project: Project {
                id: ProjectId(id.into()),
                name: name.into(),
                path: path.into(),
                missing: false,
            },
        }
    }

    fn session(host: &str, id: &str, title: &str, at: &str, status: SessionStatus) -> SessionEntry {
        SessionEntry {
            address: format!("{host}/{id}"),
            host: host.into(),
            project_name: "cove".into(),
            session: SessionInfo {
                id: SessionId(id.into()),
                project_id: ProjectId("p".into()),
                title: title.into(),
                title_source: TitleSource::User,
                created_at: at.into(),
                status,
                archived: false,
                mode: PermissionMode::Default,
                model: None,
                effort: None,
                shells: 0,
                parent: None,
            },
        }
    }

    fn ids(s: &[SessionEntry]) -> Vec<&str> {
        s.iter().map(|s| s.session.id.0.as_str()).collect()
    }

    #[test]
    fn sessions_default_to_newest_first_without_archived() {
        let mut old = session("a", "old", "x", "2026-12-01T00:00:00Z", SessionStatus::Idle);
        let new = session(
            "b",
            "new",
            "x",
            "2026-12-02T00:00:00.5Z",
            SessionStatus::Idle,
        );
        let mut gone = session(
            "a",
            "gone",
            "x",
            "2026-12-03T00:00:00Z",
            SessionStatus::Idle,
        );
        gone.session.archived = true;
        old.session.title = "old".into();
        let out = sessions(vec![old, gone, new], &SessionQuery::default());
        assert_eq!(ids(&out), ["new", "old"]);
    }

    #[test]
    fn sessions_filter_by_status_text_project_and_archived() {
        let a = session(
            "a",
            "a",
            "Fix login",
            "2026-12-01T00:00:00Z",
            SessionStatus::Running,
        );
        let b = session(
            "a",
            "b",
            "fix logout",
            "2026-12-02T00:00:00Z",
            SessionStatus::Idle,
        );
        let mut c = session(
            "b",
            "c",
            "FIX nothing",
            "2026-12-03T00:00:00Z",
            SessionStatus::Running,
        );
        c.session.archived = true;
        let mut d = session(
            "b",
            "d",
            "other",
            "2026-12-04T00:00:00Z",
            SessionStatus::Running,
        );
        d.session.project_id = ProjectId("q".into());
        let all = vec![a, b, c, d];

        let q = SessionQuery {
            status: vec![SessionStatus::Running],
            text: Some("fix".into()),
            archived: Archived::Include,
            ..SessionQuery::default()
        };
        assert_eq!(ids(&sessions(all.clone(), &q)), ["c", "a"]);

        let only = SessionQuery {
            archived: Archived::Only,
            ..SessionQuery::default()
        };
        assert_eq!(ids(&sessions(all.clone(), &only)), ["c"]);

        let by_project = SessionQuery {
            projects: vec![ProjectId("q".into())],
            ..SessionQuery::default()
        };
        assert_eq!(ids(&sessions(all.clone(), &by_project)), ["d"]);

        let by_project_name = SessionQuery {
            text: Some("COVE".into()),
            ..SessionQuery::default()
        };
        assert_eq!(sessions(all, &by_project_name).len(), 3);
    }

    #[test]
    fn sessions_sort_by_status_title_and_host_both_ways() {
        let a = session(
            "h2",
            "a",
            "beta",
            "2026-12-01T00:00:00Z",
            SessionStatus::Idle,
        );
        let b = session(
            "h1",
            "b",
            "Alpha",
            "2026-12-02T00:00:00Z",
            SessionStatus::Running,
        );
        let c = session(
            "h3",
            "c",
            "gamma",
            "2026-12-03T00:00:00Z",
            SessionStatus::Stopped,
        );
        let all = vec![a, b, c];
        let q = |sort, order| SessionQuery {
            sort,
            order,
            ..SessionQuery::default()
        };
        assert_eq!(
            ids(&sessions(all.clone(), &q(SessionSort::Status, None))),
            ["b", "a", "c"]
        );
        assert_eq!(
            ids(&sessions(all.clone(), &q(SessionSort::Title, None))),
            ["b", "a", "c"]
        );
        assert_eq!(
            ids(&sessions(
                all.clone(),
                &q(SessionSort::Host, Some(Order::Desc))
            )),
            ["c", "a", "b"]
        );
        assert_eq!(
            ids(&sessions(all, &q(SessionSort::CreatedAt, Some(Order::Asc)))),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn projects_filter_by_name_or_path_and_sort() {
        let all = vec![
            project("h2", "1", "web", "/src/web"),
            project("h1", "2", "api", "/src/api"),
            project("h1", "3", "notes", "/home/notes"),
        ];
        let names =
            |v: Vec<ProjectEntry>| v.into_iter().map(|p| p.project.name).collect::<Vec<_>>();
        assert_eq!(
            names(projects(all.clone(), &ProjectQuery::default())),
            ["api", "notes", "web"]
        );
        let q = ProjectQuery {
            text: Some("SRC".into()),
            sort: ProjectSort::Name,
            order: Some(Order::Desc),
        };
        assert_eq!(names(projects(all, &q)), ["web", "api"]);
    }

    #[test]
    fn pages_walk_the_whole_list_with_the_cursor() {
        let req = |cursor: Option<String>| PageRequest {
            limit: Some(2),
            cursor,
        };
        let (first, total, next) = page(vec![1, 2, 3, 4, 5], &req(None)).unwrap_or_default();
        assert_eq!((first, total), (vec![1, 2], 5));
        let (second, _, next) = page(vec![1, 2, 3, 4, 5], &req(next)).unwrap_or_default();
        assert_eq!(second, vec![3, 4]);
        let (last, _, next) = page(vec![1, 2, 3, 4, 5], &req(next)).unwrap_or_default();
        assert_eq!((last, next), (vec![5], None));
    }

    #[test]
    fn a_foreign_cursor_is_refused_and_the_limit_is_capped() {
        assert!(
            page(
                vec![1],
                &PageRequest {
                    limit: None,
                    cursor: Some("abc".into())
                }
            )
            .is_err()
        );
        let many: Vec<usize> = (0..1000).collect();
        let (items, _, next) = page(
            many,
            &PageRequest {
                limit: Some(10_000),
                cursor: None,
            },
        )
        .unwrap_or_default();
        assert_eq!(
            (items.len(), next),
            (LIMIT_MAX, Some(LIMIT_MAX.to_string()))
        );
    }
}
