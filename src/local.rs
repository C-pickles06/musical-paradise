use gtk4::glib;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::prelude::Accessor;
use lofty::probe::Probe;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct LocalTrack {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: Option<u64>,
    /// Carátula incrustada en bytes (JPEG/PNG) si el archivo la trae
    pub cover_bytes: Option<Vec<u8>>,
}

impl LocalTrack {
    /// Genera la URI lista para pasar a playbin (ej. file:///home/usuario/Music/cancion.mp3)
    pub fn gstreamer_uri(&self) -> Result<String, String> {
        glib::filename_to_uri(&self.path, None)
            .map(|g| g.to_string())
            .map_err(|e| format!("No se pudo convertir ruta a URI: {e}"))
    }
}

const SUPPORTED_EXTENSIONS: &[&str] = &["mp3", "flac", "ogg", "opus", "m4a", "wav", "aac", "mp4", "mkv", "mov", "webm"];

/// Escanea una carpeta de forma recursiva y devuelve las canciones encontradas
pub fn scan_music_folder(dir: &Path) -> Vec<LocalTrack> {
    let mut tracks = Vec::new();

    for entry in WalkDir::new(dir)
        .follow_links(true)
        .into_iter()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let is_audio = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|ext| SUPPORTED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
            .unwrap_or(false);

        if is_audio {
            tracks.push(read_metadata(path));
        }
    }

    // Ordenar alfabéticamente por título
    tracks.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    tracks
}

/// Lee los tags de un archivo; si no tiene o falla, usa el nombre del archivo como fallback
fn read_metadata(path: &Path) -> LocalTrack {
    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Desconocido")
        .to_string();

    let mut track = LocalTrack {
        path: path.to_path_buf(),
        title: fallback_title,
        artist: "Artista desconocido".to_string(),
        album: "Álbum desconocido".to_string(),
        duration_secs: None,
        cover_bytes: None,
    };

    if let Ok(tagged_file) = Probe::open(path).and_then(|p| p.read()) {
        // Duración (siempre útil para la barra de progreso)
        let props = tagged_file.properties();
        let secs = props.duration().as_secs();
        if secs > 0 {
            track.duration_secs = Some(secs);
        }

        // Prioriza el tag principal (ID3v2, VorbisComment, etc.)
        if let Some(tag) = tagged_file.primary_tag().or_else(|| tagged_file.first_tag()) {
            if let Some(t) = tag.title() {
                let s = t.trim();
                if !s.is_empty() {
                    track.title = s.to_string();
                }
            }
            if let Some(a) = tag.artist() {
                let s = a.trim();
                if !s.is_empty() {
                    track.artist = s.to_string();
                }
            }
            if let Some(al) = tag.album() {
                let s = al.trim();
                if !s.is_empty() {
                    track.album = s.to_string();
                }
            }
            if let Some(pic) = tag.pictures().first() {
                track.cover_bytes = Some(pic.data().to_vec());
            }
        }
    }

    track
}

/// Obtiene la carpeta Música del sistema
/// Busca primero ~/Música (Linux Mint/español), luego ~/Music (estándar), luego XDG_MUSIC_DIR
pub fn default_music_dir() -> Option<PathBuf> {
    // Primero intentar ~/Música (locale español/Linux Mint)
    let spanish_dir = dirs::home_dir().map(|h| h.join("Música"));
    if spanish_dir.as_ref().map_or(false, |p| p.exists()) {
        return spanish_dir;
    }
    // Luego intentar ~/Music (estándar XDG)
    let music_dir = dirs::audio_dir();
    if music_dir.as_ref().map_or(false, |p| p.exists()) {
        return music_dir;
    }
    // Fallback a HOME/Music
    dirs::home_dir().map(|h| h.join("Music"))
}