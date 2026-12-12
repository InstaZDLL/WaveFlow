use std::{collections::BTreeSet, ops::Range};

use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, rgba, size, Bounds, ClipboardItem, Context, Div,
    FontWeight, HighlightStyle, KeyDownEvent, MouseButton, Stateful, StyledText,
};
use unicode_segmentation::UnicodeSegmentation as _;
use waveflow_core::lyrics::{
    model::{join_words, split_words},
    Agent, AgentKind, Document, Line, Translation, Word,
};

use super::{Draft, Shell};
use crate::{
    assets::icons,
    theme::{Theme, ThemeMode},
    ui::{icon, icon_button, StudioStyled as _},
};

#[derive(Default)]
pub(super) struct State {
    selected: usize,
    expanded: BTreeSet<usize>,
    input: Option<Input>,
}

impl State {
    pub(super) fn selected(&self) -> usize {
        self.selected
    }

    pub(super) fn select(&mut self, index: usize) {
        self.selected = index;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Title,
    Artist,
    Album,
    Language,
    SingerName(usize),
    Lyric(usize),
    Section(usize),
    Backing(usize),
    TranslationLanguage(usize),
    Translation(usize),
    Romanization(usize),
}

impl Field {
    fn index(self) -> usize {
        match self {
            Self::Title | Self::Artist | Self::Album | Self::Language => 0,
            Self::SingerName(i)
            | Self::Lyric(i)
            | Self::Section(i)
            | Self::Backing(i)
            | Self::TranslationLanguage(i)
            | Self::Translation(i)
            | Self::Romanization(i) => i,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Album => "Album",
            Self::Language => "Language",
            Self::SingerName(_) => "Singer name",
            Self::Lyric(_) => "Lyric line",
            Self::Section(_) => "Section",
            Self::Backing(_) => "Backing vocals",
            Self::TranslationLanguage(_) => "Translation language",
            Self::Translation(_) => "Translation",
            Self::Romanization(_) => "Romanization",
        }
    }

    fn read(self, doc: &Document) -> String {
        let line = || doc.lines.get(self.index());
        let value = match self {
            Self::Title => doc.metadata.title.as_deref(),
            Self::Artist => doc.metadata.artist.as_deref(),
            Self::Album => doc.metadata.album.as_deref(),
            Self::Language => doc.metadata.language.as_deref(),
            Self::SingerName(i) => doc.agents.get(i).and_then(|singer| singer.name.as_deref()),
            Self::Lyric(_) => return line().map(Line::text).unwrap_or_default(),
            Self::Section(_) => line().and_then(|line| line.part.as_deref()),
            Self::Backing(_) => {
                return line()
                    .map(|line| join_words(&line.background))
                    .unwrap_or_default();
            }
            Self::TranslationLanguage(_) => line()
                .and_then(|line| line.translations.first())
                .and_then(|translation| translation.lang.as_deref()),
            Self::Translation(_) => line()
                .and_then(|line| line.translations.first())
                .map(|translation| translation.text.as_str()),
            Self::Romanization(_) => line().and_then(|line| line.romanization.as_deref()),
        };
        value.unwrap_or_default().to_owned()
    }

    fn write(self, doc: &mut Document, value: &str) {
        let value = value.trim();
        let some = || (!value.is_empty()).then(|| value.to_owned());
        match self {
            Self::Title => doc.metadata.title = some(),
            Self::Artist => doc.metadata.artist = some(),
            Self::Album => doc.metadata.album = some(),
            Self::Language => doc.metadata.language = some(),
            Self::SingerName(i) => {
                if let Some(agent) = doc.agents.get_mut(i) {
                    agent.name = some();
                }
            }
            field => {
                let Some(line) = doc.lines.get_mut(field.index()) else {
                    return;
                };
                match field {
                    Self::Lyric(_) => {
                        let begin = line.effective_begin();
                        rewrite_words(&mut line.words, value);
                        if line.effective_begin().is_none() {
                            line.begin_ms = begin;
                        }
                    }
                    Self::Section(_) => line.part = some(),
                    Self::Backing(_) => rewrite_words(&mut line.background, value),
                    Self::TranslationLanguage(_) | Self::Translation(_) => {
                        if line.translations.is_empty() && !value.is_empty() {
                            line.translations.push(Translation {
                                lang: None,
                                text: String::new(),
                            });
                        }
                        if let Some(translation) = line.translations.first_mut() {
                            if matches!(field, Self::TranslationLanguage(_)) {
                                translation.lang = some();
                            } else {
                                translation.text = value.to_owned();
                            }
                            if translation.lang.is_none() && translation.text.is_empty() {
                                line.translations.remove(0);
                            }
                        }
                    }
                    Self::Romanization(_) => {
                        if !line.romanization_words.is_empty() {
                            rewrite_words(&mut line.romanization_words, value);
                        }
                        line.romanization = some();
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
}

/// Keep every unchanged group, including its joined syllables. A correction
/// with the same word count inherits the replaced group's time range. When
/// words are inserted or removed, keep timestamps on the untouched ends.
fn rewrite_words(units: &mut Vec<Word>, value: &str) {
    if join_words(units) == value {
        return;
    }
    let fresh = split_words(value);
    let mut groups = Vec::<Vec<Word>>::new();
    let mut group = Vec::new();
    for unit in std::mem::take(units) {
        let joined = unit.joined;
        group.push(unit);
        if !joined {
            groups.push(std::mem::take(&mut group));
        }
    }
    if !group.is_empty() {
        groups.push(group);
    }
    let texts = groups
        .iter()
        .map(|group| join_words(group))
        .collect::<Vec<_>>();
    if groups.len() == fresh.len() {
        for ((group, text), mut word) in groups.into_iter().zip(texts).zip(fresh) {
            if text == word.text {
                units.extend(group);
            } else {
                word.begin_ms = group.first().and_then(|unit| unit.begin_ms);
                word.end_ms = group.last().and_then(|unit| unit.end_ms);
                units.push(word);
            }
        }
    } else {
        let shared = groups.len().min(fresh.len());
        let prefix = (0..shared)
            .take_while(|&i| texts[i] == fresh[i].text)
            .count();
        let suffix = (0..shared - prefix)
            .take_while(|&i| texts[texts.len() - i - 1] == fresh[fresh.len() - i - 1].text)
            .count();
        let last_group = groups.len() - suffix;
        let last_word = fresh.len() - suffix;
        let mut groups = groups.into_iter();
        units.extend(groups.by_ref().take(prefix).flatten());
        units.extend(fresh.into_iter().skip(prefix).take(last_word - prefix));
        units.extend(groups.skip(last_group - prefix).flatten());
    }
    if let Some(last) = units.last_mut() {
        last.joined = false;
    }
}

struct Input {
    field: Field,
    value: String,
    anchor: usize,
    position: usize,
}

impl Input {
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.position)..self.anchor.max(self.position)
    }

    fn navigate(&mut self, position: usize, extend: bool) {
        self.position = position;
        if !extend {
            self.anchor = position;
        }
    }

    fn replace(&mut self, text: &str) {
        let selection = self.selection();
        self.value.replace_range(selection.clone(), text);
        self.navigate(selection.start + text.len(), false);
    }

    fn boundary(&self, backwards: bool) -> usize {
        let mut offsets = self.value.grapheme_indices(true).map(|(index, _)| index);
        if backwards {
            offsets.rfind(|&index| index < self.position).unwrap_or(0)
        } else {
            offsets
                .find(|&index| index > self.position)
                .unwrap_or(self.value.len())
        }
    }
}

pub(super) fn commit(draft: &mut Draft) {
    let Some(input) = draft.lines.input.take() else {
        return;
    };
    if input.field.read(&draft.document) != input.value.trim() {
        draft.edit_document(|doc| input.field.write(doc, &input.value));
    }
}

fn update(shell: &mut Shell, cx: &mut Context<Shell>, edit: impl FnOnce(&mut Draft)) {
    if let Some(draft) = &mut shell.lyrics_controls.editor {
        edit(draft);
        cx.notify();
    }
}

fn insert_at(draft: &mut Draft, index: usize) {
    commit(draft);
    let index = index.min(draft.document.lines.len());
    draft.edit_document(|doc| doc.lines.insert(index, Line::default()));
    draft.lines.expanded = draft
        .lines
        .expanded
        .iter()
        .map(|&i| i + usize::from(i >= index))
        .collect();
    draft.lines.selected = index;
    draft.lines.input = Some(Input {
        field: Field::Lyric(index),
        value: String::new(),
        anchor: 0,
        position: 0,
    });
}

fn delete_at(draft: &mut Draft, index: usize) {
    commit(draft);
    if index >= draft.document.lines.len() {
        return;
    }
    draft.edit_document(|doc| {
        doc.lines.remove(index);
    });
    draft.lines.expanded = draft
        .lines
        .expanded
        .iter()
        .filter(|&&i| i != index)
        .map(|&i| i - usize::from(i > index))
        .collect();
    draft.lines.selected = index.min(draft.document.lines.len().saturating_sub(1));
}

pub(super) fn handle_key(shell: &mut Shell, event: &KeyDownEvent, cx: &mut Context<Shell>) -> bool {
    let Some(draft) = &mut shell.lyrics_controls.editor else {
        return false;
    };
    let key = &event.keystroke;
    let command = key.modifiers.control || key.modifiers.platform;
    if key.key == "tab" {
        let current = draft.lines.input.as_ref().map(|input| input.field);
        let next = next_field(draft, current, key.modifiers.shift);
        commit(draft);
        let value = next.read(&draft.document);
        draft.lines.input = Some(Input {
            field: next,
            position: value.len(),
            value,
            anchor: 0,
        });
        if let Field::Lyric(i) = next {
            draft.lines.selected = i;
        }
        cx.notify();
        return true;
    }
    let Some(input) = &mut draft.lines.input else {
        return false;
    };
    match key.key.as_str() {
        "escape" => draft.lines.input = None,
        "enter" => {
            let field = input.field;
            commit(draft);
            if let Field::Lyric(i) = field {
                if draft
                    .document
                    .lines
                    .get(i)
                    .is_some_and(|line| !line.words.is_empty())
                {
                    insert_at(draft, i + 1);
                }
            }
        }
        "a" if command => {
            input.anchor = 0;
            input.position = input.value.len();
        }
        "c" | "x" if command => {
            let selection = input.selection();
            if !selection.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(input.value[selection].to_owned()));
                if key.key == "x" {
                    input.replace("");
                }
            }
        }
        "v" if command => {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                input.replace(&text.replace(['\n', '\r'], " "));
            }
        }
        "left" | "right" => {
            let backwards = key.key == "left";
            let selection = input.selection();
            let position = if command {
                if backwards {
                    0
                } else {
                    input.value.len()
                }
            } else if selection.is_empty() || key.modifiers.shift {
                input.boundary(backwards)
            } else if backwards {
                selection.start
            } else {
                selection.end
            };
            input.navigate(position, key.modifiers.shift);
        }
        "home" | "end" => input.navigate(
            if key.key == "home" {
                0
            } else {
                input.value.len()
            },
            key.modifiers.shift,
        ),
        "backspace" | "delete" => {
            if input.selection().is_empty() {
                input.anchor = input.boundary(key.key == "backspace");
            }
            input.replace("");
        }
        _ if !command => {
            if let Some(value) = key
                .key_char
                .as_deref()
                .filter(|value| !value.chars().any(char::is_control))
            {
                input.replace(value);
            }
        }
        _ => return false,
    }
    cx.notify();
    true
}

fn next_field(draft: &Draft, field: Option<Field>, backwards: bool) -> Field {
    let mut fields = vec![Field::Title, Field::Artist, Field::Album, Field::Language];
    fields.extend((0..draft.document.agents.len()).map(Field::SingerName));
    for i in 0..draft.document.lines.len() {
        fields.push(Field::Lyric(i));
        if draft.lines.expanded.contains(&i) {
            fields.extend([
                Field::Section(i),
                Field::Backing(i),
                Field::TranslationLanguage(i),
                Field::Translation(i),
                Field::Romanization(i),
            ]);
        }
    }
    let i = fields.iter().position(|&other| Some(other) == field);
    let i = if backwards {
        i.and_then(|i| i.checked_sub(1)).unwrap_or(fields.len() - 1)
    } else {
        i.map_or(0, |i| (i + 1) % fields.len())
    };
    fields[i]
}

fn label(value: impl Into<gpui::SharedString>, theme: &Theme) -> Div {
    div()
        .typeset(11., 16., FontWeight::MEDIUM)
        .text_color(theme.studio.ink_3)
        .child(value.into())
}

fn field(
    draft: &Draft,
    field: Field,
    placeholder: &str,
    boxed: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let input = draft
        .lines
        .input
        .as_ref()
        .filter(|input| input.field == field);
    let selection = input.map(Input::selection).unwrap_or_default();
    let position = input.map(|input| input.position);
    let value = input.map_or_else(|| field.read(&draft.document), |input| input.value.clone());
    let pink = rgb(0xdb2777);
    let ink = theme.studio.ink;
    let text = if input.is_some() {
        StyledText::new(format!("{value} ")).with_highlights((!selection.is_empty()).then(|| {
            (
                selection.clone(),
                HighlightStyle {
                    background_color: Some(rgba(0xdb277766).into()),
                    ..Default::default()
                },
            )
        }))
    } else if value.is_empty() {
        StyledText::new(placeholder.to_owned()).with_highlights(
            Some((
                0..placeholder.len(),
                HighlightStyle {
                    color: Some(theme.studio.ink_3.into()),
                    ..Default::default()
                },
            ))
            .filter(|(range, _)| !range.is_empty()),
        )
    } else {
        StyledText::new(value)
    };
    let layout = text.layout().clone();
    let caret_layout = layout.clone();
    div()
        .id((field.label(), field.index()))
        .aria_label(match field {
            Field::Lyric(i) => format!("Lyric line {}", i + 1),
            _ => field.label().to_owned(),
        })
        .relative()
        .min_w_0()
        .h(px(if boxed { 34. } else { 30. }))
        .px(px(if boxed { 10. } else { 4. }))
        .when(boxed, |el| {
            el.rounded(px(8.))
                .border_1()
                .border_color(if position.is_some() {
                    pink
                } else {
                    theme.studio.line_strong
                })
                .bg(theme.studio.tone_strong)
        })
        .flex()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .typeset(14., 20., FontWeight::NORMAL)
        .text_color(ink)
        .cursor_text()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                shell.lyrics_controls.focus.focus(window, cx);
                update(shell, cx, |draft| {
                    if draft
                        .lines
                        .input
                        .as_ref()
                        .is_none_or(|input| input.field != field)
                    {
                        commit(draft);
                        let value = field.read(&draft.document);
                        draft.lines.input = Some(Input {
                            field,
                            value,
                            anchor: 0,
                            position: 0,
                        });
                    }
                    if let Field::Lyric(i) = field {
                        draft.lines.selected = i;
                    }
                    if let Some(input) = &mut draft.lines.input {
                        let at = layout
                            .index_for_position(event.position)
                            .unwrap_or_else(|i| i);
                        let at = input.value.floor_char_boundary(at.min(input.value.len()));
                        input.navigate(at, event.modifiers.shift);
                    }
                });
            }),
        )
        .child(text)
        .children(position.filter(|_| selection.is_empty()).map(|position| {
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    if let Some(origin) = caret_layout.position_for_index(position) {
                        window.paint_quad(fill(
                            Bounds::new(point(origin.x, origin.y + px(2.)), size(px(1.), px(16.))),
                            ink,
                        ));
                    }
                },
            )
            .absolute()
            .inset_0()
        }))
}

const VOICE_COLORS: [u32; 6] = [0xf59e0b, 0x38bdf8, 0xa78bfa, 0x34d399, 0xf472b6, 0xfb923c];

fn voice_dot(i: usize) -> Div {
    div()
        .size(px(8.))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(VOICE_COLORS[i % VOICE_COLORS.len()]))
}

fn quiet_button(
    id: impl Into<gpui::ElementId>,
    title: &'static str,
    glyph: &'static str,
    theme: &Theme,
) -> Stateful<Div> {
    let tone = theme.studio.tone_strong;
    div()
        .id(id)
        .aria_label(title)
        .flex()
        .items_center()
        .gap(px(6.))
        .h(px(26.))
        .px(px(10.))
        .rounded_full()
        .border_1()
        .border_color(theme.studio.line_strong)
        .typeset(12., 16., FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |el| el.bg(tone))
        .child(icon(glyph, 13.))
        .child(title)
}

fn singers(draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(label("SINGERS", theme))
        .children(draft.document.agents.is_empty().then(|| {
            div()
                .typeset(14., 20., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child("One voice. Add singers for a duet.")
        }))
        .children(draft.document.agents.iter().enumerate().map(|(i, singer)| {
            let label = match singer.kind {
                AgentKind::Person => "solo",
                AgentKind::Group => "group",
                AgentKind::Other => "other",
            };
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(26.))
                .pl(px(9.))
                .pr(px(3.))
                .rounded_full()
                .border_1()
                .border_color(theme.studio.line_strong)
                .child(voice_dot(i))
                .child(
                    field(draft, Field::SingerName(i), &singer.id, false, theme, cx)
                        .w(px(108.))
                        .h(px(24.)),
                )
                .child(
                    div()
                        .id(("lyrics-singer-kind", i))
                        .aria_label("Change singer type")
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(4.))
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .cursor_pointer()
                        .child(label)
                        .child(icon(icons::CHEVRON_DOWN, 12.))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            update(shell, cx, |draft| {
                                commit(draft);
                                draft.edit_document(|doc| {
                                    if let Some(singer) = doc.agents.get_mut(i) {
                                        singer.kind = if singer.kind == AgentKind::Person {
                                            AgentKind::Group
                                        } else {
                                            AgentKind::Person
                                        };
                                    }
                                });
                            })
                        })),
                )
                .child(
                    icon_button(("lyrics-remove-singer", i), icons::X, 20., 12., theme)
                        .aria_label("Remove singer")
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            update(shell, cx, |draft| {
                                commit(draft);
                                draft.edit_document(|doc| {
                                    if i < doc.agents.len() {
                                        let id = doc.agents.remove(i).id;
                                        for line in &mut doc.lines {
                                            if line.agent.as_deref() == Some(id.as_str()) {
                                                line.agent = None;
                                            }
                                        }
                                    }
                                });
                            })
                        })),
                )
        }))
        .child(
            quiet_button("lyrics-add-singer", "Add singer", icons::USERS, theme).on_click(
                cx.listener(|shell, _, _, cx| {
                    update(shell, cx, |draft| {
                        commit(draft);
                        draft.edit_document(|doc| {
                            let id = (1..)
                                .map(|n| format!("v{n}"))
                                .find(|id| doc.agent(id).is_none())
                                .expect("unused singer id");
                            doc.agents.push(Agent {
                                id,
                                kind: AgentKind::Person,
                                name: None,
                            });
                        });
                    })
                }),
            ),
        )
}

fn detail_row(title: &'static str, content: impl IntoElement, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(label(title, theme).w(px(128.)).flex_shrink_0())
        .child(div().min_w_0().flex_1().child(content))
}

fn details(draft: &Draft, line: &Line, i: usize, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let singer = line
        .agent
        .as_deref()
        .and_then(|id| draft.document.agent(id));
    let name = singer
        .map(|singer| singer.name.as_deref().unwrap_or(&singer.id))
        .unwrap_or("Lead");
    let select_singer = div()
        .id(("lyrics-line-singer", i))
        .aria_label("Change line singer")
        .h(px(34.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.studio.tone_strong)
        .px(px(10.))
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .typeset(14., 20., FontWeight::NORMAL)
        .child(name.to_owned())
        .child(icon(icons::CHEVRON_DOWN, 14.))
        .on_click(cx.listener(move |shell, _, _, cx| {
            update(shell, cx, |draft| {
                commit(draft);
                draft.edit_document(|doc| {
                    let Some(line) = doc.lines.get_mut(i) else {
                        return;
                    };
                    let current = doc
                        .agents
                        .iter()
                        .position(|singer| line.agent.as_deref() == Some(&singer.id));
                    line.agent = doc
                        .agents
                        .get(current.map_or(0, |i| i + 1))
                        .map(|agent| agent.id.clone());
                });
            })
        }));
    div()
        .mt(px(4.))
        .mb(px(8.))
        .pl(px(58.))
        .pr(px(12.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(detail_row("SINGER", select_singer, theme))
        .child(detail_row(
            "SECTION",
            field(draft, Field::Section(i), "Verse, chorus…", true, theme, cx),
            theme,
        ))
        .child(detail_row(
            "BACKING VOCALS",
            field(draft, Field::Backing(i), "", true, theme, cx),
            theme,
        ))
        .child(detail_row(
            "TRANSLATION",
            div()
                .flex()
                .gap(px(8.))
                .child(
                    field(
                        draft,
                        Field::TranslationLanguage(i),
                        "Language",
                        true,
                        theme,
                        cx,
                    )
                    .w(px(80.))
                    .flex_shrink_0(),
                )
                .child(field(draft, Field::Translation(i), "", true, theme, cx).flex_1()),
            theme,
        ))
        .child(detail_row(
            "ROMANIZATION",
            field(draft, Field::Romanization(i), "", true, theme, cx),
            theme,
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    quiet_button(
                        ("lyrics-insert-below", i),
                        "Insert below",
                        icons::PLUS,
                        theme,
                    )
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        update(shell, cx, |draft| insert_at(draft, i + 1))
                    })),
                )
                .child(
                    quiet_button(
                        ("lyrics-remove-line", i),
                        "Remove line",
                        icons::TRASH,
                        theme,
                    )
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        update(shell, cx, |draft| delete_at(draft, i))
                    })),
                ),
        )
}

fn time_label(begin: Option<u64>) -> String {
    begin.map_or_else(
        || "—".into(),
        |ms| format!("{}:{:02}.{:02}", ms / 60_000, ms / 1000 % 60, ms / 10 % 100),
    )
}

fn line_row(draft: &Draft, line: &Line, i: usize, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let open = draft.lines.expanded.contains(&i);
    let selected = draft
        .lines
        .selected
        .min(draft.document.lines.len().saturating_sub(1))
        == i;
    let voice = draft
        .document
        .agents
        .iter()
        .position(|singer| line.agent.as_deref() == Some(&singer.id));
    let annotations = [
        (!line.background.is_empty()).then_some("BACKING"),
        line.translations
            .iter()
            .any(|t| !t.text.is_empty())
            .then_some("TRANSL."),
        line.romanization.is_some().then_some("ROM."),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let (selected_bg, selected_edge) = match theme.mode() {
        ThemeMode::Dark => (rgba(0x50072460), rgb(0x831843)),
        ThemeMode::Light => (rgb(0xfdf2f8), rgb(0xfbcfe8)),
    };
    div()
        .rounded(px(8.))
        .border_1()
        .border_color(if selected { selected_edge } else { rgba(0) })
        .when(selected, |el| el.bg(selected_bg))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(36.))
                .px(px(6.))
                .gap(px(8.))
                .child(
                    icon_button(
                        ("lyrics-line-details", i),
                        if open {
                            icons::CHEVRON_DOWN
                        } else {
                            icons::CHEVRON_RIGHT
                        },
                        24.,
                        14.,
                        theme,
                    )
                    .aria_label(if open {
                        "Hide line details"
                    } else {
                        "Show line details"
                    })
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        update(shell, cx, |draft| {
                            commit(draft);
                            draft.lines.selected = i;
                            if !draft.lines.expanded.remove(&i) {
                                draft.lines.expanded.insert(i);
                            }
                        })
                    })),
                )
                .child(
                    div()
                        .w(px(26.))
                        .flex_shrink_0()
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_right()
                        .text_color(theme.studio.ink_3)
                        .child((i + 1).to_string()),
                )
                .child(
                    div()
                        .size(px(8.))
                        .flex_shrink_0()
                        .children(voice.map(voice_dot)),
                )
                .child(field(draft, Field::Lyric(i), "Enter a line", false, theme, cx).flex_1())
                .children((!annotations.is_empty()).then(|| {
                    div()
                        .flex_shrink_0()
                        .typeset(10., 14., FontWeight::MEDIUM)
                        .text_color(rgb(0xec4899))
                        .child(annotations)
                }))
                .child(
                    div()
                        .w(px(106.))
                        .flex_shrink_0()
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(time_label(line.effective_begin())),
                ),
        )
        .children(open.then(|| details(draft, line, i, theme, cx)))
}

pub(super) fn render(
    _shell: &Shell,
    draft: &Draft,
    theme: &Theme,
    cx: &mut Context<Shell>,
    view_switcher: impl IntoElement,
) -> impl IntoElement {
    div()
        .id("lyrics-lines-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(24.))
        .flex()
        .flex_col()
        .gap(px(20.))
        .child(
            div().flex().flex_wrap().gap(px(12.)).children(
                [Field::Title, Field::Artist, Field::Album, Field::Language]
                    .into_iter()
                    .map(|meta| {
                        let language = meta == Field::Language;
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .when(language, |el| el.w(px(112.)))
                            .when(!language, |el| el.flex_1().min_w(px(152.)))
                            .child(label(meta.label().to_uppercase(), theme))
                            .child(field(
                                draft,
                                meta,
                                if language { "en" } else { "" },
                                true,
                                theme,
                                cx,
                            ))
                    }),
            ),
        )
        .child(singers(draft, theme, cx))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(label(
                    format!("LINES · {}", draft.document.lines.len()),
                    theme,
                ))
                .child(view_switcher),
        )
        .child(
            div().flex().flex_col().gap(px(2.)).children(
                draft
                    .document
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, line)| line_row(draft, line, i, theme, cx)),
            ),
        )
        .child(div().flex().child(
            quiet_button("lyrics-add-line", "Add line", icons::PLUS, theme).on_click(cx.listener(
                |shell, _, _, cx| {
                    update(shell, cx, |draft| {
                        insert_at(draft, draft.document.lines.len());
                    })
                },
            )),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_one_sung_word_keeps_its_span_and_adjacent_syllables() {
        let mut units = vec![
            Word {
                joined: true,
                ..Word::timed("Hel", 10, Some(100))
            },
            Word::timed("lo", 100, Some(300)),
            Word::timed("whirled", 350, Some(700)),
        ];
        let original = units.clone();
        rewrite_words(&mut units, "Hello world");

        assert_eq!(units[..2], original[..2]);
        assert_eq!(units[2], Word::timed("world", 350, Some(700)));
    }

    #[test]
    fn inserting_lyric_words_preserves_timing_and_readings() {
        let mut document = Document {
            lines: vec![Line {
                words: vec![
                    Word::timed("one", 100, Some(200)),
                    Word::timed("two", 500, Some(700)),
                ],
                background: vec![Word::timed("ah", 450, Some(650))],
                romanization: Some("reading".into()),
                romanization_words: vec![Word::timed("reading", 100, Some(700))],
                translations: vec![Translation {
                    lang: Some("fr".into()),
                    text: "traduction".into(),
                }],
                ..Line::default()
            }],
            ..Document::default()
        };
        let original = document.lines[0].clone();

        Field::Lyric(0).write(&mut document, "one and then two");
        let line = &document.lines[0];
        assert_eq!(line.words[0], original.words[0]);
        assert_eq!(line.words[3], original.words[1]);
        assert_eq!(line.background, original.background);
        assert_eq!(line.romanization, original.romanization);
        assert_eq!(line.romanization_words, original.romanization_words);
        assert_eq!(line.translations, original.translations);
    }
}
