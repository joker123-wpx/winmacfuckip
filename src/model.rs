//! Shared, UI-facing data types.

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// Metadata for one file inside a transfer. `rel_path` is always relative and
/// uses `/` separators so Windows and macOS agree on the wire.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMeta {
    /// Display name (always the basename).
    pub name: String,
    /// Relative destination path. Plain files use just the file name; folder
    /// drops keep their folder as the first path component.
    pub rel_path: String,
    pub size: u64,
}

/// A file selected locally, ready to send.
#[derive(Clone, Debug)]
pub struct LocalFile {
    pub meta: FileMeta,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Macos,
    Windows,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Other
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Macos => "Mac",
            Self::Windows => "Windows",
            Self::Other => "Desktop",
        }
    }
}

/// A discovered or manually added device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub platform: Platform,
    pub addr: SocketAddr,
    pub sharing: bool,
}

/// Expand a mixed list of files and folders into individual files.
/// Hidden files (dotfiles) are skipped inside folders, but are kept when the
/// user explicitly selected the file itself. Unreadable entries are skipped.
pub fn collect_files(paths: &[PathBuf]) -> Vec<LocalFile> {
    let mut out = Vec::new();
    for path in paths {
        if path.is_file() {
            if let Ok(meta) = std::fs::metadata(path) {
                let name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "file".to_string());
                out.push(LocalFile {
                    meta: FileMeta {
                        rel_path: name.clone(),
                        name,
                        size: meta.len(),
                    },
                    path: path.clone(),
                });
            }
        } else if path.is_dir() {
            let Some(root_name) = path.file_name().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            collect_dir(path, &root_name, &mut out);
        }
    }
    out
}

fn collect_dir(dir: &Path, rel: &str, out: &mut Vec<LocalFile>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let rel_path = format!("{rel}/{name}");
        if path.is_dir() {
            collect_dir(&path, &rel_path, out);
        } else if path.is_file() {
            if let Ok(meta) = entry.metadata() {
                out.push(LocalFile {
                    meta: FileMeta {
                        name,
                        rel_path,
                        size: meta.len(),
                    },
                    path,
                });
            }
        }
    }
}

/// Human readable byte count with binary-ish units used by desktop file tools.
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let n = bytes as f64;
    if n < KB {
        format!("{bytes} B")
    } else if n < KB * KB {
        format!("{:.1} KB", n / KB)
    } else if n < KB * KB * KB {
        format!("{:.1} MB", n / (KB * KB))
    } else {
        format!("{:.2} GB", n / (KB * KB * KB))
    }
}

/// Short uppercase extension for file-type badges, or an empty string.
pub fn file_ext(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|s| s.to_string_lossy().to_uppercase())
        .filter(|s| s.len() <= 5 && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn extensions_are_short_badges() {
        assert_eq!(file_ext("Report.final.pdf"), "PDF");
        assert_eq!(file_ext("movie.MOV"), "MOV");
        assert_eq!(file_ext("README"), "");
        assert_eq!(file_ext("something.verylong"), "");
    }
}
