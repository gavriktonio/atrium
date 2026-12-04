//! The project registry and people directory: read from Notion (project
//! discovery, each workspace's users and the people already assigned to
//! tasks), kept in SQLite so the hub can answer with the last known lists
//! while Notion is unreachable, and handed to the connector so assignees and
//! project relations resolve on write.
//!
//! Notion's user list leaves out guests, so the assignee property of every
//! writable task database, and the attendees of every Notion calendar, are
//! scanned too. The users found are cached in `registry_assignees`, and each
//! scan only reads pages edited since the last one. Guests found only in a
//! calendar get a name and an id, so a meeting's attendees all have names,
//! but they are never offered as assignees.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Context;
use atrium_core::api::{FormOptions, PersonOption, ProjectOption, TargetOption};
use atrium_core::model::{ContainerRef, Identity, Person, PersonId, Project, ProjectId};
use atrium_notion::api::{PropertyValue, User};
use atrium_notion::client::Query;
use atrium_notion::discovery::{ContainerKind, DiscoveredContainer, slugify};
use atrium_notion::schema::{normalize_id, same_id};
use atrium_notion::{Directory, NotionClient, NotionConnector, TaskMapper};
use atrium_store::{Db, Migration};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::db;

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "registry/0001_snapshot",
        sql: "CREATE TABLE registry_snapshot (
                  id INTEGER PRIMARY KEY CHECK (id = 1),
                  body TEXT NOT NULL,
                  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
              );",
    },
    Migration {
        name: "registry/0002_assignees",
        sql: "CREATE TABLE registry_assignees (
                  connector TEXT NOT NULL,
                  account TEXT NOT NULL,
                  container_id TEXT NOT NULL,
                  user_id TEXT NOT NULL,
                  name TEXT,
                  last_seen TEXT NOT NULL,
                  PRIMARY KEY (connector, account, container_id, user_id)
              );
              CREATE TABLE registry_assignee_scans (
                  connector TEXT NOT NULL,
                  account TEXT NOT NULL,
                  container_id TEXT NOT NULL,
                  edited_since TEXT NOT NULL,
                  scanned_at TEXT NOT NULL DEFAULT (datetime('now')),
                  PRIMARY KEY (connector, account, container_id)
              );",
    },
];

/// A user assigned to some task in `container`, or invited to a meeting in
/// it.
#[derive(Debug, Clone)]
struct Assignee {
    container: ContainerRef,
    user: User,
}

/// A mapped task database. In [`Registry::targets`] the hub can write to
/// it; in [`Registry::read_only`] it is in a read-only account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Target {
    pub container: ContainerRef,
    pub name: String,
    /// The project's name, for labels.
    pub project: Option<String>,
    /// Who a task here can be assigned to.
    #[serde(default)]
    pub people: Vec<PersonId>,
    /// The id of the project the database belongs to.
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    /// The key prefix its mapping asks for (`key_prefix`), if any.
    #[serde(default)]
    pub key_prefix: Option<String>,
    /// Its mapping writes a project property, so a task can move to
    /// another project.
    #[serde(default)]
    pub project_field: bool,
    /// Its mapping writes a size (ADR 0022).
    #[serde(default)]
    pub size_field: bool,
    /// Its mapping writes both sides of the sub-item relation, so tasks
    /// here can be given a parent and subtasks.
    #[serde(default)]
    pub subtask_field: bool,
    /// Its mapping writes both sides of the dependency relation, so tasks
    /// here can be blocked by others (ADR 0028).
    #[serde(default)]
    pub dependency_field: bool,
    /// Its mapping writes a status, so every task here has one: a new task
    /// must be given one, and a change must not leave a task without one.
    #[serde(default)]
    pub status_field: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Registry {
    /// Projects with their `task_containers` cut down to [`Self::targets`].
    pub projects: Vec<Project>,
    pub people: Vec<Person>,
    pub targets: Vec<Target>,
    /// Mapped task databases in read-only accounts (readable, never
    /// written).
    #[serde(default)]
    pub read_only: Vec<Target>,
    /// Accounts whose project discovery succeeded in this refresh, so an
    /// account without projects really has none (empty in snapshots saved
    /// before this was recorded: unknown).
    #[serde(default)]
    pub discovered: Vec<String>,
    pub refreshed_at: Option<DateTime<Utc>>,
}

impl Registry {
    pub fn directory(&self) -> Directory {
        Directory {
            people: self.people.clone(),
            projects: self.projects.clone(),
        }
    }

    pub fn target(&self, c: &ContainerRef) -> Option<&Target> {
        self.targets.iter().find(|t| &t.container == c)
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    /// The account a project lives in: its page's, else its task
    /// databases' (writable or read-only).
    pub fn project_account(&self, id: &str) -> Option<String> {
        let p = self.project(id)?;
        if let Some(page) = &p.page {
            return Some(page.container.account.clone());
        }
        // Without a page, only when every database of the project is in one
        // account: a project spanning accounts has no single owner.
        let mut accounts = p
            .task_containers
            .iter()
            .chain(
                self.read_only
                    .iter()
                    .filter(|t| t.project_id.as_deref() == Some(id))
                    .map(|t| &t.container),
            )
            .map(|c| c.account.as_str());
        let first = accounts.next()?;
        accounts.all(|a| a == first).then(|| first.to_owned())
    }

    pub fn person(&self, id: &str) -> Option<&Person> {
        self.people.iter().find(|p| p.id == id)
    }

    /// Finds the configured `me` by id, name, alias or email (any case).
    pub fn resolve_me(&self, me: &str) -> Option<PersonId> {
        let me = me.trim();
        self.people
            .iter()
            .find(|p| {
                p.id.eq_ignore_ascii_case(me)
                    || p.name.eq_ignore_ascii_case(me)
                    || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(me))
                    || p.emails.iter().any(|e| e.eq_ignore_ascii_case(me))
            })
            .map(|p| p.id.clone())
    }

    /// What the capture form offers, without the `archived` projects and
    /// their databases.
    pub fn form_options(
        &self,
        me: Option<PersonId>,
        archived: &BTreeSet<ProjectId>,
    ) -> FormOptions {
        FormOptions {
            projects: self
                .projects
                .iter()
                .filter(|p| !archived.contains(&p.id))
                .map(|p| ProjectOption {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    targets: p.task_containers.clone(),
                    people: p.people.clone(),
                })
                .collect(),
            targets: self
                .targets
                .iter()
                .filter(|t| t.project_id.as_ref().is_none_or(|p| !archived.contains(p)))
                .map(|t| TargetOption {
                    target: t.container.clone(),
                    name: t.name.clone(),
                    project: t.project.clone(),
                })
                .collect(),
            people: self
                .people
                .iter()
                .map(|p| PersonOption {
                    id: p.id.clone(),
                    name: p.name.clone(),
                })
                .collect(),
            me,
            refreshed_at: self.refreshed_at,
        }
    }

    /// Fills in who can be assigned in each target and each project (people
    /// every one of the project's targets accepts). In a people property,
    /// workspace `members` (account, user id) can be assigned anywhere in
    /// their workspace; guests only in a database, or a project, where they
    /// were assigned before.
    fn assign_people(
        &mut self,
        mappers: &[(ContainerRef, Arc<TaskMapper>)],
        members: &[(String, String)],
        assignees: &[Assignee],
    ) {
        let dir = self.directory();
        for t in &mut self.targets {
            let Some((_, m)) = mappers.iter().find(|(c, _)| c == &t.container) else {
                continue;
            };
            let container = &t.container;
            // This database and the others of its projects.
            let related: Vec<&ContainerRef> = std::iter::once(container)
                .chain(
                    self.projects
                        .iter()
                        .filter(|p| p.task_containers.contains(container))
                        .flat_map(|p| &p.task_containers),
                )
                .collect();
            let reachable = |p: &Person| {
                m.assignee_people_property().is_none()
                    || p.identities.iter().any(|i| {
                        i.account == container.account
                            && (members.iter().any(|(account, id)| {
                                account == &i.account && same_id(id, &i.external_id)
                            }) || assignees.iter().any(|a| {
                                related.contains(&&a.container)
                                    && same_id(&a.user.id, &i.external_id)
                            }))
                    })
            };
            let people = dir
                .people
                .iter()
                .filter(|p| m.can_assign(&p.id, &dir) && reachable(p))
                .map(|p| p.id.clone())
                .collect();
            t.people = people;
        }
        let targets = &self.targets;
        for p in &mut self.projects {
            let of_project: Vec<&Target> = targets
                .iter()
                .filter(|t| p.task_containers.contains(&t.container))
                .collect();
            p.people = match of_project.split_first() {
                Some((first, rest)) => first
                    .people
                    .iter()
                    .filter(|id| rest.iter().all(|t| t.people.contains(id)))
                    .cloned()
                    .collect(),
                None => Vec::new(),
            };
        }
    }

    pub fn load(db: &Db) -> anyhow::Result<Option<Self>> {
        let conn = db.conn()?;
        let body: Option<String> = conn
            .query_row("SELECT body FROM registry_snapshot WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        body.map(|b| serde_json::from_str(&b).context("registry snapshot"))
            .transpose()
    }

    pub fn save(&self, db: &Db) -> anyhow::Result<()> {
        let body = serde_json::to_string(self)?;
        db.conn()?.execute(
            "INSERT INTO registry_snapshot (id, body) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET body = excluded.body, updated_at = datetime('now')",
            [body],
        )?;
        Ok(())
    }

    /// Reads projects, task databases and users from every Notion account,
    /// and adds the users assigned to tasks (cached in `db`). An account that
    /// fails is skipped with a warning; if every account fails, so does the
    /// refresh.
    pub async fn read(
        connector: &NotionConnector,
        accounts: &[(String, bool)],
        db: &Db,
    ) -> anyhow::Result<Self> {
        let mut reg = Registry::default();
        let mut users: Vec<(String, atrium_notion::api::User)> = Vec::new();
        let mut mappers: Vec<(ContainerRef, Arc<TaskMapper>)> = Vec::new();
        let mut failures = 0;
        for (account, writable) in accounts {
            let discovery = match connector.discover(account).await {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(account, error = %e, "registry: discovery failed");
                    failures += 1;
                    continue;
                }
            };
            reg.discovered.push(account.clone());
            let norm = |c: &ContainerRef| connector.container(&c.account, &c.container_id);

            // Database names and the project each belongs to, by normalised id.
            let mut names: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
            let mut task_dbs: Vec<String> = Vec::new();
            let mut note = |c: &DiscoveredContainer, project: Option<&str>| {
                let id = norm(&connector.container(account, &c.data_source_id)).container_id;
                names
                    .entry(id.clone())
                    .or_insert_with(|| (c.name.clone(), project.map(str::to_owned)));
                if c.classification.kind == ContainerKind::Tasks && !task_dbs.contains(&id) {
                    task_dbs.push(id);
                }
            };
            for p in &discovery.projects {
                for c in &p.containers {
                    note(c, Some(&p.title));
                }
            }
            for c in &discovery.unattached {
                note(c, None);
            }

            let mut projects = discovery.to_projects(account);
            for p in &mut projects {
                p.task_containers = p.task_containers.iter().map(norm).collect();
                p.calendar_containers = p.calendar_containers.iter().map(norm).collect();
                for c in &p.task_containers {
                    if !task_dbs.contains(&c.container_id) {
                        task_dbs.push(c.container_id.clone());
                    }
                }
            }

            // Only mapped databases in writable accounts can take a task;
            // those in read-only accounts are listed for reading.
            for id in &task_dbs {
                let container = connector.container(account, id);
                match connector.mapper(&container).await {
                    Ok(mapper) => {
                        let (name, project) =
                            names.get(id).cloned().unwrap_or_else(|| (id.clone(), None));
                        let target = Target {
                            container: container.clone(),
                            name,
                            project,
                            people: Vec::new(),
                            project_id: None,
                            key_prefix: connector.key_prefix(&container),
                            project_field: mapper.writes_project(),
                            size_field: mapper.writes_size(),
                            subtask_field: mapper.writes_parent() && mapper.writes_subtasks(),
                            dependency_field: mapper.writes_dependencies(),
                            status_field: mapper.writes_status(),
                        };
                        if *writable {
                            mappers.push((container, mapper));
                            reg.targets.push(target);
                        } else {
                            reg.read_only.push(target);
                        }
                    }
                    Err(e) => tracing::debug!(account, id, error = %e, "not mapped"),
                }
            }
            reg.projects.extend(projects);

            match connector.client(account)?.list_users().await {
                Ok(list) => users.extend(list.into_iter().map(|u| (account.clone(), u))),
                Err(e) => tracing::warn!(
                    account,
                    error = %e,
                    "registry: cannot list users (give the integration \"read user information\")"
                ),
            }
        }
        if failures > 0 && failures == accounts.len() {
            anyhow::bail!("every notion account failed discovery");
        }

        // Project ids are unique per account; make them unique overall.
        let mut seen: Vec<String> = Vec::new();
        for p in &mut reg.projects {
            if seen.contains(&p.id) {
                let account = p
                    .page
                    .as_ref()
                    .map(|s| s.container.account.clone())
                    .unwrap_or_default();
                p.id = format!("{}-{account}", p.id);
            }
            seen.push(p.id.clone());
        }
        for t in reg.targets.iter_mut().chain(&mut reg.read_only) {
            t.project_id = reg
                .projects
                .iter()
                .find(|p| p.task_containers.contains(&t.container))
                .map(|p| p.id.clone());
        }
        for p in &mut reg.projects {
            p.task_containers
                .retain(|c| reg.targets.iter().any(|t| &t.container == c));
        }

        for (container, mapper) in &mappers {
            let scanned = match connector.client(&container.account) {
                Ok(client) => {
                    scan_people(client, db, container, mapper.assignee_people_property()).await
                }
                Err(e) => Err(e.into()),
            };
            if let Err(e) = scanned {
                tracing::warn!(
                    account = container.account,
                    id = container.container_id,
                    error = %e,
                    "registry: cannot scan assignees; using the cached ones"
                );
            }
        }
        // Meetings name guests that no task does (people from other
        // organisations), and Notion's user list leaves them out.
        let calendars = connector.event_containers();
        for container in &calendars {
            let scanned = async {
                let mapper = connector.event_mapper(container).await?;
                let client = connector.client(&container.account)?;
                scan_people(client, db, container, mapper.attendee_people_property()).await
            };
            if let Err(e) = scanned.await {
                tracing::warn!(
                    account = container.account,
                    id = container.container_id,
                    error = %e,
                    "registry: cannot scan attendees; using the cached ones"
                );
            }
        }
        let store = db.clone();
        let cached = db::blocking(move || load_assignees(&store)).await?;
        let attendees: Vec<Assignee> = cached
            .iter()
            .filter(|a| calendars.contains(&a.container))
            .cloned()
            .collect();
        let assignees: Vec<Assignee> = cached
            .into_iter()
            .filter(|a| reg.targets.iter().any(|t| t.container == a.container))
            .collect();
        let members: Vec<(String, String)> = users
            .iter()
            .map(|(account, u)| (account.clone(), normalize_id(&u.id)))
            .collect();
        // Members first, so their ids win when a name is ambiguous; then
        // people assigned to tasks, then meeting guests.
        users.extend(
            assignees
                .iter()
                .chain(&attendees)
                .map(|a| (a.container.account.clone(), a.user.clone())),
        );
        reg.people = people_from_users(&users);
        reg.assign_people(&mappers, &members, &assignees);
        reg.refreshed_at = Some(Utc::now());
        Ok(reg)
    }
}

/// Remembers the users in the people `property` of `container` (a task
/// database's assignees, a calendar's attendees), reading only pages edited
/// since the last scan (every page with someone in it the first time).
/// Returns how many pages were read.
async fn scan_people(
    client: &NotionClient,
    db: &Db,
    container: &ContainerRef,
    property: Option<&str>,
) -> anyhow::Result<usize> {
    let Some(property) = property else {
        return Ok(0);
    };
    let (store, c) = (db.clone(), container.clone());
    let since: Option<String> = db::blocking(move || -> anyhow::Result<_> {
        Ok(store
            .conn()?
            .query_row(
                "SELECT edited_since FROM registry_assignee_scans
                 WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
                params![c.connector, c.account, c.container_id],
                |r| r.get(0),
            )
            .optional()?)
    })
    .await?;
    let mut filter = vec![json!({ "property": property, "people": { "is_not_empty": true } })];
    // Notion keeps edit times to the minute, so the boundary is read again.
    if let Some(since) = &since {
        filter.push(json!({
            "timestamp": "last_edited_time",
            "last_edited_time": { "on_or_after": since },
        }));
    }
    let query = Query {
        filter: Some(json!({ "and": filter })),
        sorts: vec![json!({ "timestamp": "last_edited_time", "direction": "ascending" })],
        page_size: Some(100),
        ..Query::default()
    };
    let pages = client
        .query_data_source_all(&container.container_id, &query)
        .await?;

    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    // Who is assigned where, and the newest edit seen.
    let users: Vec<(String, Option<String>)> = pages
        .iter()
        .filter_map(|page| match page.properties.get(property) {
            Some(PropertyValue::People(users)) => Some(users),
            _ => None,
        })
        .flatten()
        .filter(|u| u.kind.as_deref() != Some("bot"))
        .map(|u| {
            let name = u.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
            (normalize_id(&u.id), name.map(str::to_owned))
        })
        .collect();
    let latest = pages.iter().map(|p| p.last_edited_time).max();
    let (store, c) = (db.clone(), container.clone());
    db::blocking(move || -> anyhow::Result<()> {
        let mut conn = store.conn()?;
        let tx = conn.transaction()?;
        for (user_id, name) in &users {
            tx.execute(
                "INSERT INTO registry_assignees
                     (connector, account, container_id, user_id, name, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (connector, account, container_id, user_id) DO UPDATE
                 SET name = COALESCE(excluded.name, name), last_seen = excluded.last_seen",
                params![c.connector, c.account, c.container_id, user_id, name, now],
            )?;
        }
        if let Some(latest) = latest {
            tx.execute(
                "INSERT INTO registry_assignee_scans (connector, account, container_id, edited_since)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (connector, account, container_id) DO UPDATE
                 SET edited_since = excluded.edited_since, scanned_at = datetime('now')",
                params![
                    c.connector,
                    c.account,
                    c.container_id,
                    latest.to_rfc3339_opts(SecondsFormat::Millis, true)
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
    .await?;
    Ok(pages.len())
}

fn load_assignees(db: &Db) -> anyhow::Result<Vec<Assignee>> {
    let conn = db.conn()?;
    let mut stmt = conn.prepare(
        "SELECT connector, account, container_id, user_id, name FROM registry_assignees
         ORDER BY connector, account, container_id, user_id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Assignee {
            container: ContainerRef {
                connector: r.get(0)?,
                account: r.get(1)?,
                container_id: r.get(2)?,
            },
            user: User {
                id: r.get(3)?,
                name: r.get(4)?,
                kind: Some("person".into()),
            },
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// One person per human Notion user, merged across workspaces by name.
fn people_from_users(users: &[(String, atrium_notion::api::User)]) -> Vec<Person> {
    let mut people: Vec<Person> = Vec::new();
    for (account, u) in users {
        if u.kind.as_deref() == Some("bot") {
            continue;
        }
        let Some(name) = u.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
            continue;
        };
        let identity = Identity {
            connector: "notion".into(),
            account: account.clone(),
            external_id: u.id.clone(),
        };
        if let Some(p) = people
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(name))
        {
            // The same name is the same person, also with a second user
            // in one workspace (a guest account beside the member one):
            // both read as them, and writes use the first, the member.
            if !p
                .identities
                .iter()
                .any(|i| i.account == *account && same_id(&i.external_id, &u.id))
            {
                p.identities.push(identity);
            }
            continue;
        }
        let base = match slugify(name) {
            s if s.is_empty() => "person".to_owned(),
            s => s,
        };
        let mut id = base.clone();
        let mut n = 2;
        while people.iter().any(|p| p.id == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        people.push(Person {
            id,
            name: name.to_owned(),
            aliases: Vec::new(),
            emails: Vec::new(),
            identities: vec![identity],
        });
    }
    people
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_notion::api::User;

    fn user(id: &str, name: &str, kind: &str) -> User {
        serde_json::from_value(serde_json::json!({ "id": id, "name": name, "type": kind })).unwrap()
    }

    #[test]
    fn people_merge_across_workspaces_and_skip_bots() {
        let users = vec![
            (
                "personal".to_owned(),
                user("u1", "Anton Gavrilov", "person"),
            ),
            ("work".to_owned(), user("u2", "anton gavrilov", "person")),
            ("work".to_owned(), user("u3", "Marco", "person")),
            ("work".to_owned(), user("u4", "atrium", "bot")),
            ("work".to_owned(), user("u5", "Marco!", "person")),
        ];
        let people = people_from_users(&users);
        let ids: Vec<_> = people.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["anton-gavrilov", "marco", "marco-2"]);
        assert_eq!(people[0].identities.len(), 2);
    }

    #[test]
    fn a_second_user_with_the_same_name_reads_as_the_same_person() {
        let users = vec![
            ("work".to_owned(), user("u1", "Zak", "person")),
            // A guest account of the same person, seen on a meeting.
            ("work".to_owned(), user("g1", "Zak", "person")),
            ("work".to_owned(), user("u1", "Zak", "person")),
        ];
        let people = people_from_users(&users);
        assert_eq!(people.len(), 1);
        let ids: Vec<_> = people[0]
            .identities
            .iter()
            .map(|i| i.external_id.as_str())
            .collect();
        assert_eq!(ids, ["u1", "g1"], "the member first, each user once");
    }

    fn mapper(container: &ContainerRef, assignee: Option<&str>) -> Arc<TaskMapper> {
        let ds: atrium_notion::api::DataSource = serde_json::from_value(serde_json::json!({
            "id": container.container_id,
            "parent": { "type": "database_id", "database_id": "db" },
            "properties": {
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Owner": { "id": "o", "name": "Owner", "type": "people", "people": {} },
            },
        }))
        .unwrap();
        let fields = match assignee {
            Some(p) => format!("  assignee: {{ property: {p:?}, people: true }}\n"),
            None => String::new(),
        };
        let mapping = atrium_core::mapping::Mapping::from_yaml(&format!(
            "source: notion:{}/{}\nfields:\n  title: {{ property: \"Name\" }}\n{fields}",
            container.account, container.container_id
        ))
        .unwrap();
        let schema = atrium_notion::schema::Schema::from_data_source(&ds);
        Arc::new(TaskMapper::new(container.clone(), &mapping, schema).unwrap())
    }

    #[test]
    fn project_people_are_who_every_target_can_take() {
        let c = |account: &str, id: &str| ContainerRef {
            connector: "notion".into(),
            account: account.into(),
            container_id: id.into(),
        };
        let (planning, todos, other, home) = (
            c("work", "plan"),
            c("work", "todo"),
            c("work", "other"),
            c("personal", "home"),
        );
        let target = |container: &ContainerRef| Target {
            container: container.clone(),
            name: container.container_id.clone(),
            project: None,
            people: Vec::new(),
            project_id: None,
            key_prefix: None,
            project_field: false,
            size_field: false,
            subtask_field: false,
            dependency_field: false,
            status_field: false,
        };
        let project = |id: &str, targets: Vec<ContainerRef>| Project {
            id: id.into(),
            name: id.into(),
            aliases: vec![],
            keywords: vec![],
            page: None,
            task_containers: targets,
            calendar_containers: vec![],
            people: vec![],
        };
        let members = [
            ("personal".to_owned(), user("u1", "Anton", "person")),
            ("work".to_owned(), user("u2", "Marco", "person")),
            ("work".to_owned(), user("u3", "Ines", "person")),
        ];
        // Anton is a guest in work, assigned to a task in the planning database.
        let guest = Assignee {
            container: planning.clone(),
            user: user("g1", "Anton", "person"),
        };
        let mut users = members.to_vec();
        users.push(("work".to_owned(), guest.user.clone()));
        let mut reg = Registry {
            people: people_from_users(&users),
            targets: vec![
                target(&planning),
                target(&todos),
                target(&other),
                target(&home),
            ],
            projects: vec![
                project("xr", vec![planning.clone(), todos.clone()]),
                project("flat", vec![home.clone()]),
            ],
            ..Registry::default()
        };
        let member_ids: Vec<(String, String)> = members
            .iter()
            .map(|(a, u)| (a.clone(), u.id.clone()))
            .collect();
        reg.assign_people(
            &[
                (planning.clone(), mapper(&planning, Some("Owner"))),
                (todos.clone(), mapper(&todos, Some("Owner"))),
                (other.clone(), mapper(&other, Some("Owner"))),
                (home.clone(), mapper(&home, None)),
            ],
            &member_ids,
            &[guest],
        );
        assert_eq!(reg.targets[0].people, ["anton", "marco", "ines"]);
        assert_eq!(
            reg.targets[1].people,
            ["anton", "marco", "ines"],
            "a guest of the project"
        );
        assert_eq!(reg.targets[2].people, ["marco", "ines"], "not the guest's");
        assert!(reg.targets[3].people.is_empty(), "no assignee field");
        let opts = reg.form_options(None, &BTreeSet::new());
        assert_eq!(opts.projects[0].people, ["anton", "marco", "ines"]);
        assert!(opts.projects[1].people.is_empty());
    }

    fn task(id: &str, edited: &str, owners: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "object": "page",
            "id": id,
            "created_time": "2026-01-01T00:00:00.000Z",
            "last_edited_time": edited,
            "parent": { "type": "data_source_id", "data_source_id": "plan" },
            "properties": { "Owner": { "id": "o", "type": "people", "people": owners } },
        })
    }

    #[tokio::test]
    async fn assignees_are_cached_and_scanned_incrementally() {
        use atrium_notion::client::ClientOptions;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let results = serde_json::json!({
            "object": "list",
            "has_more": false,
            "next_cursor": null,
            "results": [
                task("p1", "2026-11-01T10:00:00.000Z", serde_json::json!([
                    { "object": "user", "id": "g1", "name": "Anton", "type": "person" },
                    { "object": "user", "id": "b1", "name": "atrium", "type": "bot" },
                ])),
                task("p2", "2026-11-03T09:30:00.000Z", serde_json::json!([
                    { "object": "user", "id": "u2", "type": "person" },
                ])),
            ],
        });
        Mock::given(method("POST"))
            .and(path("/v1/data_sources/plan/query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(results))
            .mount(&server)
            .await;
        let client = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: std::time::Duration::ZERO,
                ..ClientOptions::default()
            },
        );
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        let plan = ContainerRef {
            connector: "notion".into(),
            account: "work".into(),
            container_id: "plan".into(),
        };
        let m = mapper(&plan, Some("Owner"));

        assert_eq!(
            scan_people(&client, &db, &plan, m.assignee_people_property())
                .await
                .unwrap(),
            2
        );
        scan_people(&client, &db, &plan, m.assignee_people_property())
            .await
            .unwrap();
        let cached = load_assignees(&db).unwrap();
        let found: Vec<_> = cached
            .iter()
            .map(|a| (a.user.id.as_str(), a.user.name.as_deref()))
            .collect();
        assert_eq!(found, [("g1", Some("Anton")), ("u2", None)], "no bots");

        let bodies: Vec<serde_json::Value> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect();
        let first = bodies[0]["filter"]["and"].as_array().unwrap();
        assert_eq!(first.len(), 1, "the first scan reads every assigned task");
        assert_eq!(first[0]["people"]["is_not_empty"], true);
        let second = &bodies[1]["filter"]["and"][1];
        assert_eq!(
            second["last_edited_time"]["on_or_after"],
            "2026-11-03T09:30:00.000Z"
        );

        // Without an assignee people property there is nothing to scan.
        let unmapped = mapper(&plan, None);
        assert_eq!(
            scan_people(&client, &db, &plan, unmapped.assignee_people_property())
                .await
                .unwrap(),
            0
        );
    }

    #[test]
    fn snapshot_round_trips_and_resolves_me() {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        assert!(Registry::load(&db).unwrap().is_none());
        let reg = Registry {
            people: people_from_users(&[(
                "personal".to_owned(),
                user("u1", "Anton Gavrilov", "person"),
            )]),
            refreshed_at: Some(Utc::now()),
            ..Registry::default()
        };
        reg.save(&db).unwrap();
        reg.save(&db).unwrap();
        let back = Registry::load(&db).unwrap().unwrap();
        assert_eq!(back.people.len(), 1);
        assert_eq!(
            back.resolve_me("anton gavrilov").as_deref(),
            Some("anton-gavrilov")
        );
        assert_eq!(
            back.resolve_me("Anton-Gavrilov").as_deref(),
            Some("anton-gavrilov")
        );
        assert_eq!(back.resolve_me("someone"), None);
    }

    #[test]
    fn a_page_less_project_spanning_accounts_has_no_single_account() {
        let db_in = |account: &str, id: &str| ContainerRef {
            connector: "notion".into(),
            account: account.into(),
            container_id: id.into(),
        };
        let project = |id: &str, containers: Vec<ContainerRef>| Project {
            id: id.into(),
            name: id.into(),
            aliases: vec![],
            keywords: vec![],
            page: None,
            task_containers: containers,
            calendar_containers: vec![],
            people: vec![],
        };
        let reg = Registry {
            projects: vec![
                project("one", vec![db_in("personal", "a"), db_in("personal", "b")]),
                project("mixed", vec![db_in("personal", "c")]),
            ],
            read_only: vec![Target {
                container: db_in("work", "d"),
                name: "Tasks".into(),
                project: Some("mixed".into()),
                people: vec![],
                project_id: Some("mixed".into()),
                key_prefix: None,
                project_field: false,
                size_field: false,
                subtask_field: false,
                dependency_field: false,
                status_field: false,
            }],
            ..Registry::default()
        };
        assert_eq!(reg.project_account("one").as_deref(), Some("personal"));
        assert_eq!(reg.project_account("mixed"), None);
        assert_eq!(reg.project_account("unknown"), None);
    }

    #[test]
    fn snapshots_without_discovered_accounts_still_load() {
        let old: Registry = serde_json::from_str(
            r#"{"projects": [], "people": [], "targets": [], "refreshed_at": null}"#,
        )
        .unwrap();
        assert!(old.discovered.is_empty());
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Registry {
            discovered: vec!["work".into()],
            ..Registry::default()
        }
        .save(&db)
        .unwrap();
        assert_eq!(Registry::load(&db).unwrap().unwrap().discovered, ["work"]);
    }
}
