use super::{button, empty, message, status, text_field, Field, RadioTab, Request, Shell};
use crate::{
    assets::icons,
    online::radio::{Query, Station},
    theme::Theme,
    ui::{icon, icon_button, StudioStyled as _},
};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Stateful};

pub(in crate::shell) fn radio_page(
    shell: &Shell,
    theme: &Theme,
    width: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let network = &shell.network;
    let offline = shell.settings.offline;
    let wide = width >= 810.;
    let title = div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(9.))
                .text_color(theme.studio.ink)
                .typeset(24., 30., FontWeight::BOLD)
                .child("Web Radio"),
        )
        .child(
            div()
                .typeset(14., 20., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child("Listen to radio stations from around the world"),
        );
    let header = div()
        .flex()
        .justify_between()
        .items_center()
        .min_h(px(91.))
        .px(px(24.))
        .gap(px(12.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_color(theme.accent_mode(5, 5))
                        .child(icon(icons::RADIO, 28.)),
                )
                .child(title),
        )
        .child(status(shell, theme, cx));
    let search = text_field(
        Field::Search,
        &network.search,
        "Search stations…",
        Some(icons::SEARCH),
        shell,
        theme,
        cx,
    );
    let actions = div()
        .min_h(px(59.))
        .px(px(24.))
        .flex()
        .items_center()
        .gap(px(8.))
        .justify_end()
        .flex_wrap()
        .border_y_1()
        .border_color(theme.studio.line)
        .children((!matches!(network.radio_tab, RadioTab::Discover)).then(|| {
            let label = match &network.radio_tab {
                RadioTab::Local => "Local stations",
                RadioTab::Favorites => "Favorites",
                RadioTab::Results(label) => label.as_str(),
                RadioTab::Discover => "",
            };
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(14.))
                .child(
                    div()
                        .id("radio-back")
                        .cursor_pointer()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .typeset(12., 18., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_2)
                        .child(icon(icons::CHEVRON_LEFT, 14.))
                        .child("Back to categories")
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.network.radio_tab = RadioTab::Discover;
                            shell.network.radio_message = None;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .truncate()
                        .min_w_0()
                        .typeset(12., 18., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(label.to_owned()),
                )
        }))
        .child(
            button(
                "add-station",
                "Add a station",
                icons::PLUS,
                false,
                true,
                theme,
            )
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.network.adding = !shell.network.adding;
                shell.network.browse = false;
                shell.network.radio_message = None;
                if shell.network.adding {
                    shell.network.active_field = Some(Field::Title);
                    shell.network.focus.focus(window, cx);
                } else {
                    shell.network.active_field = None;
                    shell.focus.focus(window, cx);
                }
                cx.notify();
            })),
        )
        .child(
            button(
                "radio-browse",
                "Browse by country",
                icons::CHEVRON_DOWN,
                false,
                true,
                theme,
            )
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.network.browse = !shell.network.browse;
                shell.network.adding = false;
                shell.network.active_field = None;
                shell.focus.focus(window, cx);
                cx.notify();
            })),
        )
        .child(div().w(px(if wide { 240. } else { 180. })).child(search))
        .child(
            icon_button("search-stations", icons::SEARCH, 34., 16., theme).on_click(cx.listener(
                |shell, _, window, cx| {
                    shell.radio_search(cx);
                    shell.network.active_field = None;
                    shell.focus.focus(window, cx);
                },
            )),
        );
    div()
        .flex()
        .flex_col()
        .text_color(theme.studio.ink)
        .child(header)
        .child(actions)
        .children(network.browse.then(|| country_selector(shell, theme, cx)))
        .children(network.adding.then(|| add_form(shell, theme, cx)))
        .children(
            network
                .radio_message
                .as_ref()
                .map(|m| message(m.clone(), icons::RADIO, theme)),
        )
        .child(match &network.radio_tab {
            RadioTab::Discover => discover(shell, theme, width, cx).into_any_element(),
            RadioTab::Local => results(
                &shell.settings.radio_stations,
                true,
                "No local stations",
                "Add a station URL or import a playlist.",
                shell,
                theme,
                cx,
            ),
            RadioTab::Favorites => results(
                &shell.settings.radio_favorites,
                false,
                "No favorite stations",
                "Use the star next to a station to keep it here.",
                shell,
                theme,
                cx,
            ),
            RadioTab::Results(_) => match &network.radio {
                Request::Ready(stations) => results(
                    stations,
                    false,
                    "No stations found",
                    "Try a different search or browse another category.",
                    shell,
                    theme,
                    cx,
                ),
                _ => div()
                    .child(match &network.radio {
                        _ if offline => empty(
                            icons::RADIO,
                            "You’re offline",
                            "Switch to Online Mode to find radio stations.",
                            theme,
                        ),
                        Request::Pending => empty(
                            icons::RADIO,
                            "Finding stations…",
                            "Looking in Radio Browser.",
                            theme,
                        ),
                        Request::Failed(text) => {
                            empty(icons::RADIO, "Couldn’t load stations", text.clone(), theme)
                        }
                        _ => empty(
                            icons::RADIO,
                            "Search for stations",
                            "Choose a category or enter a station name.",
                            theme,
                        ),
                    })
                    .into_any_element(),
            },
        })
        .into_any_element()
}

fn add_form(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    div()
        .p(px(16.))
        .flex()
        .flex_col()
        .gap(px(12.))
        .bg(theme.studio.tone)
        .rounded(px(12.))
        .border_1()
        .border_color(theme.studio.line)
        .child(
            div()
                .typeset(16., 22., FontWeight::SEMIBOLD)
                .child("Add a station"),
        )
        .child(text_field(
            Field::Title,
            &shell.network.title,
            "Station name (optional)",
            None,
            shell,
            theme,
            cx,
        ))
        .child(text_field(
            Field::Url,
            &shell.network.url,
            "Stream URL (https://…)",
            None,
            shell,
            theme,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .items_center()
                .child(
                    button(
                        "station-save",
                        "Save station",
                        icons::SAVE,
                        true,
                        true,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, window, cx| {
                        shell.radio_add(cx);
                        if !shell.network.adding {
                            shell.focus.focus(window, cx);
                        }
                    })),
                )
                .child(
                    button(
                        "import-stations",
                        "Import M3U or PLS",
                        icons::UPLOAD,
                        false,
                        true,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| shell.radio_import(cx))),
                )
                .child(
                    button("cancel-station", "Cancel", icons::X, false, true, theme).on_click(
                        cx.listener(|shell, _, window, cx| {
                            shell.network.adding = false;
                            shell.network.active_field = None;
                            shell.network.radio_message = None;
                            shell.focus.focus(window, cx);
                            cx.notify();
                        }),
                    ),
                ),
        )
}

fn country_selector(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let mut list = div()
        .flex()
        .flex_wrap()
        .gap(px(8.))
        .items_center()
        .p(px(12.))
        .border_1()
        .border_color(theme.studio.line)
        .rounded(px(10.))
        .child(
            div()
                .typeset(13., 20., FontWeight::MEDIUM)
                .pr(px(4.))
                .child("Country"),
        );
    for (i, name) in [
        "France",
        "Switzerland",
        "Germany",
        "United Kingdom",
        "United States",
        "Japan",
        "Canada",
    ]
    .into_iter()
    .enumerate()
    {
        list = list.child(
            button(
                ("radio-country", i),
                name,
                icons::GLOBE,
                false,
                !shell.settings.offline,
                theme,
            )
            .when(!shell.settings.offline, |el| {
                el.on_click(cx.listener(move |shell, _, _, cx| {
                    shell.radio_lookup(name.to_owned(), Query::Country(name.to_owned()), cx)
                }))
            }),
        );
    }
    list
}

fn discover(shell: &Shell, theme: &Theme, width: f32, cx: &mut Context<Shell>) -> Div {
    let width = (width - 48.).max(180.);
    let columns = if width >= 720. {
        4
    } else if width >= 370. {
        2
    } else {
        1
    };
    let gap = 12.;
    let card_width = ((width - gap * (columns as f32 - 1.)) / columns as f32).floor();
    let cards = [
        (
            "Favourites",
            icons::STAR,
            0xf59e0b,
            Some(RadioTab::Favorites),
        ),
        (
            "Local stations",
            icons::GLOBE,
            0x38bdf8,
            Some(RadioTab::Local),
        ),
        ("Top stations", icons::STAR, 0xf59e0b, None),
        ("Trending now", icons::AUDIO_WAVEFORM, 0x34d399, None),
        ("Jazz", icons::RADIO, 0xb794f4, None),
        ("Rock", icons::RADIO, 0xf87171, None),
        ("Pop", icons::RADIO, 0xf472b6, None),
        ("Electronic", icons::RADIO, 0x818cf8, None),
        ("Classical", icons::RADIO, 0xfcd34d, None),
        ("News", icons::RADIO, 0x60a5fa, None),
        ("Hip-Hop", icons::RADIO, 0xfb923c, None),
        ("Country", icons::RADIO, 0x84cc16, None),
        ("Lo-fi", icons::RADIO, 0x67e8f9, None),
        ("Ambient", icons::RADIO, 0x2dd4bf, None),
    ];
    let mut grid = div()
        .flex()
        .flex_wrap()
        .gap(px(gap))
        .w_full()
        .px(px(24.))
        .pt(px(16.));
    let surface = theme.zinc_mode(1, 8);
    let hover = theme.studio.tone_strong;
    for (i, (label, glyph, ink, tab)) in cards.into_iter().enumerate() {
        let interactive = !shell.settings.offline || tab.is_some();
        grid = grid.child(
            div()
                .id(("radio-card", i))
                .w(px(card_width))
                .min_w_0()
                .h(px(if i < 4 { 92. } else { 72. }))
                .px(px(16.))
                .justify_center()
                .flex()
                .flex_col()
                .rounded(px(12.))
                .bg(match i {
                    0 => gpui::rgb(0x9a5507).opacity(0.18),
                    1 => gpui::rgb(0x075985).opacity(0.20),
                    _ => surface,
                })
                .when(interactive, |el| {
                    el.cursor_pointer().hover(move |el| el.bg(hover))
                })
                .typeset(16., 24., FontWeight::MEDIUM)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .children(
                            (interactive && i < 4)
                                .then(|| div().text_color(gpui::rgb(ink)).child(icon(glyph, 18.))),
                        )
                        .child(div().truncate().child(label)),
                )
                .children((i == 1).then(|| {
                    div()
                        .typeset(12., 18., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(format!("{} stations", shell.settings.radio_stations.len()))
                }))
                .when(interactive, |el| {
                    el.on_click(cx.listener(move |shell, _, _, cx| {
                        if let Some(tab) = &tab {
                            shell.network.radio_tab = tab.clone();
                            shell.network.radio_message = None;
                            cx.notify();
                            return;
                        }
                        let query = match i {
                            2 => Query::Top,
                            3 => Query::Trending,
                            _ => Query::Tag(label.to_owned()),
                        };
                        shell.radio_lookup(label.to_owned(), query, cx);
                    }))
                }),
        );
    }
    grid
}

#[allow(clippy::too_many_arguments)]
fn results(
    stations: &[Station],
    editable: bool,
    empty_title: &str,
    empty_body: &str,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let list = div().flex().flex_col().pt(px(12.)).px(px(24.));
    if stations.is_empty() {
        return list
            .child(empty(
                icons::RADIO,
                empty_title.to_owned(),
                empty_body.to_owned(),
                theme,
            ))
            .into_any_element();
    }
    list.children(
        stations
            .iter()
            .enumerate()
            .map(|(i, station)| station_row(i, station, editable, shell, theme, cx)),
    )
    .into_any_element()
}

fn station_row(
    i: usize,
    station: &Station,
    editable: bool,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let playing = shell.player.playing
        && shell
            .player
            .radio
            .as_ref()
            .is_some_and(|s| s.url == station.url);
    let favorite = shell
        .settings
        .radio_favorites
        .iter()
        .any(|s| s.url == station.url);
    let station_to_play = station.clone();
    let station_to_favorite = station.clone();
    let url = station.url.clone();
    let playable = !shell.settings.offline;
    div()
        .id(("station-row", i))
        .items_center()
        .flex()
        .min_w_0()
        .gap(px(10.))
        .h(px(65.))
        .px(px(8.))
        .border_b_1()
        .border_color(theme.studio.line)
        .text_color(theme.studio.ink)
        .child(
            icon_button(
                ("station-play", i),
                if playing { icons::PAUSE } else { icons::PLAY },
                34.,
                17.,
                theme,
            )
            .rounded(px(4.))
            .bg(theme.studio.tone_strong)
            .text_color(if playing {
                theme.studio.accent_text
            } else {
                theme.studio.ink_2
            })
            .when(!playable, |el| el.opacity(0.45).cursor_default())
            .when(playable, |el| {
                el.on_click(cx.listener(move |shell, _, _, cx| {
                    if playing {
                        shell.toggle_play(cx);
                    } else {
                        shell.play_station(station_to_play.clone(), cx);
                    }
                }))
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .typeset(14., 20., FontWeight::SEMIBOLD)
                        .child(station.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .typeset(12., 18., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(if station.detail.is_empty() {
                            reqwest::Url::parse(&station.url)
                                .ok()
                                .and_then(|u| u.host_str().map(str::to_owned))
                                .unwrap_or_default()
                        } else {
                            station.detail.clone()
                        }),
                ),
        )
        .child(
            div()
                .typeset(10., 16., FontWeight::BOLD)
                .text_color(theme.studio.accent_text)
                .child("LIVE"),
        )
        .child(
            icon_button(("station-favorite", i), icons::STAR, 32., 17., theme)
                .when(favorite, |el| el.text_color(gpui::rgb(0xffc747)))
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.radio_favorite(&station_to_favorite, cx)
                })),
        )
        .children(editable.then(|| {
            icon_button(("station-remove", i), icons::TRASH, 32., 16., theme).on_click(cx.listener(
                move |shell, _, _, cx| {
                    shell.settings.radio_stations.retain(|s| s.url != url);
                    shell.save();
                    cx.notify();
                },
            ))
        }))
}
