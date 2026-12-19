//! Bibliotheque de fichiers de l'utilisateur : televersement, enregistrement
//! d'un resultat d'outil, telechargement, vignette et suppression.
//!
//! Les formes de reponse reprennent celles de l'amont
//! (apps/api/src/routes/user-files.ts).

use axum::extract::{Multipart, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use image::GenericImageView;
use serde_json::{json, Value};

use crate::api::{parse_json_body, ApiError, AppState};
use crate::auth;
use crate::permissions;
use crate::util;

/// Le type MIME deduit du nom de fichier.
fn mime_for(filename: &str) -> String {
    mime_guess::from_path(filename)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

/// Les dimensions d'une image, si le fichier en est une.
fn dimensions_for(data: &[u8]) -> (Option<i64>, Option<i64>) {
    match crate::tools::image_ops2::decode(data) {
        Ok(image) => {
            let (width, height) = image.dimensions();
            (Some(width as i64), Some(height as i64))
        }
        Err(_) => (None, None),
    }
}

/// La forme d'un fichier de la bibliotheque, comme serializeFile en amont.
fn serialize_file(
    id: &str,
    original_name: &str,
    mime_type: &str,
    size: i64,
    width: Option<i64>,
    height: Option<i64>,
    version: i64,
    parent_id: Option<String>,
    tool_chain: Option<String>,
    created_at: &str,
) -> Value {
    let chain: Vec<Value> = tool_chain
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    json!({
        "id": id,
        "originalName": original_name,
        "mimeType": mime_type,
        "size": size,
        "width": width,
        "height": height,
        "version": version,
        "parentId": parent_id,
        "toolChain": chain,
        "createdAt": created_at,
    })
}

/// Un fichier de la bibliotheque, tel que stocke.
pub(crate) struct LibraryFile {
    id: String,
    user_id: String,
    pub original_name: String,
    stored_name: String,
    pub mime_type: String,
    pub size: i64,
    width: Option<i64>,
    height: Option<i64>,
    version: i64,
    parent_id: Option<String>,
    tool_chain: Option<String>,
    created_at: String,
}

impl LibraryFile {
    /// Serialise le fichier.
    fn to_json(&self) -> Value {
        serialize_file(
            &self.id,
            &self.original_name,
            &self.mime_type,
            self.size,
            self.width,
            self.height,
            self.version,
            self.parent_id.clone(),
            self.tool_chain.clone(),
            &self.created_at,
        )
    }
}

/// Relit un fichier de la bibliotheque.
fn load_file(state: &AppState, id: &str) -> Result<Option<LibraryFile>, ApiError> {
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let row = conn
        .query_row(
            "SELECT id, user_id, original_name, stored_name, mime_type, size, width, height,
                    version, parent_id, tool_chain, created_at
             FROM user_files WHERE id = ?1",
            rusqlite::params![id],
            |row| {
                Ok(LibraryFile {
                    id: row.get(0)?,
                    user_id: row.get(1)?,
                    original_name: row.get(2)?,
                    stored_name: row.get(3)?,
                    mime_type: row.get(4)?,
                    size: row.get(5)?,
                    width: row.get(6)?,
                    height: row.get(7)?,
                    version: row.get(8)?,
                    parent_id: row.get(9)?,
                    tool_chain: row.get(10)?,
                    created_at: row.get(11)?,
                })
            },
        )
        .ok();
    Ok(row)
}

/// Ecrit un fichier dans le stockage et l'inscrit en base.
pub(crate) fn store_file(
    state: &AppState,
    user_id: &str,
    original_name: &str,
    data: &[u8],
    parent_id: Option<String>,
    tool_chain: Option<String>,
) -> Result<LibraryFile, ApiError> {
    let id = uuid::Uuid::new_v4().to_string();
    let stored_name = format!("{id}-{}", util::sanitize_filename(original_name));
    let path = state.storage.path_of(&stored_name);
    std::fs::write(&path, data).map_err(|e| ApiError::internal(e.to_string()))?;
    let mime_type = mime_for(original_name);
    let (width, height) = dimensions_for(data);
    let created_at = util::now_iso();
    let chain = tool_chain.as_ref().map(|chain| json!([chain]).to_string());
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.execute(
            "INSERT INTO user_files (id, user_id, original_name, stored_name, mime_type, size,
                                    width, height, version, parent_id, tool_chain, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10, ?11)",
            rusqlite::params![
                id,
                user_id,
                original_name,
                stored_name,
                mime_type,
                data.len() as i64,
                width,
                height,
                parent_id,
                chain,
                created_at,
            ],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
        let _ = conn.execute(
            "UPDATE users SET storage_used = storage_used + ?1 WHERE id = ?2",
            rusqlite::params![data.len() as i64, user_id],
        );
    }
    Ok(LibraryFile {
        id,
        user_id: user_id.to_string(),
        original_name: original_name.to_string(),
        stored_name,
        mime_type,
        size: data.len() as i64,
        width,
        height,
        version: 1,
        parent_id,
        tool_chain: chain,
        created_at,
    })
}

/// POST /api/v1/files/upload : televerse des fichiers dans la bibliotheque.
pub async fn upload_files(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "files:own") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    let mut created: Vec<Value> = Vec::new();
    let mut staged: Vec<(String, Vec<u8>)> = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        if field.file_name().is_none() {
            continue;
        }
        let filename = util::sanitize_filename(field.file_name().unwrap_or("file"));
        let data = field
            .bytes()
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?
            .to_vec();
        if data.is_empty() {
            continue;
        }
        staged.push((filename, data));
    }
    if staged.is_empty() {
        return Err(ApiError::bad_request("No valid files uploaded"));
    }
    for (name, data) in staged {
        let file = store_file(&state, &user.id, &name, &data, None, None)?;
        created.push(file.to_json());
    }
    Ok((StatusCode::CREATED, axum::Json(json!({ "files": created }))).into_response())
}

/// POST /api/v1/files/save-result : enregistre le resultat d'un outil.
pub async fn save_result(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "files:own") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    let mut data: Option<Vec<u8>> = None;
    let mut filename = "result".to_string();
    let mut parent_id: Option<String> = None;
    let mut tool_id: Option<String> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if field.file_name().is_some() {
            filename = util::sanitize_filename(field.file_name().unwrap_or("result"));
            data = Some(
                field
                    .bytes()
                    .await
                    .map_err(|e| ApiError::bad_request(e.to_string()))?
                    .to_vec(),
            );
        } else if name == "parentId" {
            parent_id = field
                .text()
                .await
                .ok()
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty());
        } else if name == "toolId" {
            tool_id = field
                .text()
                .await
                .ok()
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty());
        }
    }
    let Some(data) = data.filter(|bytes| !bytes.is_empty()) else {
        return Err(ApiError::bad_request("No file provided"));
    };
    let Some(parent_id) = parent_id else {
        return Err(ApiError::bad_request("parentId is required"));
    };
    let Some(parent) = load_file(&state, &parent_id)? else {
        return Err(ApiError::not_found("Parent file not found"));
    };
    if parent.user_id != user.id && !permissions::role_has(&user.role, "files:all") {
        return Err(ApiError::not_found("Parent file not found"));
    }
    let mut chain: Vec<Value> = parent
        .tool_chain
        .as_ref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    if let Some(tool_id) = tool_id {
        chain.push(json!(tool_id));
    }
    let file = store_file(
        &state,
        &user.id,
        &filename,
        &data,
        Some(parent_id),
        Some(Value::Array(chain).to_string()),
    )?;
    Ok((StatusCode::CREATED, axum::Json(json!({ "file": file.to_json() }))).into_response())
}

// GET /api/v1/files/{id} : les metadonnees d'un fichier et sa chaine de versions.
pub async fn get_file(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let Some(file) = load_file(&state, &id)? else {
        return Err(ApiError::not_found("File not found"));
    };
    if file.user_id != user.id && !permissions::role_has(&user.role, "files:all") {
        return Err(ApiError::not_found("File not found"));
    }
    // La chaine part de la racine : le fichier et toutes ses versions.
    let mut root = file.id.clone();
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        for _ in 0..64 {
            let parent: Option<String> = conn
                .query_row(
                    "SELECT parent_id FROM user_files WHERE id = ?1",
                    [&root],
                    |row| row.get(0),
                )
                .ok()
                .flatten();
            match parent {
                Some(parent) if !parent.is_empty() => root = parent,
                _ => break,
            }
        }
    }
    let mut versions: Vec<Value> = Vec::new();
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        let mut statement = conn
            .prepare(
                "WITH RECURSIVE chain(id, original_name, mime_type, size, width, height, version, \
                        parent_id, tool_chain, created_at) AS ( \
                    SELECT id, original_name, mime_type, size, width, height, version, \
                           parent_id, tool_chain, created_at FROM user_files WHERE id = ?1 \
                    UNION ALL \
                    SELECT f.id, f.original_name, f.mime_type, f.size, f.width, f.height, f.version, \
                           f.parent_id, f.tool_chain, f.created_at \
                    FROM user_files f INNER JOIN chain c ON f.parent_id = c.id \
                 ) SELECT id, original_name, mime_type, size, width, height, version, parent_id, \
                          tool_chain, created_at FROM chain ORDER BY version ASC",
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = statement
            .query_map([&root], |row| {
                let tool_chain: Option<String> = row.get(8)?;
                let chain: Vec<Value> = tool_chain
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .and_then(|value| value.as_array().cloned())
                    .unwrap_or_default();
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "originalName": row.get::<_, String>(1)?,
                    "mimeType": row.get::<_, String>(2)?,
                    "size": row.get::<_, i64>(3)?,
                    "width": row.get::<_, Option<i64>>(4)?,
                    "height": row.get::<_, Option<i64>>(5)?,
                    "version": row.get::<_, i64>(6)?,
                    "parentId": row.get::<_, Option<String>>(7)?,
                    "toolChain": chain,
                    "createdAt": row.get::<_, String>(9)?,
                }))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        for row in rows.flatten() {
            versions.push(row);
        }
    }
    Ok(axum::Json(json!({
        "file": file.to_json(),
        "versions": versions,
    }))
    .into_response())
}

/// POST /api/v1/files/download : telecharge plusieurs fichiers dans une
/// seule archive (le navigateur n'en garde qu'un sur plusieurs).
pub async fn download_files(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    let user = require_user(&state, &headers)?;
    let ids: Vec<String> = body
        .get("ids")
        .and_then(|value| value.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|value| value.as_str().map(|text| text.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        // Le schema amont exige une liste d identifiants.
        return Err(ApiError::bad_request("Required"));
    }
    // Un identifiant manquant ou etranger fait echouer toute la demande :
    // une archive qui omettrait un fichier serait pire qu'une erreur.
    let can_read_all = permissions::role_has(&user.role, "files:all");
    let mut files = Vec::new();
    for id in &ids {
        let Some(file) = load_file(&state, id)? else {
            return Err(ApiError::not_found("File not found"));
        };
        if file.user_id != user.id && !can_read_all {
            return Err(ApiError::not_found("File not found"));
        }
        files.push(file);
    }
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut used: Vec<String> = Vec::new();
    for file in &files {
        let path = state.storage.path_of(&file.stored_name);
        let data = match std::fs::read(&path) {
            Ok(data) => data,
            Err(_) => return Err(ApiError::not_found("File not found in storage")),
        };
        // Les noms d'entree sont uniques.
        let mut name = crate::util::sanitize_filename(&file.original_name);
        if used.contains(&name) {
            let stem = name.rsplit_once('.').map(|(s, _)| s.to_string()).unwrap_or(name.clone());
            let extension = name.rsplit_once('.').map(|(_, e)| e.to_string());
            let mut index = 1;
            loop {
                let candidate = match &extension {
                    Some(extension) => format!("{stem}-{index}.{extension}"),
                    None => format!("{stem}-{index}"),
                };
                if !used.contains(&candidate) {
                    name = candidate;
                    break;
                }
                index += 1;
            }
        }
        used.push(name.clone());
        use std::io::Write;
        archive
            .start_file(name, options)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        archive
            .write_all(&data)
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    let cursor = archive
        .finish()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut response = cursor.into_inner().into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/zip"),
    );
    let disposition = "attachment; filename=\"files.zip\"";
    if let Ok(value) = header::HeaderValue::from_str(disposition) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

/// GET /api/v1/files/{id}/download : rend le contenu d'un fichier.
pub async fn download_file(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let Some(file) = load_file(&state, &id)? else {
        return Err(ApiError::not_found("File not found"));
    };
    if file.user_id != user.id && !permissions::role_has(&user.role, "files:all") {
        return Err(ApiError::not_found("File not found"));
    }
    let path = state.storage.path_of(&file.stored_name);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(_) => return Err(ApiError::not_found("File not found in storage")),
    };
    let mut response = data.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_str(&file.mime_type)
            .unwrap_or(header::HeaderValue::from_static("application/octet-stream")),
    );
    let disposition = format!("attachment; filename=\"{}\"", file.original_name);
    if let Ok(value) = header::HeaderValue::from_str(&disposition) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

/// GET /api/v1/files/{id}/thumbnail : rend une vignette de l'image.
pub async fn thumbnail(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let Some(file) = load_file(&state, &id)? else {
        return Err(ApiError::not_found("File not found"));
    };
    if file.user_id != user.id && !permissions::role_has(&user.role, "files:all") {
        return Err(ApiError::not_found("File not found"));
    }
    let path = state.storage.path_of(&file.stored_name);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(_) => return Err(ApiError::not_found("File not found in storage")),
    };
    let image = match crate::tools::image_ops2::decode(&data) {
        Ok(image) => image,
        Err(_) => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "UNPROCESSABLE_ENTITY",
                "No thumbnail available for this file type",
            ))
        }
    };
    let vignette = image.thumbnail(256, 256);
    let mut buffer = Vec::new();
    vignette
        .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::Png)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut response = buffer.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("image/png"),
    );
    Ok(response)
}

/// GET /api/v1/files/{id}/preview : un apercu WebP d'un fichier stocke.
pub async fn preview_file(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let Some(file) = load_file(&state, &id)? else {
        return Err(ApiError::not_found("File not found"));
    };
    if file.user_id != user.id && !permissions::role_has(&user.role, "files:all") {
        return Err(ApiError::not_found("File not found"));
    }
    let path = state.storage.path_of(&file.stored_name);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(_) => return Err(ApiError::not_found("File not found in storage")),
    };
    let image = match crate::tools::image_ops2::decode(&data) {
        Ok(image) => image,
        Err(_) => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "UNPROCESSABLE_ENTITY",
                "Failed to decode the file",
            ))
        }
    };
    let original_width = image.width();
    let original_height = image.height();
    let preview = image.resize(1200, 1200, image::imageops::FilterType::Lanczos3);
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

/// DELETE /api/v1/files : supprime des fichiers de la bibliotheque.
///
/// L'amont supprime par lot : le corps porte la liste des identifiants.
pub async fn delete_files(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    let user = require_user(&state, &headers)?;
    let ids: Vec<String> = body
        .get("ids")
        .and_then(|value| value.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|value| value.as_str().map(|text| text.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        // Le schema amont exige une liste d identifiants.
        return Err(ApiError::bad_request("Required"));
    }
    let can_delete_all = permissions::role_has(&user.role, "files:all");
    let mut deleted = 0i64;
    for id in ids {
        let Some(file) = load_file(&state, &id)? else {
            continue;
        };
        if file.user_id != user.id && !can_delete_all {
            continue;
        }
        {
            let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
            deleted += conn
                .execute("DELETE FROM user_files WHERE id = ?1", rusqlite::params![id])
                .map_err(|e| ApiError::internal(e.to_string()))? as i64;
            let _ = conn.execute(
                "UPDATE users SET storage_used = MAX(0, storage_used - ?1) WHERE id = ?2",
                rusqlite::params![file.size, file.user_id],
            );
        }
        let _ = state.storage.delete_library_file(Some(&file.stored_name));
    }
    Ok(axum::Json(json!({ "deleted": deleted })).into_response())
}

/// Utilisateur de la requete, ou erreur 401.
fn require_user(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<auth::AuthUser, ApiError> {
    let token = crate::api::session_token(headers).ok_or_else(ApiError::unauthorized)?;
    auth::user_for_session(&state.db, &token)
        .or_else(|| auth::user_for_api_key(&state.db, &token))
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "AUTH_REQUIRED",
                "Session expired or invalid",
            )
        })
}
