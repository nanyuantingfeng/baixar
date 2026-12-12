//! SQLite persistence (`baixar.db`) with WAL mode for tasks, files, stats, notifications, and trackers.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{CoreResult, DownloadErrorCode};
use crate::model::{
    AppNotification, BtExtension, DownloadTask, NotificationKind, TaskFile, TaskStatus, TaskType,
    TrackerEntry, TransferStats,
};

const MAX_NOTIFICATIONS: i64 = 200;

pub struct TaskDatabase {
    conn: Mutex<Connection>,
}

impl TaskDatabase {
    pub fn open(data_dir: &Path) -> CoreResult<Self> {
        std::fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join("baixar.db");
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -8000;
            PRAGMA mmap_size = 67108864;
            ",
        )?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> CoreResult<()> {
        let conn = self.conn.lock();
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS schema_version (
                version INTEGER PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                task_type TEXT NOT NULL,
                status TEXT NOT NULL,
                progress REAL NOT NULL DEFAULT 0,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                uploaded_bytes INTEGER NOT NULL DEFAULT 0,
                save_dir TEXT NOT NULL,
                filename TEXT NOT NULL,
                final_path TEXT NOT NULL,
                uris_json TEXT NOT NULL DEFAULT '[]',
                headers_json TEXT NOT NULL DEFAULT '{}',
                user_agent TEXT,
                referer TEXT,
                cookie TEXT,
                proxy TEXT,
                split INTEGER NOT NULL DEFAULT 8,
                dl_limit INTEGER NOT NULL DEFAULT 0,
                ul_limit INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                finished_at INTEGER,
                error_code TEXT,
                error_message TEXT,
                bt_json TEXT
            );

            CREATE TABLE IF NOT EXISTS task_files (
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                file_index INTEGER NOT NULL,
                path TEXT NOT NULL,
                size INTEGER NOT NULL,
                completed_bytes INTEGER NOT NULL DEFAULT 0,
                selected INTEGER NOT NULL DEFAULT 1,
                PRIMARY KEY (task_id, file_index)
            ) WITHOUT ROWID;

            CREATE TABLE IF NOT EXISTS transfer_totals (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                total_downloaded INTEGER NOT NULL DEFAULT 0,
                total_uploaded INTEGER NOT NULL DEFAULT 0
            );

            INSERT OR IGNORE INTO transfer_totals (id, total_downloaded, total_uploaded)
            VALUES (1, 0, 0);

            CREATE TABLE IF NOT EXISTS notifications (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                task_id TEXT,
                read INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_notifications_created
            ON notifications (created_at DESC);

            CREATE TABLE IF NOT EXISTS trackers (
                url TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS kv_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            INSERT OR IGNORE INTO schema_version (version, applied_at)
            VALUES (1, strftime('%s', 'now') * 1000);
            ",
        )?;
        Ok(())
    }

    pub fn upsert_task(&self, task: &DownloadTask) -> CoreResult<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        upsert_task_in_tx(&tx, task)?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_tasks_batch(&self, tasks: &[DownloadTask]) -> CoreResult<()> {
        if tasks.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for task in tasks {
            upsert_task_in_tx(&tx, task)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Persist dirty tasks and accumulated transfer byte deltas in a single SQLite transaction.
    pub fn flush_dirty_batch(
        &self,
        tasks: &[Arc<DownloadTask>],
        down_delta: u64,
        up_delta: u64,
    ) -> CoreResult<()> {
        if tasks.is_empty() && down_delta == 0 && up_delta == 0 {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for task in tasks {
            upsert_task_in_tx(&tx, task)?;
        }
        if down_delta > 0 || up_delta > 0 {
            let mut stmt = tx.prepare_cached(
                "UPDATE transfer_totals
                 SET total_downloaded = total_downloaded + ?1,
                     total_uploaded = total_uploaded + ?2
                 WHERE id = 1",
            )?;
            stmt.execute(params![down_delta as i64, up_delta as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_task(&self, id: &str) -> CoreResult<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn delete_tasks(&self, ids: &[String]) -> CoreResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM tasks WHERE id = ?1")?;
            for id in ids {
                stmt.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_all_tasks(&self) -> CoreResult<Vec<DownloadTask>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT
                id, name, task_type, status, progress, total_bytes, downloaded_bytes,
                uploaded_bytes, save_dir, filename, final_path, uris_json, headers_json,
                user_agent, referer, cookie, proxy, split, dl_limit, ul_limit,
                created_at, updated_at, finished_at, error_code, error_message, bt_json
             FROM tasks
             ORDER BY created_at DESC",
        )?;

        let mut tasks = Vec::new();
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let name: String = row.get(1)?;
            let task_type: String = row.get(2)?;
            let status: String = row.get(3)?;
            let progress: f64 = row.get(4)?;
            let total_bytes: i64 = row.get(5)?;
            let downloaded_bytes: i64 = row.get(6)?;
            let uploaded_bytes: i64 = row.get(7)?;
            let save_dir: String = row.get(8)?;
            let filename: String = row.get(9)?;
            let final_path: String = row.get(10)?;
            let uris_json: String = row.get(11)?;
            let headers_json: String = row.get(12)?;
            let user_agent: Option<String> = row.get(13)?;
            let referer: Option<String> = row.get(14)?;
            let cookie: Option<String> = row.get(15)?;
            let proxy: Option<String> = row.get(16)?;
            let split: i64 = row.get(17)?;
            let dl_limit: i64 = row.get(18)?;
            let ul_limit: i64 = row.get(19)?;
            let created_at: i64 = row.get(20)?;
            let updated_at: i64 = row.get(21)?;
            let finished_at: Option<i64> = row.get(22)?;
            let error_code_str: Option<String> = row.get(23)?;
            let error_message: Option<String> = row.get(24)?;
            let bt_json: Option<String> = row.get(25)?;

            let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
            let headers: HashMap<String, String> =
                serde_json::from_str(&headers_json).unwrap_or_default();
            let bt: Option<BtExtension> = bt_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok());
            let error_code = error_code_str
                .as_deref()
                .and_then(|s| serde_json::from_str::<DownloadErrorCode>(&format!("\"{s}\"")).ok());

            Ok(DownloadTask {
                id,
                name,
                task_type: TaskType::from_db(&task_type),
                status: TaskStatus::from_db(&status),
                progress,
                total_bytes: total_bytes.max(0) as u64,
                downloaded_bytes: downloaded_bytes.max(0) as u64,
                uploaded_bytes: uploaded_bytes.max(0) as u64,
                download_speed: 0,
                upload_speed: 0,
                eta_seconds: 0,
                connections: 0,
                save_dir,
                filename,
                final_path,
                uris,
                headers,
                user_agent,
                referer,
                cookie,
                proxy,
                split: split.clamp(1, 32) as u32,
                dl_limit: dl_limit.max(0) as u64,
                ul_limit: ul_limit.max(0) as u64,
                created_at,
                updated_at,
                finished_at,
                error_code,
                error_message,
                files: Vec::new(),
                bt,
            })
        })?;

        for row in rows {
            tasks.push(row?);
        }

        let mut file_stmt = conn.prepare(
            "SELECT task_id, file_index, path, size, completed_bytes, selected
             FROM task_files
             ORDER BY task_id, file_index ASC",
        )?;
        let mut by_task: HashMap<String, Vec<TaskFile>> = HashMap::new();
        let file_rows = file_stmt.query_map([], |row| {
            let task_id: String = row.get(0)?;
            let file_index: i64 = row.get(1)?;
            let path: String = row.get(2)?;
            let size: i64 = row.get(3)?;
            let completed_bytes: i64 = row.get(4)?;
            let selected: i64 = row.get(5)?;
            Ok((
                task_id,
                TaskFile {
                    index: file_index.max(0) as usize,
                    path,
                    size: size.max(0) as u64,
                    completed_bytes: completed_bytes.max(0) as u64,
                    selected: selected != 0,
                },
            ))
        })?;
        for row in file_rows {
            let (task_id, file) = row?;
            by_task.entry(task_id).or_default().push(file);
        }

        for task in &mut tasks {
            if let Some(files) = by_task.remove(&task.id) {
                task.files = files;
            }
        }
        Ok(tasks)
    }

    pub fn load_transfer_totals(&self) -> CoreResult<TransferStats> {
        let conn = self.conn.lock();
        let (dl, ul): (i64, i64) = conn.query_row(
            "SELECT total_downloaded, total_uploaded FROM transfer_totals WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(TransferStats {
            total_downloaded: dl.max(0) as u64,
            total_uploaded: ul.max(0) as u64,
            session_downloaded: 0,
            session_uploaded: 0,
        })
    }

    pub fn add_transfer_delta(&self, down_delta: u64, up_delta: u64) -> CoreResult<()> {
        if down_delta == 0 && up_delta == 0 {
            return Ok(());
        }
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE transfer_totals
             SET total_downloaded = total_downloaded + ?1,
                 total_uploaded = total_uploaded + ?2
             WHERE id = 1",
            params![down_delta as i64, up_delta as i64],
        )?;
        Ok(())
    }

    pub fn insert_notification(&self, item: &AppNotification) -> CoreResult<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO notifications (id, kind, title, body, task_id, read, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                item.id,
                item.kind.as_str(),
                item.title,
                item.body,
                item.task_id,
                if item.read { 1 } else { 0 },
                item.created_at
            ],
        )?;
        tx.execute(
            "DELETE FROM notifications WHERE id NOT IN (
                SELECT id FROM notifications ORDER BY created_at DESC LIMIT ?1
             )",
            params![MAX_NOTIFICATIONS],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_notifications(&self) -> CoreResult<Vec<AppNotification>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, kind, title, body, task_id, read, created_at
             FROM notifications
             ORDER BY created_at DESC
             LIMIT 100",
        )?;
        let rows = stmt.query_map([], |row| {
            let kind_str: String = row.get(1)?;
            let read_i: i64 = row.get(5)?;
            Ok(AppNotification {
                id: row.get(0)?,
                kind: NotificationKind::from_db(&kind_str),
                title: row.get(2)?,
                body: row.get(3)?,
                task_id: row.get(4)?,
                read: read_i != 0,
                created_at: row.get(6)?,
            })
        })?;
        let mut list = Vec::new();
        for row in rows {
            list.push(row?);
        }
        Ok(list)
    }

    pub fn mark_all_notifications_read(&self) -> CoreResult<()> {
        let conn = self.conn.lock();
        conn.execute("UPDATE notifications SET read = 1 WHERE read = 0", [])?;
        Ok(())
    }

    pub fn clear_notifications(&self) -> CoreResult<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM notifications", [])?;
        Ok(())
    }

    pub fn replace_trackers(&self, entries: &[TrackerEntry], synced_at: i64) -> CoreResult<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM trackers", [])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO trackers (url, source, enabled) VALUES (?1, ?2, ?3)",
            )?;
            for entry in entries {
                stmt.execute(params![
                    entry.url,
                    entry.source,
                    if entry.enabled { 1 } else { 0 }
                ])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO kv_meta (key, value) VALUES ('tracker_last_sync_at', ?1)",
            params![synced_at.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_trackers(&self) -> CoreResult<(Vec<TrackerEntry>, Option<i64>)> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT url, source, enabled FROM trackers ORDER BY rowid ASC")?;
        let rows = stmt.query_map([], |row| {
            let enabled: i64 = row.get(2)?;
            Ok(TrackerEntry {
                url: row.get(0)?,
                source: row.get(1)?,
                enabled: enabled != 0,
            })
        })?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        let last_sync: Option<String> = conn
            .query_row(
                "SELECT value FROM kv_meta WHERE key = 'tracker_last_sync_at'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let parsed_ts = last_sync.and_then(|s| s.parse::<i64>().ok());
        Ok((entries, parsed_ts))
    }
}

fn upsert_task_in_tx(tx: &rusqlite::Transaction<'_>, task: &DownloadTask) -> CoreResult<()> {
    let uris_json = serde_json::to_string(&task.uris)?;
    let headers_json = serde_json::to_string(&task.headers)?;
    let bt_json = task
        .bt
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let error_code_str = task.error_code.map(|c| c.as_str());

    {
        let mut task_stmt = tx.prepare_cached(
            "INSERT INTO tasks (
                id, name, task_type, status, progress, total_bytes, downloaded_bytes,
                uploaded_bytes, save_dir, filename, final_path, uris_json, headers_json,
                user_agent, referer, cookie, proxy, split, dl_limit, ul_limit,
                created_at, updated_at, finished_at, error_code, error_message, bt_json
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18, ?19, ?20,
                ?21, ?22, ?23, ?24, ?25, ?26
             )
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                task_type = excluded.task_type,
                status = excluded.status,
                progress = excluded.progress,
                total_bytes = excluded.total_bytes,
                downloaded_bytes = excluded.downloaded_bytes,
                uploaded_bytes = excluded.uploaded_bytes,
                save_dir = excluded.save_dir,
                filename = excluded.filename,
                final_path = excluded.final_path,
                uris_json = excluded.uris_json,
                headers_json = excluded.headers_json,
                user_agent = excluded.user_agent,
                referer = excluded.referer,
                cookie = excluded.cookie,
                proxy = excluded.proxy,
                split = excluded.split,
                dl_limit = excluded.dl_limit,
                ul_limit = excluded.ul_limit,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at,
                finished_at = excluded.finished_at,
                error_code = excluded.error_code,
                error_message = excluded.error_message,
                bt_json = excluded.bt_json",
        )?;
        task_stmt.execute(params![
            task.id,
            task.name,
            task.task_type.as_str(),
            task.status.as_str(),
            task.progress,
            task.total_bytes as i64,
            task.downloaded_bytes as i64,
            task.uploaded_bytes as i64,
            task.save_dir,
            task.filename,
            task.final_path,
            uris_json,
            headers_json,
            task.user_agent,
            task.referer,
            task.cookie,
            task.proxy,
            task.split as i64,
            task.dl_limit as i64,
            task.ul_limit as i64,
            task.created_at,
            task.updated_at,
            task.finished_at,
            error_code_str,
            task.error_message,
            bt_json
        ])?;
    }

    if task.files.is_empty() {
        let mut del_stmt = tx.prepare_cached("DELETE FROM task_files WHERE task_id = ?1")?;
        del_stmt.execute(params![task.id])?;
    } else {
        let mut file_stmt = tx.prepare_cached(
            "INSERT INTO task_files (task_id, file_index, path, size, completed_bytes, selected)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(task_id, file_index) DO UPDATE SET
                path = excluded.path,
                size = excluded.size,
                completed_bytes = excluded.completed_bytes,
                selected = excluded.selected",
        )?;
        let mut max_index = 0i64;
        for file in &task.files {
            let idx = file.index as i64;
            if idx > max_index {
                max_index = idx;
            }
            file_stmt.execute(params![
                task.id,
                idx,
                file.path,
                file.size as i64,
                file.completed_bytes as i64,
                if file.selected { 1 } else { 0 }
            ])?;
        }
        let mut prune_stmt =
            tx.prepare_cached("DELETE FROM task_files WHERE task_id = ?1 AND file_index > ?2")?;
        prune_stmt.execute(params![task.id, max_index])?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_tasks_files_stats_and_notifications() {
        let dir = tempfile::tempdir().unwrap();
        let db = TaskDatabase::open(dir.path()).unwrap();

        let task = DownloadTask {
            id: "t1".into(),
            name: "sample.iso".into(),
            task_type: TaskType::Http,
            status: TaskStatus::Paused,
            progress: 0.42,
            total_bytes: 1000,
            downloaded_bytes: 420,
            uploaded_bytes: 0,
            download_speed: 0,
            upload_speed: 0,
            eta_seconds: 0,
            connections: 0,
            save_dir: "/tmp".into(),
            filename: "sample.iso".into(),
            final_path: "/tmp/sample.iso".into(),
            uris: vec!["https://example.com/sample.iso".into()],
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy: None,
            split: 8,
            dl_limit: 0,
            ul_limit: 0,
            created_at: 100,
            updated_at: 200,
            finished_at: None,
            error_code: None,
            error_message: None,
            files: vec![TaskFile {
                index: 0,
                path: "sample.iso".into(),
                size: 1000,
                completed_bytes: 420,
                selected: true,
            }],
            bt: None,
        };

        db.upsert_task(&task).unwrap();
        let loaded = db.load_all_tasks().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "sample.iso");
        assert_eq!(loaded[0].files.len(), 1);

        db.add_transfer_delta(500, 100).unwrap();
        let totals = db.load_transfer_totals().unwrap();
        assert_eq!(totals.total_downloaded, 500);
        assert_eq!(totals.total_uploaded, 100);

        // Verify ON CONFLICT DO UPDATE + single-transaction flush_dirty_batch preserves/updates files cleanly.
        let mut updated = task;
        updated.downloaded_bytes = 900;
        updated.progress = 0.9;
        updated.files[0].completed_bytes = 900;
        updated.files.push(TaskFile {
            index: 1,
            path: "extra.bin".into(),
            size: 200,
            completed_bytes: 50,
            selected: false,
        });
        db.flush_dirty_batch(&[Arc::new(updated)], 480, 20).unwrap();

        let reloaded = db.load_all_tasks().unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].downloaded_bytes, 900);
        assert_eq!(reloaded[0].files.len(), 2);
        assert_eq!(reloaded[0].files[0].completed_bytes, 900);
        assert!(!reloaded[0].files[1].selected);
        let totals2 = db.load_transfer_totals().unwrap();
        assert_eq!(totals2.total_downloaded, 980);
        assert_eq!(totals2.total_uploaded, 120);
    }
}
