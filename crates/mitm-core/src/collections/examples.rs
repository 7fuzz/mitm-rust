use std::collections::HashMap;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::Db;
use crate::repeater::HeaderItem;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestExample {
    pub id: String,
    pub request_id: String,
    pub name: String,
    pub description: Option<String>,
    pub method: String,
    pub url: String,
    pub request_headers: Vec<HeaderItem>,
    pub request_body: Option<String>,
    pub status_code: u16,
    pub response_headers: Vec<HeaderItem>,
    pub response_body: Option<String>,
    pub duration_ms: u64,
    pub created_at_ms: i64,
}

pub fn get_examples_db(db: &Db, request_id: &str) -> Result<Vec<RequestExample>, String> {
    let conn = db.conn().map_err(|e| e.to_string())?;
    query_examples(&conn, "e.request_id = ?", request_id)
}

/// Every example of the workspace's requests, grouped by request id.
pub fn get_workspace_examples_db(db: &Db, workspace_id: &str) -> Result<HashMap<String, Vec<RequestExample>>, String> {
    let conn = db.conn().map_err(|e| e.to_string())?;
    let mut grouped: HashMap<String, Vec<RequestExample>> = HashMap::new();
    let condition = "e.request_id IN (SELECT r.id FROM requests r JOIN collections c ON r.collection_id = c.id WHERE c.workspace_id = ?)";
    for example in query_examples(&conn, condition, workspace_id)? {
        grouped.entry(example.request_id.clone()).or_default().push(example);
    }
    Ok(grouped)
}

fn query_examples(conn: &Connection, condition: &str, param: &str) -> Result<Vec<RequestExample>, String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT e.id, e.request_id, e.name, e.description, e.method, e.url, e.request_headers_json, e.request_body, e.status_code, e.response_headers_json, e.response_body, e.duration_ms, e.created_at_ms
             FROM request_examples e WHERE {condition} ORDER BY e.created_at_ms ASC, e.rowid ASC"
        ))
        .map_err(|e| e.to_string())?;
    let examples = stmt
        .query_map([param], |row| {
            let request_headers: String = row.get(6)?;
            let response_headers: String = row.get(9)?;
            Ok(RequestExample {
                id: row.get(0)?,
                request_id: row.get(1)?,
                name: row.get(2)?,
                description: row.get(3)?,
                method: row.get(4)?,
                url: row.get(5)?,
                request_headers: serde_json::from_str(&request_headers).unwrap_or_default(),
                request_body: row.get(7)?,
                status_code: row.get(8)?,
                response_headers: serde_json::from_str(&response_headers).unwrap_or_default(),
                response_body: row.get(10)?,
                duration_ms: row.get::<_, i64>(11)?.max(0) as u64,
                created_at_ms: row.get(12)?,
            })
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    Ok(examples)
}

pub(crate) fn insert_example(conn: &Connection, example: &RequestExample) -> Result<(), String> {
    conn.execute(
        "INSERT INTO request_examples
            (id, request_id, name, description, method, url, request_headers_json, request_body, status_code, response_headers_json, response_body, duration_ms, created_at_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            example.id,
            example.request_id,
            example.name,
            example.description,
            example.method,
            example.url,
            serde_json::to_string(&example.request_headers).unwrap_or_else(|_| "[]".to_string()),
            example.request_body,
            example.status_code,
            serde_json::to_string(&example.response_headers).unwrap_or_else(|_| "[]".to_string()),
            example.response_body,
            example.duration_ms as i64,
            example.created_at_ms,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn copy_examples(conn: &Connection, from_request: &str, to_request: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO request_examples
            (id, request_id, name, description, method, url, request_headers_json, request_body, status_code, response_headers_json, response_body, duration_ms, created_at_ms)
         SELECT lower(hex(randomblob(16))), ?, name, description, method, url, request_headers_json, request_body, status_code, response_headers_json, response_body, duration_ms, created_at_ms
         FROM request_examples WHERE request_id = ?",
        params![to_request, from_request],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Copies a recorded run of the request into a named example that outlives the run history.
pub fn save_example_from_run_db(
    db: &Db,
    history_id: i64,
    name: String,
    description: Option<String>,
) -> Result<RequestExample, String> {
    let conn = db.conn().map_err(|e| e.to_string())?;
    let id = Uuid::new_v4().to_string();
    let inserted = conn
        .execute(
            "INSERT INTO request_examples
                (id, request_id, name, description, method, url, request_headers_json, request_body, status_code, response_headers_json, response_body, duration_ms, created_at_ms)
             SELECT ?, request_id, ?, ?, method, url, request_headers_json, request_body, status_code, response_headers_json, response_body, duration_ms, ?
             FROM request_histories WHERE id = ?",
            params![id, name, description, super::now_ms(), history_id],
        )
        .map_err(|e| e.to_string())?;
    if inserted == 0 {
        return Err("That run no longer exists".to_string());
    }
    let request_id: String = conn
        .query_row("SELECT request_id FROM request_examples WHERE id = ?", [&id], |row| row.get(0))
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or("Example was not saved")?;
    drop(conn);
    get_examples_db(db, &request_id)?
        .into_iter()
        .find(|e| e.id == id)
        .ok_or_else(|| "Example was not saved".to_string())
}

pub fn update_example_db(db: &Db, id: &str, name: &str, description: Option<&str>) -> Result<(), String> {
    let conn = db.conn().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE request_examples SET name = ?, description = ? WHERE id = ?",
        params![name, description, id],
    )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn delete_example_db(db: &Db, id: &str) -> Result<(), String> {
    let conn = db.conn().map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM request_examples WHERE id = ?", [id]).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collections::{create_collection_db, create_request_db, delete_request_db};

    fn test_db() -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("mitm-examples-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::new(dir.join("test.db"));
        crate::db::init_database(&db, None).unwrap();
        (db, dir)
    }

    #[test]
    fn example_is_a_copy_of_a_run_and_goes_with_its_request() {
        let (db, dir) = test_db();
        let workspace = crate::workspace::create_workspace_db(&db, "W".to_string(), None).unwrap();
        let folder = create_collection_db(&db, workspace.id, None, "F".to_string()).unwrap();
        let request = create_request_db(&db, folder.id, "Login".to_string()).unwrap();

        let history_id = {
            let conn = db.conn().unwrap();
            conn.execute(
                "INSERT INTO request_histories (request_id, method, url, request_headers_json, request_body, status_code, response_headers_json, response_body, duration_ms, executed_at_ms)
                 VALUES (?, 'GET', 'https://api.test/me', '[]', NULL, 200, '[]', '{\"ok\":true}', 5, 1)",
                [&request.id],
            )
            .unwrap();
            conn.last_insert_rowid()
        };

        let example = save_example_from_run_db(&db, history_id, "Success".to_string(), Some("Happy path".to_string())).unwrap();
        assert_eq!(example.name, "Success");
        assert_eq!(example.description.as_deref(), Some("Happy path"));
        assert_eq!(example.status_code, 200);
        assert_eq!(example.duration_ms, 5);
        assert_eq!(example.response_body.as_deref(), Some("{\"ok\":true}"));

        db.conn().unwrap().execute("DELETE FROM request_histories", []).unwrap();
        assert_eq!(get_examples_db(&db, &request.id).unwrap().len(), 1);

        update_example_db(&db, &example.id, "OK", None).unwrap();
        assert_eq!(get_examples_db(&db, &request.id).unwrap()[0].name, "OK");

        delete_request_db(&db, &request.id).unwrap();
        assert!(get_examples_db(&db, &request.id).unwrap().is_empty());
        assert!(save_example_from_run_db(&db, history_id, "Gone".to_string(), None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
