//! Packs de fonctions IA (bundles), alignes sur l'amont
//! (packages/shared/src/features.ts).
//!
//! Certains outils ont besoin de modeles installables a part. L'amont
//! repond alors 501 FEATURE_NOT_INSTALLED avant meme de lire la requete.
//! Le port embarque le moteur OCR (tesseract) ; les autres packs restent
//! absents, comme sur l'instance en service.

use serde_json::json;

use crate::api::ApiError;

/// Un pack de fonctions installable.
#[derive(Debug, Clone, Copy)]
pub struct Bundle {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Taille de telechargement annoncee ("4-5 GB", "600 MB").
    pub estimated_size: &'static str,
    /// Les outils que ce pack active.
    pub enables_tools: &'static [&'static str],
}

/// Les packs declares par l'amont.
pub static BUNDLES: &[Bundle] = &[
    Bundle {
        id: "background-removal",
        name: "Background Removal",
        description: "Remove image backgrounds with AI",
        estimated_size: "4-5 GB",
        enables_tools: &[
            "remove-background",
            "remove-gif-background",
            "passport-photo",
            "transparency-fixer",
            "background-replace",
            "blur-background",
        ],
    },
    Bundle {
        id: "face-detection",
        name: "Face Detection",
        description: "Detect and blur faces, fix red-eye, smart crop",
        estimated_size: "200-300 MB",
        enables_tools: &["blur-faces", "red-eye-removal", "smart-crop"],
    },
    Bundle {
        id: "object-eraser-colorize",
        name: "Object Eraser & Colorize",
        description: "Erase objects from photos and colorize B&W images",
        estimated_size: "1-2 GB",
        enables_tools: &["erase-object", "colorize", "ai-canvas-expand"],
    },
    Bundle {
        id: "inpaint-hq",
        name: "High-Quality Inpainting",
        description: "Diffusion-based object removal for large objects, detailed textures, and structured backgrounds",
        estimated_size: "5-7 GB",
        enables_tools: &["erase-object"],
    },
    Bundle {
        id: "upscale-enhance",
        name: "Upscale & Enhance",
        description: "AI upscaling, face enhancement, and noise removal",
        estimated_size: "5-6 GB",
        enables_tools: &["upscale", "enhance-faces", "noise-removal"],
    },
    Bundle {
        id: "photo-restoration",
        name: "Photo Restoration",
        description: "Restore old or damaged photos",
        estimated_size: "4-5 GB",
        enables_tools: &["restore-photo"],
    },
    Bundle {
        id: "ocr",
        name: "OCR",
        description: "Extract text from images and PDFs",
        estimated_size: "215-241 MiB",
        enables_tools: &["ocr", "ocr-pdf"],
    },
    Bundle {
        id: "transcription",
        name: "Transcription",
        description: "Speech to text for audio and video (subtitles)",
        estimated_size: "600 MB",
        enables_tools: &["transcribe-audio", "auto-subtitles"],
    },
];

/// Pack optionnel d'un outil : il ne peut pas occuper le slot principal.
fn optional_pack(tool_id: &str) -> Option<&'static str> {
    match tool_id {
        "ocr" => Some("ocr"),
        "ocr-pdf" => Some("ocr"),
        "erase-object" => Some("inpaint-hq"),
        "smart-crop" => Some("face-detection"),
        _ => None,
    }
}

/// Pack principal d'un outil : le premier pack non optionnel qui l'active.
pub fn bundle_for_tool(tool_id: &str) -> Option<&'static Bundle> {
    BUNDLES
        .iter()
        .find(|bundle| {
            bundle.enables_tools.contains(&tool_id)
                && optional_pack(tool_id) != Some(bundle.id)
        })
}

/// Packs presents sur cette instance.
///
/// Aucun : comme sur l'instance en service, les modeles IA ne sont pas
/// installes. Le niveau rapide de l'OCR fonctionne malgre tout, car il
/// s'appuie sur Tesseract, embarque dans l'image.
pub fn installed_bundles() -> &'static [&'static str] {
    &[]
}

/// Le pack est-il installe ?
pub fn bundle_is_installed(bundle_id: &str) -> bool {
    installed_bundles().contains(&bundle_id)
}

/// L'outil peut-il tourner ?
pub fn tool_is_available(tool_id: &str) -> bool {
    match bundle_for_tool(tool_id) {
        Some(bundle) => bundle_is_installed(bundle.id),
        None => true,
    }
}

/// Reponse 501 de l'amont quand le pack requis manque.
pub fn not_installed_error(bundle: &Bundle) -> ApiError {
    let mut error = ApiError::new(
        axum::http::StatusCode::NOT_IMPLEMENTED,
        "FEATURE_NOT_INSTALLED",
        "Feature not installed",
    );
    error.extra.insert("feature".to_string(), json!(bundle.id));
    error.extra.insert("featureName".to_string(), json!(bundle.name));
    error
        .extra
        .insert("estimatedSize".to_string(), json!(bundle.estimated_size));
    error
}
