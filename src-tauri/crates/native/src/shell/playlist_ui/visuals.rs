use super::{detail, Draft, Overlay, Shell};
use crate::{
    assets::icons,
    library::Settings,
    playlists::PlaylistLook,
    theme::Theme,
    ui::{icon, pill, StudioStyled as _},
};
use gpui::{
    div, img, prelude::*, px, Context, Div, FontWeight, Image, ImageFormat, ObjectFit, Stateful,
};
use std::{
    hash::{Hash, Hasher},
    io::Read,
    path::PathBuf,
    sync::Arc,
};

pub(super) const DEFAULT_COLOR: u32 = 0x8952f2;
const COLORS: [u32; 16] = [
    DEFAULT_COLOR,
    0x00bd85,
    0x00a9eb,
    0xff9a00,
    0xff2154,
    0xa242eb,
    0xef2e91,
    0x0ab9b0,
    0xf96b05,
    0x85ca02,
    0x6359fa,
    0x00b4d4,
    0xf73e39,
    0x2b77f6,
    0xd827ef,
    0xeab308,
];
const GLYPHS: [(&str, &str); 15] = [
    ("music", icons::EIGHTH_NOTE),
    ("heart", icons::HEART),
    ("star", icons::STAR),
    ("moon", icons::MOON),
    ("sun", icons::SUN),
    ("radio", icons::RADIO),
    ("disc", icons::DISC),
    ("microphone", icons::MIC_VOCAL),
    ("wave", icons::AUDIO_WAVEFORM),
    ("sparkles", icons::SPARKLES),
    ("bolt", icons::ZAP),
    ("clock", icons::CLOCK),
    ("globe", icons::GLOBE),
    ("compass", icons::COMPASS),
    ("calendar", icons::CALENDAR_DAYS),
];

fn glyph(look: &PlaylistLook) -> &'static str {
    GLYPHS
        .iter()
        .find(|(id, _)| *id == look.icon)
        .map_or(icons::EIGHTH_NOTE, |(_, path)| *path)
}

pub(super) fn icon_tile(look: &PlaylistLook, size: f32, glyph_size: f32) -> Div {
    let color = gpui::rgb(look.color.unwrap_or(DEFAULT_COLOR));
    let base: gpui::Rgba = gpui::rgb(0x1d0f40).into();
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(px(9.))
        .flex()
        .items_center()
        .justify_center()
        .bg(base.blend(color.opacity(0.32)))
        .text_color(gpui::Rgba::from(gpui::rgb(0xf3eaff)).blend(color.opacity(0.32)))
        .child(icon(glyph(look), glyph_size))
}

pub(super) fn preview(draft: &Draft, preview_title: &str) -> Div {
    let color = gpui::rgb(draft.look.color.unwrap_or(DEFAULT_COLOR));
    let bottom = gpui::Rgba::from(gpui::rgb(0x321594)).blend(color.opacity(0.23));
    let size = 112.;
    let thumb = if let Some(image) = &draft.cover_preview {
        div().size(px(size)).rounded(px(8.)).flex_shrink_0().child(
            img(image.clone())
                .size_full()
                .rounded(px(8.))
                .object_fit(ObjectFit::Cover),
        )
    } else if let Some(path) = draft.look.cover.as_deref() {
        div().size(px(size)).rounded(px(8.)).flex_shrink_0().child(
            img(path)
                .size_full()
                .rounded(px(8.))
                .object_fit(ObjectFit::Cover),
        )
    } else {
        icon_tile(&draft.look, size, 44.)
    };
    div()
        .min_h(px(160.))
        .flex()
        .items_end()
        .gap(px(16.))
        .p(px(16.))
        .rounded(px(12.))
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(color, 0.),
            gpui::linear_color_stop(bottom, 1.),
        ))
        .text_color(super::super::WHITE)
        .child(thumb)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .typeset(24., 30., FontWeight::BOLD)
                        .child(preview_title.to_owned()),
                )
                .child(div().typeset(12., 16., FontWeight::NORMAL).child(format!(
                    "{} · Playlist",
                    super::super::views::count(draft.tracks.len(), "track")
                ))),
        )
}

pub(super) fn cover_controls(draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let custom = draft.look.cover.is_some() || draft.cover_preview.is_some();
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .flex()
                .gap(px(8.))
                .child(
                    pill(
                        "playlist-pick-cover",
                        if draft.cover_busy {
                            "Loading…"
                        } else if custom {
                            "Change cover"
                        } else {
                            "Add a cover"
                        },
                        icons::IMAGE,
                        false,
                        theme,
                    )
                    .when(!draft.cover_busy, |el| {
                        el.on_click(cx.listener(|shell, _, _, cx| shell.choose_playlist_cover(cx)))
                    }),
                )
                .children((custom && !draft.cover_busy).then(|| {
                    pill(
                        "playlist-remove-cover",
                        "Remove cover",
                        icons::X,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| {
                        if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
                            draft.look.cover = None;
                            draft.cover_preview = None;
                            draft.cover_bytes = None;
                            draft.cover_error = None;
                            cx.notify();
                        }
                    }))
                })),
        )
        .children(
            draft
                .cover_error
                .as_ref()
                .map(|error| detail(error.clone(), theme).text_color(gpui::rgb(0xf87171))),
        )
}

pub(super) fn style_controls(draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let active = draft.look.color.is_some();
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(caption("HEADER COLOUR", theme))
        .child(
            div()
                .flex()
                .gap(px(8.))
                .child(
                    choice("playlist-auto-colour", "From cover", !active, theme).on_click(
                        cx.listener(|shell, _, _, cx| shell.set_playlist_colour(None, cx)),
                    ),
                )
                .child(
                    choice("playlist-manual-colour", "Choose a colour", active, theme).on_click(
                        cx.listener(|shell, _, _, cx| {
                            if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
                                draft.look.color.get_or_insert(DEFAULT_COLOR);
                                cx.notify();
                            }
                        }),
                    ),
                ),
        )
        .children(active.then(|| {
            div()
                .flex()
                .flex_wrap()
                .gap(px(7.))
                .children(COLORS.into_iter().enumerate().map(|(i, color)| {
                    let chosen = draft.look.color == Some(color);
                    div()
                        .id(("playlist-colour", i))
                        .size(px(31.))
                        .rounded_full()
                        .border_2()
                        .border_color(if chosen {
                            theme.studio.ink
                        } else {
                            theme.studio.surface
                        })
                        .bg(gpui::rgb(color))
                        .cursor_pointer()
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.set_playlist_colour(Some(color), cx)
                        }))
                }))
        }))
        .child(caption("ICON", theme))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .children(GLYPHS.into_iter().enumerate().map(|(i, (id, path))| {
                    let selected =
                        draft.look.icon == id || draft.look.icon.is_empty() && id == "music";
                    div()
                        .id(("playlist-glyph", i))
                        .size(px(39.))
                        .rounded(px(8.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(if selected {
                            theme.studio.accent_soft
                        } else {
                            theme.studio.tone
                        })
                        .text_color(if selected {
                            theme.studio.accent_text
                        } else {
                            theme.studio.ink_3
                        })
                        .child(icon(path, 17.))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
                                draft.look.icon = id.to_owned();
                                cx.notify();
                            }
                        }))
                })),
        )
}

fn caption(label: &'static str, theme: &Theme) -> Div {
    div()
        .typeset(11., 17., FontWeight::SEMIBOLD)
        .text_color(theme.studio.ink_3)
        .child(label)
}

fn choice(id: &'static str, label: &'static str, active: bool, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(36.))
        .px(px(10.))
        .rounded(px(8.))
        .border_1()
        .cursor_pointer()
        .flex()
        .items_center()
        .typeset(13., 19., FontWeight::MEDIUM)
        .border_color(if active {
            theme.studio.accent
        } else {
            theme.studio.line_strong
        })
        .bg(if active {
            theme.studio.accent_soft
        } else {
            theme.studio.tone
        })
        .text_color(if active {
            theme.studio.accent_text
        } else {
            theme.studio.ink
        })
        .child(label)
}

impl Shell {
    fn set_playlist_colour(&mut self, value: Option<u32>, cx: &mut Context<Self>) {
        if let Some(Overlay::Edit(draft)) = &mut self.playlist_ui.overlay {
            draft.look.color = value;
            cx.notify();
        }
    }

    fn choose_playlist_cover(&mut self, cx: &mut Context<Self>) {
        let Some(Overlay::Edit(draft)) = &mut self.playlist_ui.overlay else {
            return;
        };
        if draft.cover_busy {
            return;
        }
        let id = draft.dialog_id;
        draft.cover_busy = true;
        draft.cover_error = None;
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose playlist cover".into()),
        });
        cx.spawn(async move |shell, cx| {
            let result = match picker.await {
                Ok(Ok(Some(files))) => {
                    if let Some(path) = files.into_iter().next() {
                        cx.background_executor()
                            .spawn(async move {
                                use waveflow_core::artwork::avatar::{
                                    normalize_avatar, MAX_AVATAR_SOURCE_BYTES,
                                };
                                let mut bytes = Vec::new();
                                std::fs::File::open(path)?
                                    .take(MAX_AVATAR_SOURCE_BYTES + 1)
                                    .read_to_end(&mut bytes)?;
                                Ok::<_, anyhow::Error>(Some(normalize_avatar(&bytes)?))
                            })
                            .await
                    } else {
                        Ok(None)
                    }
                }
                Ok(Ok(None)) => Ok(None),
                Ok(Err(error)) => Err(error),
                Err(error) => Err(anyhow::anyhow!(error)),
            };
            let _ = shell.update(cx, |shell, cx| {
                if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
                    if draft.dialog_id != id {
                        return;
                    }
                    draft.cover_busy = false;
                    match result {
                        Ok(Some(bytes)) => {
                            draft.cover_preview =
                                Some(Arc::new(Image::from_bytes(ImageFormat::Png, bytes.clone())));
                            draft.cover_bytes = Some(bytes);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            draft.cover_error = Some(format!("Could not open this cover: {error}"))
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
}

pub(super) fn persist_cover(bytes: &[u8], settings: &Settings) -> anyhow::Result<PathBuf> {
    let directory = if settings.transient {
        std::env::temp_dir().join(format!("waveflow-native-covers-{}", std::process::id()))
    } else {
        let config = settings
            .path()
            .ok_or_else(|| anyhow::anyhow!("No configuration directory"))?;
        config.with_file_name("playlist-covers")
    };
    std::fs::create_dir_all(&directory)?;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hash);
    let path = directory.join(format!("{:016x}.png", hash.finish()));
    waveflow_core::atomic_write::write_bytes(&path, bytes)?;
    Ok(path)
}
