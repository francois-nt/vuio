//! Exercise configured root folders through the UPnP ContentDirectory handler.

mod common;

use axum::{
    body::to_bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use std::{path::Path, sync::Arc};
use vuio_core::{
    config::AppConfig,
    database::{MediaFile, MediaRepository},
    state::AppState,
    web::soap::content_directory_control,
};

fn configure(state: &AppState, entries: &str) {
    let defaults = toml::to_string(&*state.config).unwrap();
    let mut defaults = defaults.parse::<toml_edit::DocumentMut>().unwrap();
    defaults.remove("upnp");
    let config = toml::from_str::<AppConfig>(&format!("{defaults}\n{entries}")).unwrap();
    state.live_config.store(Arc::new(config));
}

async fn soap(state: &AppState, action: &str, args: &str) -> (StatusCode, String) {
    let body = format!(
        r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
        <s:Body><u:{action} xmlns:u="urn:schemas-upnp-org:service:ContentDirectory:1">
        {args}</u:{action}></s:Body></s:Envelope>"#
    );
    let response = content_directory_control(State(state.clone()), HeaderMap::new(), body).await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let xml = String::from_utf8(body.to_vec()).unwrap();
    (
        status,
        xml.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\""),
    )
}

async fn browse(
    state: &AppState,
    id: &str,
    flag: &str,
    start: u32,
    count: u32,
    sort: &str,
) -> String {
    let args = format!(
        "<ObjectID>{id}</ObjectID><BrowseFlag>{flag}</BrowseFlag><Filter>*</Filter>
        <StartingIndex>{start}</StartingIndex><RequestedCount>{count}</RequestedCount>
        <SortCriteria>{sort}</SortCriteria>"
    );
    let (status, xml) = soap(state, "Browse", &args).await;
    assert_eq!(status, StatusCode::OK, "{xml}");
    xml
}

async fn children(state: &AppState, id: &str) -> String {
    browse(state, id, "BrowseDirectChildren", 0, 0, "").await
}

async fn metadata(state: &AppState, id: &str) -> String {
    browse(state, id, "BrowseMetadata", 0, 0, "").await
}

fn ids(xml: &str) -> Vec<&str> {
    xml.split_once("<DIDL-Lite")
        .unwrap()
        .1
        .split(" id=\"")
        .skip(1)
        .map(|part| part.split('"').next().unwrap())
        .collect()
}

fn assert_counts(xml: &str, returned: usize, total: usize) {
    assert!(
        xml.contains(&format!("<NumberReturned>{returned}</NumberReturned>")),
        "{xml}"
    );
    assert!(
        xml.contains(&format!("<TotalMatches>{total}</TotalMatches>")),
        "{xml}"
    );
}

async fn add_file(state: &AppState, path: &Path, mime: &str, title: &str) -> String {
    let mut file = MediaFile::new(path.to_owned(), 42, mime.to_owned());
    file.title = Some(title.to_owned());
    state
        .database
        .store_media_file(&file)
        .await
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn default_selection_and_renaming_keep_category_ids() {
    let temp = tempfile::tempdir().unwrap();
    let state = common::state_over(temp.path(), temp.path()).await;
    let default = children(&state, "0").await;
    assert_eq!(ids(&default), ["video", "audio", "image", "radio"]);
    for title in ["Video", "Music", "Pictures", "Radio"] {
        assert!(default.contains(&format!("<dc:title>{title}</dc:title>")));
    }
    assert!(metadata(&state, "0").await.contains("childCount=\"4\""));

    configure(&state, "[upnp]\nroot_folders = []");
    assert_eq!(children(&state, "0").await, default);
    configure(&state, "[[upnp.root_folders]]\ntype = 'video'");
    let selected = children(&state, "0").await;
    assert_eq!(ids(&selected), ["video"]);
    assert!(selected.contains("<dc:title>Video</dc:title>"));
    assert!(selected.contains("childCount=\"0\""));
    assert!(metadata(&state, "video").await.contains("childCount=\"0\""));
    assert!(metadata(&state, "0").await.contains("childCount=\"1\""));

    configure(
        &state,
        "[[upnp.root_folders]]\ntype = 'video'\nname = 'Films'",
    );
    for xml in [children(&state, "0").await, metadata(&state, "video").await] {
        assert_eq!(ids(&xml), ["video"]);
        assert!(xml.contains("<dc:title>Films</dc:title>"));
    }
    let (_, feature_list) = soap(&state, "X_GetFeatureList", "").await;
    assert!(feature_list.contains(r#"id="V""#));
    assert!(!feature_list.contains(r#"id="A""#));
    assert!(!feature_list.contains(r#"id="I""#));
    assert_eq!(
        soap(&state, "Search", "").await.0,
        StatusCode::NOT_IMPLEMENTED
    );
}

#[tokio::test]
async fn flattening_uses_one_page_and_preserves_ordinary_browse() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("library");
    let folder = root.join("Z Films");
    std::fs::create_dir_all(&folder).unwrap();
    let state = common::state_over(temp.path(), &root).await;
    let station = add_file(&state, &root.join("station"), "audio/radio", "B Radio").await;
    let film = add_file(&state, &root.join("clip.mp4"), "video/mp4", "A Film").await;
    let nested = add_file(&state, &folder.join("inside.mp4"), "video/mp4", "Behind").await;
    let picture = add_file(&state, &folder.join("picture.jpg"), "image/jpeg", "Picture").await;
    assert_eq!(station, "1");
    assert_eq!(film, "2");
    let video_before = children(&state, "video").await;
    let image_before = children(&state, "image").await;
    let folder_id = "video/Z Films";
    let picture_folder_id = "image/Z Films";
    assert_eq!(ids(&video_before), [folder_id, film.as_str()]);
    assert_eq!(ids(&image_before), [picture_folder_id]);

    configure(
        &state,
        r#"
        [[upnp.root_folders]]
        type = "image"
        flatten = true
        [[upnp.root_folders]]
        type = "video"
        name = " "
        flatten = true
        [[upnp.root_folders]]
        type = "radio"
        flatten = true
        [[upnp.root_folders]]
        type = "audio"
    "#,
    );
    let all = children(&state, "0").await;
    assert_eq!(
        ids(&all),
        [picture_folder_id, folder_id, &film, &station, "audio"]
    );
    assert_counts(&all, 5, 5);
    assert!(metadata(&state, "0").await.contains("childCount=\"5\""));
    assert_eq!(children(&state, "video").await, video_before);
    assert_eq!(ids(&children(&state, folder_id).await), [nested.as_str()]);
    assert_eq!(
        ids(&children(&state, picture_folder_id).await),
        [picture.as_str()]
    );
    for id in [folder_id, picture_folder_id, &film, &station] {
        let xml = metadata(&state, id).await;
        assert_eq!(ids(&xml), [id]);
        assert!(xml.contains("parentID=\"0\""), "{xml}");
        assert_counts(&xml, 1, 1);
        if id.contains('/') {
            assert!(xml.contains("childCount=\"1\""), "{xml}");
        } else {
            assert!(xml.contains("<item "), "{xml}");
        }
    }
    let page = browse(&state, "0", "BrowseDirectChildren", 2, 2, "").await;
    assert_eq!(ids(&page), [&film, &station]);
    assert_counts(&page, 2, 5);
    let after_end = browse(&state, "0", "BrowseDirectChildren", 7, 1, "").await;
    assert_counts(&after_end, 0, 5);
    let sorted = browse(&state, "0", "BrowseDirectChildren", 0, 2, "+dc:title").await;
    assert_eq!(ids(&sorted), [&film, &station]);
    let sorted = browse(&state, "0", "BrowseDirectChildren", 2, 2, "-dc:title").await;
    assert_eq!(ids(&sorted), ["audio", &station]);

    configure(
        &state,
        r#"
        [[upnp.root_folders]]
        type = "video"
        flatten = true
        [[upnp.root_folders]]
        type = "radio"
    "#,
    );
    let radio = children(&state, "0").await;
    assert_eq!(ids(&radio), [folder_id, &film, "radio"]);
    assert_eq!(ids(&children(&state, "radio").await), [station.as_str()]);
}

#[tokio::test]
async fn flattening_music_promotes_only_categories() {
    let temp = tempfile::tempdir().unwrap();
    let state = common::state_over(temp.path(), temp.path()).await;
    let original = children(&state, "audio").await;
    configure(
        &state,
        "[[upnp.root_folders]]\ntype = 'audio'\nflatten = true",
    );
    let flattened = children(&state, "0").await;
    assert_eq!(ids(&flattened), ids(&original));
    for id in ids(&flattened) {
        let xml = metadata(&state, id).await;
        assert!(xml.contains("parentID=\"0\""), "{xml}");
        assert!(xml.contains("childCount=\"0\""), "{xml}");
        assert_counts(&children(&state, id).await, 0, 0);
    }

    configure(
        &state,
        "[[upnp.root_folders]]\ntype = 'radio'\nflatten = true",
    );
    assert_counts(&children(&state, "0").await, 0, 0);
    assert!(metadata(&state, "0").await.contains("childCount=\"0\""));
}

#[tokio::test]
async fn flattening_multiple_libraries_promotes_the_virtual_folders() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().canonicalize().unwrap().join("first");
    let second = first.with_file_name("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let state = common::state_over(temp.path(), &first).await;
    let mut second_library = state.media_directories.read().await[0].clone();
    second_library.path = second.to_string_lossy().into_owned();
    state.media_directories.write().await.push(second_library);
    state.unavailable_roots.write().await.insert(second.clone());
    let clip = add_file(&state, &first.join("clip.mp4"), "video/mp4", "Film").await;

    configure(
        &state,
        "[[upnp.root_folders]]\ntype = 'video'\nflatten = true",
    );
    assert_eq!(ids(&children(&state, "0").await), ["video/d0"]);
    assert_eq!(ids(&children(&state, "video/d0").await), [clip.as_str()]);
    state.unavailable_roots.write().await.remove(&second);

    let xml = children(&state, "0").await;
    assert_eq!(ids(&xml), ["video/d0", "video/d1"]);
    assert_counts(&xml, 2, 2);
    assert!(
        xml.contains(r#"id="video/d1" parentID="0" restricted="1" searchable="0" childCount="0""#)
    );
    let xml = metadata(&state, "video/d1").await;
    assert!(xml.contains("parentID=\"0\""), "{xml}");
    assert!(xml.contains("childCount=\"0\""), "{xml}");
}
