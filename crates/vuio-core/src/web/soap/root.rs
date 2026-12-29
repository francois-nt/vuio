//! Compose the configured UPnP root from the existing category listings.

use super::*;
use crate::{
    config::{UpnpRootFolder, UpnpRootKind},
    database::{MediaFileQuery, MediaFileView},
    web::xml::{
        didl_display_title, directory_spec, generate_didl_browse_response, write_container,
        write_media_view, BrowseRenderContext, ContainerSpec,
    },
};
use anyhow::Result;
use axum::body::Bytes;
use std::path::Path;

/// One contiguous part of the root in its default order.
enum Source {
    Containers(Vec<ContainerSpec>),
    Folders(UpnpRootKind, String, &'static str),
    Files(MediaFileQuery),
}

enum Entry<F> {
    Container(ContainerSpec),
    File(F),
}

impl Source {
    /// Visit a range and return the size of this source. With a zero limit,
    /// indexed sources evaluate only their count queries.
    fn visit<S: DatabaseReadSession>(
        &self,
        session: &mut S,
        offset: usize,
        limit: usize,
        mut visit: impl for<'a> FnMut(Entry<S::File<'a>>) -> Result<()>,
    ) -> Result<usize> {
        Ok(match self {
            Self::Containers(entries) => {
                for spec in entries.iter().skip(offset).take(limit) {
                    visit(Entry::Container(spec.clone()))?;
                }
                entries.len()
            }
            Self::Folders(kind, path, mime) => {
                session
                    .visit_direct_subdirectories(path, Some(mime), offset, limit, |dir| {
                        visit(Entry::Container(directory_spec(kind.id(), &dir)))
                    })?
                    .matched
            }
            Self::Files(query) => {
                session
                    .visit_files(query, offset, limit, |file| visit(Entry::File(file)))?
                    .matched
            }
        })
    }
}

/// The indexed stations listed by Radio.
pub(super) fn radio_query() -> MediaFileQuery {
    MediaFileQuery::Filtered {
        after_id: None,
        mime_family: Some("audio/radio".to_owned()),
        text: None,
    }
}

impl UpnpRootKind {
    /// MIME family for a category that directly browses the filesystem.
    fn folder_mime(self) -> Option<&'static str> {
        match self {
            Self::Video => Some("video/"),
            Self::Image => Some("image/"),
            _ => None,
        }
    }
}

/// Count a promoted music node with the same query it uses when opened.
async fn music_count<D: DatabaseManager + 'static>(
    node: &MusicNode,
    state: &AppState<D>,
) -> Result<usize> {
    if let Some(query) = node.track_query() {
        state
            .database
            .clone()
            .read(move |session| Source::Files(query).visit(session, 0, 0, |_| Ok(())))
            .await
    } else if let MusicNode::Folders(path) = node {
        Ok(count_media_folder_children(state, "audio/", path).await)
    } else {
        Ok(child_containers(node, state).await?.len())
    }
}

/// Prepare the direct children of an existing category. Compute the counts
/// inside virtual children only when they will appear in the response.
async fn category<D: DatabaseManager + 'static>(
    kind: UpnpRootKind,
    state: &AppState<D>,
    details: bool,
) -> Result<Vec<Source>> {
    match kind {
        UpnpRootKind::Radio => Ok(vec![Source::Files(radio_query())]),
        UpnpRootKind::Audio => {
            let mut entries = child_containers(&MusicNode::Root, state).await?;
            if details {
                for (entry, node) in entries.iter_mut().zip(root_children()) {
                    entry.child_count = music_count(&node, state).await?;
                }
            }
            Ok(vec![Source::Containers(entries)])
        }
        kind => {
            let mime = kind.folder_mime().expect("filesystem category");
            let libraries = state.media_directories.read().await.clone();
            let unavailable = state.unavailable_roots.read().await.clone();
            if libraries.len() > 1 {
                let mut entries = Vec::new();
                for (path, title) in visible_libraries(&libraries, &unavailable) {
                    let mut spec = ContainerSpec::folder(format!("{}/{path}", kind.id()), title);
                    if details {
                        spec.child_count = count_media_folder_children(state, mime, &path).await;
                    }
                    entries.push(spec);
                }
                return Ok(vec![Source::Containers(entries)]);
            }
            let Some(path) = indexed_folder(state, &libraries, &unavailable, "") else {
                return Ok(Vec::new());
            };
            Ok(vec![
                Source::Folders(kind, path.clone(), mime),
                Source::Files(MediaFileQuery::Directory {
                    path,
                    mime_family: Some(mime.into()),
                }),
            ])
        }
    }
}

/// Count a set of sources with no media rows loaded.
async fn count<D: DatabaseManager + 'static>(
    sources: Vec<Source>,
    state: &AppState<D>,
) -> Result<usize> {
    state
        .database
        .clone()
        .read(move |session| {
            sources.iter().try_fold(0, |total, source| {
                Ok(total + source.visit(session, 0, 0, |_| Ok(()))?)
            })
        })
        .await
}

async fn sources<D: DatabaseManager + 'static>(
    folders: &[UpnpRootFolder],
    state: &AppState<D>,
    details: bool,
) -> Result<Vec<Source>> {
    let mut sources = Vec::new();
    for folder in folders {
        if folder.flatten {
            sources.extend(category(folder.kind, state, details).await?);
        } else {
            let mut spec = category_spec(folder);
            if details {
                spec.child_count = count(category(folder.kind, state, false).await?, state).await?;
            }
            sources.push(Source::Containers(vec![spec]));
        }
    }
    Ok(sources)
}

fn category_spec(folder: &UpnpRootFolder) -> ContainerSpec {
    let kind = folder.kind;
    ContainerSpec::folder(kind.id(), folder.name.as_deref().unwrap_or(kind.title()))
}

/// Read a page from the combined root while preserving each source's object IDs.
pub(super) async fn browse<D: DatabaseManager + 'static>(
    params: &BrowseParams,
    folders: &[UpnpRootFolder],
    state: &AppState<D>,
) -> Result<Bytes> {
    let sources = sources(folders, state, true).await?;
    let context = render_context(state).await;
    let mut offset = params.starting_index as usize;
    let limit = browse_page_limit(params);
    let sort = params.title_sort;
    state
        .database
        .clone()
        .read(move |session| {
            generate_didl_browse_response(&context, limit.min(32), |out| {
                if let Some(sort) = sort {
                    let page = offset..offset.saturating_add(limit);
                    return sorted_page(session, sources, page, sort, &context, out);
                }
                let (mut total, mut rows) = (0, 0);
                for source in sources {
                    let size = source.visit(session, offset, limit - rows, |entry| {
                        write_entry(out, entry, &context)?;
                        rows += 1;
                        Ok(())
                    })?;
                    total += size;
                    offset = offset.saturating_sub(size);
                }
                Ok((rows, total))
            })
        })
        .await
}

/// Sort the root's titles and IDs, then read the media records for just the page.
fn sorted_page(
    session: &mut impl DatabaseReadSession,
    sources: Vec<Source>,
    page: std::ops::Range<usize>,
    sort: TitleSort,
    context: &BrowseRenderContext,
    out: &mut impl std::fmt::Write,
) -> Result<(usize, usize)> {
    let mut keys = Vec::new();
    let mut total = 0;
    for source in sources {
        total += source.visit(session, 0, i64::MAX as usize, |entry| {
            match entry {
                Entry::Container(spec) => keys.push((spec.title.clone(), Entry::Container(spec))),
                Entry::File(file) => {
                    if let Some(id) = file.id() {
                        keys.push((
                            didl_display_title(file.title(), file.filename(), context.client),
                            Entry::File(id),
                        ));
                    }
                }
            }
            Ok(())
        })?;
    }
    keys.sort_by(|(left, _), (right, _)| match sort {
        TitleSort::Ascending => crate::natural_cmp(left, right),
        TitleSort::Descending => crate::natural_cmp(right, left),
    });
    let mut rows = 0;
    for (_, entry) in keys.into_iter().skip(page.start).take(page.len()) {
        match entry {
            Entry::Container(spec) => {
                write_entry::<crate::database::MediaFile>(out, Entry::Container(spec), context)?;
                rows += 1;
            }
            Entry::File(id) => {
                rows += session.visit_files_page(&MediaFileQuery::Id(id), 0, 1, |file| {
                    write_entry(out, Entry::File(file), context)
                })?;
            }
        }
    }
    Ok((rows, total))
}

fn write_entry<F: MediaFileView>(
    out: &mut impl std::fmt::Write,
    entry: Entry<F>,
    context: &BrowseRenderContext,
) -> Result<()> {
    match entry {
        Entry::Container(spec) => write_container(
            out,
            &spec,
            "0",
            context.client,
            &context.server_ip,
            context.server_port,
        )?,
        Entry::File(file) => write_media_view(out, "0", &file, context)?,
    }
    Ok(())
}

/// Resolve the root or a kept category using the same sources as Browse.
pub(super) async fn metadata<D: DatabaseManager + 'static>(
    id: &str,
    folders: &[UpnpRootFolder],
    state: &AppState<D>,
) -> Result<Option<ContainerSpec>> {
    if id == "0" {
        let children = count(sources(folders, state, false).await?, state).await?;
        return Ok(Some(
            ContainerSpec::folder(id, state.current_config().server.name.clone())
                .with_child_count(children),
        ));
    }
    if let Some(folder) = folders
        .iter()
        .find(|folder| !folder.flatten && folder.kind.id() == id)
    {
        let children = count(category(folder.kind, state, false).await?, state).await?;
        return Ok(Some(category_spec(folder).with_child_count(children)));
    }
    Ok(None)
}

/// Determine whether the original parent was flattened and give the promoted
/// container its real count, including empty virtual folders.
pub(super) async fn promoted_count<D: DatabaseManager + 'static>(
    id: &str,
    parent: &str,
    folders: &[UpnpRootFolder],
    state: &AppState<D>,
) -> Result<Option<usize>> {
    let Some(folder) = folders
        .iter()
        .find(|folder| folder.flatten && folder.kind.id() == parent)
    else {
        return Ok(None);
    };
    if folder.kind == UpnpRootKind::Audio {
        return match root_children()
            .into_iter()
            .find(|node| node.object_id() == id)
        {
            Some(node) => Ok(Some(music_count(&node, state).await?)),
            None => Ok(None),
        };
    }
    let Some((_, child)) = id.split_once('/') else {
        return Ok(None);
    };
    for source in category(folder.kind, state, false).await? {
        match source {
            Source::Containers(entries) if entries.iter().any(|entry| entry.id == id) => {
                let mime = folder.kind.folder_mime().expect("filesystem category");
                return Ok(Some(count_media_folder_children(state, mime, child).await));
            }
            Source::Folders(_, _, mime)
                if crate::web::object_id::encode_folder_segment(
                    &crate::web::object_id::decode_segment(child),
                ) == child =>
            {
                let count = count_media_folder_children(state, mime, child).await;
                return Ok((count > 0).then_some(count));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Look for an item among direct root children before resolving Samsung aliases.
pub(super) async fn file_metadata<D: DatabaseManager + 'static>(
    id: i64,
    folders: &[UpnpRootFolder],
    state: &AppState<D>,
) -> Result<Option<Bytes>> {
    let Some(file) = state.database.get_file_by_id(id).await? else {
        return Ok(None);
    };
    for folder in folders.iter().filter(|folder| folder.flatten) {
        for source in category(folder.kind, state, false).await? {
            let visible = match source {
                Source::Files(MediaFileQuery::Directory {
                    path,
                    mime_family: Some(mime),
                }) => {
                    file.mime_type.starts_with(&mime)
                        && file.path.parent() == Some(Path::new(&path))
                }
                Source::Files(MediaFileQuery::Filtered { .. }) => {
                    file.mime_type.starts_with("audio/radio")
                }
                _ => false,
            };
            if visible {
                let context = render_context(state).await;
                return generate_didl_browse_response(&context, 1, |out| {
                    write_media_view(out, "0", &file, &context)?;
                    Ok((1, 1))
                })
                .map(Some);
            }
        }
    }
    Ok(None)
}

pub(super) fn failed(error: anyhow::Error) -> Response {
    error!(%error, "Configured UPnP root query failed");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}
