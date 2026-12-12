//! The colours the Studio skin is drawn with, theme by theme.
//!
//! The web app names its palette in OKLCH — Tailwind v4's zinc, the accent
//! scales of `src/lib/themes.ts` — and derives the rest with `color-mix`.
//! Here each is converted once, to the sRGB bytes a GPU draws, by the
//! arithmetic the CSS Color 4 spec writes. Every stop of these palettes lies
//! inside sRGB, so nothing is gamut-mapped and nothing needs to be.
//!
//! A theme picks the accent, the ambient ground and the mode
//! ([`ThemePreset`], one per entry of `THEME_PRESETS`); the Studio skin
//! folds them into the roles it draws with ([`Studio`], the tokens of
//! `studio.css`). The two axes are kept apart the way `themes.ts` and
//! `skins.ts` keep them.

use gpui::{Rgba, SharedString};

/// sRGB, 8 bits a channel: a colour as a page writes it in hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl From<Rgb> for Rgba {
    fn from(color: Rgb) -> Self {
        Self {
            r: f32::from(color.0) / 255.0,
            g: f32::from(color.1) / 255.0,
            b: f32::from(color.2) / 255.0,
            a: 1.0,
        }
    }
}

impl Rgb {
    /// The same colour at an opacity: a tone laid over a surface.
    pub fn at(self, opacity: f32) -> Rgba {
        Rgba {
            a: opacity.clamp(0.0, 1.0),
            ..self.into()
        }
    }
}

/// OKLCH: lightness 0–1, chroma, hue in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Oklch(pub f32, pub f32, pub f32);

const fn ok(lightness: f32, chroma: f32, hue: f32) -> Oklch {
    Oklch(lightness, chroma, hue)
}

fn linear_to_srgb(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    if value <= 0.003_130_8 {
        12.92 * value
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

impl Oklch {
    /// The colour in sRGB, as CSS Color 4 §9.3 and §10.3 convert it
    /// (then clipped, which no palette here needs).
    pub fn rgb(self) -> Rgb {
        let hue = self.2.to_radians();
        let a = self.1 * hue.cos();
        let b = self.1 * hue.sin();
        let l = (self.0 + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let m = (self.0 - 0.105_561_35 * a - 0.063_854_17 * b).powi(3);
        let s = (self.0 - 0.089_484_18 * a - 1.291_485_55 * b).powi(3);
        let channel = |value: f32| (linear_to_srgb(value) * 255.0).round() as u8;
        Rgb(
            channel(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_93 * s),
            channel(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s),
            channel(-0.004_196_1 * l - 0.703_418_6 * m + 1.707_614_7 * s),
        )
    }
}

/// `color-mix(in srgb, a p%, b)`: each channel of the two, weighed.
pub fn mix(a: Rgb, b: Rgb, a_share: f32) -> Rgb {
    let channel = |a: u8, b: u8| (a as f32 * a_share + b as f32 * (1.0 - a_share)) as u8;
    Rgb(channel(a.0, b.0), channel(a.1, b.1), channel(a.2, b.2))
}

/// Tailwind v4's zinc, 50 to 950: the greys of the classic layout.
pub const ZINC: [Oklch; 11] = [
    ok(0.985, 0.0, 0.0),
    ok(0.967, 0.001, 286.375),
    ok(0.92, 0.004, 286.32),
    ok(0.871, 0.006, 286.286),
    ok(0.705, 0.015, 286.067),
    ok(0.552, 0.016, 285.938),
    ok(0.442, 0.017, 285.786),
    ok(0.37, 0.013, 285.805),
    ok(0.274, 0.006, 286.033),
    ok(0.21, 0.006, 285.885),
    ok(0.141, 0.005, 285.823),
];

/// A zinc stop as an [`Rgb`]: `zinc!(800)`.
macro_rules! zinc {
    ($stop:literal) => {
        ZINC[$stop / 100].rgb()
    };
}

/// The accent scales of `themes.ts`, 50 to 950.
const EMERALD: [Oklch; 11] = [
    ok(0.979, 0.021, 166.113),
    ok(0.95, 0.052, 163.051),
    ok(0.905, 0.093, 164.15),
    ok(0.845, 0.143, 164.978),
    ok(0.765, 0.177, 163.223),
    ok(0.696, 0.17, 162.48),
    ok(0.596, 0.145, 163.225),
    ok(0.508, 0.118, 165.612),
    ok(0.432, 0.095, 166.913),
    ok(0.378, 0.077, 168.94),
    ok(0.262, 0.051, 172.552),
];
const INDIGO: [Oklch; 11] = [
    ok(0.962, 0.018, 272.314),
    ok(0.93, 0.034, 272.788),
    ok(0.87, 0.065, 274.039),
    ok(0.785, 0.115, 274.713),
    ok(0.673, 0.182, 276.935),
    ok(0.585, 0.233, 277.117),
    ok(0.511, 0.262, 276.966),
    ok(0.457, 0.24, 277.023),
    ok(0.398, 0.195, 277.366),
    ok(0.359, 0.144, 278.697),
    ok(0.257, 0.09, 281.288),
];
const VIOLET: [Oklch; 11] = [
    ok(0.969, 0.016, 293.756),
    ok(0.943, 0.029, 294.588),
    ok(0.894, 0.057, 293.283),
    ok(0.811, 0.111, 293.571),
    ok(0.702, 0.183, 293.541),
    ok(0.606, 0.25, 292.717),
    ok(0.541, 0.281, 293.009),
    ok(0.491, 0.27, 292.581),
    ok(0.432, 0.232, 292.759),
    ok(0.38, 0.189, 293.745),
    ok(0.283, 0.141, 291.089),
];
const ROSE: [Oklch; 11] = [
    ok(0.969, 0.015, 12.422),
    ok(0.941, 0.03, 12.58),
    ok(0.892, 0.058, 10.001),
    ok(0.81, 0.117, 11.638),
    ok(0.712, 0.194, 13.428),
    ok(0.645, 0.246, 16.439),
    ok(0.586, 0.253, 17.585),
    ok(0.514, 0.222, 16.935),
    ok(0.455, 0.188, 13.697),
    ok(0.41, 0.159, 10.272),
    ok(0.271, 0.105, 12.094),
];
const AMBER: [Oklch; 11] = [
    ok(0.987, 0.022, 95.277),
    ok(0.962, 0.059, 95.617),
    ok(0.924, 0.12, 95.746),
    ok(0.879, 0.169, 91.605),
    ok(0.828, 0.189, 84.429),
    ok(0.769, 0.188, 70.08),
    ok(0.666, 0.179, 58.318),
    ok(0.555, 0.163, 48.998),
    ok(0.473, 0.137, 46.201),
    ok(0.414, 0.112, 45.904),
    ok(0.279, 0.077, 45.635),
];
const SKY: [Oklch; 11] = [
    ok(0.977, 0.013, 236.62),
    ok(0.951, 0.026, 236.824),
    ok(0.901, 0.058, 230.902),
    ok(0.828, 0.111, 230.318),
    ok(0.746, 0.16, 232.661),
    ok(0.685, 0.169, 237.323),
    ok(0.588, 0.158, 241.966),
    ok(0.5, 0.134, 242.749),
    ok(0.443, 0.11, 240.79),
    ok(0.391, 0.09, 240.876),
    ok(0.293, 0.066, 243.157),
];
const FUCHSIA: [Oklch; 11] = [
    ok(0.977, 0.017, 320.058),
    ok(0.952, 0.037, 318.852),
    ok(0.903, 0.076, 319.62),
    ok(0.833, 0.145, 321.434),
    ok(0.74, 0.238, 322.16),
    ok(0.667, 0.295, 322.15),
    ok(0.591, 0.293, 322.896),
    ok(0.518, 0.253, 323.949),
    ok(0.452, 0.211, 324.591),
    ok(0.401, 0.17, 325.612),
    ok(0.293, 0.136, 325.661),
];

/// The few Tailwind colours outside zinc the classic layout spends: a
/// liked heart, the moon of the theme switch, a selection.
pub struct Accents;

impl Accents {
    pub const YELLOW_400: Oklch = ok(0.852, 0.199, 91.936);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
}

/// One entry of `THEME_PRESETS`: an accent scale, a ground, a mode.
#[derive(Clone, Copy, Debug)]
pub struct ThemePreset {
    /// The id the profile stores and `data-theme` carries.
    pub id: &'static str,
    pub mode: ThemeMode,
    /// The accent, 50 to 950, as sRGB.
    pub accent: [Oklch; 11],
    /// The page ground (`--ambient-bg`).
    pub ambient: Rgb,
    /// `--color-surface-dark`, `-elevated`, `-light`, `-light-elevated`.
    pub surface_dark: Rgb,
    pub surface_dark_elevated: Rgb,
    pub surface_light: Rgb,
    pub surface_light_elevated: Rgb,
    /// The preset of the other mode the top bar's switch goes to.
    pub pair: Option<&'static str>,
}

const WHITE: Rgb = Rgb(0xff, 0xff, 0xff);
const SURFACE_DARK: Rgb = Rgb(0x12, 0x12, 0x12);
const SURFACE_DARK_ELEVATED: Rgb = Rgb(0x18, 0x18, 0x18);
const SURFACE_LIGHT_ELEVATED: Rgb = Rgb(0xfa, 0xfa, 0xfa);

impl ThemePreset {
    /// A preset that keeps the default surfaces.
    const fn plain(
        id: &'static str,
        mode: ThemeMode,
        scale: [Oklch; 11],
        ambient: Rgb,
        pair: &'static str,
    ) -> Self {
        Self {
            id,
            mode,
            accent: scale,
            ambient,
            surface_dark: SURFACE_DARK,
            surface_dark_elevated: SURFACE_DARK_ELEVATED,
            surface_light: WHITE,
            surface_light_elevated: SURFACE_LIGHT_ELEVATED,
            pair: Some(pair),
        }
    }

    /// A light preset on a tinted ground: `surfaceLight` is the ambient.
    const fn tinted_light(
        id: &'static str,
        scale: [Oklch; 11],
        ambient: Rgb,
        pair: &'static str,
    ) -> Self {
        let mut preset = Self::plain(id, ThemeMode::Light, scale, ambient, pair);
        preset.surface_light = ambient;
        preset
    }

    /// A dark preset on a tinted ground, one step lighter when elevated.
    const fn tinted_dark(
        id: &'static str,
        scale: [Oklch; 11],
        ambient: Rgb,
        elevated: Rgb,
        pair: &'static str,
    ) -> Self {
        let mut preset = Self::plain(id, ThemeMode::Dark, scale, ambient, pair);
        preset.surface_dark = ambient;
        preset.surface_dark_elevated = elevated;
        preset
    }

    pub fn player_surface(self) -> Rgba {
        match self.mode {
            ThemeMode::Light => self.surface_light,
            ThemeMode::Dark => self.surface_dark_elevated,
        }
        .into()
    }
}

/// The catalogue of `THEME_PRESETS`, in its order: the light row, then the
/// dark one.
pub const THEME_PRESETS: [ThemePreset; 14] = [
    ThemePreset::plain("default", ThemeMode::Light, EMERALD, WHITE, "default-dark"),
    ThemePreset::tinted_light("midnight-light", INDIGO, Rgb(0xe0, 0xe7, 0xff), "midnight"),
    ThemePreset::tinted_light("sunset-light", AMBER, Rgb(0xfe, 0xf3, 0xc7), "sunset"),
    ThemePreset::tinted_light("lavender-light", VIOLET, Rgb(0xed, 0xe9, 0xfe), "lavender"),
    ThemePreset::tinted_light("crimson-light", ROSE, Rgb(0xff, 0xe4, 0xe6), "crimson"),
    ThemePreset::tinted_light("ocean-light", SKY, Rgb(0xe0, 0xf2, 0xfe), "ocean"),
    ThemePreset::plain(
        "default-dark",
        ThemeMode::Dark,
        EMERALD,
        SURFACE_DARK,
        "default",
    ),
    ThemePreset::tinted_dark(
        "oled",
        EMERALD,
        Rgb(0, 0, 0),
        Rgb(0x0a, 0x0a, 0x0a),
        "default",
    ),
    ThemePreset::tinted_dark(
        "midnight",
        INDIGO,
        Rgb(0x0b, 0x10, 0x20),
        Rgb(0x14, 0x1a, 0x2e),
        "midnight-light",
    ),
    ThemePreset::tinted_dark(
        "sunset",
        AMBER,
        Rgb(0x1a, 0x0e, 0x08),
        Rgb(0x24, 0x16, 0x12),
        "sunset-light",
    ),
    ThemePreset::tinted_dark(
        "lavender",
        VIOLET,
        Rgb(0x15, 0x10, 0x1e),
        Rgb(0x1f, 0x18, 0x28),
        "lavender-light",
    ),
    ThemePreset::tinted_dark(
        "crimson",
        ROSE,
        Rgb(0x19, 0x09, 0x0c),
        Rgb(0x24, 0x10, 0x16),
        "crimson-light",
    ),
    ThemePreset::tinted_dark(
        "ocean",
        SKY,
        Rgb(0x08, 0x14, 0x20),
        Rgb(0x0f, 0x1c, 0x30),
        "ocean-light",
    ),
    ThemePreset::tinted_dark(
        "neon",
        FUCHSIA,
        Rgb(0x1a, 0x0a, 0x18),
        Rgb(0x23, 0x10, 0x22),
        "default",
    ),
];

/// `DEFAULT_THEME_ID`: the theme a profile gets until it picks one.
pub const DEFAULT_THEME_ID: &str = "default-dark";

/// `findTheme`: the preset an id names, the default one for anything else.
pub fn find_theme(id: &str) -> &'static ThemePreset {
    let id = if id.is_empty() { DEFAULT_THEME_ID } else { id };
    THEME_PRESETS
        .iter()
        .find(|preset| preset.id == id)
        .unwrap_or(&THEME_PRESETS[6])
}

/// The tokens of `studio.css`, resolved for one preset: every flat box of
/// the skin is drawn with these and nothing else.
#[derive(Clone, Copy, Debug)]
pub struct Studio {
    /// The page, and the top bar — the page's own colour.
    pub canvas: Rgba,
    /// Cards, the sidebar, the panels, the player bar.
    pub surface: Rgba,
    /// The search field.
    pub field: Rgba,
    /// Every edge: a card, a bar's foot, a field at rest.
    pub line: Rgba,
    /// An edge under the pointer.
    pub line_strong: Rgba,
    /// A hover.
    pub tone: Rgba,
    /// The open item.
    pub tone_strong: Rgba,
    /// Titles, names, figures.
    pub ink: Rgba,
    /// Second lines, navigation at rest.
    pub ink_2: Rgba,
    /// Labels, counts, meta.
    pub ink_3: Rgba,
    /// The open item's edge, focus, the primary action.
    pub accent: Rgba,
    /// The accent as text.
    pub accent_text: Rgba,
    /// The focus ring around a field.
    pub accent_soft: Rgba,
    /// Tailwind's zinc, as the classic layout's utilities read it.
    pub zinc: [Rgba; 11],
    /// The accent scale, 50 to 950.
    pub accent_scale: [Rgba; 11],
}

impl Studio {
    /// The skin's tokens under `preset`, light or dark as its mode says.
    pub fn new(preset: &ThemePreset) -> Self {
        let zinc: [Rgba; 11] = ZINC.map(|stop| stop.rgb().into());
        let accent_scale = preset.accent.map(|stop| stop.rgb().into());
        match preset.mode {
            ThemeMode::Light => Self {
                canvas: mix(zinc!(50), preset.ambient, 0.5).into(),
                surface: preset.surface_light.into(),
                field: WHITE.into(),
                line: zinc!(200).into(),
                line_strong: zinc!(300).into(),
                tone: zinc!(900).at(0.045),
                tone_strong: zinc!(900).at(0.075),
                ink: zinc!(900).into(),
                ink_2: zinc!(600).into(),
                ink_3: zinc!(500).into(),
                accent: accent_scale[5],
                accent_text: accent_scale[6],
                accent_soft: preset.accent[5].rgb().at(0.10),
                zinc,
                accent_scale,
            },
            ThemeMode::Dark => Self {
                canvas: mix(zinc!(900), preset.ambient, 0.5).into(),
                surface: preset.surface_dark.into(),
                field: WHITE.at(0.05),
                line: zinc!(800).into(),
                line_strong: zinc!(700).into(),
                tone: WHITE.at(0.05),
                tone_strong: WHITE.at(0.085),
                ink: WHITE.into(),
                ink_2: zinc!(300).into(),
                ink_3: zinc!(400).into(),
                accent: accent_scale[4],
                accent_text: accent_scale[4],
                accent_soft: preset.accent[4].rgb().at(0.12),
                zinc,
                accent_scale,
            },
        }
    }
}

/// A theme as the app holds it: the preset, its mode, the skin's tokens.
#[derive(Clone, Debug)]
pub struct Theme {
    pub preset: &'static ThemePreset,
    /// The page ground (`bg-app-ambient`).
    pub ambient: Rgba,
    pub studio: Studio,
    /// The family every text is set in.
    pub font: SharedString,
}

impl Theme {
    pub fn new(preset: &'static ThemePreset, font: SharedString) -> Self {
        Self {
            preset,
            ambient: preset.ambient.into(),
            studio: Studio::new(preset),
            font,
        }
    }

    pub fn with_accent(mut self, palette: Option<&str>) -> Self {
        if let Some(palette) = palette {
            let accent = find_theme(palette).accent.map(|color| color.rgb().into());
            let (surface, text, alpha) = match self.mode() {
                ThemeMode::Light => (5, 6, 0.10),
                ThemeMode::Dark => (4, 4, 0.12),
            };
            self.studio.accent_scale = accent;
            self.studio.accent = accent[surface];
            self.studio.accent_text = accent[text];
            self.studio.accent_soft = accent[surface].opacity(alpha);
        }
        self
    }

    pub fn mode(&self) -> ThemeMode {
        self.preset.mode
    }

    /// A zinc stop, as the `text-zinc-*` utilities read it.
    pub fn zinc(&self, stop: usize) -> Rgba {
        self.studio.zinc[stop]
    }

    /// A zinc stop under this theme's mode: what the classic layout writes
    /// as `text-zinc-600 dark:text-zinc-300` is `zinc_mode(6, 3)`.
    pub fn zinc_mode(&self, light: usize, dark: usize) -> Rgba {
        self.zinc(match self.mode() {
            ThemeMode::Light => light,
            ThemeMode::Dark => dark,
        })
    }

    /// A stop of the accent scale under this theme's mode: `text-emerald-500
    /// dark:text-emerald-400` is `accent_mode(5, 4)`.
    pub fn accent_mode(&self, light: usize, dark: usize) -> Rgba {
        self.studio.accent_scale[match self.mode() {
            ThemeMode::Light => light,
            ThemeMode::Dark => dark,
        }]
    }
}

/// The type roles of the skin (`studio-refined.md`): a size, the line box
/// it sits in, and — where a role is tracked — its letter-spacing in
/// pixels. Tabular figures wherever a number is read in a column.
pub mod type_role {
    use gpui::FontWeight;

    /// A page title: 1.75 rem, 600, −0.02 em.
    pub const PAGE_TITLE: f32 = 28.0;
    pub const PAGE_TITLE_LINE: f32 = 35.0;
    pub const PAGE_TITLE_TRACKING: f32 = -0.56;
    pub const PAGE_TITLE_WEIGHT: FontWeight = FontWeight::SEMIBOLD;
    /// A section title: 1.125 rem, 600, −0.01 em.
    pub const SECTION_TITLE: f32 = 18.0;
    pub const SECTION_TITLE_LINE: f32 = 28.0;
    pub const SECTION_TITLE_TRACKING: f32 = -0.18;
    pub const SECTION_TITLE_WEIGHT: FontWeight = FontWeight::SEMIBOLD;
    /// Body, names: 0.875 rem.
    pub const BODY: f32 = 14.0;
    pub const BODY_LINE: f32 = 20.0;
    pub const BODY_WEIGHT: FontWeight = FontWeight::MEDIUM;
    /// Meta: 0.75 rem.
    /// A label: 0.6875 rem, 600, +0.06 em, capitals.
    pub const LABEL: f32 = 11.0;
    pub const LABEL_LINE: f32 = 16.5;
    pub const LABEL_TRACKING: f32 = 0.66;
    pub const LABEL_WEIGHT: FontWeight = FontWeight::SEMIBOLD;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stops the page was measured computing, in `capture.ts`'s
    /// recordings: a conversion that moved would repaint every surface.
    #[test]
    fn conversion_matches_the_page() {
        assert_eq!(zinc!(900), Rgb(0x18, 0x18, 0x1b));
        assert_eq!(zinc!(800), Rgb(0x27, 0x27, 0x2a));
        assert_eq!(zinc!(700), Rgb(0x3f, 0x3f, 0x46));
        assert_eq!(zinc!(600), Rgb(0x52, 0x52, 0x5c));
        assert_eq!(zinc!(500), Rgb(0x71, 0x71, 0x7b));
        assert_eq!(zinc!(400), Rgb(0x9f, 0x9f, 0xa9));
        assert_eq!(zinc!(300), Rgb(0xd4, 0xd4, 0xd8));
        assert_eq!(zinc!(200), Rgb(0xe4, 0xe4, 0xe7));
        assert_eq!(EMERALD[4].rgb(), Rgb(0x00, 0xd4, 0x92));
        assert_eq!(EMERALD[5].rgb(), Rgb(0x00, 0xbc, 0x7d));
        assert_eq!(Accents::YELLOW_400.rgb(), Rgb(0xfd, 0xc7, 0x00));
    }

    /// The canvas under the default dark theme, as the top bar paints it.
    #[test]
    fn canvas_is_the_ambient_washed_in_zinc() {
        let studio = Studio::new(find_theme("default-dark"));
        assert_eq!(studio.canvas, Rgb(0x15, 0x15, 0x16).into());
        assert_eq!(studio.surface, Rgb(0x12, 0x12, 0x12).into());
    }
}
