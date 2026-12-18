use crate::gitlab::{Issue, Note, Todo};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
    pub base: String,
    pub project: u64,
    pub enabled: bool,
    pub auto_read: bool,
    pub auto_summary: bool,
    pub auto_source: bool,
    pub auto_draft: bool,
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
            enabled: true,
            auto_read: false,
            auto_summary: false,
            auto_source: false,
            auto_draft: false,
            remote: String::new(),
            branch: "main".into(),
            export_dir: String::new(),
            endpoint: "http://127.0.0.1:4096".into(),
            model: String::new(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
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
        self.open()?.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS workspace (
                id INTEGER PRIMARY KEY, base TEXT NOT NULL, project INTEGER NOT NULL,
                account INTEGER NOT NULL, settings TEXT NOT NULL, synced INTEGER NOT NULL DEFAULT 0,
                UNIQUE(base,project)
            );
            CREATE TABLE IF NOT EXISTS event (
                workspace INTEGER NOT NULL, id INTEGER NOT NULL, data TEXT NOT NULL,
                PRIMARY KEY(workspace,id)
            );
            CREATE TABLE IF NOT EXISTS issue (
                workspace INTEGER NOT NULL, iid INTEGER NOT NULL, data TEXT NOT NULL,
                PRIMARY KEY(workspace,iid)
            );",
        )?;
        Ok(())
    }

    pub fn workspaces(&self) -> Result<Vec<Workspace>> {
        json_rows(
            &self.open()?,
            "SELECT settings FROM workspace ORDER BY id",
            [],
        )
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
            "Workspace instance, project and account are fixed; create a different workspace for another project"
        );
        credential(w.id)?;
        tx.commit()?;
        Ok(w)
    }

    pub fn discover(&self, id: i64, events: Vec<Todo>) -> Result<(Vec<Todo>, bool)> {
        let mut db = self.open()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let synced: bool = tx.query_row("SELECT synced FROM workspace WHERE id=?", [id], |r| {
            r.get(0)
        })?;
        let mut new = Vec::new();
        for todo in events {
            if tx.execute(
                "INSERT OR IGNORE INTO event(workspace,id,data) VALUES (?,?,?)",
                params![id, todo.id, serde_json::to_string(&todo)?],
            )? == 1
            {
                new.push(todo);
            }
        }
        tx.execute("UPDATE workspace SET synced=1 WHERE id=?", [id])?;
        tx.commit()?;
        Ok((new, synced))
    }

    pub fn inbox(&self, id: i64) -> Result<Vec<Todo>> {
        json_rows(
            &self.open()?,
            "SELECT data FROM event WHERE workspace=? ORDER BY id DESC",
            [id],
        )
    }

    pub fn details(&self, id: i64, iid: u64) -> Result<Option<Detail>> {
        let text: Option<String> = self
            .open()?
            .query_row(
                "SELECT data FROM issue WHERE workspace=? AND iid=?",
                params![id, iid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text.map(|x| serde_json::from_str(&x)).transpose()?)
    }

    pub fn record(&self, id: i64, iid: u64, detail: &Detail) -> Result<()> {
        self.open()?.execute("INSERT INTO issue(workspace,iid,data) VALUES (?,?,?) ON CONFLICT(workspace,iid) DO UPDATE SET data=excluded.data",
            params![id,iid,serde_json::to_string(detail)?])?;
        Ok(())
    }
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
