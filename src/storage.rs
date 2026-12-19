//! Stockage des fichiers sur disque.
//!
//! L'amont garde les fichiers dans /data/files et les sert par
//! /api/v1/download/<jobId>/<nom>. Le port Rust garde la meme organisation,
//! ce qui rend la bascule reversible.

use std::path::{Path, PathBuf};

/// Racine de stockage des fichiers utilisateur et des sorties de jobs.
#[derive(Clone, Debug)]
pub struct Storage {
    root: PathBuf,
}

impl Storage {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Repertoire des sorties d'un job.
    pub fn job_dir(&self, job_id: &str) -> PathBuf {
        self.root.join(job_id)
    }

    /// Ecrit une sortie de job et renvoie son chemin.
    pub fn write_job_output(
        &self,
        job_id: &str,
        filename: &str,
        data: &[u8],
    ) -> std::io::Result<PathBuf> {
        let dir = self.job_dir(job_id);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(filename);
        std::fs::write(&path, data)?;
        Ok(path)
    }

    /// Lit une sortie de job.
    pub fn read_job_output(&self, job_id: &str, filename: &str) -> std::io::Result<Vec<u8>> {
        let path = self.job_dir(job_id).join(filename);
        std::fs::read(path)
    }

    /// Chemin d'un fichier stocke.
    pub fn path_of(&self, stored_name: &str) -> PathBuf {
        self.root.join(stored_name)
    }

    /// Racine du stockage.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Supprime un fichier de la bibliotheque.
    pub fn delete_library_file(&self, stored_name: Option<&str>) -> std::io::Result<()> {
        let Some(name) = stored_name.filter(|name| !name.is_empty()) else {
            return Ok(());
        };
        match std::fs::remove_file(self.path_of(name)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

impl Storage {
    /// Ecrit un fichier d'entree de job et renvoie son chemin.
    pub fn write_input(
        &self,
        job_id: &str,
        filename: &str,
        data: &[u8],
    ) -> std::io::Result<PathBuf> {
        let dir = self.job_dir(job_id).join("input");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(filename);
        std::fs::write(&path, data)?;
        Ok(path)
    }
}
