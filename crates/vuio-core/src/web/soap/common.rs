use super::*;
use crate::config::MonitoredDirectoryConfig;
use crate::web::object_id::FolderPath;

/// The folder on disk that the path of a folder id names (the part after
/// `video/`, `image/` or `audio/folders/`), or `None` if no listing could have
/// minted that id. A leading `d<n>` picks library `n`; see `web::object_id`.
pub(super) fn folder_on_disk<D: DatabaseManager + 'static>(
    state: &AppState<D>,
    libraries: &[crate::config::MonitoredDirectoryConfig],
    path: &str,
) -> Option<PathBuf> {
    let folder = FolderPath::parse(path, libraries.len())?;
    let root = match folder.library.and_then(|index| libraries.get(index)) {
        Some(library) => PathBuf::from(&library.path),
        None => state.current_config().get_primary_media_dir(),
    };
    Some(folder.under(root))
}

/// Return the virtual folders for the available libraries, in configuration order.
pub(super) fn visible_libraries<'a>(
    libraries: &'a [MonitoredDirectoryConfig],
    unavailable: &'a std::collections::HashSet<PathBuf>,
) -> impl Iterator<Item = (String, String)> + 'a {
    libraries.iter().enumerate().filter_map(|(index, library)| {
        let path = std::path::Path::new(&library.path);
        if !path.is_dir() || unavailable.contains(path) {
            return None;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| library.path.clone());
        Some((format!("d{index}"), name))
    })
}

/// Resolve an available folder as its path in the media index.
///
/// Configured/removable roots are hidden while unavailable; the watcher
/// recovery loop rescans and republishes them when they return.
pub(super) fn indexed_folder<D: DatabaseManager + 'static>(
    state: &AppState<D>,
    libraries: &[MonitoredDirectoryConfig],
    unavailable: &std::collections::HashSet<PathBuf>,
    path: &str,
) -> Option<String> {
    let path = folder_on_disk(state, libraries, path)?;
    if !path.is_dir() || unavailable.iter().any(|root| path.starts_with(root)) {
        return None;
    }
    let canonical = match state.filesystem_manager.get_canonical_path(&path) {
        Ok(canonical) => PathBuf::from(canonical),
        Err(error) => {
            warn!("Failed to get canonical path for browse request '{}': {}, using basic normalization", path.display(), error);
            state.web_metrics.record_error();
            state.filesystem_manager.normalize_path(&path)
        }
    };
    Some(canonical.to_string_lossy().into_owned())
}

/// What a folder id's path calls the folder: its decoded name, or for a bare
/// `d<n>` the library's own folder name, as the listing of libraries shows it.
pub(super) fn folder_title(
    libraries: &[crate::config::MonitoredDirectoryConfig],
    path: &str,
) -> Option<String> {
    let folder = FolderPath::parse(path, libraries.len())?;
    folder.name().or_else(|| {
        let library = libraries.get(folder.library?)?;
        Some(
            std::path::Path::new(&library.path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| library.path.clone()),
        )
    })
}

pub(super) fn build_soap_response(action: &str, service_type: &str, content: &str) -> Response {
    let mut xml =
        String::with_capacity(300 + action.len() * 2 + service_type.len() + content.len());
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str("<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\n");
    xml.push_str("    <s:Body>\n");
    xml.push_str("        <u:");
    xml.push_str(action);
    xml.push_str("Response xmlns:u=\"");
    xml.push_str(service_type);
    xml.push_str("\">\n");
    xml.push_str("            ");
    xml.push_str(content);
    xml.push('\n');
    xml.push_str("        </u:");
    xml.push_str(action);
    xml.push_str("Response>\n");
    xml.push_str("    </s:Body>\n");
    xml.push_str("</s:Envelope>");

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/xml; charset=utf-8"),
            (header::HeaderName::from_static("ext"), ""),
        ],
        xml,
    )
        .into_response()
}
