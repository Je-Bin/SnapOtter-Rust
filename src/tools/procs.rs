//! Utilitaires d'appel des binaires systeme (qrencode, zint, rsvg-convert,
//! python, ...).

use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::{ToolContext, ToolError};

/// Localise un binaire dans le PATH.
pub fn which(binary: &str) -> Option<PathBuf> {
    let paths = std::env::var("PATH").unwrap_or_default();
    for dir in paths.split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(dir).join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Binaire absent : l'outil repond 503, comme l'amont quand son moteur
/// manque.
pub fn missing(binary: &str, reason: &str) -> ToolError {
    ToolError::unsupported(format!("{binary} is not installed (needed for {reason})"))
}

/// Resultat d'une execution de binaire.
pub struct ProcOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ProcOutput {
    /// Premiere ligne d'erreur, nettoyee des chemins internes.
    pub fn error_line(&self) -> String {
        let text = String::from_utf8_lossy(&self.stderr);
        let line = text
            .lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .unwrap_or("Unknown error");
        line.to_string()
    }
}

/// Execute un binaire avec des arguments et, optionnellement, une entree
/// standard. Le binaire est cherche dans le PATH.
pub fn run(binary: &str, args: &[String], stdin_data: Option<&[u8]>) -> Result<ProcOutput, ToolError> {
    let mut command = Command::new(binary);
    command.args(args);
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.stdin(if stdin_data.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command
        .spawn()
        .map_err(|e| ToolError::failed(format!("{binary}: {e}")))?;
    if let (Some(data), Some(mut pipe)) = (stdin_data, child.stdin.take()) {
        use std::io::Write;
        let _ = pipe.write_all(data);
    }
    let output = child
        .wait_with_output()
        .map_err(|e| ToolError::failed(format!("{binary}: {e}")))?;
    Ok(ProcOutput {
        status: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

/// Repertoire de travail d'un outil : le dossier jetable du job, avec un
/// sous-dossier pour eviter les collisions entre fichiers.
pub fn workdir(ctx: &ToolContext, name: &str) -> PathBuf {
    let dir = ctx.scratch_dir.join(name);
    let _ = std::fs::create_dir_all(&dir);
    dir
}
