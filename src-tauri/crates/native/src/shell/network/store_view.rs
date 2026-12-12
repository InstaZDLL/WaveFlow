use std::sync::{
    atomic::{AtomicBool, Ordering::Relaxed},
    Arc,
};

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Stateful};
use unicode_segmentation::UnicodeSegmentation as _;

use super::{pages::page_heading, Request, Shell};
use crate::{
    assets::icons,
    online::extensions::{self, Extension, Permissions},
    theme::Theme,
    ui::{icon, icon_button, pill, StudioStyled as _},
};

pub(in crate::shell) const WEB_RADIO: &str = "web-radio";
pub(in crate::shell) const RELEASE_RADAR: &str = "release-radar";

impl Shell {
    pub(in crate::shell) fn extension_enabled(&self, id: &str) -> bool {
        self.settings
            .extensions_enabled
            .get(id)
            .copied()
            .unwrap_or(matches!(id, WEB_RADIO | RELEASE_RADAR))
    }

    pub(crate) fn load_installed_extensions(&mut self) {
        self.network.installed = extensions::paths(&self.settings)
            .ok()
            .map(|paths| extensions::installed(&paths))
            .unwrap_or_default();
    }

    fn mutate_extension(&mut self, id: String, install: Option<Extension>, cx: &mut Context<Self>) {
        if self.network.extension_job.is_some() || (install.is_some() && self.settings.offline) {
            return;
        }
        let Ok(paths) = extensions::paths(&self.settings) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.network.extension_job = Some((id.clone(), cancel.clone()));
        self.network.extension_note = None;
        let installing = install.is_some();
        cx.spawn(async move |this, cx| {
            let token = cancel.clone();
            let worker_id = id.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let result = match install {
                        Some(entry) => extensions::install(&paths, &entry, &token),
                        None => extensions::uninstall(&paths, &worker_id),
                    };
                    (result, extensions::installed(&paths))
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.network.extension_job = None;
                shell.network.installed = result.1;
                match result.0 {
                    Ok(()) => {
                        if !installing {
                            shell.settings.extensions_enabled.remove(&id);
                            shell.save();
                        }
                        shell.network.extension_note = Some(
                            if installing {
                                "Extension installed."
                            } else {
                                "Extension uninstalled."
                            }
                            .into(),
                        );
                        shell.reset_plugin_lyrics();
                    }
                    Err(error) => shell.network.extension_note = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::shell) fn reset_plugin_lyrics(&mut self) {
        if let Some((_, token)) = self.network.lyrics_request.take() {
            token.store(true, Relaxed);
        }
        self.network.lyrics_attempt = None;
        if self.network.lyrics_from_plugin {
            let lyrics = self.track().and_then(|track| self.settings.lyrics(track));
            self.player.set_lyrics(lyrics);
            self.network.lyrics_from_plugin = false;
        }
    }

    pub(in crate::shell) fn maybe_plugin_lyrics(&mut self, cx: &mut Context<Self>) {
        if self.settings.offline || self.player.lyrics.is_some() || self.player.reference {
            return;
        }
        let in_lyrics = self.player.panel == Some(super::super::Panel::Lyrics)
            || self
                .immersive
                .as_ref()
                .is_some_and(|mode| mode.tab == super::super::listening::ListeningTab::Lyrics);
        if !in_lyrics {
            return;
        }
        let Some(track) = self.track() else { return };
        if self.network.lyrics_attempt.as_ref() == Some(&track.path) {
            return;
        }
        let path = track.path.clone();
        let query = waveflow_core::plugin::runtime::TrackQuery {
            artist: track.primary_artist().into(),
            title: track.title.clone(),
            album: Some(track.album.clone()),
            duration_ms: u32::try_from(track.duration).ok(),
            isrc: None,
        };
        self.network.lyrics_attempt = Some(path.clone());
        let providers: Vec<_> = self
            .network
            .installed
            .iter()
            .filter(|manifest| {
                extensions::provides_lyrics(manifest) && self.extension_enabled(&manifest.plugin.id)
            })
            .map(|manifest| manifest.plugin.clone())
            .collect();
        if providers.is_empty() {
            return;
        }
        let Ok(paths) = extensions::paths(&self.settings) else {
            return;
        };
        if let Some((_, token)) = self.network.lyrics_request.take() {
            token.store(true, Relaxed);
        }
        let token = Arc::new(AtomicBool::new(false));
        self.network.lyrics_request = Some((path.clone(), token.clone()));
        cx.spawn(async move |this, cx| {
            let cancel = token.clone();
            let doc = cx
                .background_executor()
                .spawn(async move { extensions::lyrics(paths, providers, query, cancel) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if token.load(Relaxed) {
                    return;
                }
                shell.network.lyrics_request = None;
                if shell.track().is_some_and(|track| track.path == path)
                    && shell.player.lyrics.is_none()
                    && !shell.settings.offline
                {
                    shell.network.lyrics_from_plugin = doc.is_some();
                    shell.player.set_lyrics(doc);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::shell) fn plugin_track_changed(&mut self) {
        if let Some((_, token)) = self.network.lyrics_request.take() {
            token.store(true, Relaxed);
        }
        self.network.lyrics_from_plugin = false;
        self.network.lyrics_attempt = None;
    }

    fn toggle_extension(&mut self, id: &str, cx: &mut Context<Self>) {
        let enabled = !self.extension_enabled(id);
        self.settings
            .extensions_enabled
            .insert(id.to_owned(), enabled);
        if !enabled && id == WEB_RADIO && self.player.radio.is_some() {
            self.player.radio = None;
            self.player.output = None;
            self.player.playing = false;
        }
        if !enabled && id == RELEASE_RADAR {
            if let Some(cancelled) = self.network.radar_lookup.take() {
                cancelled.store(true, Relaxed);
            }
            if let Some(cancelled) = self.network.radar_covers.take() {
                cancelled.store(true, Relaxed);
            }
            self.network.radar = Request::Idle;
        }
        self.save();
        self.reset_plugin_lyrics();
        cx.notify();
    }
}

pub(in crate::shell) fn extensions_page(
    shell: &Shell,
    theme: &Theme,
    width: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let pending = matches!(shell.network.extensions, Request::Pending);
    let query = shell.network.extension_search.to_lowercase();
    let available = !pending && !shell.settings.offline;
    let columns = if width >= 990. {
        3
    } else if width >= 560. {
        2
    } else {
        1
    };
    let card_width = (width - (columns - 1) as f32 * 12.) / columns as f32;
    let items =
        if let Request::Ready(entries) = &shell.network.extensions {
            entries
                .iter()
                .filter(|entry| !matches!(entry.id.as_str(), WEB_RADIO | RELEASE_RADAR))
                .filter(|entry| {
                    !shell.network.installed.iter().any(|item| {
                        item.plugin.id == entry.id && item.plugin.version == entry.version
                    })
                })
                .filter(|entry| {
                    query.is_empty()
                        || [&entry.name, &entry.author, &entry.id]
                            .iter()
                            .any(|text| text.to_lowercase().contains(&query))
                })
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
    let note = match (&shell.network.extension_note, &shell.network.extensions) {
        (Some(text), _) => Some(text.clone()),
        (None, Request::Failed(error)) => Some(error.clone()),
        (None, Request::Pending) => Some("Loading the plugin catalogue…".into()),
        (None, _) if shell.settings.offline => {
            Some("Offline mode. Installed extensions are available below.".into())
        }
        (None, Request::Ready(_)) if items.is_empty() => Some("No catalogue entries match.".into()),
        _ => None,
    };

    div().flex().flex_col().gap(px(28.))
        .child(page_heading(icons::PUZZLE, "Extensions", "Discover extensions and manage their settings.", gpui::rgb(0xa885ff), theme))
        .child(div().flex().flex_col().gap(px(12.))
            .child(div().flex().items_start().justify_between()
                .child(section("Plugin catalogue", "Browse and install sandboxed plugins from the WaveFlow registry.", icons::COMPASS, theme))
                .child(icon_button("extension-reload", icons::REFRESH_CW, 32., 16., theme).when(!available, |el| el.opacity(0.45))
                    .on_click(cx.listener(|shell, _, _, cx| shell.fetch_extensions(cx)))))
            .child(div().id("search-extensions").track_focus(&shell.network.focus).w(px(448.)).max_w_full().h(px(34.))
                .border_1().border_color(theme.studio.line_strong).rounded(px(9.)).px(px(10.)).gap(px(8.))
                .flex().items_center().cursor_text().typeset(13., 18., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                .child(icon(icons::SEARCH, 14.))
                .child(div().truncate().child(if query.is_empty() {"Search plugins".into()} else {shell.network.extension_search.clone()}))
                .on_click(cx.listener(|shell, _, window, cx| shell.network.focus.focus(window, cx)))
                .on_key_down(cx.listener(|shell, event: &gpui::KeyDownEvent, window, cx| {
                    cx.stop_propagation();
                    let key = &event.keystroke;
                    let input = &mut shell.network.extension_search;
                    let command = key.modifiers.control || key.modifiers.platform;
                    match key.key.as_str() {
                        "escape" => shell.focus.focus(window, cx),
                        "a" if command => input.clear(),
                        "v" if command => {
                            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                                input.extend(text.trim().chars().filter(|ch| !ch.is_control()).take(128_usize.saturating_sub(input.len())));
                            }
                        }
                        "backspace" => if let Some((i, _)) = input.grapheme_indices(true).next_back() { input.truncate(i); },
                        _ if !command && input.len() < 128 => {
                            if let Some(text) = &key.key_char { input.extend(text.chars().filter(|ch| !ch.is_control())); }
                        }
                        _ => {}
                    }
                    cx.notify();
                })))
            .children(note.map(|note| div().p(px(10.)).rounded(px(8.)).bg(theme.studio.tone).child(note)))
            .child(div().flex().flex_wrap().gap(px(12.)).children(items.into_iter().map(|entry| catalogue_card(entry, card_width, shell, theme, cx)))))
        .child(div().flex().flex_col().gap(px(12.))
            .child(section("Installed plugins", "Manage extensions that add sources, metadata or views to WaveFlow.", icons::PUZZLE, theme))
            .child(div().flex().flex_wrap().gap(px(12.))
                .children([
                    (WEB_RADIO, "Web Radio", "SOURCE", "Browse online radio stations and manage your favourites."),
                    (RELEASE_RADAR, "Release Radar", "UI", "Find recent releases from your library artists on MusicBrainz."),
                ].into_iter().map(|(id, name, kind, description)| installed_card(id, name, "", kind, "WaveFlow",
                    description, None, true, true, card_width, shell, theme, cx)))
                .children(shell.network.installed.iter().map(|item| {
                    let metadata = &item.plugin;
                    let permissions = &item.permissions;
                    installed_card(&metadata.id, &metadata.name, &metadata.version, world_name(&metadata.world),
                        &metadata.author, metadata.description.as_ref().and_then(|text| text.resolve("en")).unwrap_or_default(),
                        Some(Permissions { http: permissions.http.clone(), storage_read: permissions.storage_read,
                            storage_state: permissions.storage_state, library_read_artists: permissions.library_read_artists }),
                        false, extensions::provides_lyrics(item), card_width, shell, theme, cx)
                }))))
        .into_any_element()
}

fn world_name(world: &str) -> &'static str {
    if world.contains("metadata") {
        "METADATA"
    } else if world.contains("canvas") {
        "CANVAS"
    } else if world.contains("source") {
        "SOURCE"
    } else if world.contains("ui") {
        "UI"
    } else {
        "PLUGIN"
    }
}

fn section(
    title: &'static str,
    description: &'static str,
    glyph: &'static str,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .gap(px(12.))
        .text_color(theme.studio.ink_3)
        .child(div().mt(px(2.)).child(icon(glyph, 18.)))
        .child(
            div()
                .text_color(theme.studio.ink)
                .child(div().typeset(14., 20., FontWeight::BOLD).child(title))
                .child(
                    div()
                        .typeset(12., 18., FontWeight::NORMAL)
                        .child(description),
                ),
        )
}

fn frame(width: f32, theme: &Theme) -> Div {
    div()
        .w(px(width))
        .min_h(px(136.))
        .p(px(16.))
        .flex()
        .flex_col()
        .gap(px(5.))
        .border_1()
        .border_color(theme.studio.line)
        .rounded(px(16.))
        .bg(theme.studio.canvas)
}

fn metadata(
    name: &str,
    version: &str,
    world: &'static str,
    official: bool,
    author: &str,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .truncate()
                        .min_w_0()
                        .typeset(14., 19., FontWeight::BOLD)
                        .text_color(theme.studio.ink)
                        .child(name.to_owned()),
                )
                .children((!version.is_empty()).then(|| {
                    div()
                        .flex_shrink_0()
                        .typeset(11., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(format!("v{version}"))
                }))
                .child(tag(world.to_owned(), theme.studio.accent_text, theme))
                .children(official.then(|| tag("OFFICIAL".into(), gpui::rgb(0x00baff), theme))),
        )
        .child(
            div()
                .truncate()
                .typeset(12., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(format!("By {author}")),
        )
}

fn tag(text: String, tint: gpui::Rgba, theme: &Theme) -> Div {
    div()
        .px(px(6.))
        .rounded(px(4.))
        .bg(theme.studio.tone_strong)
        .text_color(tint)
        .typeset(10., 18., FontWeight::SEMIBOLD)
        .child(text)
}

fn permissions(
    id: &str,
    perm: &Permissions,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let expanded = shell.network.extension_details.as_deref() == Some(id);
    let id = id.to_owned();
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .id(format!("extension-permissions-{id}"))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_color(theme.studio.ink_3)
                .typeset(11., 19., FontWeight::NORMAL)
                .child(icon(
                    if expanded {
                        icons::CHEVRON_DOWN
                    } else {
                        icons::CHEVRON_RIGHT
                    },
                    12.,
                ))
                .child("Permissions")
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.network.extension_details = (!expanded).then(|| id.clone());
                    cx.notify();
                })),
        )
        .children(expanded.then(|| {
            let mut labels = perm.http.clone();
            if perm.storage_read {
                labels.push("Reads extension assets".into());
            }
            if perm.storage_state {
                labels.push("Saves extension state".into());
            }
            if perm.library_read_artists {
                labels.push("Reads your artists".into());
            }
            if labels.is_empty() {
                labels.push("No permissions requested".into());
            }
            div().flex().flex_wrap().gap(px(4.)).children(
                labels
                    .into_iter()
                    .map(|label| tag(label, theme.studio.ink_2, theme)),
            )
        }))
}

fn catalogue_card(
    entry: &Extension,
    width: f32,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let busy = shell
        .network
        .extension_job
        .as_ref()
        .is_some_and(|(id, _)| id == &entry.id);
    let can_install = !shell.settings.offline
        && !shell.settings.transient
        && entry.can_install()
        && shell.network.extension_job.is_none();
    let update = shell
        .network
        .installed
        .iter()
        .any(|item| item.plugin.id == entry.id);
    let owned = entry.clone();
    frame(width, theme)
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(8.))
                .child(metadata(
                    &entry.name,
                    &entry.version,
                    world_name(&entry.world),
                    entry.official,
                    &entry.author,
                    theme,
                ))
                .child(
                    pill(
                        format!("install-{}", entry.id),
                        if busy {
                            "Installing…"
                        } else if update {
                            "Update"
                        } else {
                            "Install"
                        },
                        icons::CLOUD_DOWNLOAD,
                        true,
                        theme,
                    )
                    .h(px(26.))
                    .px(px(8.))
                    .typeset(12., 18., FontWeight::SEMIBOLD)
                    .when(!can_install, |el| el.opacity(0.4).cursor_default())
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        if can_install {
                            shell.mutate_extension(owned.id.clone(), Some(owned.clone()), cx);
                        }
                    })),
                ),
        )
        .child(
            div()
                .line_clamp(2)
                .typeset(13., 20., FontWeight::NORMAL)
                .text_color(theme.studio.ink_2)
                .child(entry.description().to_owned()),
        )
        .child(permissions(&entry.id, &entry.permissions, shell, theme, cx))
}

#[allow(clippy::too_many_arguments)]
fn installed_card(
    id: &str,
    name: &str,
    version: &str,
    kind: &'static str,
    author: &str,
    description: &str,
    perm: Option<Permissions>,
    built_in: bool,
    supported: bool,
    width: f32,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let enabled = supported && shell.extension_enabled(id);
    let toggle_id = id.to_owned();
    let remove_id = id.to_owned();
    let confirm = shell.network.extension_remove.as_deref() == Some(id);
    frame(width, theme)
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(8.))
                .child(metadata(name, version, kind, false, author, theme))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .typeset(11., 18., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(if !supported {
                                    "Host unavailable"
                                } else if enabled {
                                    "Enabled"
                                } else {
                                    "Disabled"
                                }),
                        )
                        .child(
                            toggle(format!("toggle-{id}"), enabled, supported, theme).on_click(
                                cx.listener(move |shell, _, _, cx| {
                                    if supported {
                                        shell.toggle_extension(&toggle_id, cx);
                                    }
                                }),
                            ),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .line_clamp(2)
                        .min_w_0()
                        .typeset(13., 19., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_2)
                        .child(description.to_owned()),
                )
                .child(if built_in {
                    div()
                        .flex_shrink_0()
                        .typeset(11., 18., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child("Built in")
                        .into_any_element()
                } else {
                    div()
                        .id(format!("remove-{id}"))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .cursor_pointer()
                        .text_color(gpui::rgb(0xff696e))
                        .typeset(12., 18., FontWeight::SEMIBOLD)
                        .child(icon(icons::TRASH, 13.))
                        .child(if confirm {
                            "Confirm uninstall"
                        } else {
                            "Uninstall"
                        })
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if confirm {
                                shell.network.extension_remove = None;
                                shell.mutate_extension(remove_id.clone(), None, cx);
                            } else {
                                shell.network.extension_remove = Some(remove_id.clone());
                                cx.notify();
                            }
                        }))
                        .into_any_element()
                }),
        )
        .children(
            perm.as_ref()
                .map(|perm| permissions(id, perm, shell, theme, cx)),
        )
}

fn toggle(id: String, enabled: bool, supported: bool, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(46.))
        .h(px(26.))
        .rounded_full()
        .p(px(3.))
        .flex()
        .items_center()
        .when(supported, |el| el.cursor_pointer())
        .when(!supported, |el| el.opacity(0.5))
        .when(enabled, |el| el.justify_end())
        .bg(if enabled {
            theme.studio.accent
        } else {
            theme.studio.line_strong
        })
        .child(div().size(px(20.)).rounded_full().bg(super::super::WHITE))
}
