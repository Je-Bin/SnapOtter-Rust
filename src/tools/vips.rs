//! Operations d'image deleguees a libvips.
//!
//! L'amont rend ses images avec sharp, qui est une enveloppe de libvips. La
//! crate "image" du port resample differemment (Lanczos 3 sans etape de
//! reduction par blocs), ce qui se voit sur les images detaillees. Pour les
//! operations geometriques et le flou, le port appelle donc le binaire
//! "vips" — la meme bibliotheque que celle de l'amont — et le rendu devient
//! identique pixel pour pixel a l'instance de reference.
//!
//! Chaque appel travaille dans un repertoire temporaire, supprime a la fin.
//! Si le binaire est absent (poste de developpement, hors image), l'appelant
//! retombe sur son implementation Rust.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Mode d'ajustement, comme ceux de sharp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// L'image est ajustee dans la boite, puis posee sur un fond.
    Contain,
    /// L'image couvre la boite, puis est recadree au centre.
    Cover,
    /// L'image est etiree sur toute la boite.
    Fill,
    /// L'image est ajustee dans la boite, sans fond.
    Inside,
    /// L'image couvre la boite, sans recadrage.
    Outside,
}

/// Le binaire vips est-il present ?
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        Command::new("vips")
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    })
}

/// Repertoire de travail d'une operation.
struct Workspace {
    dir: PathBuf,
}

impl Workspace {
    fn new() -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!(
            "snapotter-vips-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(Self { dir })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn write(&self, name: &str, data: &[u8]) -> Result<PathBuf, String> {
        let path = self.path(name);
        std::fs::write(&path, data).map_err(|e| e.to_string())?;
        Ok(path)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Execute une operation vips.
fn run(args: &[String]) -> Result<(), String> {
    let output = Command::new("vips")
        .args(args)
        .output()
        .map_err(|e| format!("vips: {e}"))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("vips {}: {message}", args.join(" ")));
    }
    Ok(())
}

/// Lit un champ d'en-tete d'image (largeur, hauteur, nombre de bandes).
fn header(path: &Path, field: &str) -> Result<u32, String> {
    let output = Command::new("vipsheader")
        .args(["-f", field])
        .arg(path)
        .output()
        .map_err(|e| format!("vipsheader: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "vipsheader {field}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u32>()
        .map_err(|e| format!("vipsheader {field}: {e}"))
}

/// Extension de fichier utilisable par les chargeurs de libvips.
fn safe_extension(extension: &str) -> String {
    let cleaned: String = extension
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if cleaned.is_empty() {
        "png".to_string()
    } else {
        cleaned
    }
}

/// Arguments d'une vignette : la largeur est toujours exigee par la CLI, on
/// lui passe une valeur sans borne quand la hauteur seule est demandee, pour
/// que la reduction soit pilotee par la hauteur.
fn thumbnail_args(
    source: &Path,
    output: &Path,
    width: Option<u32>,
    height: Option<u32>,
    size: &str,
) -> Vec<String> {
    const UNBOUNDED: u32 = 100_000_000;
    let mut args = vec![
        "thumbnail".to_string(),
        source.display().to_string(),
        output.display().to_string(),
        width.unwrap_or(UNBOUNDED).to_string(),
    ];
    args.push("--height".to_string());
    args.push(height.unwrap_or(UNBOUNDED).to_string());
    args.push("--size".to_string());
    args.push(size.to_string());
    // sharp n'applique pas l'orientation EXIF par defaut : on desactive donc
    // la rotation automatique de la vignette.
    args.push("--no-rotate".to_string());
    args
}

/// Redimensionne une image comme le fait sharp.
///
/// Rend les octets PNG de l'image resultante.
pub fn resize_fit(
    input: &[u8],
    extension: &str,
    width: Option<u32>,
    height: Option<u32>,
    fit: Fit,
    alpha: bool,
) -> Result<Vec<u8>, String> {
    let workspace = Workspace::new()?;
    let source = workspace.write(&format!("in.{}", safe_extension(extension)), input)?;
    let source_width = header(&source, "width")?;
    let source_height = header(&source, "height")?;
    let (Some(width), Some(height)) = (width, height) else {
        // Une seule dimension demandee : l'image est ajustee sur cette
        // dimension, comme le fait sharp quand la boite n'a qu'un cote.
        let output = workspace.path("out.png");
        run(&thumbnail_args(&source, &output, width, height, "both"))?;
        return std::fs::read(&output).map_err(|e| e.to_string());
    };

    match fit {
        Fit::Inside => {
            let output = workspace.path("out.png");
            run(&thumbnail_args(&source, &output, Some(width), Some(height), "both"))?;
            std::fs::read(&output).map_err(|e| e.to_string())
        }
        Fit::Fill => {
            let output = workspace.path("out.png");
            run(&thumbnail_args(&source, &output, Some(width), Some(height), "force"))?;
            std::fs::read(&output).map_err(|e| e.to_string())
        }
        Fit::Contain => {
            // L'image est ajustee dans la boite, puis posee sur un canevas de
            // la taille demandee. Le fond est transparent quand le format de
            // sortie porte l'alpha, noir opaque sinon.
            let fitted = workspace.path("fitted.png");
            run(&thumbnail_args(
                &source,
                &fitted,
                Some(width),
                Some(height),
                "both",
            ))?;
            let fitted_width = header(&fitted, "width")?;
            let fitted_height = header(&fitted, "height")?;
            if fitted_width == width && fitted_height == height {
                return std::fs::read(&fitted).map_err(|e| e.to_string());
            }
            let bands = header(&fitted, "bands")?;
            let mut composed = fitted.clone();
            if alpha && bands == 3 {
                let with_alpha = workspace.path("fitted-alpha.png");
                run(&[
                    "bandjoin_const".to_string(),
                    fitted.display().to_string(),
                    with_alpha.display().to_string(),
                    "255".to_string(),
                ])?;
                composed = with_alpha;
            }
            let canvas = workspace.path("canvas.png");
            let canvas_bands = if alpha { 4 } else { bands.max(3) };
            run(&[
                "black".to_string(),
                canvas.display().to_string(),
                width.to_string(),
                height.to_string(),
                "--bands".to_string(),
                canvas_bands.to_string(),
            ])?;
            let output = workspace.path("out.png");
            let offset_x = (width.saturating_sub(fitted_width)) / 2;
            let offset_y = (height.saturating_sub(fitted_height)) / 2;
            run(&[
                "insert".to_string(),
                canvas.display().to_string(),
                composed.display().to_string(),
                output.display().to_string(),
                offset_x.to_string(),
                offset_y.to_string(),
            ])?;
            std::fs::read(&output).map_err(|e| e.to_string())
        }
        Fit::Cover | Fit::Outside => {
            // sharp calcule lui-meme l'echelle de couverture, puis recadre au
            // centre pour "cover".
            let scale = (width as f64 / source_width as f64)
                .max(height as f64 / source_height as f64);
            let scaled = workspace.path("scaled.png");
            run(&[
                "resize".to_string(),
                source.display().to_string(),
                scaled.display().to_string(),
                format!("{scale}"),
            ])?;
            if fit == Fit::Outside {
                return std::fs::read(&scaled).map_err(|e| e.to_string());
            }
            let scaled_width = header(&scaled, "width")?;
            let scaled_height = header(&scaled, "height")?;
            let left = scaled_width.saturating_sub(width).div_ceil(2);
            let top = scaled_height.saturating_sub(height).div_ceil(2);
            let output = workspace.path("out.png");
            run(&[
                "extract_area".to_string(),
                scaled.display().to_string(),
                output.display().to_string(),
                left.to_string(),
                top.to_string(),
                width.to_string(),
                height.to_string(),
            ])?;
            std::fs::read(&output).map_err(|e| e.to_string())
        }
    }
}

/// Redimensionne avec le noyau "plus proche voisin", comme le fait sharp
/// quand on lui demande le noyau nearest.
pub fn resize_nearest(
    input: &[u8],
    extension: &str,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<Vec<u8>, String> {
    let workspace = Workspace::new()?;
    let source = workspace.write(&format!("in.{}", safe_extension(extension)), input)?;
    let source_width = header(&source, "width")?;
    let source_height = header(&source, "height")?;
    let scale = match (width, height) {
        (Some(width), Some(height)) => {
            (width as f64 / source_width as f64).min(height as f64 / source_height as f64)
        }
        (Some(width), None) => width as f64 / source_width as f64,
        (None, Some(height)) => height as f64 / source_height as f64,
        (None, None) => 1.0,
    };
    let output = workspace.path("out.png");
    run(&[
        "resize".to_string(),
        source.display().to_string(),
        output.display().to_string(),
        format!("{scale}"),
        "--kernel".to_string(),
        "nearest".to_string(),
    ])?;
    std::fs::read(&output).map_err(|e| e.to_string())
}

/// Tourne une image d'un angle quelconque, comme le fait sharp.
pub fn rotate(input: &[u8], extension: &str, angle: f64) -> Result<Vec<u8>, String> {
    let workspace = Workspace::new()?;
    let source = workspace.write(&format!("in.{}", safe_extension(extension)), input)?;
    let output = workspace.path("out.png");
    run(&[
        "rotate".to_string(),
        source.display().to_string(),
        output.display().to_string(),
        format!("{angle}"),
    ])?;
    std::fs::read(&output).map_err(|e| e.to_string())
}

/// Flou gaussien qui s'arrete au bord de l'image, comme le fait sharp.
///
/// Sharp traite le debordement comme transparent : le flou n'atteint pas les
/// pixels Situes hors du cadre. On elargit donc l'image d'une marge
/// transparente avant le flou, puis on rend la taille d'origine.
pub fn gaussblur_padded(input: &[u8], sigma: f64) -> Result<Vec<u8>, String> {
    let workspace = Workspace::new()?;
    let source = workspace.write("in.png", input)?;
    let width = header(&source, "width")?;
    let height = header(&source, "height")?;
    let margin = (sigma * 4.0).ceil() as u32 + 2;
    let padded = workspace.path("padded.png");
    run(&[
        "embed".to_string(),
        source.display().to_string(),
        padded.display().to_string(),
        margin.to_string(),
        margin.to_string(),
        (width + 2 * margin).to_string(),
        (height + 2 * margin).to_string(),
        "--extend".to_string(),
        "background".to_string(),
        "--background".to_string(),
        "0".to_string(),
    ])?;
    let blurred = workspace.path("blurred.png");
    run(&[
        "gaussblur".to_string(),
        padded.display().to_string(),
        blurred.display().to_string(),
        format!("{sigma}"),
    ])?;
    let output = workspace.path("out.png");
    run(&[
        "extract_area".to_string(),
        blurred.display().to_string(),
        output.display().to_string(),
        margin.to_string(),
        margin.to_string(),
        width.to_string(),
        height.to_string(),
    ])?;
    std::fs::read(&output).map_err(|e| e.to_string())
}

/// Flou gaussien, comme le fait sharp (vips_gaussblur).
///
/// L'entree est un PNG en memoire ; le resultat aussi.
pub fn gaussblur(input: &[u8], sigma: f64) -> Result<Vec<u8>, String> {
    let workspace = Workspace::new()?;
    let source = workspace.write("in.png", input)?;
    let output = workspace.path("out.png");
    run(&[
        "gaussblur".to_string(),
        source.display().to_string(),
        output.display().to_string(),
        format!("{sigma}"),
    ])?;
    std::fs::read(&output).map_err(|e| e.to_string())
}
