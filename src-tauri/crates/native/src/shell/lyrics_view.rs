use std::{cell::Cell, ops::Range, rc::Rc};

use gpui::{
    div, point, prelude::*, px, size, AnyElement, App, Bounds, ContentMask, Div, Element,
    ElementId, FontWeight, GlobalElementId, HighlightStyle, InspectorElementId, LayoutId, Pixels,
    Rgba, ScrollHandle, SharedString, Size, Stateful, StyledText, Window,
};
use waveflow_core::lyrics::{model::join_words, Document, Line, Word};

use super::{Shell, WHITE};
use crate::{
    library::LyricsLocalization,
    theme::{Theme, ThemeMode},
    ui::StudioStyled as _,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Surface {
    Panel,
    Immersive,
    Mini,
}

impl Surface {
    fn is_panel(self) -> bool {
        self == Self::Panel
    }

    pub(super) fn gap(self, synced: bool) -> f32 {
        match self {
            Self::Panel if synced => 12.,
            Self::Panel => 0.,
            Self::Immersive => 24.,
            Self::Mini => 9.,
        }
    }

    fn reading(self) -> (f32, f32, FontWeight) {
        match self {
            Self::Panel => (14., 20., FontWeight::NORMAL),
            Self::Immersive => (24., 30., FontWeight::SEMIBOLD),
            Self::Mini => (14., 20., FontWeight::SEMIBOLD),
        }
    }

    fn word_accent(self, theme: &Theme) -> Rgba {
        if self.is_panel() {
            gpui::rgb(if theme.mode() == ThemeMode::Dark {
                0xf472b6
            } else {
                0xec4899
            })
        } else {
            WHITE
        }
    }
}

pub(super) struct Cursor {
    pub synced: bool,
    pub active: Option<usize>,
    overlap: Option<usize>,
    position: u64,
}

impl Cursor {
    pub(super) fn new(document: &Document, position: u64) -> Self {
        let synced = document.is_line_synced();
        let active = if synced {
            document.lines.iter().rposition(|line| {
                line.effective_begin()
                    .is_some_and(|begin| begin <= position)
            })
        } else {
            None
        };
        let overlap = active.and_then(|index| {
            let lead = &document.lines[index];
            let begin = lead.effective_begin()?;
            (index.saturating_sub(3)..index).rev().find(|&i| {
                let other = &document.lines[i];
                other.agent.is_some()
                    && lead.agent.is_some()
                    && other.agent != lead.agent
                    && other
                        .end_ms
                        .is_some_and(|end| end > position && end.saturating_sub(begin) >= 400)
            })
        });
        Self {
            synced,
            active,
            overlap,
            position,
        }
    }
}

#[derive(Default)]
pub(super) struct FollowScroll {
    handle: ScrollHandle,
    last: Rc<Cell<Option<FollowTarget>>>,
}

#[derive(Clone, Copy, PartialEq)]
struct FollowTarget {
    document: usize,
    active: Option<usize>,
    viewport: Size<Pixels>,
    localization: LyricsLocalization,
}

impl FollowScroll {
    pub(super) fn track(
        &self,
        surface: Surface,
        body: Div,
        document: &Document,
        active: Option<usize>,
        enabled: bool,
        localization: LyricsLocalization,
    ) -> Stateful<Div> {
        let document = document.lines.as_ptr() as usize;
        let handle = self.handle.clone();
        let last = self.last.clone();
        body.on_children_prepainted(move |_, window, _| {
            let viewport = handle.bounds();
            let target = FollowTarget {
                document,
                active: active.filter(|_| enabled),
                viewport: viewport.size,
                localization,
            };
            let previous = last.replace(Some(target));
            if previous == Some(target) {
                return;
            }
            let position = if let Some(line) = target.active {
                let Some(row) = handle.bounds_for_item(line) else {
                    last.set(None);
                    return;
                };
                let optical_offset = px(if surface == Surface::Immersive {
                    5.
                } else {
                    0.
                });
                (viewport.top() + viewport.size.height * 0.5
                    - row.top()
                    - row.size.height * 0.5
                    - optical_offset)
                    .clamp(-handle.max_offset().y, px(0.))
            } else if previous.is_none_or(|old| old.document != document) {
                px(0.)
            } else {
                return;
            };
            if (handle.offset().y - position).abs() > px(0.5) {
                handle.set_offset(point(px(0.), position));
                window.on_next_frame(|window, _| window.refresh());
            }
        })
        .id(match surface {
            Surface::Panel => "lyrics-scroll",
            Surface::Immersive => "stage-lyrics",
            Surface::Mini => "mini-lyrics",
        })
        .overflow_y_scroll()
        .track_scroll(&self.handle)
    }
}

pub(super) fn localization_control(
    document: &Document,
    mode: LyricsLocalization,
) -> Option<(LyricsLocalization, LyricsLocalization)> {
    use LyricsLocalization::{Off, Romanization, Translation};

    let romanization = document.lines.iter().any(|line| {
        line.romanization
            .as_deref()
            .is_some_and(|reading| distinct(reading, &line.text()))
    });
    let translation = document.lines.iter().any(|line| {
        line.translations
            .iter()
            .any(|reading| distinct(&reading.text, &line.text()))
    });
    let current = match mode {
        Romanization if romanization => Romanization,
        Translation if translation => Translation,
        _ => Off,
    };
    let next = match current {
        Off if romanization => Romanization,
        Off | Romanization if translation => Translation,
        Romanization | Translation => Off,
        Off => return None,
    };
    Some((current, next))
}

fn distinct(reading: &str, text: &str) -> bool {
    fn content(value: &str) -> impl Iterator<Item = char> + '_ {
        value
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .flat_map(char::to_lowercase)
    }
    !reading.trim().is_empty() && !content(reading).eq(content(text))
}

pub(super) fn row(
    surface: Surface,
    index: usize,
    line: &Line,
    cursor: &Cursor,
    shell: &Shell,
    theme: &Theme,
) -> Div {
    let hangul_font = shell.lyrics_hangul_font.as_ref();
    let active = cursor.active == Some(index) || cursor.overlap == Some(index);
    let past = cursor.active.is_some_and(|current| index < current);
    let (font, height, weight) = match surface {
        Surface::Panel if active => (16., 26., FontWeight::SEMIBOLD),
        Surface::Panel if !cursor.synced => (14., 22., FontWeight::NORMAL),
        Surface::Panel => (16., 26., FontWeight::NORMAL),
        Surface::Immersive => (36., 49.5, FontWeight::BOLD),
        Surface::Mini => (18., 26., FontWeight::BOLD),
    };
    let faded = match surface {
        Surface::Panel if active => theme.studio.ink,
        Surface::Panel if past => theme.zinc_mode(4, 6),
        Surface::Panel => theme.zinc_mode(5, 4),
        _ if active => WHITE,
        _ => {
            let distance = cursor.active.map_or(0, |current| index.abs_diff(current));
            WHITE.opacity((0.70 - distance as f32 * 0.08).max(0.18) * if past { 0.4 } else { 0.7 })
        }
    };
    let mut row = div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .when(surface == Surface::Immersive && !active, |row| {
            row.px(px(8.))
        })
        .flex()
        .flex_col()
        .text_color(faded)
        .typeset(font, height, weight);
    let text = line.text();
    let accent = surface.word_accent(theme);
    row = row.child(
        if active && line.words.iter().any(|word| word.begin_ms.is_some()) {
            timed_text(
                &line.words,
                cursor.position,
                faded,
                accent,
                if surface.is_panel() { 1. } else { 0.8 },
                if surface.is_panel() { 0.6 } else { 0.45 },
                !surface.is_panel(),
                hangul_font,
            )
        } else {
            shaped_text(text.clone(), Vec::new(), hangul_font).into_any_element()
        },
    );

    let reading = |content: AnyElement| {
        let (font, height, weight) = surface.reading();
        div()
            .min_w_0()
            .mt(px(if surface.is_panel() { 2. } else { 4. }))
            .typeset(font, height, weight)
            .child(content)
    };
    if !line.background.is_empty() {
        let voice = if active {
            timed_text(
                &line.background,
                cursor.position,
                faded,
                faded,
                0.75,
                0.4,
                false,
                hangul_font,
            )
        } else {
            shaped_text(join_words(&line.background), Vec::new(), hangul_font).into_any_element()
        };
        row = row.child(reading(voice).text_color(faded.opacity(if active { 0.75 } else { 0.55 })));
    }
    match shell.settings.lyrics_localization {
        LyricsLocalization::Romanization => {
            if let Some(romanization) = line.romanization.as_ref().filter(|r| distinct(r, &text)) {
                let style_timed = active && !line.romanization_words.is_empty();
                let voice = if style_timed {
                    timed_text(
                        &line.romanization_words,
                        cursor.position,
                        faded,
                        accent,
                        0.9,
                        0.55,
                        false,
                        hangul_font,
                    )
                } else {
                    shaped_text(romanization.clone(), Vec::new(), hangul_font).into_any_element()
                };
                row = row.child(reading(voice).text_color(faded.opacity(0.7)));
            }
        }
        LyricsLocalization::Translation => {
            if let Some(translation) = line.translations.iter().find(|r| distinct(&r.text, &text)) {
                row = row.child(
                    reading(
                        shaped_text(translation.text.clone(), Vec::new(), hangul_font)
                            .into_any_element(),
                    )
                    .italic()
                    .text_color(faded.opacity(0.7)),
                );
            }
        }
        LyricsLocalization::Off => {}
    }
    row
}

pub(super) fn hangul_font(cx: &App) -> Option<SharedString> {
    let available = cx.text_system().all_font_names();
    ["Malgun Gothic", "Apple SD Gothic Neo", "Noto Sans CJK KR"]
        .into_iter()
        .find(|family| available.iter().any(|name| name == family))
        .map(SharedString::from)
}

fn is_hangul(ch: char) -> bool {
    matches!(
        ch,
        '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{a960}'..='\u{a97f}'
            | '\u{ac00}'..='\u{d7ff}' | '\u{ffa0}'..='\u{ffdc}'
    )
}

fn shaped_text(
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    hangul_font: Option<&SharedString>,
) -> StyledText {
    let Some(font) = hangul_font.filter(|_| text.chars().any(is_hangul)) else {
        return StyledText::new(text).with_highlights(highlights);
    };

    // GPUI applies a family override to whole runs. Split at script changes
    // as well as word colors so Hangul uses a face with the requested weight.
    let mut styles = Vec::<(Range<usize>, HighlightStyle)>::new();
    let mut overrides = Vec::new();
    let mut highlights = highlights.into_iter().peekable();
    let mut previous_hangul = false;
    for (index, ch) in text.char_indices() {
        while highlights
            .peek()
            .is_some_and(|(range, _)| range.end <= index)
        {
            highlights.next();
        }
        let style = highlights
            .peek()
            .filter(|(range, _)| range.contains(&index))
            .map_or_else(HighlightStyle::default, |(_, style)| *style);
        let hangul = is_hangul(ch);
        let end = index + ch.len_utf8();
        if let Some((range, _)) = styles
            .last_mut()
            .filter(|(_, prev_style)| *prev_style == style && previous_hangul == hangul)
        {
            range.end = end;
        } else {
            styles.push((index..end, style));
        }
        previous_hangul = hangul;
    }
    for (range, _) in &styles {
        if text[range.clone()].starts_with(is_hangul) {
            overrides.push((range.clone(), font.clone()));
        }
    }
    StyledText::new(text)
        .with_highlights(styles)
        .with_font_family_overrides(overrides)
}

fn timed_text(
    words: &[Word],
    position: u64,
    ink: Rgba,
    accent: Rgba,
    past: f32,
    future: f32,
    progressive: bool,
    hangul_font: Option<&SharedString>,
) -> AnyElement {
    let active = words
        .iter()
        .rposition(|word| word.begin_ms.is_some_and(|begin| position >= begin));
    let mut text = String::new();
    let mut highlights = Vec::with_capacity(words.len());
    let mut fill = None;
    for (i, word) in words.iter().enumerate() {
        let start = text.len();
        text.push_str(&word.text);
        let range = start..text.len();
        if !word.joined && i + 1 < words.len() {
            text.push(' ');
        }
        let color = if word.begin_ms.is_none() {
            ink
        } else if active == Some(i) {
            if progressive {
                let begin = word.begin_ms.unwrap_or(position);
                let end = word
                    .end_ms
                    .or_else(|| words.get(i + 1).and_then(|next| next.begin_ms));
                let fraction = end.filter(|&end| end > begin).map_or(1., |end| {
                    (position.saturating_sub(begin) as f32 / (end - begin) as f32).clamp(0., 1.)
                });
                if fraction >= 1. {
                    accent
                } else {
                    if fraction > 0. {
                        fill = Some((range.clone(), fraction));
                    }
                    ink.opacity(0.5)
                }
            } else {
                accent
            }
        } else if active.is_some_and(|current| i < current) {
            ink.opacity(past)
        } else {
            ink.opacity(future)
        };
        if !range.is_empty() {
            highlights.push((range, highlight(color)));
        }
    }
    let base = shaped_text(text.clone(), highlights, hangul_font);
    let Some((range, fraction)) = fill.filter(|(range, _)| !range.is_empty()) else {
        return base.into_any_element();
    };
    div()
        .relative()
        .w_full()
        .child(base)
        .child(
            div()
                .absolute()
                .inset_0()
                .text_color(gpui::transparent_black())
                .child(WordFill {
                    text: shaped_text(text, vec![(range.clone(), highlight(accent))], hangul_font),
                    range,
                    fraction,
                }),
        )
        .into_any_element()
}

fn highlight(color: Rgba) -> HighlightStyle {
    HighlightStyle {
        // GPUI blends a highlight's RGB channels into the inherited text
        // color. Set the opacity separately so the upcoming words dim.
        color: Some(color.alpha(1.).into()),
        fade_out: Some(1. - color.a),
        ..Default::default()
    }
}

struct WordFill {
    text: StyledText,
    range: Range<usize>,
    fraction: f32,
}

impl Element for WordFill {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text
            .prepaint(id, inspector_id, bounds, layout, window, cx);
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut (),
        prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let text = self.text.layout();
        let mask = text
            .position_for_index(self.range.start)
            .zip(text.position_for_index(self.range.end))
            .filter(|(start, end)| start.y == end.y)
            .map(|(start, end)| {
                let width = (end.x - start.x).abs() * self.fraction;
                let left = if start.x <= end.x {
                    start.x
                } else {
                    start.x - width
                };
                ContentMask {
                    bounds: Bounds::new(point(left, bounds.top()), size(width, bounds.size.height)),
                }
            });
        window.with_content_mask(mask, |window| {
            self.text
                .paint(id, inspector_id, bounds, layout, prepaint, window, cx);
        });
    }
}
