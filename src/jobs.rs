//! File d'attente de jobs, dans le processus.
//!
//! L'amont utilise BullMQ sur Redis ; le port Rust execute les jobs longs
//! dans une file in-process. L'etat reste dans la table jobs, donc un
//! redemarrage retrouve les jobs en attente et le client peut interroger
//! l'etat par la meme URL.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::db::Db;
use crate::storage::Storage;
use crate::tools::{self, ToolContext, ToolError, ToolErrorKind};
use crate::util;

/// Statuts d'un job, comme l'enum upstream.
pub const STATUS_QUEUED: &str = "queued";
pub const STATUS_PROCESSING: &str = "processing";
pub const STATUS_COMPLETED: &str = "completed";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_CANCELED: &str = "canceled";

/// Description d'un fichier d'entree conserve pour un job.
#[derive(Debug, Clone, serde::Serialize)]
pub struct InputRef {
    pub filename: String,
    pub path: String,
    pub size: u64,
}

/// Dependances du worker.
#[derive(Clone)]
pub struct JobRunner {
    pub db: Db,
    pub storage: Arc<Storage>,
    pub scratch_root: std::path::PathBuf,
    pub concurrent: usize,
}

/// Cree la ligne de job pour une execution.
pub fn create_job(
    db: &Db,
    job_id: &str,
    user_id: Option<&str>,
    tool_id: &str,
    settings: &Value,
    inputs: &[InputRef],
) -> rusqlite::Result<()> {
    let inputs_json = serde_json::to_string(inputs).unwrap_or_else(|_| "[]".to_string());
    let settings_json = serde_json::to_string(settings).unwrap_or_else(|_| "{}".to_string());
    let conn = db.lock().expect("db");
    conn.execute(
        "INSERT INTO jobs (id, type, status, settings, created_at, user_id, tool_id, input_refs)
         VALUES (?1, 'tool', ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            job_id,
            STATUS_QUEUED,
            settings_json,
            util::now_iso(),
            user_id,
            tool_id,
            inputs_json
        ],
    )?;
    Ok(())
}

/// Marque un job comme termine.
pub fn finish_job(
    db: &Db,
    job_id: &str,
    status: &str,
    outputs: Option<&Value>,
    error: Option<&Value>,
    bytes_out: Option<i64>,
    duration_ms: Option<i64>,
) -> rusqlite::Result<()> {
    let conn = db.lock().expect("db");
    // La progression porte le resultat, comme en amont : la route de suivi
    // le relit dans progress.result.
    let progress = match outputs {
        Some(result) => json!({
            "percent": 100,
            "stage": "complete",
            "result": result,
        })
        .to_string(),
        None => json!({ "percent": 0 }).to_string(),
    };
    conn.execute(
        "UPDATE jobs SET status = ?2, completed_at = ?3, output_refs = ?4, error = ?5,
         bytes_out = ?6, duration_ms = ?7, progress = ?8 WHERE id = ?1",
        rusqlite::params![
            job_id,
            status,
            util::now_iso(),
            outputs.map(|v| v.to_string()),
            error.map(|v| v.to_string()),
            bytes_out,
            duration_ms,
            progress
        ],
    )?;
    Ok(())
}

/// Le job est-il dans un etat terminal (le flux SSE se ferme alors) ?
pub fn job_is_terminal(state: &Value) -> bool {
    matches!(
        state.get("status").and_then(|v| v.as_str()),
        Some("completed") | Some("failed") | Some("cancelled") | Some("canceled")
    )
}

/// Etat d'un job, pour la route /api/v1/jobs/<id>.
///
/// La forme suit celle de l'amont : jobId, status, createdAt, progress
/// (percent et stage), result quand le job a produit une sortie, error quand
/// il a echoue, et l'URL du flux de progression.
pub fn job_state(db: &Db, job_id: &str) -> Option<Value> {
    let conn = db.lock().ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, type, status, tool_id, created_at, completed_at, output_refs, error,
             bytes_in, bytes_out, duration_ms, progress
             FROM jobs WHERE id = ?1",
        )
        .ok()?;
    let mut rows = stmt.query(rusqlite::params![job_id]).ok()?;
    let row = rows.next().ok()??;
    let output_refs: Option<String> = row.get(6).ok()?;
    let error: Option<String> = row.get(7).ok()?;
    let progress: Option<String> = row.get(11).ok()?;
    let progress_value = progress.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let percent = progress_value
        .as_ref()
        .and_then(|p| p.get("percent"))
        .and_then(|p| p.as_f64())
        .unwrap_or(0.0);
    let stage = progress_value
        .as_ref()
        .and_then(|p| p.get("stage"))
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());
    let result = progress_value
        .as_ref()
        .and_then(|p| p.get("result"))
        .cloned();
    let error_value = error.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let mut body = json!({
        "jobId": row.get::<_, String>(0).ok()?,
        "status": row.get::<_, String>(2).ok()?,
        "createdAt": row.get::<_, String>(4).ok()?,
        "progress": { "percent": percent },
        "progressUrl": format!("/api/v1/jobs/{job_id}/progress"),
    });
    if let Some(stage) = stage {
        body["progress"]["stage"] = json!(stage);
    }
    if let Some(result) = result {
        body["result"] = result;
    }
    if let Some(error_value) = error_value {
        let message = error_value
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Processing failed")
            .to_string();
        let mut error_body = json!({ "message": message });
        if let Some(code) = error_value.get("code").and_then(|c| c.as_str()) {
            error_body["code"] = json!(code);
        }
        body["error"] = error_body;
    }
    let _ = output_refs;
    let _ = row.get::<_, Option<String>>(3).ok()?;
    let _ = row.get::<_, Option<String>>(5).ok()?;
    let _ = row.get::<_, Option<i64>>(8).ok()?;
    let _ = row.get::<_, Option<i64>>(9).ok()?;
    let _ = row.get::<_, Option<i64>>(10).ok()?;
    Some(body)
}

/// Recupere la liste des jobs en attente.
fn queued_jobs(db: &Db, limit: usize) -> Vec<(String, String, Option<String>)> {
    let conn = match db.lock() {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let mut stmt = match conn
        .prepare("SELECT id, tool_id, settings FROM jobs WHERE status = ?1 ORDER BY created_at LIMIT ?2")
    {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = stmt
        .query_map(rusqlite::params![STATUS_QUEUED, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map(|it| it.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    rows
}

/// Lance la boucle de travail : prend les jobs en attente et les execute.
pub async fn run_worker(runner: JobRunner) {
    let runner = Arc::new(runner);
    loop {
        let pending = queued_jobs(&runner.db, runner.concurrent);
        if pending.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            continue;
        }
        for (job_id, tool_id, settings_json) in pending {
            let _ = execute_job(&runner, &job_id, Some(tool_id.as_str()), settings_json).await;
        }
    }
}

/// Execute un job en attente.
async fn execute_job(
    runner: &JobRunner,
    job_id: &str,
    tool_id: Option<&str>,
    settings_json: Option<String>,
) -> Result<(), ToolError> {
    let Some(tool_id) = tool_id else {
        let _ = finish_job(
            &runner.db,
            job_id,
            STATUS_FAILED,
            None,
            Some(&json!({"message": "job sans outil"})),
            None,
            None,
        );
        return Ok(());
    };
    let Some(handler) = tools::handler(tool_id) else {
        let _ = finish_job(
            &runner.db,
            job_id,
            STATUS_FAILED,
            None,
            Some(&json!({"message": format!("outil non implemente: {tool_id}")})),
            None,
            None,
        );
        return Ok(());
    };

    let started = std::time::Instant::now();
    {
        let conn = runner.db.lock().expect("db");
        let _ = conn.execute(
            "UPDATE jobs SET status = ?2, started_at = ?3 WHERE id = ?1",
            rusqlite::params![job_id, STATUS_PROCESSING, util::now_iso()],
        );
    }

    let settings: Value = settings_json
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!({}));
    let inputs = load_inputs(runner, job_id);
    let scratch_dir = runner.scratch_root.join(job_id);
    let _ = std::fs::create_dir_all(&scratch_dir);

    let ctx = ToolContext {
        job_id: job_id.to_string(),
        inputs,
        settings,
        scratch_dir,
        base_path: String::new(),
        report: Box::new(|_percent, _stage| {}),
    };

    match handler.run(&ctx) {
        Ok(tools::ToolOutcome::File(output)) => {
            let _stored = runner
                .storage
                .write_job_output(job_id, &output.filename, &output.data)
                .map_err(|e| ToolError::failed(e.to_string()))?;
            // Le resultat du job a la forme de la reponse d'outil : c'est
            // ce que la route de suivi relit dans progress.result.
            let original_size: usize = ctx.inputs.iter().map(|input| input.data.len()).sum();
            let mut outputs = json!({
                "jobId": job_id,
                "downloadUrl": format!(
                    "/api/v1/download/{job_id}/{}",
                    crate::util::percent_encode(&output.filename)
                ),
                "originalSize": original_size,
                "processedSize": output.data.len(),
            });
            // Les informations de l'outil (texte extrait, metadonnees) suivent
            // la reponse, comme en amont.
            if let Some(extra) = output.result.as_object() {
                for (key, value) in extra {
                    outputs[key] = value.clone();
                }
            }
            if !output.warnings.is_empty() {
                outputs["warnings"] = json!(output.warnings);
            }
            let _ = finish_job(
                &runner.db,
                job_id,
                STATUS_COMPLETED,
                Some(&outputs),
                None,
                Some(output.data.len() as i64),
                Some(started.elapsed().as_millis() as i64),
            );
        }
        Ok(tools::ToolOutcome::Json(_value)) => {
            // Un outil JSON direct n'a pas de sortie fichier.
            let _ = finish_job(
                &runner.db,
                job_id,
                STATUS_COMPLETED,
                None,
                None,
                None,
                Some(started.elapsed().as_millis() as i64),
            );
        }
        Ok(tools::ToolOutcome::JsonWithFile { payload, file }) => {
            // Le fichier est stocke, la reponse est le JSON de l'outil.
            let _stored = runner
                .storage
                .write_job_output(job_id, &file.filename, &file.data)
                .map_err(|e| ToolError::failed(e.to_string()))?;
            let _ = finish_job(
                &runner.db,
                job_id,
                STATUS_COMPLETED,
                Some(&payload),
                None,
                Some(file.data.len() as i64),
                Some(started.elapsed().as_millis() as i64),
            );
        }
        Err(err) => {
            let status = match err.kind {
                ToolErrorKind::InvalidInput => STATUS_FAILED,
                _ => STATUS_FAILED,
            };
            let _ = finish_job(
                &runner.db,
                job_id,
                status,
                None,
                Some(&json!({"message": err.message})),
                None,
                Some(started.elapsed().as_millis() as i64),
            );
        }
    }
    Ok(())
}

/// Recharge les fichiers d'entree d'un job depuis le disque.
fn load_inputs(runner: &JobRunner, job_id: &str) -> Vec<crate::tools::ToolInput> {
    let conn = match runner.db.lock() {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let raw: Option<String> = conn
        .query_row(
            "SELECT input_refs FROM jobs WHERE id = ?1",
            rusqlite::params![job_id],
            |row| row.get(0),
        )
        .ok();
    drop(conn);
    let Some(raw) = raw else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let filename = item.get("filename")?.as_str()?.to_string();
            let path = item.get("path")?.as_str()?.to_string();
            let data = std::fs::read(&path).ok()?;
            let field = filename.clone();
            Some(crate::tools::ToolInput { filename, data, field })
        })
        .collect()
}
