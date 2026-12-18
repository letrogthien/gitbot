use crate::gitlab::{Issue, Note, ResourceKind, Todo, canonical_instance};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{path::PathBuf, time::Duration};

const SCHEMA_VERSION: i64 = 4;

#[derive(Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
    pub base: String,
    pub project: u64,
    #[serde(skip)]
    pub account_id: u64,
    pub enabled: bool,
    pub auto_read: bool,
    pub auto_summary: bool,
    pub auto_source: bool,
    pub auto_draft: bool,
    #[serde(default)]
    pub global_ai_opt_in: bool,
    pub remote: String,
    pub branch: String,
    pub export_dir: String,
    pub endpoint: String,
    pub model: String,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            base: "https://gitlab.com".into(),
            project: 0,
            account_id: 0,
            enabled: true,
            auto_read: false,
            auto_summary: false,
            auto_source: false,
            auto_draft: false,
            global_ai_opt_in: false,
            remote: String::new(),
            branch: "main".into(),
            export_dir: String::new(),
            endpoint: String::new(),
            model: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Draft {
    pub comment: String,
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub expected_labels: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Delivery {
    #[default]
    Ready,
    CommentUnknown,
    LabelsPending(Draft),
    Done,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Detail {
    pub issue: Issue,
    pub notes: Vec<Note>,
    pub summary: String,
    pub source: String,
    pub draft: Option<Draft>,
    pub export_path: String,
    pub status: String,
    pub(crate) delivery: Delivery,
}

impl Detail {
    pub fn labels_pending(&self) -> bool {
        matches!(self.delivery, Delivery::LabelsPending(_))
    }

    pub fn draft_editable(&self) -> bool {
        self.delivery == Delivery::Ready && self.draft.is_some()
    }
}

#[derive(Clone)]
pub(crate) struct Store(pub PathBuf);

impl Store {
    pub fn open(&self) -> Result<Connection> {
        let db = Connection::open(&self.0)?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(db)
    }

    pub fn init(&self) -> Result<()> {
        let mut db = self.open()?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let had_workspace: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='workspace')",
            [],
            |row| row.get(0),
        )?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS workspace (
                id INTEGER PRIMARY KEY, base TEXT NOT NULL, project INTEGER NOT NULL,
                account INTEGER NOT NULL, settings TEXT NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                UNIQUE(base,project,account)
            );
            CREATE TABLE IF NOT EXISTS event (
                workspace INTEGER NOT NULL, id INTEGER NOT NULL, data TEXT NOT NULL,
                PRIMARY KEY(workspace,id)
            );
            CREATE TABLE IF NOT EXISTS issue (
                workspace INTEGER NOT NULL, iid INTEGER NOT NULL, data TEXT NOT NULL,
                PRIMARY KEY(workspace,iid)
            );
            CREATE TABLE IF NOT EXISTS account_sync (
                base TEXT NOT NULL, account INTEGER NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(base,account)
            );
            CREATE TABLE IF NOT EXISTS account_event (
                base TEXT NOT NULL, account INTEGER NOT NULL, id INTEGER NOT NULL,
                data TEXT NOT NULL,
                PRIMARY KEY(base,account,id)
            );
            CREATE TABLE IF NOT EXISTS target_detail (
                base TEXT NOT NULL, account INTEGER NOT NULL, project INTEGER NOT NULL,
                kind TEXT NOT NULL, iid INTEGER NOT NULL, data TEXT NOT NULL,
                PRIMARY KEY(base,account,project,kind,iid)
            );
            CREATE TABLE IF NOT EXISTS app_setting (
                key TEXT PRIMARY KEY, value TEXT NOT NULL
            );",
        )?;
        if version < 2 {
            if had_workspace {
                tx.execute_batch(
                    "CREATE TABLE workspace_migrated (
                        id INTEGER PRIMARY KEY, base TEXT NOT NULL, project INTEGER NOT NULL,
                        account INTEGER NOT NULL, settings TEXT NOT NULL,
                        synced INTEGER NOT NULL DEFAULT 0,
                        UNIQUE(base,project,account)
                    );
                    INSERT INTO workspace_migrated(id,base,project,account,settings,synced)
                    SELECT id,base,project,account,settings,synced FROM workspace;
                    DROP TABLE workspace;
                    ALTER TABLE workspace_migrated RENAME TO workspace;",
                )?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO account_event(base,account,id,data)
                 SELECT w.base, w.account, e.id, e.data
                 FROM event e
                 JOIN workspace w ON w.id = e.workspace
                 ORDER BY e.workspace ASC, e.id ASC",
                [],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO target_detail(base,account,project,kind,iid,data)
                 SELECT w.base, w.account, w.project, ?1, i.iid, i.data
                 FROM issue i
                 JOIN workspace w ON w.id = i.workspace
                 ORDER BY i.workspace ASC, i.iid ASC",
                [ResourceKind::Issue.api_segment()],
            )?;
        }
        if version < 3 {
            normalize_instances(&tx)?;
        }
        if version < SCHEMA_VERSION {
            tx.execute_batch(
                "CREATE TABLE workspace_v4 (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, base TEXT NOT NULL,
                    project INTEGER NOT NULL, account INTEGER NOT NULL, settings TEXT NOT NULL,
                    synced INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT INTO workspace_v4(id,base,project,account,settings,synced)
                    SELECT id,base,project,account,json_set(settings,'$.auto_source',json('false')),synced FROM workspace;
                 DROP TABLE workspace;
                 ALTER TABLE workspace_v4 RENAME TO workspace;",
            )?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn ui_setting(&self, key: &str) -> Result<String> {
        Ok(self
            .open()?
            .query_row("SELECT value FROM app_setting WHERE key=?", [key], |row| {
                row.get(0)
            })
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_ui_setting(&self, key: &str, value: &str) -> Result<()> {
        let trimmed = value.trim();
        let db = self.open()?;
        if trimmed.is_empty() {
            db.execute("DELETE FROM app_setting WHERE key=?", [key])?;
        } else {
            db.execute(
                "INSERT INTO app_setting(key,value) VALUES (?,?)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, trimmed],
            )?;
        }
        Ok(())
    }

    pub fn ui_selected_model(&self) -> Result<String> {
        self.ui_setting("ui_selected_model")
    }

    pub fn set_ui_selected_model(&self, model: &str) -> Result<()> {
        self.set_ui_setting("ui_selected_model", model)
    }

    pub fn workspaces(&self) -> Result<Vec<Workspace>> {
        let db = self.open()?;
        let mut stmt = db.prepare("SELECT settings, account FROM workspace ORDER BY id")?;
        let mut rows = stmt.query([])?;
        let mut profiles = Vec::new();
        while let Some(row) = rows.next()? {
            let mut profile: Workspace = serde_json::from_str(&row.get::<_, String>(0)?)?;
            profile.account_id = row.get(1)?;
            profiles.push(profile);
        }
        Ok(profiles)
    }

    pub fn delete(&self, id: i64, credential: impl FnOnce() -> Result<()>) -> Result<()> {
        let mut db = self.open()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute("DELETE FROM workspace WHERE id=?", [id])? == 1,
            "Profile no longer exists"
        );
        credential()?;
        tx.commit()?;
        Ok(())
    }

    pub fn account(&self, id: i64) -> Result<u64> {
        Ok(self
            .open()?
            .query_row("SELECT account FROM workspace WHERE id=?", [id], |r| {
                r.get(0)
            })?)
    }

    pub fn identity(&self, id: i64) -> Result<(String, u64, u64)> {
        Ok(self.open()?.query_row(
            "SELECT base, project, account FROM workspace WHERE id=?",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    }

    pub fn save(
        &self,
        mut w: Workspace,
        account: u64,
        credential: impl FnOnce(i64) -> Result<()>,
    ) -> Result<Workspace> {
        let mut db = self.open()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if w.id == 0 {
            tx.execute(
                "INSERT INTO workspace(base,project,account,settings) VALUES (?,?,?,'')",
                params![w.base, w.project, account],
            )?;
            w.id = tx.last_insert_rowid();
        }
        let changed = tx.execute(
            "UPDATE workspace SET settings=? WHERE id=? AND base=? AND project=? AND account=?",
            params![serde_json::to_string(&w)?, w.id, w.base, w.project, account],
        )?;
        ensure!(
            changed == 1,
            "Profile identity is fixed; create a new profile for another account"
        );
        credential(w.id)?;
        tx.commit()?;
        w.account_id = account;
        Ok(w)
    }

    pub fn discover(&self, id: i64, events: Vec<Todo>) -> Result<(Vec<Todo>, bool)> {
        let mut db = self.open()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (base, account) = account_key(&tx, id)?;
        let synced: bool = tx
            .query_row(
                "SELECT synced FROM account_sync WHERE base=? AND account=?",
                params![&base, account],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        let mut new = Vec::new();
        for todo in events {
            if tx.execute(
                "INSERT OR IGNORE INTO account_event(base,account,id,data) VALUES (?,?,?,?)",
                params![&base, account, todo.id, serde_json::to_string(&todo)?],
            )? == 1
            {
                new.push(todo);
            }
        }
        tx.execute(
            "INSERT INTO account_sync(base,account,synced) VALUES (?,?,1)
             ON CONFLICT(base,account) DO UPDATE SET synced=1",
            params![&base, account],
        )?;
        tx.commit()?;
        Ok((new, synced))
    }

    pub fn inbox(&self, id: i64) -> Result<Vec<Todo>> {
        json_rows(
            &self.open()?,
            "SELECT e.data
             FROM account_event e
             JOIN workspace w ON w.base = e.base AND w.account = e.account
             WHERE w.id = ?
             ORDER BY e.id DESC",
            [id],
        )
    }

    pub fn event(&self, id: i64, event_id: u64) -> Result<Todo> {
        let text: String = self
            .open()?
            .query_row(
                "SELECT e.data
                 FROM account_event e
                 JOIN workspace w ON w.base = e.base AND w.account = e.account
                 WHERE w.id = ? AND e.id = ?",
                params![id, event_id],
                |r| r.get(0),
            )
            .optional()?
            .with_context(|| {
                format!("Stored inbox event #{event_id} was not found for this account")
            })?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn target_detail(
        &self,
        id: i64,
        project: u64,
        kind: ResourceKind,
        iid: u64,
    ) -> Result<Option<Detail>> {
        let text: Option<String> = self
            .open()?
            .query_row(
                "SELECT d.data
                 FROM target_detail d
                 JOIN workspace w ON w.base = d.base AND w.account = d.account
                 WHERE w.id = ? AND d.project = ? AND d.kind = ? AND d.iid = ?",
                params![id, project, kind.api_segment(), iid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text.map(|x| serde_json::from_str(&x)).transpose()?)
    }

    pub fn record_target(
        &self,
        id: i64,
        project: u64,
        kind: ResourceKind,
        iid: u64,
        detail: &Detail,
    ) -> Result<()> {
        let mut db = self.open()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (base, account) = account_key(&tx, id)?;
        tx.execute(
            "INSERT INTO target_detail(base,account,project,kind,iid,data)
             VALUES (?,?,?,?,?,?)
             ON CONFLICT(base,account,project,kind,iid) DO UPDATE SET data=excluded.data",
            params![
                base,
                account,
                project,
                kind.api_segment(),
                iid,
                serde_json::to_string(detail)?
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    fn source_profile(&self, id: i64, project: u64) -> Result<Option<Workspace>> {
        let text: Option<String> = self
            .open()?
            .query_row(
                "SELECT target.settings
             FROM workspace target
             JOIN workspace current
               ON current.base = target.base AND current.account = target.account
             WHERE current.id = ? AND target.project = ?",
                params![id, project],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text
            .as_deref()
            .map(serde_json::from_str::<Workspace>)
            .transpose()?
            .filter(|profile| !profile.remote.trim().is_empty()))
    }

    pub fn automation_profile(&self, id: i64) -> Result<Option<Workspace>> {
        let profiles: Vec<Workspace> = json_rows(
            &self.open()?,
            "SELECT profile.settings FROM workspace profile
             JOIN workspace current ON current.base = profile.base AND current.account = profile.account
             WHERE current.id = ?
             ORDER BY profile.project != 0, profile.id",
            [id],
        )?;
        Ok(profiles.into_iter().find(|profile| profile.enabled))
    }

    #[allow(dead_code)]
    pub fn details(&self, id: i64, iid: u64) -> Result<Option<Detail>> {
        let text: Option<String> = self
            .open()?
            .query_row(
                "SELECT d.data
                 FROM target_detail d
                 JOIN workspace w
                   ON w.base = d.base AND w.account = d.account AND w.project = d.project
                 WHERE w.id = ? AND d.kind = ? AND d.iid = ?",
                params![id, ResourceKind::Issue.api_segment(), iid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text.map(|x| serde_json::from_str(&x)).transpose()?)
    }

    #[allow(dead_code)]
    pub fn record(&self, id: i64, iid: u64, detail: &Detail) -> Result<()> {
        let (_, project, _) = self.identity(id)?;
        self.record_target(id, project, ResourceKind::Issue, iid, detail)
    }
}

fn normalize_instances(db: &Connection) -> Result<()> {
    let profiles = db
        .prepare("SELECT id,base,settings FROM workspace ORDER BY id")?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, previous, settings) in profiles {
        let base = canonical_instance(&previous).context("Invalid saved GitLab instance URL")?;
        if previous == base {
            continue;
        }
        let mut profile: Workspace = serde_json::from_str(&settings)?;
        profile.base.clone_from(&base);
        db.execute("UPDATE workspace SET base=?,settings=? WHERE id=?",
            params![base, serde_json::to_string(&profile)?, id])
            .context("Cannot merge GitLab URL aliases: conflicting profiles; no migration changes were saved")?;
        db.execute("UPDATE target_detail SET base=? WHERE base=?", params![base, previous])
            .context("Cannot merge GitLab URL aliases: conflicting delivery state; no migration changes were saved")?;
        db.execute(
            "UPDATE OR IGNORE account_event SET base=? WHERE base=?",
            params![base, previous],
        )?;
        db.execute("DELETE FROM account_event WHERE base=?", [&previous])?;
        db.execute(
            "INSERT INTO account_sync(base,account,synced)
                    SELECT ?1,account,synced FROM account_sync WHERE base=?2
                    ON CONFLICT(base,account) DO UPDATE SET synced=max(synced,excluded.synced)",
            params![base, previous],
        )?;
        db.execute("DELETE FROM account_sync WHERE base=?", [&previous])?;
    }
    Ok(())
}

fn account_key(db: &Connection, id: i64) -> Result<(String, u64)> {
    Ok(db.query_row(
        "SELECT base, account FROM workspace WHERE id=?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

fn json_rows<T: DeserializeOwned>(
    db: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<T>> {
    let mut query = db.prepare(sql)?;
    query
        .query_map(args, |r| r.get::<_, String>(0))?
        .map(|r| Ok(serde_json::from_str(&r?)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitlab::User;
    use tempfile::TempDir;

    fn make_store() -> (TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store(dir.path().join("gitbot.sqlite3"));
        (dir, store)
    }

    fn sample_detail(project_id: u64, iid: u64, status: &str, delivery: Delivery) -> Detail {
        Detail {
            issue: Issue {
                iid,
                project_id: Some(project_id),
                moved_to_id: None,
                title: format!("Item {project_id}#{iid}"),
                description: format!("Desc for {project_id}#{iid}"),
                web_url: format!("https://gitlab.example/p/{project_id}/-/{iid}"),
                labels: vec!["bug".into()],
                author: User {
                    id: 1,
                    username: "alice".into(),
                },
                assignees: vec![],
            },
            notes: vec![Note {
                body: format!("Note on {project_id}#{iid}"),
                author: User {
                    id: 2,
                    username: "bob".into(),
                },
            }],
            summary: format!("Summary {project_id}#{iid}"),
            source: format!("Source {project_id}#{iid}"),
            draft: Some(Draft {
                comment: format!("Reply {project_id}#{iid}"),
                add: vec!["triaged".into()],
                remove: vec![],
                expected_labels: vec!["bug".into()],
            }),
            export_path: format!("/tmp/export-{project_id}-{iid}.md"),
            status: status.into(),
            delivery,
        }
    }

    fn sample_todo(id: u64, project_id: u64, kind: ResourceKind, iid: u64, action: &str) -> Todo {
        Todo {
            id,
            project_id,
            kind,
            iid,
            title: format!("{kind} {project_id}#{iid}"),
            action: action.into(),
            created_at: "2026-12-18T10:00:00Z".into(),
        }
    }

    #[test]
    fn migrates_v1_state_preserving_details_dedup_legacy_tables_and_suppressing_first_global_sync()
    {
        let (_dir, store) = make_store();

        // Build an exact v1 SQLite database (user_version = 0, UNIQUE(base, project)).
        {
            let db = store.open().unwrap();
            db.execute_batch(
                "CREATE TABLE workspace (
                    id INTEGER PRIMARY KEY, base TEXT NOT NULL, project INTEGER NOT NULL,
                    account INTEGER NOT NULL, settings TEXT NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(base,project)
                );
                CREATE TABLE event (
                    workspace INTEGER NOT NULL, id INTEGER NOT NULL, data TEXT NOT NULL,
                    PRIMARY KEY(workspace,id)
                );
                CREATE TABLE issue (
                    workspace INTEGER NOT NULL, iid INTEGER NOT NULL, data TEXT NOT NULL,
                    PRIMARY KEY(workspace,iid)
                );",
            )
            .unwrap();

            let w1 = Workspace {
                id: 1,
                name: "proj-10".into(),
                base: "https://gitlab.example".into(),
                project: 10,
                remote: "ssh://git@gitlab.example/group/proj-10.git".into(),
                ..Workspace::default()
            };
            let w2 = Workspace {
                id: 2,
                name: "proj-20".into(),
                base: "HTTPS://GitLab.Example:443/api/v4/".into(),
                project: 20,
                ..Workspace::default()
            };
            let w3 = Workspace {
                id: 3,
                name: "other-account-proj-30".into(),
                base: "https://gitlab.example".into(),
                project: 30,
                ..Workspace::default()
            };
            for (w, account) in [(&w1, 7u64), (&w2, 7u64), (&w3, 9u64)] {
                db.execute(
                    "INSERT INTO workspace(id,base,project,account,settings,synced) VALUES (?,?,?,?,?,1)",
                    params![w.id, w.base, w.project, account, serde_json::to_string(w).unwrap()],
                )
                .unwrap();
            }

            // Legacy v1 Todo JSON without `kind` field.
            let legacy_event = |id: u64, project_id: u64, iid: u64, title: &str| {
                serde_json::json!({
                    "id": id,
                    "project_id": project_id,
                    "iid": iid,
                    "title": title,
                    "action": "assigned",
                    "created_at": "2026-12-18T08:00:00Z"
                })
                .to_string()
            };
            db.execute(
                "INSERT INTO event(workspace,id,data) VALUES (1, 101, ?1)",
                [legacy_event(101, 10, 4, "Legacy issue in proj 10")],
            )
            .unwrap();
            db.execute(
                "INSERT INTO event(workspace,id,data) VALUES (2, 102, ?1)",
                [legacy_event(102, 20, 4, "Legacy issue in proj 20")],
            )
            .unwrap();
            db.execute(
                "INSERT INTO event(workspace,id,data) VALUES (3, 101, ?1)",
                [legacy_event(101, 30, 4, "Legacy issue for account 9")],
            )
            .unwrap();

            // Legacy issue details with pending/unknown/done delivery states and colliding IID #4.
            let pending_draft = Draft {
                comment: "Already sent".into(),
                add: vec!["triaged".into()],
                remove: vec![],
                expected_labels: vec!["bug".into()],
            };
            let d1 = sample_detail(
                10,
                4,
                "Comment sent; labels pending.",
                Delivery::LabelsPending(pending_draft.clone()),
            );
            let d2 = sample_detail(
                20,
                4,
                "Comment result unknown. Check GitLab; this app will not resend it.",
                Delivery::CommentUnknown,
            );
            let d3 = sample_detail(30, 4, "Comment sent.", Delivery::Done);
            for (ws_id, iid, detail) in [(1i64, 4u64, &d1), (2, 4, &d2), (3, 4, &d3)] {
                db.execute(
                    "INSERT INTO issue(workspace,iid,data) VALUES (?1,?2,?3)",
                    params![ws_id, iid, serde_json::to_string(detail).unwrap()],
                )
                .unwrap();
            }
        }

        // Run v2 migration.
        store.init().unwrap();

        // Version bumped, legacy tables preserved intact.
        {
            let db = store.open().unwrap();
            let version: i64 = db
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, SCHEMA_VERSION);
            let legacy_events: i64 = db
                .query_row("SELECT COUNT(*) FROM event", [], |r| r.get(0))
                .unwrap();
            let legacy_issues: i64 = db
                .query_row("SELECT COUNT(*) FROM issue", [], |r| r.get(0))
                .unwrap();
            assert_eq!(legacy_events, 3);
            assert_eq!(legacy_issues, 3);
        }

        // Account-wide inbox merges v1 workspaces on the same (base, account) and isolates other accounts.
        let inbox1 = store.inbox(1).unwrap();
        let inbox2 = store.inbox(2).unwrap();
        assert_eq!(inbox1, inbox2);
        assert_eq!(inbox1.len(), 2);
        assert_eq!(inbox1[0].id, 102);
        assert_eq!(inbox1[0].project_id, 20);
        assert_eq!(inbox1[0].kind, ResourceKind::Issue);
        assert_eq!(inbox1[1].id, 101);
        assert_eq!(inbox1[1].project_id, 10);
        assert_eq!(inbox1[1].kind, ResourceKind::Issue);

        let inbox3 = store.inbox(3).unwrap();
        assert_eq!(inbox3.len(), 1);
        assert_eq!(inbox3[0].id, 101);
        assert_eq!(inbox3[0].project_id, 30);

        // Migrated details preserve pending/unknown/done delivery states without colliding across projects or kinds.
        let migrated_d1 = store
            .target_detail(1, 10, ResourceKind::Issue, 4)
            .unwrap()
            .unwrap();
        assert!(migrated_d1.labels_pending());
        assert_eq!(migrated_d1.status, "Comment sent; labels pending.");

        let migrated_d2 = store
            .target_detail(1, 20, ResourceKind::Issue, 4)
            .unwrap()
            .unwrap();
        assert!(migrated_d2.delivery == Delivery::CommentUnknown);
        assert_eq!(
            migrated_d2.status,
            "Comment result unknown. Check GitLab; this app will not resend it."
        );
        assert!(
            store
                .target_detail(1, 10, ResourceKind::MergeRequest, 4)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .target_detail(3, 10, ResourceKind::Issue, 4)
                .unwrap()
                .is_none()
        );
        let migrated_d3 = store
            .target_detail(3, 30, ResourceKind::Issue, 4)
            .unwrap()
            .unwrap();
        assert!(migrated_d3.delivery == Delivery::Done);

        // First account-wide sync MUST be baseline suppressed (notify == false) even though v1 had synced=1,
        // while preserving old event dedup keys (101, 102) and discovering new cross-project/MR events.
        let ev101 = sample_todo(101, 10, ResourceKind::Issue, 4, "assigned");
        let ev102 = sample_todo(102, 20, ResourceKind::Issue, 4, "assigned");
        let ev103 = sample_todo(103, 99, ResourceKind::Issue, 1, "mentioned");
        let ev104 = sample_todo(104, 10, ResourceKind::MergeRequest, 4, "mentioned");
        let (first_new, first_notify) = store
            .discover(
                1,
                vec![ev101.clone(), ev102.clone(), ev103.clone(), ev104.clone()],
            )
            .unwrap();
        assert!(!first_notify);
        assert_eq!(first_new, vec![ev103.clone(), ev104.clone()]);

        // Polling from workspace 2 on the same account sees everything deduplicated and notify enabled.
        let (second_new, second_notify) = store
            .discover(2, vec![ev101.clone(), ev103, ev104])
            .unwrap();
        assert!(second_notify);
        assert!(second_new.is_empty());

        // Subsequent new event triggers notification.
        let ev105 = sample_todo(105, 55, ResourceKind::MergeRequest, 8, "directly_addressed");
        let (third_new, third_notify) = store.discover(2, vec![ev105.clone()]).unwrap();
        assert!(third_notify);
        assert_eq!(third_new, vec![ev105.clone()]);

        // Re-running init (restart / idempotent migration) keeps v2 state untouched and deduplicated.
        let updated_d1 = sample_detail(10, 4, "Labels applied.", Delivery::Done);
        store
            .record_target(1, 10, ResourceKind::Issue, 4, &updated_d1)
            .unwrap();
        store.init().unwrap();
        let after_reinit = store
            .target_detail(1, 10, ResourceKind::Issue, 4)
            .unwrap()
            .unwrap();
        assert!(after_reinit.delivery == Delivery::Done);
        let (restart_new, restart_notify) = store.discover(1, vec![ev101, ev105]).unwrap();
        assert!(restart_notify);
        assert!(restart_new.is_empty());

        // Upgraded v4 schema allows binding a distinct account and also creating multiple
        // profiles on the same (base, account) without uniqueness conflicts on old project IDs.
        let distinct_acct = store
            .save(
                Workspace {
                    name: "proj-10-acct-9".into(),
                    base: "https://gitlab.example".into(),
                    project: 10,
                    ..Workspace::default()
                },
                9,
                |_| Ok(()),
            )
            .unwrap();
        assert_ne!(distinct_acct.id, 1);
        let second_for_acct = store
            .save(
                Workspace {
                    name: "proj-10-acct-7-second".into(),
                    base: "https://gitlab.example".into(),
                    project: 10,
                    ..Workspace::default()
                },
                7,
                |_| Ok(()),
            )
            .unwrap();
        assert!(second_for_acct.id > distinct_acct.id);
    }

    #[test]
    fn canonical_migration_keeps_v2_sync_and_rolls_back_profile_conflicts() {
        let (_dir, store) = make_store();
        let canonical = Workspace {
            id: 1,
            base: "https://gitlab.example".into(),
            project: 10,
            ..Workspace::default()
        };
        let alias = Workspace {
            id: 2,
            base: "https://GitLab.Example:443/api/v4".into(),
            project: 20,
            ..Workspace::default()
        };
        let event = sample_todo(1, 20, ResourceKind::Issue, 7, "mentioned");
        let detail = sample_detail(20, 7, "Comment unknown", Delivery::CommentUnknown);
        let stale = sample_detail(20, 7, "Draft ready", Delivery::Ready);
        let db = store.open().unwrap();
        db.execute_batch(
            "CREATE TABLE workspace (
                id INTEGER PRIMARY KEY, base TEXT NOT NULL, project INTEGER NOT NULL,
                account INTEGER NOT NULL, settings TEXT NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                UNIQUE(base,project,account)
            );
            CREATE TABLE account_sync (
                base TEXT NOT NULL, account INTEGER NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(base,account)
            );
            CREATE TABLE account_event (
                base TEXT NOT NULL, account INTEGER NOT NULL, id INTEGER NOT NULL,
                data TEXT NOT NULL,
                PRIMARY KEY(base,account,id)
            );
            CREATE TABLE target_detail (
                base TEXT NOT NULL, account INTEGER NOT NULL, project INTEGER NOT NULL,
                kind TEXT NOT NULL, iid INTEGER NOT NULL, data TEXT NOT NULL,
                PRIMARY KEY(base,account,project,kind,iid)
            );
            PRAGMA user_version = 2;",
        )
        .unwrap();
        db.execute(
            "INSERT INTO workspace(id,base,project,account,settings,synced) VALUES (?,?,?,?,?,0)",
            params![
                canonical.id,
                canonical.base,
                canonical.project,
                7u64,
                serde_json::to_string(&canonical).unwrap()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO workspace(id,base,project,account,settings,synced) VALUES (?,?,?,?,?,0)",
            params![
                alias.id,
                alias.base,
                10u64,
                7u64,
                serde_json::to_string(&alias).unwrap()
            ],
        )
        .unwrap();
        for b in [&canonical.base, &alias.base] {
            db.execute(
                "INSERT INTO account_sync(base,account,synced) VALUES (?,7,1)",
                [b],
            )
            .unwrap();
            db.execute(
                "INSERT INTO account_event(base,account,id,data) VALUES (?,7,?,?)",
                params![b, event.id, serde_json::to_string(&event).unwrap()],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO target_detail(base,account,project,kind,iid,data) VALUES (?,7,20,?,?,?)",
            params![
                &alias.base,
                ResourceKind::Issue.api_segment(),
                7u64,
                serde_json::to_string(&detail).unwrap()
            ],
        )
        .unwrap();
        assert!(
            store
                .init()
                .unwrap_err()
                .to_string()
                .contains("conflicting profiles")
        );
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(store.identity(alias.id).unwrap().0, alias.base);
        db.execute("UPDATE workspace SET project=20 WHERE id=?", [alias.id])
            .unwrap();
        db.execute(
            "INSERT INTO target_detail(base,account,project,kind,iid,data) VALUES (?,7,20,?,?,?)",
            params![
                &canonical.base,
                ResourceKind::Issue.api_segment(),
                7u64,
                serde_json::to_string(&stale).unwrap()
            ],
        )
        .unwrap();
        assert!(
            store
                .init()
                .unwrap_err()
                .to_string()
                .contains("conflicting delivery state")
        );
        assert_eq!(store.identity(alias.id).unwrap().0, alias.base);
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        db.execute("DELETE FROM target_detail WHERE base=?", [&canonical.base])
            .unwrap();
        store.init().unwrap();
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert_eq!(store.identity(alias.id).unwrap().0, canonical.base);
        assert_eq!(store.inbox(canonical.id).unwrap().len(), 1);
        assert!(store.discover(alias.id, vec![event]).unwrap().1);
        assert!(matches!(
            store
                .target_detail(canonical.id, 20, ResourceKind::Issue, 7)
                .unwrap()
                .unwrap()
                .delivery,
            Delivery::CommentUnknown
        ));
    }

    #[test]
    fn disambiguates_targets_by_instance_account_project_kind_and_iid() {
        let (_dir, store) = make_store();
        store.init().unwrap();

        let w1 = store
            .save(
                Workspace {
                    name: "a1-p10".into(),
                    base: "https://gitlab.one".into(),
                    project: 10,
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();
        let w2 = store
            .save(
                Workspace {
                    name: "a1-p20".into(),
                    base: "https://gitlab.one".into(),
                    project: 20,
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();
        let w3 = store
            .save(
                Workspace {
                    name: "a2-p10".into(),
                    base: "https://gitlab.one".into(),
                    project: 10,
                    ..Workspace::default()
                },
                2,
                |_| Ok(()),
            )
            .unwrap();
        let w4 = store
            .save(
                Workspace {
                    name: "other-base-a1-p10".into(),
                    base: "https://gitlab.two".into(),
                    project: 10,
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();

        let d_a1_p10_issue = sample_detail(10, 7, "a1 p10 issue", Delivery::Ready);
        let d_a1_p10_mr = sample_detail(10, 7, "a1 p10 mr", Delivery::CommentUnknown);
        let d_a1_p20_issue = sample_detail(20, 7, "a1 p20 issue", Delivery::Done);
        let d_a1_p99_mr = sample_detail(99, 7, "a1 unmapped p99 mr", Delivery::Ready);
        let d_a2_p10_issue = sample_detail(10, 7, "a2 p10 issue", Delivery::Done);
        let d_b2_p10_issue = sample_detail(10, 7, "b2 a1 p10 issue", Delivery::CommentUnknown);

        store
            .record_target(w1.id, 10, ResourceKind::Issue, 7, &d_a1_p10_issue)
            .unwrap();
        store
            .record_target(w1.id, 10, ResourceKind::MergeRequest, 7, &d_a1_p10_mr)
            .unwrap();
        store
            .record_target(w1.id, 20, ResourceKind::Issue, 7, &d_a1_p20_issue)
            .unwrap();
        store
            .record_target(w1.id, 99, ResourceKind::MergeRequest, 7, &d_a1_p99_mr)
            .unwrap();
        store
            .record_target(w3.id, 10, ResourceKind::Issue, 7, &d_a2_p10_issue)
            .unwrap();
        store
            .record_target(w4.id, 10, ResourceKind::Issue, 7, &d_b2_p10_issue)
            .unwrap();

        // Same account workspaces (w1 and w2) see the exact same disambiguated targets.
        assert_eq!(
            store
                .target_detail(w2.id, 10, ResourceKind::Issue, 7)
                .unwrap()
                .unwrap()
                .status,
            "a1 p10 issue"
        );
        assert_eq!(
            store
                .target_detail(w2.id, 10, ResourceKind::MergeRequest, 7)
                .unwrap()
                .unwrap()
                .status,
            "a1 p10 mr"
        );
        assert_eq!(
            store
                .target_detail(w2.id, 20, ResourceKind::Issue, 7)
                .unwrap()
                .unwrap()
                .status,
            "a1 p20 issue"
        );
        assert_eq!(
            store
                .target_detail(w2.id, 99, ResourceKind::MergeRequest, 7)
                .unwrap()
                .unwrap()
                .status,
            "a1 unmapped p99 mr"
        );

        // Distinct account and distinct instance are isolated even for identical (project, kind, iid).
        assert_eq!(
            store
                .target_detail(w3.id, 10, ResourceKind::Issue, 7)
                .unwrap()
                .unwrap()
                .status,
            "a2 p10 issue"
        );
        assert!(
            store
                .target_detail(w3.id, 10, ResourceKind::MergeRequest, 7)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .target_detail(w4.id, 10, ResourceKind::Issue, 7)
                .unwrap()
                .unwrap()
                .status,
            "b2 a1 p10 issue"
        );

        // Legacy compatibility methods operate on the workspace's own (project, Issue, iid).
        assert_eq!(
            store.details(w1.id, 7).unwrap().unwrap().status,
            "a1 p10 issue"
        );
        let updated = sample_detail(10, 7, "updated via legacy record", Delivery::Done);
        store.record(w1.id, 7, &updated).unwrap();
        assert_eq!(
            store
                .target_detail(w1.id, 10, ResourceKind::Issue, 7)
                .unwrap()
                .unwrap()
                .status,
            "updated via legacy record"
        );
        assert_eq!(
            store
                .target_detail(w1.id, 10, ResourceKind::MergeRequest, 7)
                .unwrap()
                .unwrap()
                .status,
            "a1 p10 mr"
        );
    }

    #[test]
    fn event_resolution_is_strictly_scoped_to_workspace_account() {
        let (_dir, store) = make_store();
        store.init().unwrap();

        let w1 = store
            .save(
                Workspace {
                    name: "acct1-p1".into(),
                    base: "https://gitlab.one".into(),
                    project: 1,
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();
        let w1_sibling = store
            .save(
                Workspace {
                    name: "acct1-p2".into(),
                    base: "https://gitlab.one".into(),
                    project: 2,
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();
        let w2 = store
            .save(
                Workspace {
                    name: "acct2-p1".into(),
                    base: "https://gitlab.one".into(),
                    project: 1,
                    ..Workspace::default()
                },
                2,
                |_| Ok(()),
            )
            .unwrap();
        let w3 = store
            .save(
                Workspace {
                    name: "base2-acct1-p1".into(),
                    base: "https://gitlab.two".into(),
                    project: 1,
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();

        let e_w1 = sample_todo(42, 100, ResourceKind::Issue, 5, "assigned");
        let e_w2 = sample_todo(42, 200, ResourceKind::MergeRequest, 6, "mentioned");
        let e_w2_only = sample_todo(99, 200, ResourceKind::Issue, 7, "mentioned");
        let e_w3 = sample_todo(42, 300, ResourceKind::Issue, 8, "assigned");

        store.discover(w1.id, vec![e_w1.clone()]).unwrap();
        store
            .discover(w2.id, vec![e_w2.clone(), e_w2_only.clone()])
            .unwrap();
        store.discover(w3.id, vec![e_w3.clone()]).unwrap();

        assert_eq!(store.event(w1.id, 42).unwrap(), e_w1);
        assert_eq!(store.event(w1_sibling.id, 42).unwrap(), e_w1);
        assert_eq!(store.event(w2.id, 42).unwrap(), e_w2);
        assert_eq!(store.event(w2.id, 99).unwrap(), e_w2_only);
        assert_eq!(store.event(w3.id, 42).unwrap(), e_w3);

        assert!(store.event(w1.id, 99).is_err());
        assert!(store.event(w3.id, 99).is_err());
        assert!(store.event(9999, 42).is_err());
    }

    #[test]
    fn source_profile_matches_account_and_project_requiring_nonempty_remote() {
        let (_dir, store) = make_store();
        store.init().unwrap();

        let w_empty = store
            .save(
                Workspace {
                    name: "a1-p10-empty".into(),
                    base: "https://gitlab.one".into(),
                    project: 10,
                    remote: String::new(),
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();
        let _w_spaces = store
            .save(
                Workspace {
                    name: "a1-p20-spaces".into(),
                    base: "https://gitlab.one".into(),
                    project: 20,
                    remote: "   \t  ".into(),
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();
        let w_valid = store
            .save(
                Workspace {
                    name: "a1-p30-valid".into(),
                    base: "https://gitlab.one".into(),
                    project: 30,
                    enabled: false,
                    remote: "ssh://git@gitlab.one/group/p30.git".into(),
                    branch: "develop".into(),
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();
        let w_other_account = store
            .save(
                Workspace {
                    name: "a2-p10-valid".into(),
                    base: "https://gitlab.one".into(),
                    project: 10,
                    remote: "ssh://git@gitlab.one/group/p10-other.git".into(),
                    ..Workspace::default()
                },
                2,
                |_| Ok(()),
            )
            .unwrap();
        let w_other_base = store
            .save(
                Workspace {
                    name: "b2-a1-p10-valid".into(),
                    base: "https://gitlab.two".into(),
                    project: 10,
                    remote: "ssh://git@gitlab.two/group/p10.git".into(),
                    ..Workspace::default()
                },
                1,
                |_| Ok(()),
            )
            .unwrap();

        assert!(store.source_profile(w_empty.id, 10).unwrap().is_none());
        assert!(store.source_profile(w_empty.id, 20).unwrap().is_none());
        assert!(store.source_profile(w_empty.id, 99).unwrap().is_none());

        let resolved = store
            .source_profile(w_empty.id, 30)
            .unwrap()
            .expect("should resolve sibling workspace with nonempty remote");
        assert_eq!(resolved.id, w_valid.id);
        assert_eq!(resolved.remote, w_valid.remote);
        assert_eq!(resolved.branch, "develop");

        assert_eq!(
            store
                .source_profile(w_other_account.id, 10)
                .unwrap()
                .unwrap()
                .id,
            w_other_account.id
        );
        assert!(
            store
                .source_profile(w_other_account.id, 30)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .source_profile(w_other_base.id, 10)
                .unwrap()
                .unwrap()
                .id,
            w_other_base.id
        );
        assert!(store.source_profile(w_other_base.id, 30).unwrap().is_none());
    }

    #[test]
    fn migration_handles_orphaned_legacy_rows_and_fresh_reinit() {
        let (_dir, store) = make_store();
        {
            let db = store.open().unwrap();
            db.execute_batch(
                "CREATE TABLE workspace (
                    id INTEGER PRIMARY KEY, base TEXT NOT NULL, project INTEGER NOT NULL,
                    account INTEGER NOT NULL, settings TEXT NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(base,project)
                );
                CREATE TABLE event (
                    workspace INTEGER NOT NULL, id INTEGER NOT NULL, data TEXT NOT NULL,
                    PRIMARY KEY(workspace,id)
                );
                CREATE TABLE issue (
                    workspace INTEGER NOT NULL, iid INTEGER NOT NULL, data TEXT NOT NULL,
                    PRIMARY KEY(workspace,iid)
                );",
            )
            .unwrap();
            db.execute(
                "INSERT INTO event(workspace,id,data) VALUES (999, 1, '{}')",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO issue(workspace,iid,data) VALUES (999, 1, '{}')",
                [],
            )
            .unwrap();
        }

        store.init().unwrap();
        store.init().unwrap();
        assert!(store.workspaces().unwrap().is_empty());

        let w = store
            .save(
                Workspace {
                    name: "fresh".into(),
                    base: "https://gitlab.example".into(),
                    project: 1,
                    ..Workspace::default()
                },
                5,
                |_| Ok(()),
            )
            .unwrap();
        let e1 = sample_todo(1, 1, ResourceKind::Issue, 1, "assigned");
        let e2 = sample_todo(2, 2, ResourceKind::MergeRequest, 3, "mentioned");
        let (first, notify1) = store.discover(w.id, vec![e1.clone()]).unwrap();
        assert!(!notify1);
        assert_eq!(first, vec![e1]);
        let (second, notify2) = store.discover(w.id, vec![e2.clone()]).unwrap();
        assert!(notify2);
        assert_eq!(second, vec![e2]);
    }

    #[test]
    fn v3_to_v4_migration_pauses_auto_source_and_preserves_profiles_and_history() {
        let (_dir, store) = make_store();
        let p1 = Workspace {
            id: 1,
            name: "Legacy Backend".into(),
            base: "https://gitlab.example".into(),
            project: 42,
            enabled: true,
            auto_read: true,
            auto_summary: true,
            auto_source: true,
            auto_draft: true,
            global_ai_opt_in: true,
            remote: "ssh://git@gitlab.example/team/backend.git".into(),
            branch: "release/v2".into(),
            export_dir: "/tmp/exports".into(),
            endpoint: "http://127.0.0.1:49374".into(),
            model: "provider/model".into(),
            ..Workspace::default()
        };
        let p2 = Workspace {
            id: 2,
            name: "Account Inbox".into(),
            base: "https://gitlab.example".into(),
            project: 0,
            auto_source: true,
            ..Workspace::default()
        };
        let event = sample_todo(77, 99, ResourceKind::MergeRequest, 12, "mentioned");
        let detail = sample_detail(99, 12, "Draft ready", Delivery::Ready);
        {
            let db = store.open().unwrap();
            db.execute_batch(
                "CREATE TABLE workspace (
                    id INTEGER PRIMARY KEY, base TEXT NOT NULL, project INTEGER NOT NULL,
                    account INTEGER NOT NULL, settings TEXT NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(base,project,account)
                );
                CREATE TABLE account_sync (
                    base TEXT NOT NULL, account INTEGER NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY(base,account)
                );
                CREATE TABLE account_event (
                    base TEXT NOT NULL, account INTEGER NOT NULL, id INTEGER NOT NULL,
                    data TEXT NOT NULL,
                    PRIMARY KEY(base,account,id)
                );
                CREATE TABLE target_detail (
                    base TEXT NOT NULL, account INTEGER NOT NULL, project INTEGER NOT NULL,
                    kind TEXT NOT NULL, iid INTEGER NOT NULL, data TEXT NOT NULL,
                    PRIMARY KEY(base,account,project,kind,iid)
                );
                PRAGMA user_version = 3;",
            )
            .unwrap();
            for p in [&p1, &p2] {
                db.execute(
                    "INSERT INTO workspace(id,base,project,account,settings,synced) VALUES (?,?,?,?,?,1)",
                    params![p.id, p.base, p.project, 7u64, serde_json::to_string(p).unwrap()],
                )
                .unwrap();
            }
            db.execute(
                "INSERT INTO account_sync(base,account,synced) VALUES ('https://gitlab.example',7,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO account_event(base,account,id,data) VALUES ('https://gitlab.example',7,?,?)",
                params![event.id, serde_json::to_string(&event).unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO target_detail(base,account,project,kind,iid,data) VALUES ('https://gitlab.example',7,99,?,?,?)",
                params![
                    ResourceKind::MergeRequest.api_segment(),
                    12u64,
                    serde_json::to_string(&detail).unwrap()
                ],
            )
            .unwrap();
        }

        store.init().unwrap();
        let migrated = store.workspaces().unwrap();
        assert_eq!(migrated.len(), 2);
        assert_eq!(migrated[0].id, 1);
        assert_eq!(migrated[0].name, "Legacy Backend");
        assert_eq!(
            migrated[0].remote,
            "ssh://git@gitlab.example/team/backend.git"
        );
        assert_eq!(migrated[0].branch, "release/v2");
        assert_eq!(migrated[0].model, "provider/model");
        assert!(migrated[0].auto_read);
        assert!(migrated[0].auto_summary);
        assert!(migrated[0].auto_draft);
        assert!(migrated[0].global_ai_opt_in);
        assert!(!migrated[0].auto_source);
        assert!(!migrated[1].auto_source);

        assert_eq!(store.inbox(1).unwrap(), vec![event]);
        assert!(
            store
                .target_detail(1, 99, ResourceKind::MergeRequest, 12)
                .unwrap()
                .is_some()
        );

        // User can re-enable auto_source and add another profile on the same account.
        let mut updated = migrated[0].clone();
        updated.auto_source = true;
        let saved = store.save(updated, 7, |_| Ok(())).unwrap();
        assert!(saved.auto_source);
        let third = store
            .save(
                Workspace {
                    name: "Third".into(),
                    base: "https://gitlab.example".into(),
                    ..Workspace::default()
                },
                7,
                |_| Ok(()),
            )
            .unwrap();
        assert!(third.id > 2);
    }

    #[test]
    fn delete_removes_only_profile_and_never_reuses_ids_or_deletes_shared_history() {
        let (_dir, store) = make_store();
        store.init().unwrap();
        let p1 = store
            .save(
                Workspace {
                    name: "First".into(),
                    base: "https://gitlab.example".into(),
                    remote: "/tmp/repo-a".into(),
                    ..Workspace::default()
                },
                7,
                |_| Ok(()),
            )
            .unwrap();
        let p2 = store
            .save(
                Workspace {
                    name: "Second".into(),
                    base: "https://gitlab.example".into(),
                    remote: "/tmp/repo-b".into(),
                    ..Workspace::default()
                },
                7,
                |_| Ok(()),
            )
            .unwrap();
        let event = sample_todo(55, 10, ResourceKind::Issue, 4, "assigned");
        let detail = sample_detail(10, 4, "Draft ready", Delivery::Ready);
        store.discover(p1.id, vec![event.clone()]).unwrap();
        store
            .record_target(p1.id, 10, ResourceKind::Issue, 4, &detail)
            .unwrap();

        // Credential deletion error rolls back SQLite deletion.
        assert!(
            store
                .delete(p1.id, || Err(anyhow::anyhow!("keyring unavailable")))
                .is_err()
        );
        assert_eq!(store.workspaces().unwrap().len(), 2);

        // Deleting p1 preserves p2 and shared account history.
        store.delete(p1.id, || Ok(())).unwrap();
        assert!(store.delete(p1.id, || Ok(())).is_err());
        assert_eq!(
            store
                .workspaces()
                .unwrap()
                .iter()
                .map(|w| w.id)
                .collect::<Vec<_>>(),
            vec![p2.id]
        );
        assert_eq!(store.inbox(p2.id).unwrap(), vec![event.clone()]);
        assert_eq!(
            store
                .target_detail(p2.id, 10, ResourceKind::Issue, 4)
                .unwrap()
                .unwrap()
                .status,
            "Draft ready"
        );

        // Deleting the last profile leaves profiles empty without reusing deleted IDs or losing history.
        store.delete(p2.id, || Ok(())).unwrap();
        assert!(store.workspaces().unwrap().is_empty());

        let p3 = store
            .save(
                Workspace {
                    name: "Reconnected".into(),
                    base: "https://gitlab.example".into(),
                    ..Workspace::default()
                },
                7,
                |_| Ok(()),
            )
            .unwrap();
        assert!(p3.id > p2.id);
        assert_eq!(store.inbox(p3.id).unwrap(), vec![event]);
        assert!(
            store
                .target_detail(p3.id, 10, ResourceKind::Issue, 4)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn ui_selected_model_persists_across_reopen_and_clears_on_empty() {
        let (_dir, store) = make_store();
        store.init().unwrap();
        assert_eq!(store.ui_selected_model().unwrap(), "");

        store.set_ui_selected_model("  openai/gpt-5  ").unwrap();
        assert_eq!(store.ui_selected_model().unwrap(), "openai/gpt-5");

        let reopened = Store(store.0.clone());
        reopened.init().unwrap();
        assert_eq!(reopened.ui_selected_model().unwrap(), "openai/gpt-5");

        reopened
            .set_ui_selected_model("anthropic/claude-sonnet-4")
            .unwrap();
        assert_eq!(
            reopened.ui_selected_model().unwrap(),
            "anthropic/claude-sonnet-4"
        );

        reopened.set_ui_selected_model("   ").unwrap();
        assert_eq!(reopened.ui_selected_model().unwrap(), "");
    }
}
