mod common;

#[cfg(feature = "custom-device-icon")]
use std::{io::Cursor, path::Path, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use tower::ServiceExt;
use vuio_core::web::{create_router, Surface};
#[cfg(feature = "custom-device-icon")]
use vuio_core::{config::AppConfig, state::LiveConfig};

const DEFAULT_LOGO: &[u8] = include_bytes!("../assets/logo.png");

/// Checks that the UPnP description advertises the expected PNG and its actual metadata.
async fn assert_advertised_icon(router: &Router, bytes: &[u8]) {
    #[cfg(feature = "custom-device-icon")]
    let (width, height, depth) = {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        let info = decoder.read_header_info().unwrap();
        let depth = info.color_type.samples() * usize::from(info.bit_depth as u8);
        (info.width, info.height, depth)
    };
    #[cfg(not(feature = "custom-device-icon"))]
    let (width, height, depth) = (1254, 1254, 32);

    let request = Request::get("/description.xml")
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let xml = std::str::from_utf8(&body).unwrap();
    let (_, icon_list) = xml.split_once("<iconList>").unwrap();
    let (icon_list, _) = icon_list.split_once("</iconList>").unwrap();
    assert!(icon_list.contains("<mimetype>image/png</mimetype>"));
    assert!(icon_list.contains(&format!("<width>{width}</width>")));
    assert!(icon_list.contains(&format!("<height>{height}</height>")));
    assert!(icon_list.contains(&format!("<depth>{depth}</depth>")));

    let (_, url) = icon_list.split_once("<url>").unwrap();
    let (url, _) = url.split_once("</url>").unwrap();
    assert_eq!(url, "/logo.png");
    let request = Request::get(url).body(Body::empty()).unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        bytes
    );
}

/// Writes a small RGB PNG for the override tests.
#[cfg(feature = "custom-device-icon")]
fn write_icon(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 3);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[255; 18]).unwrap();
    writer.finish().unwrap();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

#[tokio::test]
async fn uses_the_embedded_logo_when_no_icon_is_configured() {
    let temp = tempfile::tempdir().unwrap();
    let state = common::state_over(temp.path(), temp.path()).await;
    let router = create_router(state, Surface::Primary);
    assert_advertised_icon(&router, DEFAULT_LOGO).await;
}

#[cfg(feature = "custom-device-icon")]
#[tokio::test]
async fn loads_custom_icons_and_falls_back_when_an_override_cannot_be_loaded() {
    let temp = tempfile::tempdir().unwrap();
    let mut state = common::state_over(temp.path(), temp.path()).await;
    let config_file = temp.path().join("config.toml");
    let logo_file = temp.path().join("custom.png");
    let custom_logo = write_icon(&logo_file);

    let mut config = (*state.current_config()).clone();
    config.server.icon_path = Some(logo_file.to_str().unwrap().to_owned());
    config.save_to_file(&config_file).unwrap();
    let loaded = Arc::new(AppConfig::load_from_file(&config_file).unwrap());
    state.live_config = Arc::new(LiveConfig::for_config_file(loaded, &config_file));
    let live_config = state.live_config.clone();
    let router = create_router(state, Surface::Primary);
    assert_advertised_icon(&router, &custom_logo).await;

    config.server.icon_path = Some("missing.png".to_owned());
    live_config.store(Arc::new(config.clone()));
    assert_advertised_icon(&router, DEFAULT_LOGO).await;

    config.server.icon_path = Some("custom.png".to_owned());
    live_config.store(Arc::new(config.clone()));
    assert_advertised_icon(&router, &custom_logo).await;

    std::fs::write(&logo_file, &custom_logo[..custom_logo.len() - 12]).unwrap();
    live_config.store(Arc::new(config));
    assert_advertised_icon(&router, DEFAULT_LOGO).await;
}
