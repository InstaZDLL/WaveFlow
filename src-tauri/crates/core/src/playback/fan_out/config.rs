//! Which outputs the user added, at what volume and delay, and what becomes
//! of each of them: the part of the feature that is neither audio nor a
//! device.

use serde::{Deserialize, Serialize};

use super::tap::MAX_DELAY_MS;

/// Outputs that can play beside the main one.
pub const MAX_OUTPUTS: usize = 3;

/// Devices whose volume and delay are remembered, the selected ones first.
/// Far past what one machine has, and a bound on a stored row.
const MAX_REMEMBERED: usize = 64;

/// The longest a device's identifier or name may be: a name comes from the
/// system, and a stored row is read back as it was written.
const MAX_TEXT: usize = 512;

/// One device the user has selected or adjusted. Kept when it is deselected
/// and when it is not connected, so that its volume and delay are there the
/// next time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputChoice {
    /// What the device is opened by.
    pub id: String,
    /// What it was called when it was last seen, shown while it is away.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub selected: bool,
    /// 0 to 100, of this output alone: the main volume does not move it.
    #[serde(default = "full_volume")]
    pub volume: u8,
    /// Milliseconds added behind the main output, up to [`MAX_DELAY_MS`].
    #[serde(default)]
    pub delay_ms: u32,
}

fn full_volume() -> u8 {
    100
}

impl OutputChoice {
    /// The gain its volume stands for, linear like the main volume.
    pub fn gain(&self) -> f32 {
        f32::from(self.volume.min(100)) / 100.0
    }
}

/// One entry of a stored row, before it is trusted: any number where a
/// volume or a delay goes, so that one out of range is brought back in
/// rather than refused with the whole row.
#[derive(Deserialize)]
struct StoredChoice {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    selected: bool,
    #[serde(default = "full_volume_stored")]
    volume: f64,
    #[serde(default)]
    delay_ms: f64,
}

fn full_volume_stored() -> f64 {
    f64::from(full_volume())
}

/// A change to one device, each part optional.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Change {
    pub selected: Option<bool>,
    pub volume: Option<u8>,
    pub delay_ms: Option<u32>,
}

/// Why a change was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// [`MAX_OUTPUTS`] are selected already.
    TooMany,
    /// No identifier, or one too long to be a device's.
    BadDevice,
}

/// The devices of one profile, as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choices(Vec<OutputChoice>);

impl Choices {
    /// Read a stored row. Anything that is not a list reads as none. Each
    /// entry is read on its own, so one that is not a device is left out
    /// and takes no other with it; values out of range are brought back in,
    /// a device listed twice keeps its first entry, and no more than
    /// [`MAX_OUTPUTS`] stay selected.
    pub fn parse(json: &str) -> Self {
        let stored: Vec<serde_json::Value> = serde_json::from_str(json).unwrap_or_default();
        let mut choices = Self::default();
        let mut selected = 0;
        for entry in stored {
            let Ok(entry) = serde_json::from_value::<StoredChoice>(entry) else {
                continue;
            };
            // Bounded as the numbers they were stored as, before they are
            // made a volume and a delay: 256 is no `u8`, and -5 no `u32`.
            let mut choice = OutputChoice {
                id: entry.id,
                name: entry.name,
                selected: entry.selected,
                volume: entry.volume.clamp(0.0, 100.0).round() as u8,
                delay_ms: entry.delay_ms.clamp(0.0, f64::from(MAX_DELAY_MS)).round() as u32,
            };
            if choice.id.is_empty()
                || choice.id.len() > MAX_TEXT
                || choices.get(&choice.id).is_some()
                || choices.0.len() == MAX_REMEMBERED
            {
                continue;
            }
            truncate(&mut choice.name);
            if choice.selected {
                selected += 1;
                choice.selected = selected <= MAX_OUTPUTS;
            }
            choices.0.push(choice);
        }
        choices
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_else(|_| "[]".into())
    }

    pub fn all(&self) -> &[OutputChoice] {
        &self.0
    }

    pub fn get(&self, id: &str) -> Option<&OutputChoice> {
        self.0.iter().find(|choice| choice.id == id)
    }

    pub fn selected(&self) -> impl Iterator<Item = &OutputChoice> {
        self.0.iter().filter(|choice| choice.selected)
    }

    /// Apply `change` to the device `id`, remembering it if it was not.
    /// `name` is what it is called now; an empty one keeps the name on
    /// record.
    pub fn change(&mut self, id: &str, name: &str, change: Change) -> Result<(), Refused> {
        if id.is_empty() || id.len() > MAX_TEXT {
            return Err(Refused::BadDevice);
        }
        let known = self.0.iter().position(|choice| choice.id == id);
        let was_selected = known.is_some_and(|at| self.0[at].selected);
        if change.selected == Some(true) && !was_selected && self.selected().count() >= MAX_OUTPUTS
        {
            return Err(Refused::TooMany);
        }
        let at = match known {
            Some(at) => at,
            None => {
                self.make_room();
                self.0.push(OutputChoice {
                    id: id.to_string(),
                    name: String::new(),
                    selected: false,
                    volume: full_volume(),
                    delay_ms: 0,
                });
                self.0.len() - 1
            }
        };
        let choice = &mut self.0[at];
        if !name.is_empty() {
            choice.name = name.to_string();
            truncate(&mut choice.name);
        }
        if let Some(selected) = change.selected {
            choice.selected = selected;
        }
        if let Some(volume) = change.volume {
            choice.volume = volume.min(100);
        }
        if let Some(delay_ms) = change.delay_ms {
            choice.delay_ms = delay_ms.min(MAX_DELAY_MS);
        }
        Ok(())
    }

    /// Forget the oldest device that is not selected, when the list is full.
    fn make_room(&mut self) {
        if self.0.len() < MAX_REMEMBERED {
            return;
        }
        if let Some(at) = self.0.iter().position(|choice| !choice.selected) {
            self.0.remove(at);
        }
    }
}

/// Cut a name at [`MAX_TEXT`] bytes, on a character.
fn truncate(text: &mut String) {
    if text.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

/// What keeps every added output closed, whatever is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    /// The main output owns its device: nothing may be read off it.
    Exclusive,
    /// The main output carries DSD words, which are not audio to copy.
    Dop,
}

/// What an added output is to do, before any device is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// Open it and play.
    Open,
    /// Leave it closed: it is the device the main output plays on.
    SameAsMain,
}

/// The outputs to have open: none while the switch is off or something
/// blocks them, else the selected ones, the main output's own device set
/// aside.
pub fn plan<'a>(
    enabled: bool,
    blocked: Option<Blocked>,
    main_device: Option<&str>,
    choices: &'a Choices,
) -> Vec<(&'a OutputChoice, Wanted)> {
    if !enabled || blocked.is_some() {
        return Vec::new();
    }
    choices
        .selected()
        .map(|choice| {
            let wanted = if main_device == Some(choice.id.as_str()) {
                Wanted::SameAsMain
            } else {
                Wanted::Open
            };
            (choice, wanted)
        })
        .collect()
}
