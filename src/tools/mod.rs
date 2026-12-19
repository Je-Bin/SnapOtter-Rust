//! Cadre d'execution des outils.
//!
//! L'amont factorise ses 320 routes d'outils dans une fabrique unique
//! (createToolRoute) : multipart (fichier + JSON de reglages), validation des
//! reglages, resolution du format de sortie, job, progression, telechargement.
//! Le port Rust garde la meme decomposition : chaque outil est un gestionnaire
//! qui recoit un contexte et rend un resultat.

pub mod animated;
pub mod chart;
pub mod codes;
pub mod collage_templates;
pub mod csv_ops;
pub mod data_extra;
pub mod doc_tools;
pub mod files_ops;
pub mod data_ops;
pub mod enhance;
pub mod gif_ops;
pub mod html_img;
pub mod image_analysis;
pub mod image_extra;
pub mod image_extra2;
pub mod image_extra3;
pub mod image_family;
pub mod image_filters;
pub mod image_ops2;
pub mod image_ops3;
pub mod meme;
pub mod media_extra;
pub mod masks;
pub mod media_more;
pub mod misc_tools;
pub mod media_ops;
pub mod ocr;
pub mod media_ops2;
pub mod media_ops3;
pub mod pdf_engine;
pub mod pdf_extra;
pub mod pdf_extra2;
pub mod pdf_ops;
pub mod pipeline_tools;
pub mod presets;
pub mod procs;
pub mod qr;
pub mod preview;
pub mod image_ops;
pub mod registry;
pub mod py_docs;
pub mod schema;
pub mod smart;
pub mod subroutes;
pub mod visual;
pub mod vips;
pub mod xml;
pub mod xlsx;
pub mod yaml_style;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

/// Fichier d'entree d'un outil.
#[derive(Debug, Clone)]
pub struct ToolInput {
    pub filename: String,
    pub data: Vec<u8>,
    /// Nom du champ multipart d'origine : quelques outils amont font la
    /// difference entre le fichier principal et une piece jointe (les
    /// signatures de sign-pdf, par exemple).
    pub field: String,
}

/// Contexte d'execution.
pub struct ToolContext {
    /// Identifiant du job (les sorties sont servies depuis /api/v1/download/<jobId>/).
    pub job_id: String,
    /// Fichiers d'entree, dans l'ordre d'arrivee.
    pub inputs: Vec<ToolInput>,
    /// Reglages de l'outil, deja valides.
    pub settings: Value,
    /// Repertoire de travail jetable du job.
    pub scratch_dir: PathBuf,
    /// Prefixe de l'application ("/snapotter" par exemple), pour construire
    /// les URL de telechargement comme l'amont.
    pub base_path: String,
    /// Rapporte la progression (pourcentage, etape optionnelle).
    pub report: Box<dyn Fn(u8, Option<&str>) + Send + Sync>,
}

impl ToolContext {
    /// Premier fichier d'entree (la plupart des outils n'en acceptent qu'un).
    pub fn input(&self) -> Result<&ToolInput, ToolError> {
        self.inputs.first().ok_or_else(|| {
            ToolError::invalid("Aucun fichier recu")
        })
    }
}

/// Resultat d'un outil.
///
/// Deux formes, comme en amont : un fichier a telecharger, ou une reponse
/// JSON directe (base64, convert-case).
#[derive(Debug, Clone)]
pub enum ToolOutcome {
    /// Un fichier produit.
    File(ToolOutput),
    /// Une reponse JSON renvoyee telle quelle (mode, result).
    Json(serde_json::Value),
    /// Une reponse JSON et un fichier produit : quelques routes amont
    /// repondent un JSON (liste de codes-barres lus, par exemple) tout en
    /// exposant une URL de telechargement.
    JsonWithFile {
        payload: serde_json::Value,
        file: ToolOutput,
    },
}

/// Fichier produit par un outil.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
    /// Avertissements non bloquants affiches a cote du resultat.
    pub warnings: Vec<String>,
    /// Champs additionnels fusionnes dans la reponse JSON de l'outil.
    pub result: Value,
    /// Fichiers supplementaires produits par l'outil (une page par PDF, par
    /// exemple). L'API les ecrit dans le dossier du job et expose leur URL.
    pub extra_files: Vec<(String, Vec<u8>)>,
}

/// Nature d'une erreur d'outil.
#[derive(Debug, Clone)]
pub enum ToolErrorKind {
    /// Entree invalide : reponse 400.
    InvalidInput,
    /// Dependance absente ou outil desactive : reponse 503/501.
    Unsupported,
    /// Echec d'execution : reponse 500.
    Failed,
    /// Entree correcte mais non convertible : reponse 422.
    Unprocessable,
}

/// Erreur d'un outil.
#[derive(Debug, Clone)]
pub struct ToolError {
    pub kind: ToolErrorKind,
    pub message: String,
    /// Reglage en cause, quand l'erreur porte sur les reglages (champ `path`
    /// de l'amont). Le message remonte alors dans `details`, comme en amont.
    pub path: Option<String>,
    /// Code d'erreur applicatif (INVALID_SETTINGS, IMAGE_UNDECODABLE, ...),
    /// comme le porte `ToolInputError` en amont.
    pub code: Option<String>,
    /// Cause technique de l'echec, rendue dans `details`.
    pub details: Option<String>,
}

impl ToolError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::InvalidInput,
            message: message.into(),
            path: None,
            code: None,
            details: None,
        }
    }

    /// Erreur d'entree portant un code applicatif.
    pub fn invalid_with_code(code: &str, message: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::InvalidInput,
            message: message.into(),
            path: None,
            code: Some(code.to_string()),
            details: None,
        }
    }
    /// Erreur portant sur un reglage : le message est adresse par son chemin,
    /// comme le fait zod en amont ("width: ...").
    pub fn invalid_at(path: &str, message: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::InvalidInput,
            message: message.into(),
            path: Some(path.to_string()),
            code: None,
            details: None,
        }
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Unsupported,
            message: message.into(),
            path: None,
            code: None,
            details: None,
        }
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Failed,
            message: message.into(),
            path: None,
            code: None,
            details: None,
        }
    }
    /// Entree correcte mais non convertible, avec un code applicatif
    /// (NO_TEXT_LAYER, ...) : l'amont repond 422 avec ce code.
    pub fn unprocessable_with_code(code: &str, message: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Unprocessable,
            message: message.into(),
            path: None,
            code: Some(code.to_string()),
            details: None,
        }
    }

    /// Entree correcte mais non convertible : l'amont repond 422 avec la
    /// cause technique dans `details`.
    pub fn unprocessable(message: impl Into<String>, details: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Unprocessable,
            message: message.into(),
            path: None,
            code: None,
            details: Some(details.into()),
        }
    }

    /// Entree correcte mais non traitable, sans detail technique : certaines
    /// routes amont repondent 422 avec le seul message.
    pub fn unprocessable_plain(message: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Unprocessable,
            message: message.into(),
            path: None,
            code: None,
            details: None,
        }
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ToolError {}

/// Resultat d'un handler d'outil.
pub type ToolResult = Result<ToolOutcome, ToolError>;

/// Gestionnaire d'un outil.
pub trait ToolHandler: Send + Sync {
    /// Identifiant de l'outil (celui du catalogue).
    fn id(&self) -> &'static str;

    /// Execute l'outil.
    fn run(&self, ctx: &ToolContext) -> ToolResult;

    /// L'outil repond-il par un JSON direct plutot que par un fichier ?
    fn returns_json(&self) -> bool {
        false
    }
}

/// Trouve le gestionnaire d'un outil par son identifiant.
pub fn handler(id: &str) -> Option<Arc<dyn ToolHandler>> {
    // Un preset (jpg-to-png, compress-image-to-20kb...) delegue a son outil de
    // base : les reglages verrouilles sont appliques par l'appelant.
    if let Some(preset) = presets::find(id) {
        return base_handler(&preset.base);
    }
    base_handler(id)
}

/// Gestionnaire d'un outil de base (hors preset).
pub fn base_handler(id: &str) -> Option<Arc<dyn ToolHandler>> {
    match id {
        "resize" => Some(Arc::new(image_ops::Resize)),
        "convert" => Some(Arc::new(image_ops2::Convert)),
        "adjust-colors" => Some(Arc::new(image_filters::AdjustColors)),
        "border" => Some(Arc::new(image_ops3::Border)),
        "circle-crop" => Some(Arc::new(image_ops3::CircleCrop)),
        "rounded-crop" => Some(Arc::new(image_ops3::RoundedCrop)),
        "pixelate" => Some(Arc::new(image_ops3::Pixelate)),
        "vignette" => Some(Arc::new(image_ops3::Vignette)),
        "duotone" => Some(Arc::new(image_ops3::Duotone)),
        "lqip-placeholder" => Some(Arc::new(image_ops3::LqipPlaceholder)),
        "watermark-image" => Some(Arc::new(image_analysis::WatermarkImage)),
        "image-to-base64" => Some(Arc::new(image_analysis::ImageToBase64)),
        "aspect-ratio-calculator" => Some(Arc::new(image_analysis::AspectRatioCalculator)),
        // Outils PDF restants.
        "organize-pdf" => Some(Arc::new(pdf_extra2::OrganizePdf)),
        "multi-tool-pdf" => Some(Arc::new(pdf_extra2::MultiToolPdf)),
        "pdf-to-markdown" => Some(Arc::new(pdf_extra2::PdfToMarkdown)),
        // Outils restants.
        "edit-metadata" => Some(Arc::new(misc_tools::EditMetadata)),
        "convert-presentation" => Some(Arc::new(misc_tools::ConvertPresentation)),
        "to-epub" => Some(Arc::new(misc_tools::ToEpub)),
        "epub-convert" => Some(Arc::new(misc_tools::EpubConvert)),
        "stabilize-video" => Some(Arc::new(misc_tools::StabilizeVideo)),
        "stitch" => Some(Arc::new(misc_tools::Stitch)),
        // Outils de documents (LibreOffice + pandoc).
        "word-to-pdf" => Some(Arc::new(doc_tools::WordToPdf)),
        "excel-to-pdf" => Some(Arc::new(doc_tools::ExcelToPdf)),
        "powerpoint-to-pdf" => Some(Arc::new(doc_tools::PowerPointToPdf)),
        "html-to-pdf" => Some(Arc::new(doc_tools::HtmlToPdf)),
        "convert-document" => Some(Arc::new(doc_tools::ConvertDocument)),
        "convert-spreadsheet" => Some(Arc::new(doc_tools::ConvertSpreadsheet)),
        "markdown-to-html" => Some(Arc::new(doc_tools::MarkdownToHtml)),
        "markdown-to-docx" => Some(Arc::new(doc_tools::MarkdownToDocx)),
        "markdown-to-pdf" => Some(Arc::new(doc_tools::MarkdownToPdf)),
        // Doublons et favicons.
        "find-duplicates" => Some(Arc::new(image_extra3::FindDuplicates)),
        "favicon" => Some(Arc::new(image_extra3::Favicon)),
        // Outils image multi-fichiers.
        "compare" => Some(Arc::new(image_extra2::Compare)),
        "bulk-rename" => Some(Arc::new(image_extra2::BulkRename)),
        "sprite-sheet" => Some(Arc::new(image_extra2::SpriteSheet)),
        // Outils de donnees et de metadonnees.
        "split-csv" => Some(Arc::new(data_extra::SplitCsv)),
        "pdf-to-text" => Some(Arc::new(data_extra::PdfToText)),
        "pdf-metadata" => Some(Arc::new(data_extra::PdfMetadata)),
        "proportion-calculator" => Some(Arc::new(data_extra::ProportionCalculator)),
        // Extraction de texte (Tesseract).
        "ocr" => Some(Arc::new(ocr::Ocr)),
        "ocr-pdf" => Some(Arc::new(ocr::OcrPdf)),
        // Outils video, audio et sous-titres supplementaires.
        "watermark-video" => Some(Arc::new(media_more::WatermarkVideo)),
        "video-to-webp" => Some(Arc::new(media_more::VideoToWebp)),
        "video-to-avif" => Some(Arc::new(media_more::VideoToAvif)),
        "noise-reduction" => Some(Arc::new(media_more::NoiseReduction)),
        "split-audio" => Some(Arc::new(media_more::SplitAudio)),
        "images-to-video" => Some(Arc::new(media_more::ImagesToVideo)),
        "gif-webp" => Some(Arc::new(media_more::GifWebp)),
        "convert-subtitles" => Some(Arc::new(media_more::ConvertSubtitles)),
        "embed-subtitles" => Some(Arc::new(media_more::EmbedSubtitles)),
        "burn-subtitles" => Some(Arc::new(media_more::BurnSubtitles)),
        // Outils video et audio supplementaires (ffmpeg).
        "crop-video" => Some(Arc::new(media_extra::CropVideo)),
        "change-fps" => Some(Arc::new(media_extra::ChangeFps)),
        "reverse-video" => Some(Arc::new(media_extra::ReverseVideo)),
        "video-loudnorm" => Some(Arc::new(media_extra::VideoLoudnorm)),
        "aspect-pad" => Some(Arc::new(media_extra::AspectPad)),
        "blur-pad" => Some(Arc::new(media_extra::BlurPad)),
        "audio-channels" => Some(Arc::new(media_extra::AudioChannels)),
        "pitch-shift" => Some(Arc::new(media_extra::PitchShift)),
        "replace-audio" => Some(Arc::new(media_extra::ReplaceAudio)),
        "video-to-frames" => Some(Arc::new(media_extra::VideoToFrames)),
        // Outils PDF supplementaires (pdfcpu + Ghostscript).
        "crop-pdf" => Some(Arc::new(pdf_extra::CropPdf)),
        "resize-pdf-pages" => Some(Arc::new(pdf_extra::ResizePdfPages)),
        "nup-pdf" => Some(Arc::new(pdf_extra::NupPdf)),
        "booklet-pdf" => Some(Arc::new(pdf_extra::BookletPdf)),
        "watermark-pdf" => Some(Arc::new(pdf_extra::WatermarkPdf)),
        "pdf-page-numbers" => Some(Arc::new(pdf_extra::PdfPageNumbers)),
        "flatten-pdf" => Some(Arc::new(pdf_extra::FlattenPdf)),
        "grayscale-pdf" => Some(Arc::new(pdf_extra::GrayscalePdf)),
        "pdfa-convert" => Some(Arc::new(pdf_extra::PdfaConvert)),
        "compress-pdf" => Some(Arc::new(pdf_extra::CompressPdf)),
        // Outils image supplementaires.
        "color-blindness" => Some(Arc::new(image_extra::ColorBlindness)),
        "replace-color" => Some(Arc::new(image_extra::ReplaceColor)),
        "sharpening" => Some(Arc::new(image_extra::Sharpening)),
        "strip-metadata" => Some(Arc::new(image_extra::StripMetadata)),
        "info" => Some(Arc::new(image_extra::Info)),
        "color-palette" => Some(Arc::new(image_extra::ColorPalette)),
        "image-pad" => Some(Arc::new(image_extra::ImagePad)),
        "optimize-svg" => Some(Arc::new(image_extra::OptimizeSvg)),
        "vectorize" => Some(Arc::new(image_extra::Vectorize)),
        "text-overlay" => Some(Arc::new(image_extra::TextOverlay)),
        "watermark-text" => Some(Arc::new(image_extra::WatermarkText)),
        "histogram" => Some(Arc::new(image_extra::Histogram)),
        "split" => Some(Arc::new(image_extra::Split)),
        "optimize-for-web" => Some(Arc::new(image_filters::OptimizeForWeb)),
        "pdf-to-image" => Some(Arc::new(image_ops2::PdfToImage)),
        "svg-to-raster" => Some(Arc::new(image_ops2::SvgToRaster)),
        "image-to-pdf" => Some(Arc::new(image_ops2::ImageToPdf)),
        "crop" => Some(Arc::new(image_family::Crop)),
        "rotate" => Some(Arc::new(image_family::Rotate)),
        "grayscale" => Some(Arc::new(image_family::Grayscale)),
        "compress" => Some(Arc::new(image_family::Compress)),
        "base64" => Some(Arc::new(data_ops::Base64)),
        "convert-case" => Some(Arc::new(data_ops::ConvertCase)),
        "csv-json" => Some(Arc::new(csv_ops::CsvJson)),
        "merge-csvs" => Some(Arc::new(csv_ops::MergeCsvs)),
        "yaml-json" => Some(Arc::new(csv_ops::YamlJson)),
        "merge-pdf" => Some(Arc::new(pdf_ops::MergePdf)),
        "split-pdf" => Some(Arc::new(pdf_ops::SplitPdf)),
        "rotate-pdf" => Some(Arc::new(pdf_ops::RotatePdf)),
        "extract-pages" => Some(Arc::new(pdf_ops::ExtractPages)),
        "remove-pages" => Some(Arc::new(pdf_ops::RemovePages)),
        "protect-pdf" => Some(Arc::new(pdf_ops::ProtectPdf)),
        "unlock-pdf" => Some(Arc::new(pdf_ops::UnlockPdf)),
        "repair-pdf" => Some(Arc::new(pdf_ops::RepairPdf)),
        "linearize-pdf" => Some(Arc::new(pdf_ops::LinearizePdf)),
        "convert-video" => Some(Arc::new(media_ops::ConvertVideo)),
        "resize-video" => Some(Arc::new(media_ops::ResizeVideo)),
        "rotate-video" => Some(Arc::new(media_ops::RotateVideo)),
        "mute-video" => Some(Arc::new(media_ops::MuteVideo)),
        "volume-adjust" => Some(Arc::new(media_ops::VolumeAdjust)),
        "extract-audio" => Some(Arc::new(media_ops::ExtractAudio)),
        "convert-audio" => Some(Arc::new(media_ops::ConvertAudio)),
        "video-metadata" => Some(Arc::new(media_ops::VideoMetadata)),
        "audio-metadata" => Some(Arc::new(media_ops::AudioMetadata)),
        "merge-videos" => Some(Arc::new(media_ops2::MergeVideos)),
        "merge-audio" => Some(Arc::new(media_ops2::MergeAudio)),
        "compress-video" => Some(Arc::new(media_ops2::CompressVideo)),
        "audio-speed" => Some(Arc::new(media_ops2::AudioSpeed)),
        "video-speed" => Some(Arc::new(media_ops2::VideoSpeed)),
        "reverse-audio" => Some(Arc::new(media_ops2::ReverseAudio)),
        "normalize-audio" => Some(Arc::new(media_ops2::NormalizeAudio)),
        "silence-removal" => Some(Arc::new(media_ops2::SilenceRemoval)),
        "fade-audio" => Some(Arc::new(media_ops2::FadeAudio)),
        "trim-audio" => Some(Arc::new(media_ops2::TrimAudio)),
        "trim-video" => Some(Arc::new(media_ops2::TrimVideo)),
        "video-to-gif" => Some(Arc::new(media_ops3::VideoToGif)),
        "gif-to-video" => Some(Arc::new(media_ops3::GifToVideo)),
        "extract-subtitles" => Some(Arc::new(media_ops3::ExtractSubtitles)),
        "video-color" => Some(Arc::new(media_ops3::VideoColor)),
        "waveform-image" => Some(Arc::new(media_ops3::WaveformImage)),
        "ringtone-maker" => Some(Arc::new(media_ops3::RingtoneMaker)),
        // Outils PDF et polices (moteurs Python).
        "redact-pdf" => Some(Arc::new(py_docs::RedactPdf)),
        "sign-pdf" => Some(Arc::new(py_docs::SignPdf)),
        "pdf-to-word" => Some(Arc::new(py_docs::PdfToWord)),
        "convert-font" => Some(Arc::new(py_docs::ConvertFont)),
        // Donnees : JSON/XML, XML/CSV, CSV/Excel.
        "json-xml" => Some(Arc::new(xml::JsonXml)),
        "xml-to-csv" => Some(Arc::new(xml::XmlToCsv)),
        "csv-excel" => Some(Arc::new(xlsx::CsvExcel)),
        // Recadrage, amelioration, mise en page et capture d'ecran.
        "smart-crop" => Some(Arc::new(smart::SmartCrop)),
        "content-aware-resize" => Some(Arc::new(smart::ContentAwareResize)),
        "image-enhancement" => Some(Arc::new(enhance::ImageEnhancement)),
        "beautify" => Some(Arc::new(enhance::Beautify)),
        "html-to-image" => Some(Arc::new(html_img::HtmlToImage)),
        // Composition d'images, memes, GIF et graphiques.
        "compose" => Some(Arc::new(visual::Compose)),
        "collage" => Some(Arc::new(visual::Collage)),
        "meme-generator" => Some(Arc::new(meme::MemeGenerator)),
        "gif-tools" => Some(Arc::new(gif_ops::GifTools)),
        "chart-maker" => Some(Arc::new(chart::ChartMaker)),
        // Codes QR et codes-barres.
        "qr-generate" => Some(Arc::new(codes::QrGenerate)),
        "barcode-generate" => Some(Arc::new(codes::BarcodeGenerate)),
        "barcode-read" => Some(Arc::new(codes::BarcodeRead)),
        "create-zip" => Some(Arc::new(files_ops::CreateZip)),
        "extract-zip" => Some(Arc::new(files_ops::ExtractZip)),
        "merge-text" => Some(Arc::new(files_ops::MergeText)),
        _ => None,
    }
}

/// Nom du type JSON d'une valeur, comme le rapporte zod.
fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Lecture d'un reglage numerique. Les messages reprennent ceux de zod.
pub fn number_setting(settings: &Value, key: &str) -> Result<Option<f64>, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            let v = n
                .as_f64()
                .ok_or_else(|| ToolError::invalid_at(key, "Expected number, received infinity"))?;
            if !v.is_finite() {
                return Err(ToolError::invalid_at(key, "Number must be finite"));
            }
            Ok(Some(v))
        }
        Some(other) => Err(ToolError::invalid_at(
            key,
            format!("Expected number, received {}", json_type(other)),
        )),
    }
}

/// Lecture d'un reglage booleen.
pub fn bool_setting(settings: &Value, key: &str, fallback: bool) -> Result<bool, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(fallback),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(ToolError::invalid_at(
            key,
            format!("Expected boolean, received {}", json_type(other)),
        )),
    }
}

/// Lecture d'un reglage texte.
pub fn string_setting(settings: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(ToolError::invalid_at(
            key,
            format!("Expected string, received {}", json_type(other)),
        )),
    }
}

/// Reglage enumere : la valeur doit appartenir a la liste.
pub fn enum_setting(
    settings: &Value,
    key: &str,
    allowed: &[&str],
    fallback: &str,
) -> Result<String, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(fallback.to_string()),
        Some(Value::String(s)) => {
            if allowed.contains(&s.as_str()) {
                Ok(s.clone())
            } else {
                Err(ToolError::invalid_at(
                    key,
                    format!(
                        "Invalid enum value. Expected {}, received {}",
                        allowed.join(" | "),
                        s
                    ),
                ))
            }
        }
        Some(other) => Err(ToolError::invalid_at(
            key,
            format!("Expected string, received {}", json_type(other)),
        )),
    }
}
