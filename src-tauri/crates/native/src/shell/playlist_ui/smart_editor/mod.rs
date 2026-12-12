mod model;

pub(super) use model::SmartDraft;

use gpui::{div, prelude::*, px, Context, Div, FontWeight, Rgba, Stateful};
use waveflow_core::smart_playlists::custom::{CustomRules, CustomSort, Predicate, RuleNode};

use super::{detail, overlay, Draft, Field, Overlay, Shell, Theme};
use crate::{
    assets::icons,
    imported_smart::needs_analysis,
    ui::{icon, icon_button, StudioStyled as _},
};
use model::{Kind, Menu, Node, Value, PREDICATES};

const SORTS: &[(CustomSort, &str)] = &[
    (CustomSort::AddedDesc, "Recently added"),
    (CustomSort::AddedAsc, "Oldest added"),
    (CustomSort::YearDesc, "Year (descending)"),
    (CustomSort::YearAsc, "Year (ascending)"),
    (CustomSort::TitleAsc, "Title (A → Z)"),
    (CustomSort::ArtistAsc, "Artist (A → Z)"),
    (CustomSort::Random, "Random"),
];
const FORMATS: &[&str] = &[
    "FLAC", "MP3", "AAC", "ALAC", "OGG", "Opus", "WAV", "AIFF", "WavPack", "APE", "DSF", "DFF",
];

#[derive(Clone, Copy)]
enum Template {
    Recent,
    NeverPlayed,
    Favourites,
    Forgotten,
    HiRes,
    UpTempo,
}

const TEMPLATES: &[(Template, &str)] = &[
    (Template::Recent, "Recently added"),
    (Template::NeverPlayed, "Never played"),
    (Template::Favourites, "Favourites"),
    (Template::Forgotten, "Forgotten"),
    (Template::HiRes, "Hi-Res"),
    (Template::UpTempo, "Up-tempo"),
];

impl Template {
    fn rules(self) -> CustomRules {
        use Predicate as P;
        let leaf = |predicate| RuleNode::Leaf { predicate };
        let (children, sort, limit) = match self {
            Self::Recent => (
                vec![leaf(P::AddedInLastDays { value: 30 })],
                CustomSort::AddedDesc,
                Some(100),
            ),
            Self::NeverPlayed => (
                vec![leaf(P::PlayCountMax { value: 0 })],
                CustomSort::Random,
                Some(100),
            ),
            Self::Favourites => (
                vec![leaf(P::Liked), leaf(P::RatingMin { value: 204 })],
                CustomSort::AddedDesc,
                None,
            ),
            Self::Forgotten => (
                vec![
                    leaf(P::PlayCountMin { value: 1 }),
                    RuleNode::Not {
                        child: Box::new(leaf(P::PlayedInLastDays { value: 180 })),
                    },
                ],
                CustomSort::Random,
                Some(100),
            ),
            Self::HiRes => (vec![leaf(P::HiRes)], CustomSort::AddedDesc, None),
            Self::UpTempo => (
                vec![
                    leaf(P::BpmMin { value: 120. }),
                    leaf(P::BpmMax { value: 180. }),
                ],
                CustomSort::Random,
                Some(50),
            ),
        };
        CustomRules {
            tree: RuleNode::All { children },
            sort: Some(sort),
            limit,
        }
    }
}

pub(super) fn render(
    shell: &Shell,
    draft: &Draft,
    smart: &SmartDraft,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let editing = draft.id.is_some();
    let rules = smart.rules();
    let count = if let Some(legacy) = smart.legacy.as_ref().filter(|_| !smart.changed) {
        let count = legacy.matched_count(
            &shell.library,
            &shell.settings.liked,
            &shell.settings.ratings,
        );
        Some((count, count))
    } else {
        rules.as_ref().map(|rules| shell.preview_smart_rules(rules))
    };
    let status = match count {
        Some((total, kept)) if total != kept => format!("{kept} kept of {total} matching"),
        Some((1, _)) => "1 track matches".into(),
        Some((total, _)) => format!("{total} tracks match"),
        None => "Enter a valid condition or track limit".into(),
    };
    let sort = SORTS
        .iter()
        .find(|(option, _)| std::mem::discriminant(option) == std::mem::discriminant(&smart.sort))
        .map_or(SORTS[0].1, |(_, name)| *name);
    let selector_width = 164.;
    let analysis = rules.as_ref().filter(|rules| needs_analysis(&rules.tree));
    let valid = draft.valid();
    div().id("smart-playlist-dialog").occlude()
        .w(px(768.)).max_w(gpui::relative(0.94)).max_h(gpui::relative(0.90))
        .flex().flex_col().overflow_hidden().rounded(px(24.)).border_1()
        .border_color(theme.studio.line).bg(theme.preset.player_surface()).text_color(theme.studio.ink).shadow_lg()
        .child(div().flex_shrink_0().h(px(66.)).px(px(24.)).border_b_1().border_color(theme.studio.line)
            .flex().items_center().gap(px(8.))
            .child(div().text_color(gpui::rgb(0x8c4bff)).child(icon(icons::SPARKLES, 18.)))
            .child(div().flex_1().typeset(18., 24., FontWeight::BOLD)
                .child(if editing {"Edit smart playlist"} else {"New smart playlist"}))
            .child(icon_button("smart-playlist-close", icons::X, 32., 16., theme)
                .aria_label("Close smart playlist editor")
                .on_click(cx.listener(|shell, _, window, cx| shell.close_playlist_overlay(window, cx)))))
        .child(div().id("smart-playlist-scroll").flex_1().min_h_0().overflow_y_scroll()
            .flex().flex_col().p(px(24.)).gap(px(12.))
            .child(overlay::input(Field::Name, "NAME", "My 2024 favourites", draft, theme, cx))
            .child(overlay::input(Field::Description, "DESCRIPTION", "Optional", draft, theme, cx))
            .child(div().flex().items_center().justify_between().gap(px(8.)).mt(px(8.))
                .child(div().typeset(14., 20., FontWeight::BOLD).child("Rules"))
                .child(div().flex().items_center().gap(px(6.))
                    .child(div().text_color(theme.studio.ink_3).child(icon(icons::SPARKLES, 13.)))
                    .child(detail("Template", theme))
                    .child(select("smart-template".into(), Menu::Template, "Start from a template…", 26., theme, cx).w(px(selector_width)))))
            .children((smart.menu == Some(Menu::Template)).then(|| {
                options("smart-template-options".into(), theme).w(px(selector_width)).self_end().children(TEMPLATES.iter().enumerate().map(|(i,(template,label))| {
                    let template = *template;
                    option(("smart-template-option", i), *label, theme)
                        .on_click(change(cx, move |smart| {
                            let legacy = smart.legacy.take();
                            *smart = SmartDraft::from_rules(template.rules());
                            smart.legacy = legacy;
                            smart.changed = true;
                        }))
                }))
            }))
            .child(div().pb(px(7.)).border_b_1().border_color(theme.studio.line)
                .typeset(12., 17., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                .child("Combine conditions with AND / OR / NOT. Click AND or OR to flip the group operator."))
            .child(tree(&smart.tree, &[], false, shell, draft, smart, theme, cx))
            .children(analysis.map(|_| analysis_status(shell, theme, cx)))
            .child(div().mt(px(7.)).pb(px(8.)).border_b_1().border_color(theme.studio.line)
                .typeset(14., 20., FontWeight::BOLD).child("Sort & limit"))
            .child(div().flex().flex_col().gap(px(5.))
                .child(overlay::field_label("SORT BY", theme))
                .child(select("smart-sort".into(), Menu::Sort, sort, 38., theme, cx))
                .children((smart.menu == Some(Menu::Sort)).then(|| {
                    options("smart-sort-options".into(), theme).children(SORTS.iter().enumerate().map(|(i,(sort,name))| {
                        let sort = sort.clone();
                        option(("smart-sort-option", i), *name, theme).on_click(change(cx, move |smart| smart.sort = sort.clone()))
                    }))
                })))
            .child(overlay::input(Field::Limit, "MAX TRACKS", "Unlimited", draft, theme, cx)))
        .child(div().h(px(69.)).flex_shrink_0().px(px(24.)).border_t_1().border_color(theme.studio.line)
            .flex().items_center().gap(px(8.))
            .child(div().flex_1().typeset(14., 20., FontWeight::NORMAL)
                .text_color(if draft.error.is_some() { gpui::rgb(0xf87171).into() } else { theme.studio.ink_3 })
                .child(draft.error.clone().unwrap_or(status)))
            .child(footer_button("smart-cancel", "Cancel", false, theme)
                .on_click(cx.listener(|shell, _, window, cx| shell.close_playlist_overlay(window, cx))))
            .child(footer_button("smart-create", if editing {"Save changes"} else {"Create"}, true, theme)
                .aria_label(if valid && editing {"Save changes"} else if editing {"Save smart playlist"} else {"Create smart playlist"})
                .on_click(cx.listener(|shell, _, window, cx| shell.submit_playlist(window, cx)))))
}

fn footer_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(36.))
        .px(px(20.))
        .rounded_full()
        .flex()
        .items_center()
        .cursor_pointer()
        .typeset(14., 20., FontWeight::SEMIBOLD)
        .when(primary, |b| {
            b.bg(theme.studio.ink).text_color(theme.studio.surface)
        })
        .when(!primary, |b| b.hover(|b| b.bg(theme.zinc_mode(1, 8))))
        .child(label)
}

fn analysis_status(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let missing = shell.library.tracks.iter().any(|track| {
        !shell
            .settings
            .archive_playlist_metadata
            .analysis
            .contains_key(&track.path)
    });
    let busy = shell.playlist_ui.analysis.is_some();
    let failures = shell.playlist_ui.analysis_failures;
    let text = if busy {
        "Analyzing library…".into()
    } else if failures > 0 {
        format!(
            "{} could not be analyzed",
            super::super::views::count(failures, "track")
        )
    } else if missing {
        "Analyze the library to match the audio criteria.".into()
    } else {
        "Audio analysis ready".into()
    };
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(detail(text, theme))
        .children((missing || busy).then(|| {
            compact(
                "smart-analyze".into(),
                if busy {
                    "Cancel analysis"
                } else {
                    "Analyze library"
                },
                if busy { icons::X } else { icons::AUDIO_LINES },
                theme,
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                if busy {
                    shell.playlist_ui.cancel_analysis();
                    cx.notify();
                } else {
                    shell.analyze_smart_library(cx);
                }
            }))
        }))
}

#[allow(clippy::too_many_arguments)]
fn tree(
    node: &Node,
    path: &[usize],
    removable: bool,
    shell: &Shell,
    draft: &Draft,
    smart: &SmartDraft,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let id = tree_id(path);
    match node {
        Node::Group { any, children } => {
            let any = *any;
            let tint: Rgba = if any {
                gpui::rgb(0x8c4bff).into()
            } else {
                theme.studio.accent
            };
            let label = if any { "OR" } else { "AND" };
            let desc = if children.is_empty() {
                if any {
                    "(no tracks)".into()
                } else {
                    "(entire library)".into()
                }
            } else if children.len() == 1 {
                "1 condition".into()
            } else {
                format!("{} conditions", children.len())
            };
            div()
                .p(px(12.))
                .rounded(px(16.))
                .border_1()
                .border_color(tint.opacity(0.35))
                .bg(tint.opacity(0.055))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            badge(format!("{id}-operator"), label, tint)
                                .aria_label(if any {
                                    "Change OR to AND"
                                } else {
                                    "Change AND to OR"
                                })
                                .on_click(change(cx, {
                                    let path = path.to_vec();
                                    move |smart| {
                                        if let Some(Node::Group { any, .. }) =
                                            smart.tree.at_mut(&path)
                                        {
                                            *any = !*any;
                                        }
                                    }
                                })),
                        )
                        .child(detail(desc, theme).flex_1())
                        .children(removable.then(|| delete(path, theme, cx))),
                )
                .children((!children.is_empty()).then(|| {
                    div()
                        .pl(px(12.))
                        .border_l_2()
                        .border_color(theme.studio.line_strong)
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(children.iter().enumerate().map(|(index, child)| {
                            let mut child_path = path.to_vec();
                            child_path.push(index);
                            tree(child, &child_path, true, shell, draft, smart, theme, cx)
                        }))
                }))
                .child(
                    div().mt(px(3.)).flex().flex_wrap().gap(px(6.)).children(
                        [
                            ("Condition", icons::PLUS, Node::condition()),
                            ("OR group", icons::FOLDER_TREE, Node::group(true)),
                            ("AND group", icons::FOLDER_TREE, Node::group(false)),
                            (
                                "NOT",
                                icons::BAN,
                                Node::Not(Box::new(Node::Condition(model::Condition::new(
                                    Kind::Liked,
                                )))),
                            ),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, (label, glyph, new))| {
                            let path = path.to_vec();
                            compact(format!("{id}-add-{i}"), label, glyph, theme).on_click(change(
                                cx,
                                move |smart| {
                                    if let Some(Node::Group { children, .. }) =
                                        smart.tree.at_mut(&path)
                                    {
                                        children.push(new.clone());
                                    }
                                },
                            ))
                        }),
                    ),
                )
        }
        Node::Not(child) => {
            let mut path_child = path.to_vec();
            path_child.push(0);
            div()
                .p(px(12.))
                .rounded(px(14.))
                .border_1()
                .border_color(gpui::rgba(0xf59e0b66))
                .bg(gpui::rgba(0xf59e0b0f))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(badge(
                            format!("{id}-not"),
                            "NOT",
                            gpui::rgb(0xb45309).into(),
                        ))
                        .child(detail("Excludes anything matching the child", theme).flex_1())
                        .children(removable.then(|| delete(path, theme, cx))),
                )
                .child(tree(
                    child,
                    &path_child,
                    false,
                    shell,
                    draft,
                    smart,
                    theme,
                    cx,
                ))
        }
        Node::Condition(condition) => {
            let paths = path.to_vec();
            let (label, _, _) = condition.kind.spec();
            div()
                .p(px(10.))
                .rounded(px(12.))
                .border_1()
                .border_color(theme.studio.line_strong)
                .bg(theme.studio.tone.opacity(0.65))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            select(
                                format!("{id}-predicate"),
                                Menu::Predicate(paths.clone()),
                                label,
                                30.,
                                theme,
                                cx,
                            )
                            .w(px(170.))
                            .max_w_full(),
                        )
                        .children(condition_value(
                            condition,
                            path,
                            draft,
                            &shell.settings.archive_playlist_metadata,
                            theme,
                            cx,
                        ))
                        .child(div().flex_1())
                        .children(removable.then(|| delete(path, theme, cx))),
                )
                .children(
                    (smart.menu == Some(Menu::Predicate(paths.clone()))).then(|| {
                        options(format!("{id}-predicate-options"), theme).children(
                            PREDICATES
                                .iter()
                                .enumerate()
                                .map(|(i, (kind, label, _, _))| {
                                    let kind = *kind;
                                    let path = paths.clone();
                                    option(format!("{id}-predicate-{i}"), *label, theme).on_click(
                                        change(cx, move |smart| {
                                            if let Some(Node::Condition(c)) =
                                                smart.tree.at_mut(&path)
                                            {
                                                if c.kind != kind {
                                                    *c = model::Condition::new(kind);
                                                }
                                            }
                                        }),
                                    )
                                }),
                        )
                    }),
                )
                .children((smart.menu == Some(Menu::Genre(paths.clone()))).then(|| {
                    let genres = &shell.settings.archive_playlist_metadata.genres;
                    options(format!("{id}-genre-options"), theme)
                        .children(
                            genres
                                .is_empty()
                                .then(|| detail("No genres in this library", theme).p(px(8.))),
                        )
                        .children(genres.iter().map(|(&value, name)| {
                            choice(
                                format!("{id}-genre-{value}"),
                                name.clone(),
                                path,
                                value.to_string(),
                                theme,
                                cx,
                            )
                        }))
                }))
                .children((smart.menu == Some(Menu::Format(paths.clone()))).then(|| {
                    options(format!("{id}-format-options"), theme).children(
                        FORMATS.iter().enumerate().map(|(i, name)| {
                            choice(
                                format!("{id}-format-{i}"),
                                (*name).into(),
                                path,
                                (*name).into(),
                                theme,
                                cx,
                            )
                        }),
                    )
                }))
                .children((smart.menu == Some(Menu::Tag(paths))).then(|| {
                    let tags: std::collections::BTreeSet<_> = shell
                        .library
                        .tracks
                        .iter()
                        .flat_map(|track| track.smart_tags.iter().map(|(tag, _)| tag.as_str()))
                        .collect();
                    options(format!("{id}-tag-options"), theme)
                        .children(
                            tags.is_empty()
                                .then(|| detail("No extra tags in this library", theme).p(px(8.))),
                        )
                        .children(tags.into_iter().enumerate().map(|(i, name)| {
                            choice(
                                format!("{id}-tag-{i}"),
                                name.into(),
                                path,
                                name.into(),
                                theme,
                                cx,
                            )
                        }))
                }))
        }
    }
}

fn condition_value(
    condition: &model::Condition,
    path: &[usize],
    draft: &Draft,
    metadata: &crate::imported_smart::ArchiveMetadata,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Vec<Div> {
    let (_, kind, _) = condition.kind.spec();
    if kind == Value::None {
        return vec![];
    }
    let id = tree_id(path);
    if matches!(kind, Value::Genre | Value::Format) {
        let name = if kind == Value::Genre {
            condition
                .value
                .parse::<i64>()
                .ok()
                .and_then(|id| metadata.genres.get(&id).map(String::as_str))
                .unwrap_or("Pick a genre…")
        } else {
            &condition.value
        };
        let menu = if kind == Value::Genre {
            Menu::Genre(path.to_vec())
        } else {
            Menu::Format(path.to_vec())
        };
        return vec![div().w(px(160.)).max_w_full().child(select(
            format!("{id}-choice"),
            menu,
            name,
            30.,
            theme,
            cx,
        ))];
    }
    let placeholder = if matches!(kind, Value::Tag | Value::TagText) {
        "Tag name…"
    } else if condition.kind == Kind::PathContains {
        "Folder or path…"
    } else if kind == Value::Rating {
        "Stars"
    } else if kind == Value::Text {
        "Contains…"
    } else {
        "Value…"
    };
    let mut fields = vec![div()
        .w(px(160.))
        .max_w_full()
        .flex()
        .items_center()
        .gap(px(2.))
        .child(
            overlay::text_input(
                format!("{id}-value"),
                Field::RuleValue(path.to_vec(), false),
                placeholder,
                30.,
                draft,
                theme,
                cx,
            )
            .flex_1(),
        )
        .children(matches!(kind, Value::Tag | Value::TagText).then(|| {
            icon_button(
                format!("{id}-pick-tag"),
                icons::CHEVRON_DOWN,
                26.,
                14.,
                theme,
            )
            .aria_label("Pick a tag from the library")
            .on_click(cx.listener({
                let menu = Menu::Tag(path.to_vec());
                move |shell, _, _, cx| toggle_menu(shell, &menu, cx)
            }))
        }))];
    if kind == Value::TagText {
        fields.push(div().w(px(160.)).max_w_full().child(overlay::text_input(
            format!("{id}-text"),
            Field::RuleValue(path.to_vec(), true),
            "Contains…",
            30.,
            draft,
            theme,
            cx,
        )));
    }
    fields
}

fn tree_id(path: &[usize]) -> String {
    let mut id = String::from("smart-tree");
    for part in path {
        id.push('-');
        id.push_str(&part.to_string());
    }
    id
}

type EditorClick = Box<dyn Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App)>;

fn change(cx: &mut Context<Shell>, edit: impl Fn(&mut SmartDraft) + 'static) -> EditorClick {
    Box::new(cx.listener(move |shell, _, _, cx| {
        if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
            if let Some(smart) = &mut draft.smart {
                edit(smart);
                smart.changed = true;
                smart.menu = None;
                draft.selected = false;
                draft.error = None;
                if matches!(draft.field, Field::RuleValue(_, _)) {
                    draft.field = Field::Name;
                }
                cx.notify();
            }
        }
    }))
}

fn compact(id: String, label: &'static str, glyph: &'static str, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.))
        .px(px(8.))
        .gap(px(4.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .bg(theme.studio.tone_strong)
        .hover(|s| s.bg(theme.studio.line_strong))
        .cursor_pointer()
        .typeset(12., 16., FontWeight::MEDIUM)
        .child(icon(glyph, 12.))
        .child(label)
}

fn badge(id: String, label: &'static str, tint: Rgba) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.))
        .px(px(9.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .cursor_pointer()
        .bg(tint)
        .text_color(gpui::white())
        .typeset(13., 17., FontWeight::BOLD)
        .child(label)
}

fn delete(path: &[usize], theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    let id = format!("{}-remove", tree_id(path));
    let path = path.to_vec();
    icon_button(id, icons::TRASH, 26., 14., theme)
        .aria_label("Delete rule")
        .on_click(change(cx, move |smart| smart.tree.remove(&path)))
}

fn select(
    id: String,
    menu: Menu,
    label: &str,
    height: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(height))
        .px(px(if height > 30. { 12. } else { 8. }))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.zinc_mode(0, 8))
        .cursor_pointer()
        .typeset(
            if height > 30. { 14. } else { 12. },
            18.,
            FontWeight::NORMAL,
        )
        .child(div().flex_1().min_w_0().truncate().child(label.to_owned()))
        .child(
            div()
                .text_color(theme.studio.ink_3)
                .child(icon(icons::CHEVRON_DOWN, 14.)),
        )
        .on_click(cx.listener(move |shell, _, _, cx| toggle_menu(shell, &menu, cx)))
}

fn toggle_menu(shell: &mut Shell, menu: &Menu, cx: &mut Context<Shell>) {
    if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
        if let Some(smart) = &mut draft.smart {
            smart.menu = (smart.menu.as_ref() != Some(menu)).then(|| menu.clone());
            cx.notify();
        }
    }
}

fn options(id: String, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .max_h(px(178.))
        .flex_shrink_0()
        .overflow_y_scroll()
        .p(px(4.))
        .bg(theme.studio.surface)
        .border_1()
        .border_color(theme.studio.line_strong)
        .rounded(px(8.))
}

fn option(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .cursor_pointer()
        .hover(|s| s.bg(theme.studio.tone_strong))
        .typeset(13., 18., FontWeight::NORMAL)
        .child(label.into())
}

fn choice(
    id: impl Into<gpui::ElementId>,
    label: String,
    path: &[usize],
    value: String,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let path = path.to_vec();
    option(id, label, theme).on_click(change(cx, move |smart| {
        if let Some(Node::Condition(c)) = smart.tree.at_mut(&path) {
            c.value = value.clone();
        }
    }))
}
