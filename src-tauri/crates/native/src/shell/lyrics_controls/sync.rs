use gpui::{div, prelude::*, px, Context, Div, FontWeight, KeyDownEvent, ScrollHandle, Stateful};
use waveflow_core::lyrics::{Document, Line, Word};

use super::{Draft, Shell};
use crate::{
    assets::icons,
    theme::{Theme, ThemeMode},
    ui::{icon_button, StudioStyled as _},
};

const MAX_REACTION_MS: u16 = 500;
const ARROW_SEEK_MS: i64 = 2_000;
const LEAD_IN_MS: u64 = 1_500;
const NUDGE_MS: i64 = 10;
const SHIFT_MS: i64 = 100;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Line,
    Word,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Cursor {
    line: usize,
    word: usize,
}

struct ReactionInput {
    value: u16,
    selected: bool,
}

#[derive(Default)]
pub(super) struct State {
    mode: Mode,
    cursor: Cursor,
    reaction: Option<ReactionInput>,
    scroll: ScrollHandle,
}

impl State {
    pub(super) fn selected(&self) -> usize {
        self.cursor.line
    }

    pub(super) fn select_line(&mut self, line: usize) {
        self.go_to(Cursor { line, word: 0 });
    }

    fn go_to(&mut self, cursor: Cursor) {
        self.cursor = cursor;
        self.scroll.scroll_to_item(cursor.line);
    }
}

fn next_unit(document: &Document, from: Cursor) -> Option<Cursor> {
    document
        .lines
        .iter()
        .enumerate()
        .skip(from.line)
        .find_map(|(line, row)| {
            let word = if line == from.line { from.word } else { 0 };
            (word < row.words.len()).then_some(Cursor { line, word })
        })
}

fn previous_unit(document: &Document, from: Cursor) -> Option<Cursor> {
    if let Some(line) = document.lines.get(from.line) {
        if let Some(word) = from.word.min(line.words.len()).checked_sub(1) {
            return Some(Cursor {
                line: from.line,
                word,
            });
        }
    }
    document
        .lines
        .iter()
        .take(from.line)
        .enumerate()
        .rev()
        .find_map(|(line, row)| {
            row.words
                .len()
                .checked_sub(1)
                .map(|word| Cursor { line, word })
        })
}

fn shift_line(line: &mut Line, shift: impl Fn(u64) -> u64) {
    line.begin_ms = line.begin_ms.map(&shift);
    line.end_ms = line.end_ms.map(&shift);
    for word in line
        .words
        .iter_mut()
        .chain(&mut line.background)
        .chain(&mut line.romanization_words)
    {
        word.begin_ms = word.begin_ms.map(&shift);
        word.end_ms = word.end_ms.map(&shift);
    }
}

fn stamp_line(line: &mut Line, at: u64) {
    if let Some(before) = line.effective_begin() {
        shift_line(line, |value| {
            value
                .saturating_add(at.saturating_sub(before))
                .saturating_sub(before.saturating_sub(at))
        });
    }
    line.begin_ms = Some(at);
    line.end_ms = line.end_ms.filter(|&end| end > at);
}

fn stamp_word(line: &mut Line, index: usize, at: u64) {
    let word = &mut line.words[index];
    word.begin_ms = Some(at);
    word.end_ms = word.end_ms.filter(|&end| end > at);
    line.end_ms = line.end_ms.filter(|&end| end >= at);
    if let Some(previous) = index.checked_sub(1) {
        let previous = &mut line.words[previous];
        previous.end_ms = previous.end_ms.filter(|&end| end <= at);
    } else {
        line.begin_ms = Some(at);
    }
}

fn end_word(line: &mut Line, index: usize, at: u64) {
    let word = &mut line.words[index];
    let end = Some(at.max(word.begin_ms.unwrap_or(at)));
    word.end_ms = end;
    if index + 1 == line.words.len() {
        line.end_ms = end;
    }
}

fn clear_word(word: &mut Word) {
    word.begin_ms = None;
    word.end_ms = None;
}

fn timing_key(draft: &mut Draft, key: &str, at: u64) {
    let cursor = draft.sync.cursor;
    let mode = draft.sync.mode;
    let from = if mode == Mode::Line {
        Cursor {
            line: cursor.line,
            word: 0,
        }
    } else {
        cursor
    };
    let target = if key == "space" {
        next_unit(&draft.document, from)
    } else {
        previous_unit(&draft.document, from)
    };
    let Some(target) = target else { return };

    draft.edit_document(|document| {
        let line = &mut document.lines[target.line];
        match (mode, key) {
            (Mode::Line, "space") => stamp_line(line, at),
            (Mode::Word, "space") => stamp_word(line, target.word, at),
            (Mode::Line, "enter") => {
                line.end_ms = Some(at.max(line.effective_begin().unwrap_or(0)));
            }
            (Mode::Word, "enter") => end_word(line, target.word, at),
            (Mode::Line, "backspace") => {
                line.begin_ms = None;
                line.end_ms = None;
                for word in &mut line.words {
                    clear_word(word);
                }
            }
            (Mode::Word, "backspace") => {
                clear_word(&mut line.words[target.word]);
                if target.word == 0 {
                    line.begin_ms = None;
                }
                if target.word + 1 == line.words.len() {
                    line.end_ms = None;
                }
            }
            _ => {}
        }
    });
    match key {
        "space" if mode == Mode::Line => draft.sync.go_to(Cursor {
            line: target.line + 1,
            word: 0,
        }),
        "space" => draft.sync.go_to(Cursor {
            line: target.line,
            word: target.word + 1,
        }),
        "backspace" if mode == Mode::Line => draft.sync.go_to(Cursor {
            line: target.line,
            word: 0,
        }),
        "backspace" => draft.sync.go_to(target),
        _ => {}
    }
}

fn position(shell: &Shell) -> u64 {
    let player = &shell.player;
    if let Some(output) = &player.output {
        output.position().min(player.duration_ms)
    } else if let Some(start) = player.reference_start {
        player
            .reference_offset
            .saturating_add(start.elapsed().as_millis() as u64)
            .min(player.duration_ms)
    } else {
        player.position_ms
    }
}

fn seek(shell: &mut Shell, target: u64, cx: &mut Context<Shell>) {
    if !track_matches(shell) {
        return;
    }
    let duration = shell.player.duration_ms;
    if duration > 0 {
        shell.seek(target.min(duration) as f32 / duration as f32, cx);
    }
}

fn track_matches(shell: &Shell) -> bool {
    shell
        .lyrics_controls
        .editor
        .as_ref()
        .is_some_and(|draft| shell.track().is_some_and(|track| track.path == draft.path))
}

fn commit_reaction(shell: &mut Shell, cx: &mut Context<Shell>) {
    let input = shell
        .lyrics_controls
        .editor
        .as_mut()
        .and_then(|draft| draft.sync.reaction.take());
    if let Some(input) = input {
        if shell.settings.lyrics_reaction_ms != input.value {
            shell.settings.lyrics_reaction_ms = input.value;
            shell.save();
        }
        cx.notify();
    }
}

fn reaction_key(shell: &mut Shell, event: &KeyDownEvent, cx: &mut Context<Shell>) -> bool {
    let Some(draft) = &mut shell.lyrics_controls.editor else {
        return false;
    };
    let Some(input) = &mut draft.sync.reaction else {
        return false;
    };
    let key = &event.keystroke;
    let command = key.modifiers.control || key.modifiers.platform;
    match key.key.as_str() {
        "enter" | "tab" => commit_reaction(shell, cx),
        "escape" => draft.sync.reaction = None,
        "up" => {
            input.value = (input.value + 10).min(MAX_REACTION_MS);
            input.selected = false;
        }
        "down" => {
            input.value = input.value.saturating_sub(10);
            input.selected = false;
        }
        "backspace" => {
            input.value = if input.selected { 0 } else { input.value / 10 };
            input.selected = false;
        }
        "delete" => {
            input.value = 0;
            input.selected = false;
        }
        "a" if command => input.selected = true,
        _ if !command && !key.modifiers.alt => {
            if let Some(digit) = key.key_char.as_deref().and_then(|value| {
                let mut characters = value.chars();
                let digit = characters.next()?.to_digit(10)?;
                characters.next().is_none().then_some(digit as u16)
            }) {
                let prefix = if input.selected { 0 } else { input.value };
                input.value = (prefix * 10 + digit).min(MAX_REACTION_MS);
                input.selected = false;
            }
        }
        _ => return false,
    }
    cx.notify();
    true
}

pub(super) fn handle_key(shell: &mut Shell, event: &KeyDownEvent, cx: &mut Context<Shell>) -> bool {
    if reaction_key(shell, event, cx) {
        return true;
    }
    let key = &event.keystroke;
    if key.modifiers.control || key.modifiers.platform || key.modifiers.alt {
        return false;
    }
    let key_name = key.key.as_str();
    if event.is_held && matches!(key_name, "space" | "enter" | "backspace" | "p") {
        return true;
    }
    if matches!(key_name, "space" | "enter" | "p") && !track_matches(shell) {
        return true;
    }
    let now = position(shell);
    let reaction = u64::from(shell.settings.lyrics_reaction_ms.min(MAX_REACTION_MS));
    let Some(draft) = &mut shell.lyrics_controls.editor else {
        return false;
    };
    match key_name {
        "space" | "enter" | "backspace" => {
            timing_key(draft, key_name, now.saturating_sub(reaction))
        }
        "p" => shell.toggle_play(cx),
        "left" => seek(shell, now.saturating_add_signed(-ARROW_SEEK_MS), cx),
        "right" => seek(shell, now.saturating_add_signed(ARROW_SEEK_MS), cx),
        "up" | "down" => {
            if let Some(last) = draft.document.lines.len().checked_sub(1) {
                let current = draft.sync.cursor.line;
                let line = if key_name == "up" {
                    current.saturating_sub(1).min(last)
                } else {
                    current.saturating_add(1).min(last)
                };
                draft.sync.go_to(Cursor { line, word: 0 });
                if let Some(begin) = draft.document.lines[line].effective_begin() {
                    if !key.modifiers.shift {
                        seek(shell, begin.saturating_sub(LEAD_IN_MS), cx);
                    }
                }
            }
        }
        _ => return false,
    }
    cx.notify();
    true
}

fn format_time(ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return "–:––.––".into();
    };
    let cs = ms.saturating_add(5) / 10;
    format!("{}:{:02}.{:02}", cs / 6000, (cs / 100) % 60, cs % 100)
}

fn stats(document: &Document, mode: Mode) -> String {
    let (synced, total) = match mode {
        Mode::Line => document
            .lines
            .iter()
            .filter(|line| !line.words.is_empty())
            .fold((0, 0), |(synced, total), line| {
                (
                    synced + usize::from(line.effective_begin().is_some()),
                    total + 1,
                )
            }),
        Mode::Word => document
            .lines
            .iter()
            .flat_map(|line| &line.words)
            .fold((0, 0), |(synced, total), word| {
                (synced + usize::from(word.begin_ms.is_some()), total + 1)
            }),
    };
    let label = if mode == Mode::Line { "Lines" } else { "Words" };
    format!("{label} synced: {synced} / {total}")
}

pub(super) fn render(
    shell: &Shell,
    draft: &Draft,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let current = if track_matches(shell) {
        position(shell)
    } else {
        0
    };
    let active = draft
        .document
        .lines
        .iter()
        .rposition(|line| line.effective_begin().is_some_and(|begin| begin <= current));
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .px(px(24.))
        .pt(px(24.))
        .gap(px(15.))
        .child(toolbar(shell, draft, theme, cx))
        .child(shortcuts(draft.sync.mode, theme))
        .child(
            div()
                .id("lyrics-sync-list")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(2.))
                .pb(px(16.))
                .pr(px(2.))
                .overflow_y_scroll()
                .track_scroll(&draft.sync.scroll)
                .children(
                    draft
                        .document
                        .lines
                        .iter()
                        .enumerate()
                        .map(|(i, line)| sync_row(draft, i, line, active == Some(i), theme, cx)),
                )
                .when(draft.document.lines.is_empty(), |list| {
                    list.child(
                        div()
                            .typeset(14., 20., FontWeight::NORMAL)
                            .text_color(theme.studio.ink_3)
                            .child("Add lyrics in Edit to start syncing."),
                    )
                }),
        )
}

fn toolbar(shell: &Shell, draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let mode = draft.sync.mode;
    let reaction = draft.sync.reaction.as_ref();
    let value = reaction.map_or(
        shell.settings.lyrics_reaction_ms.min(MAX_REACTION_MS),
        |value| value.value,
    );
    let editing = reaction.is_some();
    let pink = gpui::rgb(0xf6339a);
    let muted = theme.studio.ink_3;
    let hover = theme.studio.tone;
    div()
        .flex()
        .flex_wrap()
        .flex_shrink_0()
        .items_center()
        .gap_x(px(20.))
        .gap_y(px(8.))
        .typeset(12., 16., FontWeight::NORMAL)
        .text_color(theme.studio.ink_2)
        .child(
            div()
                .flex()
                .p(px(2.))
                .rounded_full()
                .bg(theme.studio.tone_strong)
                .children(
                    [(Mode::Line, "Line by line"), (Mode::Word, "Word by word")].map(
                        |(choice, label)| {
                            let selected = choice == mode;
                            div()
                                .id(("lyrics-sync-mode", usize::from(choice == Mode::Word)))
                                .aria_label(label)
                                .occlude()
                                .rounded_full()
                                .px(px(12.))
                                .py(px(4.))
                                .cursor_pointer()
                                .typeset(12., 16., FontWeight::MEDIUM)
                                .text_color(if selected { gpui::rgb(0xffffff) } else { muted })
                                .when(selected, |button| button.bg(pink))
                                .when(!selected, |button| {
                                    button.hover(move |style| style.bg(hover))
                                })
                                .child(label)
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    if let Some(draft) = &mut shell.lyrics_controls.editor {
                                        draft.sync.mode = choice;
                                    }
                                    cx.notify();
                                }))
                        },
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child("Reaction offset")
                .child(
                    div()
                        .id("lyrics-sync-reaction")
                        .aria_label("Reaction offset in milliseconds")
                        .w(px(80.))
                        .h(px(26.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .cursor_text()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if editing {
                            pink
                        } else {
                            theme.studio.line_strong
                        })
                        .bg(theme.studio.tone_strong)
                        .child(
                            div()
                                .when(reaction.is_some_and(|input| input.selected), |el| {
                                    el.bg(pink).text_color(gpui::rgb(0xffffff))
                                })
                                .child(value.to_string()),
                        )
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            let value = shell.settings.lyrics_reaction_ms.min(MAX_REACTION_MS);
                            if let Some(draft) = &mut shell.lyrics_controls.editor {
                                draft.sync.reaction = Some(ReactionInput {
                                    value,
                                    selected: true,
                                });
                            }
                            cx.notify();
                        }))
                        .on_mouse_down_out(
                            cx.listener(|shell, _, _, cx| commit_reaction(shell, cx)),
                        ),
                )
                .child("ms"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child("Shift all")
                .child(timing_button(None, -SHIFT_MS, theme, cx))
                .child(timing_button(None, SHIFT_MS, theme, cx)),
        )
        .child(
            div()
                .ml_auto()
                .text_color(muted)
                .child(stats(&draft.document, mode)),
        )
}

fn shortcuts(mode: Mode, theme: &Theme) -> Div {
    let (next, end) = match mode {
        Mode::Line => ("start the next line", "end the line just sung"),
        Mode::Word => ("start the next word", "end the word just sung"),
    };
    div()
        .flex()
        .flex_wrap()
        .flex_shrink_0()
        .items_center()
        .gap_x(px(14.))
        .gap_y(px(4.))
        .typeset(12., 16., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .children(
            [
                ("Space", next),
                ("Enter", end),
                ("⌫", "undo the last tap"),
                ("P", "play / pause"),
                ("← →", "2 s back / forward"),
                ("↑ ↓", "pick a line"),
            ]
            .map(|(key, note)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .px(px(5.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(theme.studio.line_strong)
                            .bg(theme.studio.tone_strong)
                            .text_color(theme.studio.ink_2)
                            .font_family("monospace")
                            .typeset(10., 15., FontWeight::NORMAL)
                            .child(key),
                    )
                    .child(note)
            }),
        )
}

fn timing_button(
    line: Option<usize>,
    delta: i64,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let icon = if delta < 0 { icons::MINUS } else { icons::PLUS };
    let label = format!(
        "{} {} ms {}",
        if line.is_some() {
            "Nudge line"
        } else {
            "Shift all"
        },
        delta.unsigned_abs(),
        if delta < 0 { "earlier" } else { "later" },
    );
    icon_button(
        ("lyrics-sync-shift", usize::from(delta > 0)),
        icon,
        22.,
        12.,
        theme,
    )
    .aria_label(label)
    .occlude()
    .on_click(cx.listener(move |shell, _, _, cx| {
        cx.stop_propagation();
        if let Some(draft) = &mut shell.lyrics_controls.editor {
            draft.edit_document(|document| {
                let shift = |time: u64| time.saturating_add_signed(delta);
                if let Some(index) = line {
                    if let Some(line) = document.lines.get_mut(index) {
                        shift_line(line, shift);
                    }
                } else {
                    for line in &mut document.lines {
                        shift_line(line, shift);
                    }
                }
            });
        }
        cx.notify();
    }))
}

fn sync_row(
    draft: &Draft,
    index: usize,
    line: &Line,
    playing: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let cursor = draft.sync.cursor;
    let selected = index == cursor.line;
    let pink = gpui::rgb(0xf6339a);
    let is_dark = theme.mode() == ThemeMode::Dark;
    let begin = line.effective_begin();
    let row_hover = theme.studio.tone;

    div()
        .id(("lyrics-sync-row", index))
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(12.))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(8.))
        .border_1()
        .border_color(gpui::rgba(0x00000000))
        .cursor_pointer()
        .when(selected, |row| {
            if is_dark {
                row.bg(gpui::rgba(0x5007244d))
                    .border_color(gpui::rgb(0x861043))
            } else {
                row.bg(gpui::rgb(0xfdf2f8))
                    .border_color(gpui::rgb(0xfbcfe8))
            }
        })
        .when(!selected, |row| row.hover(move |style| style.bg(row_hover)))
        .child(
            div()
                .w(px(28.))
                .flex_shrink_0()
                .font_family("monospace")
                .text_right()
                .typeset(
                    12.,
                    16.,
                    if playing {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    },
                )
                .text_color(if playing { pink } else { theme.studio.ink_3 })
                .child((index + 1).to_string()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .flex_shrink_0()
                .child(timing_button(Some(index), -NUDGE_MS, theme, cx))
                .child(
                    div()
                        .id(("lyrics-sync-seek", index))
                        .aria_label("Seek to this timestamp")
                        .w(px(72.))
                        .text_center()
                        .font_family("monospace")
                        .typeset(12., 16., FontWeight::MEDIUM)
                        .text_color(if begin.is_some() {
                            theme.studio.ink
                        } else {
                            theme.studio.ink_3
                        })
                        .child(format_time(begin))
                        .when_some(begin, |time, begin| {
                            time.occlude().on_click(cx.listener(move |shell, _, _, cx| {
                                cx.stop_propagation();
                                seek(shell, begin, cx);
                            }))
                        }),
                )
                .child(timing_button(Some(index), NUDGE_MS, theme, cx)),
        )
        .child(if draft.sync.mode == Mode::Line {
            let label = if line.words.is_empty() {
                "Empty line".into()
            } else {
                line.text()
            };
            div()
                .flex_1()
                .min_w_0()
                .typeset(
                    16.,
                    22.,
                    if playing {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    },
                )
                .text_color(if playing {
                    theme.studio.ink
                } else if begin.is_none() {
                    theme.studio.ink_3
                } else {
                    theme.studio.ink_2
                })
                .child(label)
        } else {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .children(line.words.iter().enumerate().map(|(word, unit)| {
                    let next = selected && word == cursor.word;
                    let synced = unit.begin_ms.is_some();
                    div()
                        .id(("lyrics-sync-word", word))
                        .aria_label(unit.text.clone())
                        .occlude()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(if next {
                            gpui::rgb(0x00d492)
                        } else {
                            gpui::rgba(0x00000000)
                        })
                        .bg(if next {
                            if is_dark {
                                gpui::rgba(0x004f3b66)
                            } else {
                                gpui::rgb(0xd0fae5)
                            }
                        } else if synced {
                            if is_dark {
                                gpui::rgba(0x86104366)
                            } else {
                                gpui::rgb(0xfce7f3)
                            }
                        } else {
                            theme.studio.tone_strong
                        })
                        .typeset(14., 18., FontWeight::NORMAL)
                        .text_color(if next {
                            if is_dark {
                                gpui::rgb(0xa4f4cf)
                            } else {
                                gpui::rgb(0x007a55)
                            }
                        } else if synced {
                            if is_dark {
                                gpui::rgb(0xfccee8)
                            } else {
                                gpui::rgb(0xa3004c)
                            }
                        } else {
                            theme.studio.ink_3
                        })
                        .when(unit.joined, |word| word.mr(px(-4.)).rounded_r(px(0.)))
                        .child(unit.text.clone())
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(draft) = &mut shell.lyrics_controls.editor {
                                draft.sync.go_to(Cursor { line: index, word });
                            }
                            cx.notify();
                        }))
                }))
        })
        .on_click(cx.listener(move |shell, _, _, cx| {
            if let Some(draft) = &mut shell.lyrics_controls.editor {
                draft.sync.go_to(Cursor {
                    line: index,
                    word: 0,
                });
            }
            cx.notify();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_skips_empty_lines_and_wraps_word_boundaries() {
        let document = Document {
            lines: vec![
                Line::default(),
                Line::from_text("one two"),
                Line::default(),
                Line::from_text("three"),
            ],
            ..Default::default()
        };
        assert_eq!(
            next_unit(&document, Cursor::default()),
            Some(Cursor { line: 1, word: 0 })
        );
        let third = Cursor { line: 3, word: 0 };
        assert_eq!(
            next_unit(&document, Cursor { line: 1, word: 2 }),
            Some(third)
        );
        assert_eq!(
            previous_unit(&document, third),
            Some(Cursor { line: 1, word: 1 })
        );
    }

    #[test]
    fn restamping_a_line_moves_backing_and_romanization_together() {
        let mut line = Line {
            begin_ms: Some(1_000),
            end_ms: Some(2_500),
            words: vec![Word::timed("lead", 1_000, Some(2_000))],
            background: vec![Word::timed("back", 1_500, Some(2_500))],
            romanization_words: vec![Word::timed("read", 1_100, Some(2_500))],
            ..Default::default()
        };
        stamp_line(&mut line, 700);
        assert_eq!(line.end_ms, Some(2_200));
        assert_eq!(line.words[0].begin_ms, Some(700));
        assert_eq!(line.background[0].begin_ms, Some(1_200));
        assert_eq!(line.romanization_words[0].begin_ms, Some(800));
    }

    #[test]
    fn word_stamps_repair_an_overlapping_previous_end() {
        let mut line = Line::from_text("one two");
        stamp_word(&mut line, 0, 1_000);
        end_word(&mut line, 0, 1_800);
        stamp_word(&mut line, 1, 1_500);
        assert_eq!(line.effective_begin(), Some(1_000));
        assert_eq!(line.words[0].end_ms, None);
        end_word(&mut line, 1, 1_400);
        assert_eq!(line.end_ms, Some(1_500));
        assert_eq!(line.words[1].end_ms, Some(1_500));
    }
}
