use std::collections::HashMap;
use std::sync::{Arc, atomic::Ordering};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, VaultRecordKind, VaultRecordMeta};
use pipit_vault::service::{LibraryEntry, LibraryOrder, LibraryPlacement};
use pipit_vault::{VaultError, VaultService};
use uuid::Uuid;

use super::LibraryPalette;
use crate::i18n::tr;
use crate::shell::{AppShell, DragPreview};
use crate::smooth_scroll::SmoothScrollExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortOrder {
    Manual,
    Updated,
    Title,
    MostUsed,
}

impl SortOrder {
    pub fn effective(self, order: &LibraryOrder) -> Self {
        if self == Self::Manual && order.ids.is_empty() {
            Self::Updated
        } else {
            self
        }
    }

    pub fn next(self, snippets: bool, has_manual: bool) -> Self {
        match self {
            Self::Updated => Self::Title,
            Self::Title if snippets => Self::MostUsed,
            Self::Title | Self::MostUsed if has_manual => Self::Manual,
            _ => Self::Updated,
        }
    }

    pub fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Manual => tr(lang, "Manual", "手动排序"),
            Self::Updated => tr(lang, "Recently updated", "最近更新"),
            Self::Title => tr(lang, "Name", "名称"),
            Self::MostUsed => tr(lang, "Recently used", "最近使用"),
        }
    }
}

pub(crate) struct LibraryTree {
    pub folders: RowOrder,
    pub items: RowOrder,
}

#[derive(Clone)]
pub(crate) struct RowOrder {
    kind: VaultRecordKind,
    epoch: u64,
    version: u64,
    displayed: Arc<[Uuid]>,
}

#[derive(Clone)]
struct LibraryDrag {
    source: LibraryEntry,
    order: RowOrder,
}

impl RowOrder {
    pub fn new<T>(
        vault: &VaultService,
        kind: VaultRecordKind,
        rows: &mut [T],
        id: impl Fn(&T) -> Uuid,
        order: &LibraryOrder,
        manual: bool,
    ) -> Self {
        if manual && !order.ids.is_empty() {
            let ranks: HashMap<_, _> = order
                .ids
                .iter()
                .enumerate()
                .map(|(i, id)| (*id, i))
                .collect();
            rows.sort_by_key(|row| ranks.get(&id(row)).copied().unwrap_or(usize::MAX));
        }
        Self {
            kind,
            epoch: vault.read_epoch().load(Ordering::Acquire),
            version: order.version,
            displayed: rows.iter().map(id).collect(),
        }
    }

    pub fn bind(
        &self,
        row: Stateful<Div>,
        meta: &VaultRecordMeta,
        parent: Option<Uuid>,
        label: String,
        cx: &mut Context<AppShell>,
    ) -> Stateful<Div> {
        let entry = LibraryEntry {
            kind: self.kind,
            id: meta.id,
            revision: meta.revision,
            parent,
        };
        let drag = LibraryDrag {
            source: entry,
            order: self.clone(),
        };
        let row = row.on_drag(drag, move |_, _, _, cx| {
            cx.new(|_| DragPreview::new(label.clone()))
        });
        if !cx.has_active_drag() {
            return row;
        }
        let palette = LibraryPalette::current(cx);
        let folder = matches!(
            self.kind,
            VaultRecordKind::NoteFolder | VaultRecordKind::SnippetFolder
        );
        let mut row = row;
        for after in [false, true] {
            let position = if after {
                LibraryPlacement::After(entry)
            } else {
                LibraryPlacement::Before(entry)
            };
            let placement = move |drag: &LibraryDrag| {
                if folder && drag.source.kind != entry.kind {
                    LibraryPlacement::Into(entry)
                } else {
                    position
                }
            };
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "library-drop-{}-{after}",
                        entry.id
                    )))
                    .absolute()
                    .left_0()
                    .right_0()
                    .h(relative(0.5))
                    .when(after, |zone| zone.bottom_0())
                    .when(!after, |zone| zone.top_0())
                    .can_drop(move |value, _, _| {
                        value
                            .downcast_ref::<LibraryDrag>()
                            .is_some_and(|drag| placement(drag).accepts(drag.source))
                    })
                    .drag_over::<LibraryDrag>(move |style, drag, _, _| {
                        if matches!(placement(drag), LibraryPlacement::Into(_)) {
                            style
                        } else if after {
                            style.border_b_2().border_color(palette.accent)
                        } else {
                            style.border_t_2().border_color(palette.accent)
                        }
                    })
                    .on_drop(cx.listener(move |shell, drag: &LibraryDrag, _, cx| {
                        shell.drop_library_row(drag, placement(drag), cx);
                    })),
            );
        }
        row.when(folder, |row| {
            row.drag_over::<LibraryDrag>(move |style, drag, _, _| {
                if LibraryPlacement::Into(entry).accepts(drag.source) {
                    style.bg(palette.soft)
                } else {
                    style
                }
            })
        })
    }

    pub fn unfiled(&self, label: Div, cx: &mut Context<AppShell>) -> Stateful<Div> {
        let palette = LibraryPalette::current(cx);
        let kind = self.kind;
        label
            .id("library-unfiled")
            .rounded(palette.style.radius_control())
            .can_drop(move |value, _, _| {
                value
                    .downcast_ref::<LibraryDrag>()
                    .is_some_and(|drag| drag.source.kind == kind)
            })
            .drag_over::<LibraryDrag>(move |style, _, _, _| {
                style.bg(palette.soft).text_color(palette.accent)
            })
            .on_drop(cx.listener(|shell, drag: &LibraryDrag, _, cx| {
                shell.drop_library_row(drag, LibraryPlacement::Unfiled, cx);
            }))
    }
}

pub(crate) fn tree_scroll(
    rows: Stateful<Div>,
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let handle = window
        .use_keyed_state((ElementId::from(key), "tree-scroll"), cx, |_, _| {
            ScrollHandle::new()
        })
        .read(cx)
        .clone();
    let bounds = handle.bounds();
    let pointer = window.mouse_position();
    if cx.has_active_drag() && bounds.contains(&pointer) {
        let edge = px(24.);
        let top = (edge - (pointer.y - bounds.top())).max(px(0.));
        let bottom = (edge - (bounds.bottom() - pointer.y)).max(px(0.));
        let offset = handle.offset();
        let y = (offset.y + (top - bottom) * 0.4).clamp(-handle.max_offset().y, px(0.));
        if y != offset.y {
            handle.set_offset(point(offset.x, y));
            window.request_animation_frame();
        }
    }
    rows.smooth_y_scroll_with(key, &handle)
}

impl AppShell {
    fn drop_library_row(
        &mut self,
        drag: &LibraryDrag,
        placement: LibraryPlacement,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() || !placement.accepts(drag.source) {
            return;
        }
        let source = drag.source;
        let parent = placement.parent();
        let order = drag.order.clone();
        let vault = self.vault.clone();
        let epoch = vault.read_epoch();
        let expected = order.epoch;
        let draft = match source.kind {
            VaultRecordKind::Note => self.notes.draft_record(),
            VaultRecordKind::Snippet => self.snippets.draft_record(),
            _ => None,
        };
        let task = cx.background_executor().spawn(async move {
            if draft.is_some_and(|(id, revision)| id == source.id && revision != source.revision) {
                return Err(VaultError::RecordChanged);
            }
            vault.move_library_entry(
                source,
                placement,
                order.displayed.to_vec(),
                order.version,
                expected,
            )
        });
        cx.spawn(async move |shell, cx| {
            let result = task.await;
            let _ = shell.update(cx, |shell, cx| {
                if shell.workspace_ui_locked() {
                    return;
                }
                let completed = result.as_ref().map_or(expected, |(_, epoch)| *epoch);
                if epoch.load(Ordering::Acquire) != completed {
                    return;
                }
                let saved = match result {
                    Ok((meta, _)) => meta,
                    Err(error) => {
                        let message = match error {
                            VaultError::RecordChanged => tr(
                                shell.lang(),
                                "The list changed. Try dragging again.",
                                "列表已更新，请重新拖动。",
                            ),
                            _ => tr(
                                shell.lang(),
                                "Could not save the new position.",
                                "无法保存新位置。",
                            ),
                        };
                        shell.show_toast(message, cx);
                        return;
                    }
                };
                match source.kind {
                    VaultRecordKind::Note | VaultRecordKind::NoteFolder => {
                        shell.finish_note_drop(source, parent, saved)
                    }
                    VaultRecordKind::Snippet | VaultRecordKind::SnippetFolder => {
                        shell.finish_snippet_drop(source, parent, saved)
                    }
                    _ => return,
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::{AppShell, Arc, Uuid, VaultRecordMeta, VaultService};
    use crate::themes::ThemeRegistry;
    use gpui_kit::test::{TestEventExt, TestWindowExt};
    use gpui_kit::{
        AppContext, Bounds, MouseButton, SharedString, TestAppContext, WindowBounds, WindowOptions,
        point, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{NoteRecord, SecretText, SessionRegistry, SettingsStore, SnippetRecord};
    use pipit_vault::{KdfParams, VaultStore};

    #[gpui_kit::test]
    fn library_drag_reorders_siblings_and_moves_items_between_groups(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(
            VaultService::open_with_options(
                VaultStore::open_in_memory().unwrap(),
                KdfParams::fast_for_test(),
                None,
            )
            .unwrap(),
        );
        vault.initialize("fixture password").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(960.), px(720.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault.clone(),
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        for notes in [false, true] {
            let folder = |name| {
                if notes {
                    vault.save_note_folder(name, None).unwrap().meta.id
                } else {
                    vault.save_snippet_folder(name, None).unwrap().meta.id
                }
            };
            let first = folder("Alpha");
            let second = folder("Beta");
            let save = |title: &str| {
                if notes {
                    vault
                        .save_note(
                            NoteRecord {
                                meta: VaultRecordMeta::new(Uuid::nil()),
                                title: title.into(),
                                folder_id: Some(first),
                                linked_host_ids: vec![],
                                tags: vec![],
                                body_markdown: SecretText::new("Body"),
                            },
                            None,
                        )
                        .unwrap()
                        .meta
                        .id
                } else {
                    let mut record = SnippetRecord::new(title, "echo fixture");
                    record.folder_id = Some(first);
                    vault.save_snippet(record).unwrap().meta.id
                }
            };
            let a = save("A");
            let b = save("B");
            let prefix = if notes { "note" } else { "snippet" };
            let group = |id| SharedString::from(format!("{prefix}-folder-{id}"));
            let row = |id| {
                SharedString::from(if notes {
                    format!("edit-saved-note-{id}")
                } else {
                    format!("snippet-row-{id}")
                })
            };
            let parent = || {
                if notes {
                    vault
                        .list_notes()
                        .unwrap()
                        .iter()
                        .find(|n| n.meta.id == b)
                        .unwrap()
                        .folder_id
                } else {
                    vault
                        .list_snippets()
                        .unwrap()
                        .iter()
                        .find(|n| n.meta.id == b)
                        .unwrap()
                        .folder_id
                }
            };
            cx.update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    if notes {
                        shell.show_notes_library(cx)
                    } else {
                        shell.show_snippets_library(cx)
                    }
                });
                window.render_frame(cx);
                let from = window.find(group(first)).bounds().center();
                let to = window.find(group(second)).bounds();
                window.drag(from, point(to.center().x, to.bottom() - px(4.)), cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(
                    window.find(group(second)).bounds().top()
                        < window.find(group(first)).bounds().top()
                );
                window.click(SharedString::from(format!("{prefix}-sort")), cx);
                window.render_frame(cx);
                let from = window.find(row(b)).bounds().center();
                let to = window.find(row(a)).bounds();
                assert!(from.y > to.bottom());
                window.drag(from, point(to.center().x, to.top() + px(4.)), cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find(row(b)).bounds().top() < window.find(row(a)).bounds().top());
                shell.update(cx, |shell, cx| {
                    if notes {
                        shell.open_notes_library_at(Some(b), true, window, cx);
                    } else {
                        let record = vault
                            .list_snippets()
                            .unwrap()
                            .into_iter()
                            .find(|s| s.meta.id == b);
                        assert!(shell.edit_snippet(record, window, cx));
                    }
                });
                window.render_frame(cx);
                window.input("edited", cx);
                window.drag_to(row(b), group(second), cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(parent(), Some(second));
            cx.update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    if notes {
                        assert!(shell.save_current_note_shortcut(window, cx));
                        let saved = vault
                            .list_notes()
                            .unwrap()
                            .into_iter()
                            .find(|n| n.meta.id == b)
                            .unwrap();
                        assert!(saved.body_markdown.expose().contains("edited"));
                    } else {
                        assert!(shell.save_snippet_draft(window, cx));
                        let saved = vault
                            .list_snippets()
                            .unwrap()
                            .into_iter()
                            .find(|s| s.meta.id == b)
                            .unwrap();
                        assert!(saved.name.contains("edited"));
                    }
                    assert_eq!(parent(), Some(second));
                });
                window.render_frame(cx);
                let from = window.find(row(b)).bounds().center();
                window.pointer_down(from, MouseButton::Left, cx);
                window.pointer_move(point(from.x + px(20.), from.y), Some(MouseButton::Left), cx);
                window.render_frame(cx);
                let target = window.find("library-unfiled").bounds().center();
                window.pointer_move(target, Some(MouseButton::Left), cx);
                window.pointer_up(target, MouseButton::Left, cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(parent(), None);
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.drag_to(row(b), row(a), cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(parent(), Some(first));
        }
    }
}
