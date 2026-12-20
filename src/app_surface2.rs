//! Surface applicative : modeles de memes, pipelines, roles, audit,
//! administration, avis et captures d'URL.
//!
//! Ces routes complètent celles deja portees (config, preferences, comptes,
//! cles d'API, bibliotheque de fichiers). Elles suivent les memes formes que
//! l'amont renvoie, pour que l'interface reste identique.

use std::path::PathBuf;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::api::{parse_json_body, session_token, ApiError, AppState};
use crate::auth::{self, AuthUser};
use crate::permissions;
use crate::tools::{self, ToolContext, ToolInput};
use crate::util;

/// Dossier des modeles de memes dans l'image.
const TEMPLATE_DIR: &str = "/usr/local/share/snapotter/meme-templates";
/// Dossier des polices dans l'image.
const FONT_DIR: &str = "/usr/share/fonts/truetype/snapotter";

/// Une URL doit designer une ressource publique : les adresses internes et
/// les adresses de metadonnees sont refusees.
fn url_is_public(url: &str) -> bool {
    let rest = match url.split_once("://") {
        Some((scheme, rest)) if scheme == "http" || scheme == "https" => rest,
        _ => return false,
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split('@').next_back().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let lowered = host.to_lowercase();
    if lowered == "localhost"
        || lowered.ends_with(".localhost")
        || lowered.ends_with(".local")
        || lowered.ends_with(".internal")
        || lowered == "metadata.google.internal"
    {
        return false;
    }
    let private = [
        "127.",
        "10.",
        "192.168.",
        "169.254.",
        "172.16.",
        "172.17.",
        "172.18.",
        "172.19.",
        "172.2",
        "172.30.",
        "172.31.",
        "0.0.0.0",
        "[::1]",
        "[fc",
        "[fd",
        "[fe80:",
    ];
    !private.iter().any(|prefix| lowered.starts_with(prefix))
}
/// Exige un utilisateur connecte.
fn require_user(state: &AppState, headers: &HeaderMap) -> Result<AuthUser, ApiError> {
    let token = session_token(headers).ok_or_else(ApiError::unauthorized)?;
    auth::user_for_session(&state.db, &token).ok_or_else(ApiError::unauthorized)
}

/// GET /api/v1/meme-templates : le manifeste des modeles.
pub async fn meme_templates(State(state): State<AppState>) -> Result<Response, ApiError> {
    let path = PathBuf::from(TEMPLATE_DIR).join("meme-templates.json");
    let body = std::fs::read(&path)
        .map_err(|_| ApiError::internal("The meme templates are not installed"))?;
    let mut manifest: Value = serde_json::from_slice(&body)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((StatusCode::OK, Json(manifest)).into_response())
}

/// GET /api/v1/meme-templates/{dossier}/{fichier} : les images et polices.
pub async fn meme_template_asset(
    Path((folder, filename)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    if filename.contains("..") || filename.contains('/') || filename.contains('\\') {
        return Err(ApiError::bad_request("Invalid filename"));
    }
    let base = match folder.as_str() {
        "full" => PathBuf::from(TEMPLATE_DIR).join("full"),
        "thumbs" => PathBuf::from(TEMPLATE_DIR).join("thumbs"),
        "fonts" => PathBuf::from(FONT_DIR),
        _ => return Err(ApiError::bad_request("Invalid filename")),
    };
    let path = base.join(&filename);
    let data = std::fs::read(&path)
        .map_err(|_| ApiError::not_found(format!("File not found: {filename}")))?;
    let content_type = match filename.rsplit_once('.') {
        Some((_, "jpg")) | Some((_, "jpeg")) => "image/jpeg",
        Some((_, "png")) => "image/png",
        Some((_, "webp")) => "image/webp",
        Some((_, "ttf")) => "font/ttf",
        _ => return Err(ApiError::bad_request("Unsupported file type")),
    };
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "public, max-age=86400")],
        data,
    )
        .into_response())
}

/// GET /api/v1/pipeline/tools : les outils utilisables dans un pipeline.
pub async fn pipeline_tools(State(state): State<AppState>) -> Result<Response, ApiError> {
    let _ = state;
    Ok((
        StatusCode::OK,
        Json(json!({ "toolIds": crate::tools::pipeline_tools::PIPELINE_TOOL_IDS })),
    )
        .into_response())
}

/// Nombre maximal d etapes d un pipeline, comme l amont.
const MAX_PIPELINE_STEPS: usize = 20;

/// Le nom d un type JSON, comme le rapporte zod.
pub(crate) fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Valide une definition de pipeline comme le fait l amont.
///
/// Les refus portent le tableau des details : chemin et message, a la
/// maniere des issues zod.
pub(crate) fn validate_pipeline(
    definition: &Value,
) -> Result<(String, Option<String>, Vec<(String, Value)>), ApiError> {
    let mut issues: Vec<Value> = Vec::new();
    let name = match definition.get("name") {
        Some(Value::String(text)) => {
            if text.is_empty() {
                issues.push(json!({ "path": "name", "message": "Pipeline name is required" }));
            } else if text.chars().count() > 100 {
                issues.push(json!({
                    "path": "name",
                    "message": "String must contain at most 100 character(s)",
                }));
            }
            text.clone()
        }
        Some(other) => {
            issues.push(json!({
                "path": "name",
                "message": format!("Expected string, received {}", json_type_name(other)),
            }));
            String::new()
        }
        None => {
            issues.push(json!({ "path": "name", "message": "Required" }));
            String::new()
        }
    };
    let description = match definition.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            if text.chars().count() > 500 {
                issues.push(json!({
                    "path": "description",
                    "message": "String must contain at most 500 character(s)",
                }));
            }
            Some(text.clone())
        }
        Some(other) => {
            issues.push(json!({
                "path": "description",
                "message": format!("Expected string, received {}", json_type_name(other)),
            }));
            None
        }
    };
    let steps = pipeline_steps(definition, &mut issues);
    if !issues.is_empty() {
        let mut error = ApiError::bad_request("Invalid pipeline definition");
        error = error.with_field("details", Value::Array(issues));
        return Err(error);
    }
    Ok((name, description, steps))
}
/// Les etapes d un pipeline, avec les memes refus que l amont.
///
/// L amont valide le schema avant d enregistrer : nom obligatoire (1 a 100
/// caracteres), description facultative (500 caracteres maximum), et des
/// etapes dont chacune porte un toolId et un objet de reglages. Le refus
/// reprend la forme de l amont : le message et le tableau des details.
fn pipeline_steps(definition: &Value, issues: &mut Vec<Value>) -> Vec<(String, Value)> {
    let steps = match definition.get("steps") {
        Some(Value::Array(items)) => items.clone(),
        Some(other) => {
            issues.push(json!({
                "path": "steps",
                "message": format!("Expected array, received {}", json_type_name(other)),
            }));
            Vec::new()
        }
        None => {
            issues.push(json!({ "path": "steps", "message": "Required" }));
            Vec::new()
        }
    };
    if issues.is_empty() && steps.is_empty() {
        issues.push(json!({
            "path": "steps",
            "message": "Pipeline must have at least one step",
        }));
    }
    if steps.len() > MAX_PIPELINE_STEPS {
        issues.push(json!({
            "path": "steps",
            "message": "Pipeline exceeds maximum steps",
        }));
    }
    let mut parsed: Vec<(String, Value)> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let object = match step.as_object() {
            Some(object) => object,
            None => {
                issues.push(json!({
                    "path": format!("steps.{index}"),
                    "message": format!("Expected object, received {}", json_type_name(step)),
                }));
                continue;
            }
        };
        let tool_id = match object.get("toolId") {
            Some(Value::String(text)) => text.clone(),
            Some(other) => {
                issues.push(json!({
                    "path": format!("steps.{index}.toolId"),
                    "message": format!("Expected string, received {}", json_type_name(other)),
                }));
                continue;
            }
            None => {
                issues.push(json!({
                    "path": format!("steps.{index}.toolId"),
                    "message": "Required",
                }));
                continue;
            }
        };
        let settings = match object.get("settings") {
            None | Some(Value::Null) => json!({}),
            Some(Value::Object(map)) => Value::Object(map.clone()),
            Some(other) => {
                issues.push(json!({
                    "path": format!("steps.{index}.settings"),
                    "message": format!("Expected object, received {}", json_type_name(other)),
                }));
                continue;
            }
        };
        parsed.push((tool_id, settings));
    }
    parsed
}

/// Les etapes d un pipeline, avec le refus formate comme l amont.
fn pipeline_steps_checked(definition: &Value) -> Result<Vec<(String, Value)>, ApiError> {
    let mut issues: Vec<Value> = Vec::new();
    let parsed = pipeline_steps(definition, &mut issues);
    if !issues.is_empty() {
        let mut error = ApiError::bad_request("Invalid pipeline definition");
        error = error.with_field("details", Value::Array(issues));
        return Err(error);
    }
    Ok(parsed)
}
fn run_pipeline(
    state: &AppState,
    steps: &[(String, Value)],
    input: (String, Vec<u8>),
) -> Result<(String, String, Vec<u8>), ApiError> {
    let mut current = input;
    for (tool_id, settings) in steps {
        let handler = tools::handler(tool_id)
            .ok_or_else(|| ApiError::not_found(format!("Unknown tool: {tool_id}")))?;
        let job_id = uuid::Uuid::new_v4().to_string();
        let scratch_dir = state.cfg.workspace_dir.join(format!("pipeline-{job_id}"));
        let _ = std::fs::create_dir_all(&scratch_dir);
        let ctx = ToolContext {
            job_id: job_id.clone(),
            inputs: vec![ToolInput {
                filename: current.0.clone(),
                data: current.1.clone(),
                field: "file".to_string(),
            }],
            settings: settings.clone(),
            scratch_dir,
            base_path: state.cfg.base_path.clone(),
            report: Box::new(|_percent, _stage| {}),
        };
        let outcome = handler.run(&ctx).map_err(|err| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "TOOL_FAILED",
                err.message.clone(),
            )
        })?;
        let output = match outcome {
            tools::ToolOutcome::File(output) => output,
            tools::ToolOutcome::Json(_) => {
                return Err(ApiError::bad_request(
                    "A pipeline step cannot return JSON",
                ))
            }
            tools::ToolOutcome::JsonWithFile { file, .. } => file,
        };
        current = (output.filename.clone(), output.data.clone());
    }
    let (filename, data) = current;
    let content_type = match filename.rsplit_once('.') {
        Some((_, "png")) => "image/png",
        Some((_, "jpg")) | Some((_, "jpeg")) => "image/jpeg",
        Some((_, "webp")) => "image/webp",
        Some((_, "gif")) => "image/gif",
        Some((_, "pdf")) => "application/pdf",
        Some((_, "txt")) => "text/plain",
        Some((_, "csv")) => "text/csv",
        Some((_, "json")) => "application/json",
        Some((_, "xml")) => "application/xml",
        _ => "application/octet-stream",
    };
    Ok((filename, content_type.to_string(), data))
}

/// POST /api/v1/pipeline/execute : enchaine les etapes sur un fichier.
pub async fn pipeline_execute(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: axum::extract::Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let mut file: Option<(String, Vec<u8>)> = None;
    let mut definition: Option<Value> = None;
    while let Some(field) = multipart.next_field().await.map_err(|e| ApiError::bad_request(e.to_string()))? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "pipeline" {
            let text = field.text().await.map_err(|e| ApiError::bad_request(e.to_string()))?;
            definition = Some(
                serde_json::from_str(&text)
                    .map_err(|_| ApiError::bad_request("Pipeline must be valid JSON"))?,
            );
        } else if field.file_name().is_some() {
            let filename = util::sanitize_filename(
                field.file_name().unwrap_or("file"),
            );
            let data = field.bytes().await.map_err(|e| ApiError::bad_request(e.to_string()))?;
            file = Some((filename, data.to_vec()));
        } else {
            let _ = field.bytes().await;
        }
    }
    let definition = definition.ok_or_else(|| ApiError::bad_request("No pipeline definition provided"))?;
    let steps = pipeline_steps_checked(&definition)?;
    let file = file.ok_or_else(|| ApiError::bad_request("No file provided"))?;
    let (filename, content_type, data) = run_pipeline(&state, &steps, file)?;

    let job_id = uuid::Uuid::new_v4().to_string();
    state
        .storage
        .write_job_output(&job_id, &filename, &data)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let base = &state.cfg.base_path;
    Ok((
        StatusCode::OK,
        Json(json!({
            "jobId": job_id,
            "downloadUrl": format!("{base}/api/v1/download/{job_id}/{}", util::percent_encode(&filename)),
            "originalSize": 0,
            "processedSize": data.len(),
            "contentType": content_type,
        })),
    )
        .into_response())
}

/// POST /api/v1/pipeline/batch : applique le pipeline a plusieurs fichiers.
pub async fn pipeline_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: axum::extract::Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut definition: Option<Value> = None;
    while let Some(field) = multipart.next_field().await.map_err(|e| ApiError::bad_request(e.to_string()))? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "pipeline" {
            let text = field.text().await.map_err(|e| ApiError::bad_request(e.to_string()))?;
            definition = Some(
                serde_json::from_str(&text)
                    .map_err(|_| ApiError::bad_request("Pipeline must be valid JSON"))?,
            );
        } else if field.file_name().is_some() {
            let filename = util::sanitize_filename(
                field.file_name().unwrap_or("file"),
            );
            let data = field.bytes().await.map_err(|e| ApiError::bad_request(e.to_string()))?;
            files.push((filename, data.to_vec()));
        } else {
            let _ = field.bytes().await;
        }
    }
    let definition = definition.ok_or_else(|| ApiError::bad_request("No pipeline definition provided"))?;
    let steps = pipeline_steps_checked(&definition)?;
    if files.is_empty() {
        return Err(ApiError::bad_request("No file provided"));
    }
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for file in files {
        let (filename, _content_type, data) = run_pipeline(&state, &steps, file)?;
        use std::io::Write;
        archive
            .start_file(filename, options)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        archive
            .write_all(&data)
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    let cursor = archive
        .finish()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let job_id = uuid::Uuid::new_v4().to_string();
    state
        .storage
        .write_job_output(&job_id, "batch.zip", &cursor.into_inner())
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let base = &state.cfg.base_path;
    Ok((
        StatusCode::OK,
        Json(json!({
            "jobId": job_id,
            "downloadUrl": format!("{base}/api/v1/download/{job_id}/batch.zip"),
            "originalSize": 0,
            "processedSize": 0,
        })),
    )
        .into_response())
}

/// GET /api/v1/roles : la liste des roles.
///
/// La forme est celle de l amont : chaque role porte ses permissions, son
/// outil de gestion, son nombre d utilisateurs et ses dates.
pub async fn list_roles(State(state): State<AppState>) -> Result<Response, ApiError> {
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let mut statement = conn
        .prepare(
            "SELECT id, name, description, permissions, tool_permissions, is_builtin,
                    created_at, updated_at,
                    (SELECT count(*) FROM users WHERE users.role = roles.name
                       AND users.id != 'anonymous')
             FROM roles ORDER BY created_at, name",
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
            ))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut roles = Vec::new();
    for row in rows.flatten() {
        let permissions = serde_json::from_str::<Value>(&row.3).unwrap_or(Value::Array(Vec::new()));
        let tool_permissions = row
            .4
            .as_ref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or(Value::Null);
        roles.push(json!({
            "id": row.0,
            "name": row.1,
            "description": row.2,
            "permissions": permissions,
            "toolPermissions": tool_permissions,
            "isBuiltin": row.5 != 0,
            "userCount": row.8,
            "createdAt": row.6,
            "updatedAt": row.7,
        }));
    }
    Ok((StatusCode::OK, Json(json!({ "roles": roles }))).into_response())
}

/// GET /api/v1/teams : la liste des equipes.
///
/// La forme est celle de l amont : chaque equipe porte son quota, sa duree
/// de conservation, son nombre de membres et sa date de creation.
pub async fn list_teams(State(state): State<AppState>) -> Result<Response, ApiError> {
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let mut statement = conn
        .prepare(
            "SELECT id, name, storage_quota, retention_hours, created_at,
                    (SELECT count(*) FROM users WHERE users.team = teams.id
                       AND users.id != 'anonymous')
             FROM teams ORDER BY created_at, name",
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut teams = Vec::new();
    for row in rows.flatten() {
        teams.push(json!({
            "id": row.0,
            "name": row.1,
            "storageQuota": row.2,
            "retentionHours": row.3,
            "memberCount": row.5,
            "createdAt": row.4,
        }));
    }
    Ok((StatusCode::OK, Json(json!({ "teams": teams }))).into_response())
}

/// GET /api/v1/config/analytics : l'etat du suivi d'usage.
pub async fn config_analytics(State(state): State<AppState>) -> Result<Response, ApiError> {
    let _ = state;
    // Le schema est celui de l amont : le client s en sert pour savoir s il
    // doit activer PostHog et Sentry.
    Ok((
        StatusCode::OK,
        Json(json!({
            "enabled": false,
            "posthogApiKey": "",
            "posthogHost": "",
            "posthogProxyPath": "",
            "feedbackSink": false,
            "sentryDsn": "",
            "sentryDsnWeb": "",
            "posthogSampleRate": 0,
            "instanceId": "",
        })),
    )
        .into_response())
}

/// GET /api/v1/audit-log : le journal d'audit (vide en edition simple).
pub async fn audit_log(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    crate::app_surface3::require_permission(&state, &headers, "audit:read")?;
    let _ = state;
    Ok((StatusCode::OK, Json(json!({ "entries": [] }))).into_response())
}

/// GET /api/v1/metrics : quelques compteurs.
pub async fn metrics(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    crate::app_surface3::require_permission(&state, &headers, "system:health")?;
    let _ = state;
    Ok((
        StatusCode::OK,
        Json(json!({
            "jobs": { "total": 0, "completed": 0, "failed": 0 },
            "tools": { "total": state.registry.len() }
        })),
    )
        .into_response())
}

/// GET /api/v1/admin/usage : l'usage de l'instance.
///
/// La forme est celle de l amont : jobs par jour, outils les plus utilises,
/// activite par compte, durees par pool, volume de la bibliotheque et volume
/// par equipe.
pub async fn admin_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, ApiError> {
    crate::app_surface3::require_permission(&state, &headers, "audit:read")?;
    let days = query
        .get("days")
        .and_then(|value| value.trim().parse::<i64>().ok())
        .map(|value| value.clamp(1, 365))
        .unwrap_or(30);
    let window = format!("-{days} days");
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;

    let jobs_per_day: Vec<Value> = {
        let mut statement = conn
            .prepare(
                "SELECT substr(datetime(created_at), 1, 10) AS jour, count(*),
                        sum(CASE WHEN status = 'completed' THEN 1 ELSE 0 END),
                        sum(CASE WHEN status = 'failed' THEN 1 ELSE 0 END)
                 FROM jobs WHERE datetime(created_at) > datetime('now', ?1)
                 GROUP BY jour ORDER BY jour",
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = statement
            .query_map(rusqlite::params![&window], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let mut list = Vec::new();
        for row in rows.flatten() {
            list.push(json!({
                "day": row.0,
                "total": row.1,
                "completed": row.2,
                "failed": row.3,
            }));
        }
        list
    };

    let top_tools: Vec<Value> = {
        let mut statement = conn
            .prepare(
                "SELECT tool_id, count(*) FROM jobs
                 WHERE tool_id IS NOT NULL AND datetime(created_at) > datetime('now', ?1)
                 GROUP BY tool_id ORDER BY 2 DESC LIMIT 15",
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = statement
            .query_map(rusqlite::params![&window], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let mut list = Vec::new();
        for row in rows.flatten() {
            list.push(json!({ "toolId": row.0, "runs": row.1 }));
        }
        list
    };

    let per_user: Vec<Value> = {
        let mut statement = conn
            .prepare(
                "SELECT u.username, count(j.id), coalesce(sum(j.bytes_in), 0)
                 FROM jobs j LEFT JOIN users u ON u.id = j.user_id
                 WHERE datetime(j.created_at) > datetime('now', ?1)
                 GROUP BY u.username ORDER BY 2 DESC LIMIT 15",
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = statement
            .query_map(rusqlite::params![&window], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let mut list = Vec::new();
        for row in rows.flatten() {
            list.push(json!({
                "username": row.0,
                "runs": row.1,
                "bytesIn": row.2.to_string(),
            }));
        }
        list
    };

    // Les durees par pool : les percentiles sont interpoles comme en amont.
    let durations: Vec<Value> = {
        let mut statement = conn
            .prepare(
                "SELECT pool, duration_ms FROM jobs
                 WHERE duration_ms IS NOT NULL AND datetime(created_at) > datetime('now', ?1)",
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = statement
            .query_map(rusqlite::params![&window], |row| {
                Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let mut par_pool: Vec<(String, Vec<i64>)> = Vec::new();
        for row in rows.flatten() {
            let pool = row.0.unwrap_or_else(|| "default".to_string());
            match par_pool.iter_mut().find(|(name, _)| *name == pool) {
                Some((_, valeurs)) => valeurs.push(row.1),
                None => par_pool.push((pool, vec![row.1])),
            }
        }
        let mut list = Vec::new();
        for (pool, mut valeurs) in par_pool {
            valeurs.sort_unstable();
            list.push(json!({
                "pool": pool,
                "p50Ms": percentile(&valeurs, 0.5),
                "p95Ms": percentile(&valeurs, 0.95),
            }));
        }
        list
    };

    let (library_bytes, library_files): (i64, i64) = conn
        .query_row(
            "SELECT coalesce(sum(size), 0), count(*) FROM user_files",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap_or((0, 0));

    let team_storage: Vec<Value> = {
        let mut statement = conn
            .prepare(
                "SELECT coalesce(t.name, u.team), coalesce(sum(u.storage_used), 0),
                        count(*) filter (where u.id != 'anonymous')
                 FROM users u LEFT JOIN teams t ON t.id = u.team
                 GROUP BY coalesce(t.name, u.team)",
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let mut list = Vec::new();
        for row in rows.flatten() {
            list.push(json!({
                "teamName": row.0,
                "totalBytes": row.1.to_string(),
                "userCount": row.2,
            }));
        }
        list
    };

    Ok((
        StatusCode::OK,
        Json(json!({
            "days": days,
            "jobsPerDay": jobs_per_day,
            "topTools": top_tools,
            "perUser": per_user,
            "durations": durations,
            "storage": {
                "libraryBytes": library_bytes.to_string(),
                "libraryFiles": library_files,
            },
            "teamStorage": team_storage,
        })),
    )
        .into_response())
}

/// Percentile continue, comme `percentile_cont` de PostgreSQL.
fn percentile(values: &[i64], fraction: f64) -> i64 {
    if values.is_empty() {
        return 0;
    }
    if values.len() == 1 {
        return values[0];
    }
    let position = fraction * (values.len() - 1) as f64;
    let bas = position.floor() as usize;
    let haut = position.ceil() as usize;
    let poids = position - bas as f64;
    (values[bas] as f64 * (1.0 - poids) + values[haut] as f64 * poids).round() as i64
}

/// GET /api/v1/admin/version : la version du serveur.
pub async fn admin_version(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    crate::app_surface3::require_permission(&state, &headers, "system:health")?;
    let _ = state;
    Err(crate::app_surface3::upgrade_license_refusal())
}

/// GET /api/v1/admin/log-level : le niveau de journalisation courant.
pub async fn admin_log_level(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    crate::app_surface3::require_permission(&state, &headers, "settings:write")?;
    let level = state
        .log_level
        .lock()
        .map(|value| value.clone())
        .unwrap_or_else(|_| "info".to_string());
    Ok((StatusCode::OK, Json(json!({ "level": level }))).into_response())
}

/// POST /api/v1/admin/log-level : change le niveau de journalisation.
///
/// L amont verifie la permission avant de lire le corps, et refuse une valeur
/// hors de la liste avec un 400.
pub async fn set_admin_log_level(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    crate::app_surface3::require_permission(&state, &headers, "settings:write")?;
    let body = crate::api::json_body_or_empty(&body)?;
    let level = body
        .get("level")
        .and_then(|value| value.as_str())
        .ok_or_else(|| invalid_log_level())?;
    if !["fatal", "error", "warn", "info", "debug", "trace", "silent"].contains(&level) {
        return Err(invalid_log_level());
    }
    // Le niveau est memorise : la lecture le renvoie, comme en amont.
    if let Ok(mut current) = state.log_level.lock() {
        *current = level.to_string();
    }
    Ok((StatusCode::OK, Json(json!({ "level": level }))).into_response())
}

/// Niveau de journalisation refuse : le message et le detail sont ceux de
/// l amont.
fn invalid_log_level() -> ApiError {
    let mut error = ApiError::new(
        StatusCode::BAD_REQUEST,
        "VALIDATION_ERROR",
        "Invalid log level",
    );
    error.details = Some(
        "level: Invalid enum value. Expected 'fatal' | 'error' | 'warn' | 'info' | 'debug' | 'trace' | 'silent'".to_string(),
    );
    error
}

/// GET /api/v1/admin/latest-release : la derniere version publiee.
///
/// L amont ne consulte rien quand le suivi est desactive : la reponse est
/// alors { "latest": null }.
pub async fn admin_latest_release(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    crate::app_surface3::require_permission(&state, &headers, "settings:write")?;
    let _ = state;
    Ok((StatusCode::OK, Json(json!({ "latest": null }))).into_response())
}

/// Les sources de retour possibles, comme l amont.
const FEEDBACK_SOURCES: [&str; 6] = [
    "global",
    "tool_result",
    "failed_job",
    "admin_installer",
    "search_miss",
    "onboarding",
];

/// POST /api/v1/feedback : recoit un avis (stocke en base d evenements).
///
/// La source est obligatoire, et la reponse dit si l avis a ete transmis
/// quelque part : sans collecte active, il ne part pas.
pub async fn feedback(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let _user = require_user(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    let source = body.get("source").and_then(|value| value.as_str());
    let mut issue: Option<(&str, String)> = match source {
        None => Some(("source", "Required".to_string())),
        Some(value) if FEEDBACK_SOURCES.contains(&value) => None,
        Some(value) => Some((
            "source",
            format!(
                "Invalid enum value. Expected 'global' | 'tool_result' | 'failed_job' | 'admin_installer' | 'search_miss' | 'onboarding', received '{value}'"
            ),
        )),
    };
    // Le retour doit porter une note, un type ou un message.
    if issue.is_none() {
        let has_text = body
            .get("message")
            .and_then(|value| value.as_str())
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false);
        let has_choice = ["sentiment", "feedbackType", "installMethod", "usageType", "searchQuery"]
            .iter()
            .any(|key| body.get(*key).map(|value| !value.is_null()).unwrap_or(false));
        if !has_text && !has_choice {
            issue = Some((
                "message",
                "Feedback must include a rating, type, or message.".to_string(),
            ));
        }
    }
    if let Some((path, message)) = issue {
        let mut error = ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "Invalid feedback payload",
        );
        error.extra.insert(
            "details".to_string(),
            json!([{ "path": path, "message": message }]),
        );
        return Err(error);
    }
    // Sans collecte active, l avis ne part nulle part : le port le dit.
    Ok((StatusCode::OK, Json(json!({ "ok": true, "accepted": false }))).into_response())
}

/// POST /api/v1/fetch-urls : telecharge des URL et les depose dans la
/// bibliotheque, comme le fait l amont.
pub async fn fetch_urls(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "files:own") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    let body = parse_json_body(&headers, &body)?;
    let urls = body
        .get("urls")
        .and_then(|value| value.as_array())
        .ok_or_else(|| ApiError::bad_request("Required"))?;
    if urls.is_empty() {
        return Err(ApiError::bad_request("At least one URL is required"));
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut results: Vec<Value> = Vec::new();
    for entry in urls {
        let url = match entry.as_str() {
            Some(url) => url.to_string(),
            None => {
                results.push(json!({
                    "success": false,
                    "error": "Each entry must be a valid URL",
                }));
                continue;
            }
        };
        if !url_is_public(&url) {
            results.push(json!({
                "success": false,
                "url": url,
                "error": "URL is not allowed",
            }));
            continue;
        }
        let response = match client.get(&url).send().await {
            Ok(response) => response,
            Err(error) => {
                results.push(json!({
                    "success": false,
                    "url": url,
                    "error": error.to_string(),
                }));
                continue;
            }
        };
        if !response.status().is_success() {
            results.push(json!({
                "success": false,
                "url": url,
                "error": format!("HTTP {}", response.status().as_u16()),
            }));
            continue;
        }
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let data = match response.bytes().await {
            Ok(data) => data.to_vec(),
            Err(error) => {
                results.push(json!({
                    "success": false,
                    "url": url,
                    "error": error.to_string(),
                }));
                continue;
            }
        };
        let filename = url
            .split('/')
            .next_back()
            .filter(|part| !part.is_empty())
            .map(|part| part.to_string())
            .unwrap_or_else(|| "download".to_string());
        let file = match crate::files::store_file(
            &state,
            &user.id,
            &filename,
            &data,
            None,
            None,
        ) {
            Ok(file) => file,
            Err(error) => {
                results.push(json!({
                    "success": false,
                    "url": url,
                    "error": error.message,
                }));
                continue;
            }
        };
        results.push(json!({
            "success": true,
            "url": url,
            "filename": file.original_name,
            "contentType": file.mime_type,
            "size": file.size,
        }));
    }
    Ok((StatusCode::OK, Json(json!({ "results": results }))).into_response())
}
/// GET /api/v1/readyz : le service est pret.
pub async fn readyz() -> Response {
    (StatusCode::OK, Json(json!({ "status": "ok" }))).into_response()
}

/// POST /api/v1/jobs/{jobId}/cancel : annule un job.
pub async fn cancel_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_id): Path<String>,
) -> Result<Response, ApiError> {
    let _user = require_user(&state, &headers)?;
    if crate::jobs::job_state(&state.db, &job_id).is_none() {
        return Err(ApiError::not_found("Job not found"));
    }
    let _ = crate::jobs::finish_job(
        &state.db,
        &job_id,
        crate::jobs::STATUS_CANCELED,
        None,
        Some(&json!({ "message": "Canceled" })),
        None,
        None,
    );
    Ok((StatusCode::OK, Json(json!({ "jobId": job_id, "status": "canceled" }))).into_response())
}
/// Les extensions video transcodees en MP4 par l apercu, comme l amont.
const PREVIEW_VIDEO_EXTS: [&str; 23] = [
    "avi", "mkv", "wmv", "flv", "mov", "mpg", "mpeg", "m4v", "3gp", "3g2", "ts", "mts",
    "m2ts", "vob", "divx", "asf", "rm", "rmvb", "f4v", "ogv", "mp4", "webm", "ogg",
];

/// Les extensions audio transcodees en MP3 par l apercu.
const PREVIEW_AUDIO_EXTS: [&str; 14] = [
    "wav", "flac", "aac", "wma", "ogg", "oga", "opus", "m4a", "aiff", "aif", "amr", "ape",
    "ac3", "mp3",
];

/// POST /api/v1/preview/generate : transcode un media envoye en MP4 ou MP3.
///
/// L amont limite la video a 30 secondes et l audio a 60, et rend les
/// octets transcodes directement.
pub async fn preview_generate(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: axum::extract::Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let mut data: Option<(String, Vec<u8>)> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("Failed to parse multipart request: {e}")))?
    {
        if field.file_name().is_some() {
            let filename = field.file_name().unwrap_or_default().to_string();
            let bytes = field
                .bytes()
                .await
                .map_err(|e| ApiError::bad_request(e.to_string()))?
                .to_vec();
            data = Some((filename, bytes));
            break;
        }
    }
    let Some((filename, bytes)) = data else {
        return Err(ApiError::bad_request("No file provided"));
    };
    if bytes.is_empty() {
        return Err(ApiError::bad_request("No file provided"));
    }
    let extension = filename
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let is_video = PREVIEW_VIDEO_EXTS.contains(&extension.as_str());
    let is_audio = PREVIEW_AUDIO_EXTS.contains(&extension.as_str());
    if !is_video && !is_audio {
        return Err(ApiError::bad_request("Unsupported file type for preview"));
    }
    let dir = crate::tools::procs::workdir(&ctx_preview(&state), "preview-generate");
    let input_path = dir.join(format!("input.{extension}"));
    let output_path = dir.join(if is_video { "output.mp4" } else { "output.mp3" });
    std::fs::write(&input_path, &bytes).map_err(|e| ApiError::internal(e.to_string()))?;
    let mut command = std::process::Command::new("ffmpeg");
    command.arg("-i").arg(&input_path);
    if is_video {
        command
            .arg("-t")
            .arg("30")
            .arg("-vf")
            .arg("scale='min(720,iw)':-2")
            .arg("-c:v")
            .arg("libx264")
            .arg("-preset")
            .arg("ultrafast")
            .arg("-crf")
            .arg("28")
            .arg("-c:a")
            .arg("aac")
            .arg("-b:a")
            .arg("128k")
            .arg("-movflags")
            .arg("+faststart")
            .arg("-y");
    } else {
        command
            .arg("-t")
            .arg("60")
            .arg("-c:a")
            .arg("libmp3lame")
            .arg("-b:a")
            .arg("128k")
            .arg("-y");
    }
    command.arg(&output_path);
    let status = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| ApiError::internal(format!("ffmpeg: {e}")))?;
    if !status.status.success() {
        let detail = String::from_utf8_lossy(&status.stderr);
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            "Could not generate preview",
        ));
    }
    let output = std::fs::read(&output_path).map_err(|e| ApiError::internal(e.to_string()))?;
    let content_type = if is_video { "video/mp4" } else { "audio/mpeg" };
    Ok((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, content_type)],
        output,
    )
        .into_response())
}

/// Un contexte de travail minimal pour l apercu.
fn ctx_preview(state: &AppState) -> crate::tools::ToolContext {
    crate::tools::ToolContext {
        job_id: "preview-generate".to_string(),
        inputs: Vec::new(),
        settings: json!({}),
        scratch_dir: state.cfg.workspace_dir.clone(),
        base_path: state.cfg.base_path.clone(),
        report: Box::new(|_percent, _stage| {}),
    }
}

/// POST /api/v1/preview : un apercu WebP d'un fichier envoye.
///
/// Les formats que le navigateur ne sait pas afficher (HEIC, TIFF, PSD...)
/// sont convertis en WebP, comme en amont.
pub async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: axum::extract::Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let mut data: Option<Vec<u8>> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("Failed to parse multipart request: {e}")))?
    {
        if field.file_name().is_some() {
            data = Some(
                field
                    .bytes()
                    .await
                    .map_err(|e| ApiError::bad_request(e.to_string()))?
                    .to_vec(),
            );
            break;
        }
        let _ = field.bytes().await;
    }
    let data = data.ok_or_else(|| ApiError::bad_request("No file provided"))?;
    if data.is_empty() {
        return Err(ApiError::bad_request("No file provided"));
    }
    let image = crate::tools::image_ops2::decode(&data).map_err(|err| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            format!("Failed to decode the file: {}", err.message),
        )
    })?;
    let original_width = image.width();
    let original_height = image.height();
    let preview = image
        .resize(1200, 1200, image::imageops::FilterType::Lanczos3);
    let mut buffer = Vec::new();
    image::DynamicImage::ImageRgba8(preview.to_rgba8())
        .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::WebP)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut response = buffer.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("image/webp"),
    );
    if let Ok(value) = header::HeaderValue::from_str(&original_width.to_string()) {
        response.headers_mut().insert("x-original-width", value);
    }
    if let Ok(value) = header::HeaderValue::from_str(&original_height.to_string()) {
        response.headers_mut().insert("x-original-height", value);
    }
    Ok(response)
}
