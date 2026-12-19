//! Moteurs PDF du port : pdfcpu (imposition, rognage, tampon) et
//! Ghostscript (compression, niveaux de gris, PDF/A).
//!
//! Les commandes sont celles de l'amont (packages/doc-engine), pour que les
//! fichiers produits soient identiques.

use std::path::Path;
use std::process::{Command, Stdio};

use super::ToolError;

/// Chemin du binaire pdfcpu.
fn pdfcpu_binary() -> Option<String> {
    if let Ok(path) = std::env::var("PDFCPU_PATH") {
        if !path.is_empty() {
            return Some(path);
        }
    }
    let status = Command::new("pdfcpu")
        .arg("version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if status.success() {
        Some("pdfcpu".to_string())
    } else {
        None
    }
}

/// Execute pdfcpu et rend sa sortie standard.
///
/// L'option `-c disable` evite toute ecriture de configuration, comme en
/// amont : le conteneur peut avoir un systeme de fichiers en lecture seule.
pub fn run_pdfcpu(args: &[String]) -> Result<String, ToolError> {
    let binary = pdfcpu_binary().ok_or_else(|| {
        ToolError::unsupported("pdfcpu binary not found (set PDFCPU_PATH or install pdfcpu)")
    })?;
    let mut command = Command::new(&binary);
    command.arg("-c").arg("disable");
    command.args(args);
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| ToolError::failed(format!("spawn pdfcpu: {err}")))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(ToolError::failed(format!(
        "pdfcpu exited {}: {}",
        output.status.code().unwrap_or(-1),
        detail
    )))
}

/// Chemin du binaire Ghostscript.
fn gs_binary() -> Option<String> {
    if let Ok(path) = std::env::var("GS_PATH") {
        if !path.is_empty() {
            return Some(path);
        }
    }
    let status = Command::new("gs")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if status.success() {
        Some("gs".to_string())
    } else {
        None
    }
}

/// Execute Ghostscript.
pub fn run_gs(args: &[String]) -> Result<(), ToolError> {
    let binary = gs_binary().ok_or_else(|| {
        ToolError::unsupported("gs binary not found (set GS_PATH or install ghostscript)")
    })?;
    let output = Command::new(&binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| ToolError::failed(format!("spawn gs: {err}")))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(ToolError::failed(format!(
        "gs exited {}: {}",
        output.status.code().unwrap_or(-1),
        detail
    )))
}

/// Rotation d'une page, normalisee a 0, 90, 180 ou 270 degres.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageRotation {
    None,
    Clockwise90,
    UpsideDown,
    CounterClockwise90,
}

impl PageRotation {
    /// La valeur de rotation normalisee.
    pub fn as_degrees(self) -> i64 {
        match self {
            PageRotation::None => 0,
            PageRotation::Clockwise90 => 90,
            PageRotation::UpsideDown => 180,
            PageRotation::CounterClockwise90 => 270,
        }
    }

    /// La rotation normalisee d'une valeur brute.
    pub fn from_value(value: i64) -> Self {
        let normalized = ((value % 360) + 360) % 360;
        match normalized {
            90 => PageRotation::Clockwise90,
            180 => PageRotation::UpsideDown,
            270 => PageRotation::CounterClockwise90,
            _ => PageRotation::None,
        }
    }
}

/// Une page d'un PDF : taille non pivotee et rotation.
#[derive(Debug, Clone, Copy)]
pub struct PdfPage {
    /// Numero de page (a partir de 1).
    pub page: u32,
    /// Largeur de la MediaBox, en points.
    pub width: f64,
    /// Hauteur de la MediaBox, en points.
    pub height: f64,
    pub rotation: PageRotation,
}

/// Taille d'une page, orientee comme elle est affichee.
#[derive(Debug, Clone, Copy)]
pub struct PdfPageSize {
    pub width: f64,
    pub height: f64,
}

/// La boite de rognage demandee.
#[derive(Debug, Clone, Copy)]
pub enum CropBox {
    /// Marge identique sur les quatre cotes.
    Uniform { margin: f64 },
    /// Marge par cote.
    Sides {
        top: f64,
        right: f64,
        bottom: f64,
        left: f64,
    },
    /// Rectangle, mesure depuis le coin superieur gauche de chaque page.
    Region {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
}

/// La plus grande taille de page acceptee par pdfcpu et par la norme, en points.
const MAX_PAGE_SIDE: f64 = 14_400.0;

/// Une marge est-elle dans les bornes acceptees ?
fn is_margin(value: f64) -> bool {
    value.is_finite() && (0.0..=2000.0).contains(&value)
}

/// La description `pdfcpu crop` d'une boite, pour une rotation donnee.
///
/// Les formes verifiees (pdfcpu v0.13.0) :
///   '20'                              marge uniforme
///   '10 20 30 40'                     marges haut droite bas gauche
///   'pos:tl, off:x -y, dim: w h abs'  region ancree a un coin
///
/// L'offset est exprime dans l'espace utilisateur du PDF, ou y grandit vers le
/// haut : le signe est donc inverse. La boite est donnee comme affichee, donc
/// une page pivotee s'ancre sur le coin utilisateur qui apparait en haut a
/// gauche, et largeur et hauteur sont echangees.
pub fn crop_description(box_: &CropBox, rotation: PageRotation) -> Result<String, ToolError> {
    match *box_ {
        CropBox::Uniform { margin } => {
            if !is_margin(margin) {
                return Err(ToolError::invalid("Crop margin must be 0-2000 points"));
            }
            Ok(format!("{margin}"))
        }
        CropBox::Sides {
            top,
            right,
            bottom,
            left,
        } => {
            if ![top, right, bottom, left].iter().all(|value| is_margin(*value)) {
                return Err(ToolError::invalid("Crop margins must be 0-2000 points"));
            }
            // pdfcpu veut haut droite bas gauche en espace utilisateur : les
            // cotes affiches sont pivotes pour y revenir.
            let by_side = match rotation {
                PageRotation::None => [top, right, bottom, left],
                PageRotation::Clockwise90 => [right, bottom, left, top],
                PageRotation::UpsideDown => [bottom, left, top, right],
                PageRotation::CounterClockwise90 => [left, top, right, bottom],
            };
            Ok(by_side
                .iter()
                .map(|value| format!("{value}"))
                .collect::<Vec<String>>()
                .join(" "))
        }
        CropBox::Region {
            x,
            y,
            width,
            height,
        } => {
            let valid = [x, y, width, height]
                .iter()
                .all(|value| value.is_finite() && *value <= MAX_PAGE_SIDE)
                && x >= 0.0
                && y >= 0.0
                && width > 0.0
                && height > 0.0;
            if !valid {
                return Err(ToolError::invalid(
                    "Crop region must start inside the page and have a positive size",
                ));
            }
            let neg = |value: f64| if value == 0.0 { 0.0 } else { -value };
            Ok(match rotation {
                PageRotation::None => {
                    format!("pos:tl, off:{x} {}, dim: {width} {height} abs", neg(y))
                }
                PageRotation::Clockwise90 => {
                    format!("pos:bl, off:{y} {x}, dim: {height} {width} abs")
                }
                PageRotation::UpsideDown => {
                    format!("pos:br, off:{} {y}, dim: {width} {height} abs", neg(x))
                }
                PageRotation::CounterClockwise90 => {
                    format!("pos:tr, off:{} {}, dim: {height} {width} abs", neg(y), neg(x))
                }
            })
        }
    }
}

/// Les tailles de page distinctes d'un PDF, en points, orientees comme elles
/// sont affichees.
pub fn page_sizes(pages: &[PdfPage]) -> Vec<PdfPageSize> {
    let mut sizes: Vec<PdfPageSize> = Vec::new();
    for page in pages {
        let sideways = matches!(
            page.rotation,
            PageRotation::Clockwise90 | PageRotation::CounterClockwise90
        );
        let size = if sideways {
            PdfPageSize {
                width: page.height,
                height: page.width,
            }
        } else {
            PdfPageSize {
                width: page.width,
                height: page.height,
            }
        };
        if !sizes
            .iter()
            .any(|other| other.width == size.width && other.height == size.height)
        {
            sizes.push(size);
        }
    }
    sizes
}

/// La boite de rognage tient-elle dans toutes les pages ?
///
/// Une marge uniforme de la moitie du plus petit cote ou plus ne laisse aucune
/// zone : pdfcpu ecrit alors un CropBox inverse au lieu d'echouer.
pub fn assert_crop_fits(box_: &CropBox, sizes: &[PdfPageSize]) -> Result<(), ToolError> {
    let floor_points = |value: f64| (value * 100.0).floor() / 100.0;
    match *box_ {
        CropBox::Uniform { margin } => {
            let shortest = sizes
                .iter()
                .flat_map(|size| [size.width, size.height])
                .fold(f64::INFINITY, f64::min);
            if 2.0 * margin < shortest {
                return Ok(());
            }
            let limit = floor_points(shortest / 2.0);
            Err(ToolError::invalid_with_code(
                "INVALID_SETTINGS",
                format!(
                    "Crop margin is too large for this PDF. It must be less than {limit} points, half the shortest page side."
                ),
            ))
        }
        CropBox::Sides {
            top,
            right,
            bottom,
            left,
        } => {
            let min_width = sizes.iter().map(|size| size.width).fold(f64::INFINITY, f64::min);
            let min_height = sizes.iter().map(|size| size.height).fold(f64::INFINITY, f64::min);
            if left + right < min_width && top + bottom < min_height {
                return Ok(());
            }
            Err(ToolError::invalid_with_code(
                "INVALID_SETTINGS",
                format!(
                    "Crop margins are too large for this PDF. Left plus right must be less than {} points and top plus bottom less than {} points.",
                    floor_points(min_width),
                    floor_points(min_height)
                ),
            ))
        }
        CropBox::Region {
            x,
            y,
            width,
            height,
        } => {
            let min_width = sizes.iter().map(|size| size.width).fold(f64::INFINITY, f64::min);
            let min_height = sizes.iter().map(|size| size.height).fold(f64::INFINITY, f64::min);
            if x + width <= min_width && y + height <= min_height {
                return Ok(());
            }
            Err(ToolError::invalid_with_code(
                "INVALID_SETTINGS",
                format!(
                    "Crop region doesn't fit on every page. It must stay within {} x {} points, the smallest page size.",
                    floor_points(min_width),
                    floor_points(min_height)
                ),
            ))
        }
    }
}

/// Les pages d'un PDF : taille non pivotee et rotation.
///
/// La taille vient des frontieres de page de `pdfcpu info -j`, pas de
/// `pageSizes` : celle-ci echange largeur et hauteur sur une page pivotee,
/// alors que le rognage se fait sur la MediaBox non pivotee.
pub fn pages(input: &Path) -> Result<Vec<PdfPage>, ToolError> {
    let out = run_pdfcpu(&[
        "info".to_string(),
        "-j".to_string(),
        "-p".to_string(),
        "1-".to_string(),
        input.to_string_lossy().to_string(),
    ])?;
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap_or(serde_json::Value::Null);
    let boundaries = parsed
        .get("infos")
        .and_then(|infos| infos.get(0))
        .and_then(|info| info.get("pageBoundaries"))
        .and_then(|value| value.as_object())
        .cloned()
        .unwrap_or_default();

    let mut pages: Vec<PdfPage> = Vec::new();
    for (key, entry) in boundaries {
        let rect = entry.get("mediaBox").and_then(|box_| box_.get("rect"));
        let lower_x = rect
            .and_then(|rect| rect.get("ll"))
            .and_then(|point| point.get("x"))
            .and_then(|value| value.as_f64())
            .unwrap_or(f64::NAN);
        let lower_y = rect
            .and_then(|rect| rect.get("ll"))
            .and_then(|point| point.get("y"))
            .and_then(|value| value.as_f64())
            .unwrap_or(f64::NAN);
        let upper_x = rect
            .and_then(|rect| rect.get("ur"))
            .and_then(|point| point.get("x"))
            .and_then(|value| value.as_f64())
            .unwrap_or(f64::NAN);
        let upper_y = rect
            .and_then(|rect| rect.get("ur"))
            .and_then(|point| point.get("y"))
            .and_then(|value| value.as_f64())
            .unwrap_or(f64::NAN);
        let width = upper_x - lower_x;
        let height = upper_y - lower_y;
        let page = key.parse::<u32>().unwrap_or(0);
        if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) || page == 0 {
            return Err(ToolError::failed("pdfcpu info reported no page sizes"));
        }
        let rotation = entry
            .get("rot")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        pages.push(PdfPage {
            page,
            width,
            height,
            rotation: PageRotation::from_value(rotation),
        });
    }
    if pages.is_empty() {
        return Err(ToolError::failed("pdfcpu info reported no page sizes"));
    }
    pages.sort_by_key(|page| page.page);
    Ok(pages)
}

/// Rogne toutes les pages d'un PDF.
///
/// pdfcpu n'accepte qu'une description par execution : un document dont les
/// pages portent des rotations differentes est donc rogne en une passe par
/// rotation.
pub fn crop(input: &Path, box_: &CropBox, out: &Path) -> Result<(), ToolError> {
    if let CropBox::Uniform { margin } = *box_ {
        return run_pdfcpu(&[
            "crop".to_string(),
            format!("{margin}"),
            input.to_string_lossy().to_string(),
            out.to_string_lossy().to_string(),
        ])
        .map(|_| ());
    }
    // La description est validee avant de lancer quoi que ce soit.
    crop_description(box_, PageRotation::None)?;

    let mut by_rotation: Vec<(PageRotation, Vec<u32>)> = Vec::new();
    for page in pages(input)? {
        match by_rotation.iter_mut().find(|(rotation, _)| *rotation == page.rotation) {
            Some((_, list)) => list.push(page.page),
            None => by_rotation.push((page.rotation, vec![page.page])),
        }
    }
    for (index, (rotation, list)) in by_rotation.iter().enumerate() {
        let description = crop_description(box_, *rotation)?;
        let selection = if by_rotation.len() > 1 {
            vec!["-p".to_string(), list.iter().map(|page| page.to_string()).collect::<Vec<String>>().join(",")]
        } else {
            Vec::new()
        };
        // Les passes suivantes editent en place la sortie de la premiere.
        let files = if index == 0 {
            vec![input.to_string_lossy().to_string(), out.to_string_lossy().to_string()]
        } else {
            vec![out.to_string_lossy().to_string()]
        };
        let mut args = vec!["crop".to_string()];
        args.extend(selection);
        args.push(description);
        args.extend(files);
        run_pdfcpu(&args)?;
    }
    Ok(())
}

/// Imposition : plusieurs pages par feuille.
///
/// Forme CLI verifiee : `pdfcpu nup outFile n inFile` — le fichier de sortie
/// vient avant `n` et l'entree.
pub fn nup(input: &Path, count: u32, out: &Path) -> Result<(), ToolError> {
    if !matches!(count, 2 | 3 | 4 | 8 | 9 | 12 | 16) {
        return Err(ToolError::invalid(
            "Invalid n-up value. Must be one of: 2, 3, 4, 8, 9, 12, 16",
        ));
    }
    run_pdfcpu(&[
        "nup".to_string(),
        out.to_string_lossy().to_string(),
        count.to_string(),
        input.to_string_lossy().to_string(),
    ])
    .map(|_| ())
}

/// Imposition en brochure.
pub fn booklet(input: &Path, count: u32, out: &Path) -> Result<(), ToolError> {
    if !matches!(count, 2 | 4 | 6 | 8) {
        return Err(ToolError::invalid(
            "Invalid booklet value. Must be one of: 2, 4, 6, 8",
        ));
    }
    run_pdfcpu(&[
        "booklet".to_string(),
        out.to_string_lossy().to_string(),
        count.to_string(),
        input.to_string_lossy().to_string(),
    ])
    .map(|_| ())
}

/// Redimensionne toutes les pages a une taille cible.
///
/// pdfcpu met le contenu a l'echelle, le centre, garde les vecteurs et mesure
/// depuis la CropBox quand la page en a une.
pub fn resize(
    input: &Path,
    width: f64,
    height: f64,
    keep_orientation: bool,
    out: &Path,
) -> Result<(), ToolError> {
    let in_range = |value: f64| value.is_finite() && (36.0..=14_400.0).contains(&value);
    if !in_range(width) || !in_range(height) {
        return Err(ToolError::invalid(
            "Page size must be 36-14400 points on each side",
        ));
    }
    let round = |value: f64| (value * 100.0).round() / 100.0;
    let description = format!(
        "dim:{} {}, enforce:{}",
        round(width),
        round(height),
        !keep_orientation
    );
    run_pdfcpu(&[
        "resize".to_string(),
        description,
        input.to_string_lossy().to_string(),
        out.to_string_lossy().to_string(),
    ])
    .map(|_| ())
}

/// Tampon texte sur toutes les pages (filigrane, numerotation).
///
/// Forme CLI verifiee : `pdfcpu stamp add -- 'texte' 'description' inFile
/// outFile`. `%p` et `%P` sont les numeros de page et le total.
pub fn text_stamp(
    input: &Path,
    text: &str,
    position: &str,
    font_size: f64,
    opacity: f64,
    rotation: f64,
    out: &Path,
) -> Result<(), ToolError> {
    if text.is_empty() || text.chars().count() > 200 {
        return Err(ToolError::invalid("Stamp text must be 1-200 characters"));
    }
    if !matches!(
        position,
        "tl" | "tc" | "tr" | "l" | "c" | "r" | "bl" | "bc" | "br"
    ) {
        return Err(ToolError::invalid(
            "Invalid stamp position. Must be one of: tl, tc, tr, l, c, r, bl, bc, br",
        ));
    }
    if !font_size.is_finite() || !(6.0..=72.0).contains(&font_size) {
        return Err(ToolError::invalid("Font size must be 6-72"));
    }
    if !opacity.is_finite() || !(0.05..=1.0).contains(&opacity) {
        return Err(ToolError::invalid("Opacity must be 0.05-1"));
    }
    if !rotation.is_finite() || !(-180.0..=180.0).contains(&rotation) {
        return Err(ToolError::invalid("Rotation must be -180..180"));
    }
    // pdfcpu interprete le signe pourcent comme un marqueur de modele : un
    /// marqueur suspendu le fait paniquer, on le double.
    let escaped = text.replace('%', "%%").replace("%%p", "%p").replace("%%P", "%P");
    let description = format!("pos:{position}, points:{font_size}, op:{opacity}, rotation:{rotation}");
    run_pdfcpu(&[
        "stamp".to_string(),
        "add".to_string(),
        "--".to_string(),
        escaped,
        description,
        input.to_string_lossy().to_string(),
        out.to_string_lossy().to_string(),
    ])
    .map(|_| ())
}

/// Compression d'un PDF par re-distillation Ghostscript, a une resolution et
/// une qualite JPEG donnees.
///
/// Le re-encodage des flux image est force (PassThroughJPEGImages desactive) :
/// sans cela Ghostscript laisse passer les images deja en JPEG et le levier de
/// qualite ne joue pas sur les scans.
pub fn gs_compress_tuned(
    input: &Path,
    out: &Path,
    dpi: f64,
    q_factor: f64,
) -> Result<(), ToolError> {
    let resolution = dpi.round().clamp(9.0, 600.0);
    let factor = q_factor.clamp(0.05, 4.0);
    let dict = format!(
        "<< /ColorImageDict << /QFactor {factor} /Blend 1 /HSamples [2 1 1 2] /VSamples [2 1 1 2] >> /GrayImageDict << /QFactor {factor} /Blend 1 >> >> setdistillerparams"
    );
    let mono_resolution = (resolution * 4.0).min(600.0);
    run_gs(&[
        "-dSAFER".to_string(),
        "-dBATCH".to_string(),
        "-dNOPAUSE".to_string(),
        "-dQUIET".to_string(),
        "-sDEVICE=pdfwrite".to_string(),
        "-dCompatibilityLevel=1.6".to_string(),
        "-dEmbedAllFonts=true".to_string(),
        "-dSubsetFonts=true".to_string(),
        "-dDownsampleColorImages=true".to_string(),
        "-dColorImageDownsampleType=/Average".to_string(),
        format!("-dColorImageResolution={resolution}"),
        "-dDownsampleGrayImages=true".to_string(),
        "-dGrayImageDownsampleType=/Average".to_string(),
        format!("-dGrayImageResolution={resolution}"),
        "-dDownsampleMonoImages=true".to_string(),
        "-dMonoImageDownsampleType=/Subsample".to_string(),
        format!("-dMonoImageResolution={mono_resolution}"),
        "-dAutoFilterColorImages=false".to_string(),
        "-dColorImageFilter=/DCTEncode".to_string(),
        "-dAutoFilterGrayImages=false".to_string(),
        "-dGrayImageFilter=/DCTEncode".to_string(),
        "-dPassThroughJPEGImages=false".to_string(),
        format!("-sOutputFile={}", out.to_string_lossy()),
        "-c".to_string(),
        dict,
        "-f".to_string(),
        input.to_string_lossy().to_string(),
    ])
}

/// Passe un PDF en niveaux de gris.
pub fn gs_grayscale(input: &Path, out: &Path) -> Result<(), ToolError> {
    run_gs(&[
        "-dSAFER".to_string(),
        "-dBATCH".to_string(),
        "-dNOPAUSE".to_string(),
        "-dQUIET".to_string(),
        "-sDEVICE=pdfwrite".to_string(),
        "-sColorConversionStrategy=Gray".to_string(),
        "-dProcessColorModel=/DeviceGray".to_string(),
        format!("-sOutputFile={}", out.to_string_lossy()),
        input.to_string_lossy().to_string(),
    ])
}

/// Convertit un PDF en PDF/A-2b (candidat, sans validation veraPDF).
pub fn gs_pdfa(input: &Path, out: &Path) -> Result<(), ToolError> {
    run_gs(&[
        "-dSAFER".to_string(),
        "-dBATCH".to_string(),
        "-dNOPAUSE".to_string(),
        "-dQUIET".to_string(),
        "-dPDFA=2".to_string(),
        "-dPDFACompatibilityPolicy=1".to_string(),
        "-sColorConversionStrategy=RGB".to_string(),
        "-sDEVICE=pdfwrite".to_string(),
        format!("-sOutputFile={}", out.to_string_lossy()),
        input.to_string_lossy().to_string(),
    ])
}

/// Aplatit un PDF : le document est re-distille, sans element interactif.
///
/// L'amont utilise le « bake » de PyMuPDF, qui integre annotations et
/// formulaires au contenu des pages. Ghostscript fait le meme travail par
/// re-distillation, et il est plus tolerant que qpdf sur les PDF dont le
/// dictionnaire de police est incomplet.
pub fn gs_flatten(input: &Path, out: &Path) -> Result<(), ToolError> {
    run_gs(&[
        "-dSAFER".to_string(),
        "-dBATCH".to_string(),
        "-dNOPAUSE".to_string(),
        "-dQUIET".to_string(),
        "-sDEVICE=pdfwrite".to_string(),
        "-dCompatibilityLevel=1.7".to_string(),
        "-dEmbedAllFonts=true".to_string(),
        "-dSubsetFonts=true".to_string(),
        "-dDetectDuplicateImages=true".to_string(),
        format!("-sOutputFile={}", out.to_string_lossy()),
        input.to_string_lossy().to_string(),
    ])
}
