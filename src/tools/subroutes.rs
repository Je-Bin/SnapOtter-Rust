//! Sous-routes d'outils : inspection, analyse, apercu et traitement par lot.
//!
//! L'amont expose, pour quelques outils, une route annexe qui analyse le
//! fichier sans le transformer (gif-tools/info, edit-metadata/inspect,
//! image-enhancement/analyze, pdf-to-image/info et preview). Le port les
//! sert de la meme facon.

use std::io::Cursor;
use std::process::Command;

use axum::extract::{Multipart, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::api::{session_token, ApiError, AppState};
use crate::auth::{self, AuthUser};
use crate::permissions;
use crate::tools::{self, ToolContext, ToolInput};

/// Un fichier recu dans une requete multipart.
struct Part {
    field: String,
    filename: String,
    data: Vec<u8>,
}

/// Lit toutes les parties d'une requete multipart.
async fn read_parts(
    multipart: &mut Multipart,
) -> Result<Vec<Part>, ApiError> {
    let mut parts = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("Failed to parse multipart request: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        let filename = field.file_name().unwrap_or_default().to_string();
        let data = field
            .bytes()
            .await
            .map_err(|e| ApiError::bad_request(format!("Failed to parse multipart request: {e}")))?
            .to_vec();
        parts.push(Part {
            field: name,
            filename,
            data,
        });
    }
    Ok(parts)
}

/// Exige un utilisateur connecte.
fn require_user(state: &AppState, headers: &HeaderMap) -> Result<AuthUser, ApiError> {
    let token = session_token(headers).ok_or_else(ApiError::unauthorized)?;
    auth::user_for_session(&state.db, &token).ok_or_else(ApiError::unauthorized)
}

/// Le premier fichier envoye, quel que soit le nom du champ.
fn first_file(parts: &[Part]) -> Option<&Part> {
    parts.iter().find(|part| !part.filename.is_empty())
}

/// Les reglages d'une requete multipart (champ "settings").
fn settings_of(parts: &[Part]) -> Value {
    parts
        .iter()
        .find(|part| part.field == "settings")
        .and_then(|part| serde_json::from_slice::<Value>(&part.data).ok())
        .unwrap_or_else(|| json!({}))
}

/// POST /api/v1/tools/image/gif-tools/info : les metadonnees d'une GIF.
pub async fn gif_tools_info(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let file = first_file(&parts).ok_or_else(|| ApiError::bad_request("No file provided"))?;
    let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(file.data.clone()))
        .map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "UNPROCESSABLE_ENTITY", "Could not read image metadata"))?;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut delays: Vec<u64> = Vec::new();
    for frame in image::AnimationDecoder::into_frames(decoder) {
        let frame = frame.map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "UNPROCESSABLE_ENTITY", "Could not read image metadata"))?;
        let (numer, denom) = frame_delay(&frame);
        delays.push(numer as u64 / denom.max(1) as u64);
        let buffer = frame.into_buffer();
        width = buffer.width();
        height = buffer.height();
    }
    let pages = delays.len().max(1);
    if delays.is_empty() {
        delays.push(100);
    }
    let duration: u64 = delays.iter().sum();
    Ok((
        StatusCode::OK,
        Json(json!({
            "width": width,
            "height": height,
            "pages": pages,
            "delay": delays,
            "loop": 0,
            "fileSize": file.data.len(),
            "duration": duration,
        })),
    )
        .into_response())
}

/// Le delai d'une frame, en millisecondes.
fn frame_delay(frame: &image::Frame) -> (u32, u32) {
    frame.delay().numer_denom_ms()
}

/// Le rectangle de selection d'une image (pour les thumbnails).
fn unused() {}

/// POST /api/v1/tools/image/edit-metadata/inspect : les metadonnees d'une
/// image, sans les modifier.
pub async fn image_metadata_inspect(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let file = first_file(&parts).ok_or_else(|| ApiError::bad_request("No image file provided"))?;
    let metadata = exiftool_json(&state, file)?;
    Ok((
        StatusCode::OK,
        Json(json!({ "metadata": metadata, "fileSize": file.data.len() })),
    )
        .into_response())
}

/// Lit les metadonnees d'un fichier avec exiftool.
fn exiftool_json(state: &AppState, file: &Part) -> Result<Value, ApiError> {
    let dir = crate::tools::procs::workdir(
        &crate::tools::ToolContext {
            job_id: "inspect".to_string(),
            inputs: Vec::new(),
            settings: json!({}),
            scratch_dir: state.cfg.workspace_dir.clone(),
            base_path: state.cfg.base_path.clone(),
            report: Box::new(|_percent, _stage| {}),
        },
        "inspect",
    );
    let path = dir.join("input");
    std::fs::write(&path, &file.data).map_err(|e| ApiError::internal(e.to_string()))?;
    let output = Command::new("exiftool")
        .arg("-json")
        .arg("-a")
        .arg("-G1")
        .arg(&path)
        .output()
        .map_err(|e| ApiError::internal(format!("exiftool: {e}")))?;
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let parsed: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!([]));
    Ok(parsed)
}

/// POST /api/v1/tools/image/strip-metadata/inspect : les metadonnees qui
/// seraient retirees.
pub async fn strip_metadata_inspect(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let file = first_file(&parts).ok_or_else(|| ApiError::bad_request("No image file provided"))?;
    let metadata = exiftool_json(&state, file)?;
    let count = metadata
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item.as_object())
        .map(|fields| fields.len())
        .unwrap_or(0);
    Ok((
        StatusCode::OK,
        Json(json!({ "metadata": metadata, "fields": count, "fileSize": file.data.len() })),
    )
        .into_response())
}

/// POST /api/v1/tools/image/image-enhancement/analyze : l'analyse de
/// l'image (exposition, contraste, couleurs...).
pub async fn enhancement_analysis(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let file = first_file(&parts).ok_or_else(|| ApiError::bad_request("No image file provided"))?;
    let image = crate::tools::image_ops2::decode(&file.data)
        .map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "UNPROCESSABLE_ENTITY", "Could not read image metadata"))?;
    let analysis = crate::tools::enhance::analyze_json(&image);
    Ok((StatusCode::OK, Json(analysis)).into_response())
}

/// POST /api/v1/tools/pdf/pdf-to-image/info : le nombre de pages d'un PDF.
pub async fn pdf_to_image_info(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let file = first_file(&parts).ok_or_else(|| ApiError::bad_request("No PDF file provided"))?;
    if !file.data.starts_with(b"%PDF-") {
        return Err(ApiError::bad_request("Invalid or corrupt PDF file"));
    }
    let page_count = pdf_page_count(&state, file)?;
    Ok((StatusCode::OK, Json(json!({ "pageCount": page_count }))).into_response())
}

/// Nombre de pages d'un PDF (pdfcpu).
fn pdf_page_count(state: &AppState, file: &Part) -> Result<usize, ApiError> {
    let dir = state.cfg.workspace_dir.join("pdf-info");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("input.pdf");
    std::fs::write(&path, &file.data).map_err(|e| ApiError::internal(e.to_string()))?;
    let output = Command::new("pdfinfo")
        .arg(&path)
        .output()
        .map_err(|e| ApiError::internal(format!("pdfinfo: {e}")))?;
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pages:") {
            return Ok(rest.trim().parse::<usize>().unwrap_or(0));
        }
    }
    Ok(0)
}

/// POST /api/v1/tools/pdf/pdf-to-image/preview : les vignettes des pages.
pub async fn pdf_to_image_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let file = first_file(&parts).ok_or_else(|| ApiError::bad_request("No PDF file provided"))?;
    if !file.data.starts_with(b"%PDF-") {
        return Err(ApiError::bad_request("Invalid or corrupt PDF file"));
    }
    let dir = state.cfg.workspace_dir.join("pdf-preview");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("input.pdf");
    std::fs::write(&path, &file.data).map_err(|e| ApiError::internal(e.to_string()))?;
    let page_count = pdf_page_count(&state, file)?;
    let mut thumbnails: Vec<Value> = Vec::new();
    for page in 0..page_count.min(50) {
        let output_path = dir.join(format!("page-{page}.png"));
        let output = Command::new("pdftoppm")
            .arg("-png")
            .arg("-r")
            .arg("72")
            .arg("-f")
            .arg((page + 1).to_string())
            .arg("-l")
            .arg((page + 1).to_string())
            .arg(&path)
            .arg(dir.join(format!("page-{page}")).to_string_lossy().to_string())
            .output()
            .map_err(|e| ApiError::internal(format!("pdftoppm: {e}")))?;
        let _ = output;
        let produced = dir.join(format!("page-{page}.png"));
        let Ok(data) = std::fs::read(&produced) else {
            continue;
        };
        let image = match image::load_from_memory(&data) {
            Ok(image) => image,
            Err(_) => continue,
        };
        let thumb = image.resize(300, u32::MAX, image::imageops::FilterType::Triangle);
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(thumb.to_rgb8())
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let width = thumb.width();
        let height = thumb.height();
        thumbnails.push(json!({
            "page": page + 1,
            "dataUrl": format!("data:image/jpeg;base64,{}", base64_encode(&jpeg)),
            "width": width,
            "height": height,
        }));
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "pageCount": page_count, "thumbnails": thumbnails })),
    )
        .into_response())
}

/// Encodage base64 standard.
fn base64_encode(data: &[u8]) -> String {
    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, data)
}

/// POST /api/v1/tools/image/optimize-for-web/preview : l'image optimisee,
/// rendue directement (sans fichier a telecharger).
pub async fn optimize_for_web_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let file = first_file(&parts).ok_or_else(|| ApiError::bad_request("No image file provided"))?;
    let settings = settings_of(&parts);
    let handler = tools::handler("optimize-for-web")
        .ok_or_else(|| ApiError::not_found("Unknown tool: optimize-for-web"))?;
    let job_id = uuid::Uuid::new_v4().to_string();
    let scratch_dir = state.cfg.workspace_dir.join(format!("preview-{job_id}"));
    let _ = std::fs::create_dir_all(&scratch_dir);
    let ctx = ToolContext {
        job_id: job_id.clone(),
        inputs: vec![ToolInput {
            filename: file.filename.clone(),
            data: file.data.clone(),
            field: "file".to_string(),
        }],
        settings,
        scratch_dir,
        base_path: state.cfg.base_path.clone(),
        report: Box::new(|_percent, _stage| {}),
    };
    let outcome = handler.run(&ctx).map_err(|err| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            err.message,
        )
    })?;
    let output = match outcome {
        tools::ToolOutcome::File(output) => output,
        tools::ToolOutcome::Json(_) => {
            return Err(ApiError::bad_request("This tool answers with JSON"))
        }
        tools::ToolOutcome::JsonWithFile { file, .. } => file,
    };
    let mut response = output.data.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_str(&output.content_type)
            .unwrap_or(header::HeaderValue::from_static("application/octet-stream")),
    );
    Ok(response)
}

/// POST /api/v1/tools/image/svg-to-raster/batch : plusieurs SVG convertis
/// en une archive.
pub async fn svg_to_raster_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let parts = read_parts(&mut multipart).await?;
    let settings = settings_of(&parts);
    let handler = tools::handler("svg-to-raster")
        .ok_or_else(|| ApiError::not_found("Unknown tool: svg-to-raster"))?;
    let files: Vec<&Part> = parts
        .iter()
        .filter(|part| !part.filename.is_empty())
        .collect();
    if files.is_empty() {
        return Err(ApiError::bad_request("No SVG files provided"));
    }
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for file in files {
        let job_id = uuid::Uuid::new_v4().to_string();
        let scratch_dir = state.cfg.workspace_dir.join(format!("svg-batch-{job_id}"));
        let _ = std::fs::create_dir_all(&scratch_dir);
        let ctx = ToolContext {
            job_id: job_id.clone(),
            inputs: vec![ToolInput {
                filename: file.filename.clone(),
                data: file.data.clone(),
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
                "UNPROCESSABLE_ENTITY",
                err.message,
            )
        })?;
        let output = match outcome {
            tools::ToolOutcome::File(output) => output,
            tools::ToolOutcome::Json(_) => {
                return Err(ApiError::bad_request("This tool answers with JSON"))
            }
            tools::ToolOutcome::JsonWithFile { file, .. } => file,
        };
        use std::io::Write;
        archive
            .start_file(output.filename.clone(), options)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        archive
            .write_all(&output.data)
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
    Ok(response)
}

/// POST /api/v1/tools/{section}/{toolId}/batch : un outil sur plusieurs
/// fichiers, le resultat dans une archive.
pub async fn tool_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((section, tool_id)): Path<(String, String)>,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let tool = state
        .registry
        .tool_in_section(&section, &tool_id)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("Unknown tool: {tool_id}")))?;
    let handler = tools::handler(&tool.id)
        .ok_or_else(|| ApiError::not_found(format!("Unknown tool: {tool_id}")))?;
    let parts = read_parts(&mut multipart).await?;
    let settings = settings_of(&parts);
    let files: Vec<&Part> = parts
        .iter()
        .filter(|part| !part.filename.is_empty())
        .collect();
    if files.is_empty() {
        return Err(ApiError::bad_request("No files provided"));
    }
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for file in files {
        let job_id = uuid::Uuid::new_v4().to_string();
        let scratch_dir = state.cfg.workspace_dir.join(format!("batch-{job_id}"));
        let _ = std::fs::create_dir_all(&scratch_dir);
        let ctx = ToolContext {
            job_id: job_id.clone(),
            inputs: vec![ToolInput {
                filename: file.filename.clone(),
                data: file.data.clone(),
                field: "file".to_string(),
            }],
            settings: settings.clone(),
            scratch_dir,
            base_path: state.cfg.base_path.clone(),
            report: Box::new(|_percent, _stage| {}),
        };
        let outcome = handler.run(&ctx).map_err(|err| match err.kind {
            tools::ToolErrorKind::InvalidInput => ApiError::bad_request(err.message),
            tools::ToolErrorKind::Unsupported => {
                ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "FEATURE_UNAVAILABLE", err.message)
            }
            tools::ToolErrorKind::Failed => ApiError::internal(err.message),
            tools::ToolErrorKind::Unprocessable => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "UNPROCESSABLE_ENTITY",
                err.message,
            ),
        })?;
        let output = match outcome {
            tools::ToolOutcome::File(output) => output,
            tools::ToolOutcome::Json(_) => {
                return Err(ApiError::bad_request(
                    "A batch tool cannot return JSON",
                ))
            }
            tools::ToolOutcome::JsonWithFile { file, .. } => file,
        };
        use std::io::Write;
        archive
            .start_file(output.filename.clone(), options)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        archive
            .write_all(&output.data)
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
    Ok(response)
}
