use std::path::Path;

#[cfg(feature = "custom-device-icon")]
use std::{
    fs::{self, File},
    io::{Cursor, Read},
};

#[cfg(feature = "custom-device-icon")]
use anyhow::{ensure, Result};
use axum::{extract::State, http::header, response::IntoResponse};
use bytes::Bytes;

use crate::{database::DatabaseManager, state::AppState};

pub(crate) const PATH: &str = "/logo.png";
pub(crate) const CONTENT_TYPE: &str = "image/png";

const DEFAULT_ICON: DeviceIcon = DeviceIcon {
    bytes: Bytes::from_static(include_bytes!("../../assets/logo.png")),
    width: 1254,
    height: 1254,
    depth: 32,
};

/// The published PNG and the image attributes advertised in the UPnP description.
#[derive(Clone)]
pub(crate) struct DeviceIcon {
    bytes: Bytes,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: usize,
}

impl DeviceIcon {
    /// Loads the configured PNG once and falls back to the built-in logo on error.
    #[cfg(feature = "custom-device-icon")]
    pub(crate) fn load(config_directory: &Path, icon_path: Option<&str>) -> Self {
        let Some(icon_path) = icon_path else {
            return DEFAULT_ICON;
        };
        let path = config_directory.join(icon_path);
        match Self::read_png(&path) {
            Ok(icon) => icon,
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "Could not load server.icon_path, using the built-in logo"
                );
                DEFAULT_ICON
            }
        }
    }

    /// Returns the built-in logo when custom icon support is disabled.
    #[cfg(not(feature = "custom-device-icon"))]
    pub(crate) fn load(_: &Path, _: Option<&str>) -> Self {
        DEFAULT_ICON
    }

    /// Validates the PNG before publishing the original bytes and their metadata.
    #[cfg(feature = "custom-device-icon")]
    fn read_png(path: &Path) -> Result<Self> {
        ensure!(fs::metadata(path)?.is_file(), "icon is not a regular file");
        let max_bytes = png::Limits::default().bytes;
        let mut bytes = Vec::new();
        File::open(path)?
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= max_bytes,
            "PNG exceeds the decoder's memory limit"
        );

        let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info()?;
        let info = reader.info();
        let (width, height) = (info.width, info.height);
        let depth = info.color_type.samples() * usize::from(info.bit_depth as u8);
        while reader.next_interlaced_row()?.is_some() {}
        reader.finish()?;

        Ok(Self {
            bytes: Bytes::from(bytes),
            width,
            height,
            depth,
        })
    }
}

/// Serves the published icon to UPnP clients.
pub(crate) async fn serve<D: DatabaseManager>(
    State(state): State<AppState<D>>,
) -> impl IntoResponse {
    let (_, icon) = state.live_config.load_with_icon();
    ([(header::CONTENT_TYPE, CONTENT_TYPE)], icon.bytes)
}
