use crate::{imported_smart::ArchiveMetadata, playlists::SmartRule};
use waveflow_core::smart_playlists::custom::{CustomRules, CustomSort, Predicate, RuleNode};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    TitleContains,
    ArtistContains,
    AlbumContains,
    PathContains,
    GenreIs,
    YearMin,
    YearMax,
    DiscNumberIs,
    Liked,
    RatingMin,
    AddedInLastDays,
    Format,
    HiRes,
    FakeLossless,
    SampleRateMin,
    BitDepthMin,
    BpmMin,
    BpmMax,
    DurationMinMs,
    DurationMaxMs,
    PlayCountMin,
    PlayCountMax,
    PlayedInLastDays,
    TagPresent,
    TagContains,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Value {
    None,
    Text,
    Integer,
    Natural,
    Positive,
    Decimal,
    Genre,
    Format,
    Rating,
    Tag,
    TagText,
}

pub(super) const PREDICATES: &[(Kind, &str, Value, &str)] = &[
    (Kind::TitleContains, "Title contains", Value::Text, ""),
    (Kind::ArtistContains, "Artist contains", Value::Text, ""),
    (Kind::AlbumContains, "Album contains", Value::Text, ""),
    (Kind::PathContains, "Path contains", Value::Text, ""),
    (Kind::GenreIs, "Genre =", Value::Genre, ""),
    (Kind::YearMin, "Year ≥", Value::Integer, "2000"),
    (Kind::YearMax, "Year ≤", Value::Integer, "2024"),
    (Kind::DiscNumberIs, "Disc =", Value::Positive, "1"),
    (Kind::Liked, "Liked", Value::None, ""),
    (Kind::RatingMin, "Rating ≥", Value::Rating, "3"),
    (Kind::AddedInLastDays, "Added within", Value::Natural, "30"),
    (Kind::Format, "Format =", Value::Format, "flac"),
    (Kind::HiRes, "Hi-Res", Value::None, ""),
    (
        Kind::FakeLossless,
        "Probably fake lossless",
        Value::None,
        "",
    ),
    (
        Kind::SampleRateMin,
        "Sample rate ≥",
        Value::Positive,
        "88200",
    ),
    (Kind::BitDepthMin, "Bit depth ≥", Value::Positive, "24"),
    (Kind::BpmMin, "BPM ≥", Value::Decimal, "120"),
    (Kind::BpmMax, "BPM ≤", Value::Decimal, "180"),
    (
        Kind::DurationMinMs,
        "Duration (ms) ≥",
        Value::Natural,
        "60000",
    ),
    (
        Kind::DurationMaxMs,
        "Duration (ms) ≤",
        Value::Natural,
        "600000",
    ),
    (Kind::PlayCountMin, "Plays ≥", Value::Natural, "10"),
    (Kind::PlayCountMax, "Plays ≤", Value::Natural, "0"),
    (
        Kind::PlayedInLastDays,
        "Played within",
        Value::Natural,
        "30",
    ),
    (Kind::TagPresent, "Has tag", Value::Tag, ""),
    (Kind::TagContains, "Tag contains", Value::TagText, ""),
];

impl Kind {
    pub fn spec(self) -> (&'static str, Value, &'static str) {
        let (_, label, value, initial) = PREDICATES.iter().find(|item| item.0 == self).unwrap();
        (*label, *value, *initial)
    }
}

#[derive(Clone)]
pub(super) struct Condition {
    pub kind: Kind,
    pub value: String,
    pub extra: String,
}

impl Condition {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            value: kind.spec().2.into(),
            extra: String::new(),
        }
    }

    fn from_predicate(predicate: Predicate) -> Self {
        let (kind, value, extra) = match predicate {
            Predicate::TitleContains { value } => {
                (Kind::TitleContains, value.to_string(), String::new())
            }
            Predicate::ArtistContains { value } => {
                (Kind::ArtistContains, value.to_string(), String::new())
            }
            Predicate::AlbumContains { value } => {
                (Kind::AlbumContains, value.to_string(), String::new())
            }
            Predicate::PathContains { value } => {
                (Kind::PathContains, value.to_string(), String::new())
            }
            Predicate::GenreIs { value } => (Kind::GenreIs, value.to_string(), String::new()),
            Predicate::YearMin { value } => (Kind::YearMin, value.to_string(), String::new()),
            Predicate::YearMax { value } => (Kind::YearMax, value.to_string(), String::new()),
            Predicate::DiscNumberIs { value } => {
                (Kind::DiscNumberIs, value.to_string(), String::new())
            }
            Predicate::Liked => (Kind::Liked, String::new(), String::new()),
            Predicate::RatingMin { value } => (
                Kind::RatingMin,
                (value as f64 / 51.).to_string(),
                String::new(),
            ),
            Predicate::AddedInLastDays { value } => {
                (Kind::AddedInLastDays, value.to_string(), String::new())
            }
            Predicate::Format { value } => (Kind::Format, value.to_string(), String::new()),
            Predicate::HiRes => (Kind::HiRes, String::new(), String::new()),
            Predicate::FakeLossless => (Kind::FakeLossless, String::new(), String::new()),
            Predicate::SampleRateMin { value } => {
                (Kind::SampleRateMin, value.to_string(), String::new())
            }
            Predicate::BitDepthMin { value } => {
                (Kind::BitDepthMin, value.to_string(), String::new())
            }
            Predicate::BpmMin { value } => (Kind::BpmMin, value.to_string(), String::new()),
            Predicate::BpmMax { value } => (Kind::BpmMax, value.to_string(), String::new()),
            Predicate::DurationMinMs { value } => {
                (Kind::DurationMinMs, value.to_string(), String::new())
            }
            Predicate::DurationMaxMs { value } => {
                (Kind::DurationMaxMs, value.to_string(), String::new())
            }
            Predicate::PlayCountMin { value } => {
                (Kind::PlayCountMin, value.to_string(), String::new())
            }
            Predicate::PlayCountMax { value } => {
                (Kind::PlayCountMax, value.to_string(), String::new())
            }
            Predicate::PlayedInLastDays { value } => {
                (Kind::PlayedInLastDays, value.to_string(), String::new())
            }
            Predicate::TagPresent { key } => (Kind::TagPresent, key, String::new()),
            Predicate::TagContains { key, value } => (Kind::TagContains, key, value),
        };
        Self { kind, value, extra }
    }

    fn predicate(&self) -> Option<Predicate> {
        let value = self.value.trim();
        let integer = || value.parse::<i64>().ok();
        let natural = || integer().filter(|n| *n >= 0);
        let positive = || integer().filter(|n| *n > 0);
        let decimal = || {
            value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 0.)
        };
        Some(match self.kind {
            Kind::TitleContains => Predicate::TitleContains {
                value: value.into(),
            },
            Kind::ArtistContains => Predicate::ArtistContains {
                value: value.into(),
            },
            Kind::AlbumContains => Predicate::AlbumContains {
                value: value.into(),
            },
            Kind::PathContains => Predicate::PathContains {
                value: value.into(),
            },
            Kind::GenreIs => Predicate::GenreIs {
                value: value.parse().ok()?,
            },
            Kind::YearMin => Predicate::YearMin { value: integer()? },
            Kind::YearMax => Predicate::YearMax { value: integer()? },
            Kind::DiscNumberIs => Predicate::DiscNumberIs { value: positive()? },
            Kind::Liked => Predicate::Liked,
            Kind::RatingMin => Predicate::RatingMin {
                value: (decimal()?.clamp(0., 5.) * 51.).round() as i64,
            },
            Kind::AddedInLastDays => Predicate::AddedInLastDays { value: natural()? },
            Kind::Format => Predicate::Format {
                value: value.into(),
            },
            Kind::HiRes => Predicate::HiRes,
            Kind::FakeLossless => Predicate::FakeLossless,
            Kind::SampleRateMin => Predicate::SampleRateMin { value: positive()? },
            Kind::BitDepthMin => Predicate::BitDepthMin { value: positive()? },
            Kind::BpmMin => Predicate::BpmMin { value: decimal()? },
            Kind::BpmMax => Predicate::BpmMax { value: decimal()? },
            Kind::DurationMinMs => Predicate::DurationMinMs { value: natural()? },
            Kind::DurationMaxMs => Predicate::DurationMaxMs { value: natural()? },
            Kind::PlayCountMin => Predicate::PlayCountMin { value: natural()? },
            Kind::PlayCountMax => Predicate::PlayCountMax { value: natural()? },
            Kind::PlayedInLastDays => Predicate::PlayedInLastDays { value: natural()? },
            Kind::TagPresent if !value.is_empty() => Predicate::TagPresent { key: value.into() },
            Kind::TagPresent => return None,
            Kind::TagContains if !value.is_empty() => Predicate::TagContains {
                key: value.into(),
                value: self.extra.trim().into(),
            },
            Kind::TagContains => return None,
        })
    }
}

#[derive(Clone)]
pub(super) enum Node {
    Group { any: bool, children: Vec<Node> },
    Not(Box<Node>),
    Condition(Condition),
}

impl From<RuleNode> for Node {
    fn from(rule: RuleNode) -> Self {
        match rule {
            RuleNode::All { children } => Self::Group {
                any: false,
                children: children.into_iter().map(Self::from).collect(),
            },
            RuleNode::Any { children } => Self::Group {
                any: true,
                children: children.into_iter().map(Self::from).collect(),
            },
            RuleNode::Not { child } => Self::Not(Box::new(Self::from(*child))),
            RuleNode::Leaf { predicate } => Self::Condition(Condition::from_predicate(predicate)),
        }
    }
}

impl Node {
    pub fn group(any: bool) -> Self {
        Self::Group {
            any,
            children: Vec::new(),
        }
    }

    pub fn condition() -> Self {
        Self::Condition(Condition::new(Kind::TitleContains))
    }

    fn build(&self) -> Option<RuleNode> {
        match self {
            Self::Group { any, children } => {
                let children = children.iter().map(Self::build).collect::<Option<_>>()?;
                Some(if *any {
                    RuleNode::Any { children }
                } else {
                    RuleNode::All { children }
                })
            }
            Self::Not(child) => Some(RuleNode::Not {
                child: Box::new(child.build()?),
            }),
            Self::Condition(condition) => Some(RuleNode::Leaf {
                predicate: condition.predicate()?,
            }),
        }
    }

    pub fn at_mut(&mut self, path: &[usize]) -> Option<&mut Self> {
        let Some((&index, rest)) = path.split_first() else {
            return Some(self);
        };
        match self {
            Self::Group { children, .. } => children.get_mut(index)?.at_mut(rest),
            Self::Not(child) if index == 0 => child.at_mut(rest),
            _ => None,
        }
    }

    pub fn remove(&mut self, path: &[usize]) {
        if let Some((&position, parent)) = path.split_last() {
            if let Some(Self::Group { children, .. }) = self.at_mut(parent) {
                if position < children.len() {
                    children.remove(position);
                }
            }
        }
    }

    pub fn fields(&self, path: &mut Vec<usize>, fields: &mut Vec<super::super::Field>) {
        match self {
            Self::Group { children, .. } => {
                for (i, child) in children.iter().enumerate() {
                    path.push(i);
                    child.fields(path, fields);
                    path.pop();
                }
            }
            Self::Not(child) => {
                path.push(0);
                child.fields(path, fields);
                path.pop();
            }
            Self::Condition(condition) => {
                let value = condition.kind.spec().1;
                if !matches!(value, Value::None | Value::Genre | Value::Format) {
                    fields.push(super::super::Field::RuleValue(path.clone(), false));
                }
                if value == Value::TagText {
                    fields.push(super::super::Field::RuleValue(path.clone(), true));
                }
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Menu {
    Template,
    Sort,
    Predicate(Vec<usize>),
    Genre(Vec<usize>),
    Format(Vec<usize>),
    Tag(Vec<usize>),
}

pub(in crate::shell::playlist_ui) struct SmartDraft {
    pub(super) tree: Node,
    pub sort: CustomSort,
    pub limit: String,
    pub(super) menu: Option<Menu>,
    pub legacy: Option<SmartRule>,
    pub changed: bool,
}

impl SmartDraft {
    pub fn new() -> Self {
        Self::from_rules(CustomRules::default())
    }

    pub fn from_rules(rules: CustomRules) -> Self {
        Self {
            tree: Node::from(rules.tree),
            sort: rules.sort.unwrap_or_default(),
            limit: rules
                .limit
                .map_or_else(String::new, |value| value.to_string()),
            menu: None,
            legacy: None,
            changed: false,
        }
    }

    pub fn from_legacy(rule: &SmartRule, metadata: &ArchiveMetadata) -> Self {
        let mut draft = Self::from_rules(rule.legacy_rules(&metadata.genres));
        draft.legacy = Some(rule.clone());
        draft
    }

    pub fn rules(&self) -> Option<CustomRules> {
        let limit = if self.limit.trim().is_empty() {
            None
        } else {
            Some(self.limit.trim().parse::<i64>().ok().filter(|n| *n > 0)?)
        };
        Some(CustomRules {
            tree: self.tree.build()?,
            sort: Some(self.sort.clone()),
            limit,
        })
    }

    pub fn fields(&self, output: &mut Vec<super::super::Field>) {
        self.tree.fields(&mut Vec::new(), output);
    }

    pub fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    pub fn text_at(&self, path: &[usize], second: bool) -> Option<&str> {
        let mut node = &self.tree;
        for &index in path {
            node = match node {
                Node::Group { children, .. } => children.get(index)?,
                Node::Not(child) if index == 0 => child,
                _ => return None,
            };
        }
        let Node::Condition(condition) = node else {
            return None;
        };
        Some(if second {
            &condition.extra
        } else {
            &condition.value
        })
    }

    pub fn text_at_mut(&mut self, path: &[usize], second: bool) -> Option<&mut String> {
        let Node::Condition(condition) = self.tree.at_mut(path)? else {
            return None;
        };
        self.changed = true;
        Some(if second {
            &mut condition.extra
        } else {
            &mut condition.value
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_tree_keeps_condition_values_and_sort_after_editing_a_nested_group() {
        let original: CustomRules = serde_json::from_value(serde_json::json!({
            "tree": { "type": "all", "children": [
                {"type": "any", "children": [
                    {"type": "leaf", "predicate": {"kind": "genre_is", "value": 26}},
                    {"type": "leaf", "predicate": {"kind": "rating_min", "value": 129}}
                ]},
                {"type": "not", "child": {"type": "leaf", "predicate": {"kind": "tag_contains", "key": "COMPOSER", "value": "Glass"}}}
            ]},
            "sort": "year_asc",
            "limit": 10
        })).unwrap();
        let original_json = serde_json::to_value(&original).unwrap();
        let mut draft = SmartDraft::from_rules(original);
        assert_eq!(
            serde_json::to_value(draft.rules().unwrap()).unwrap(),
            original_json
        );
        draft.tree.remove(&[0, 0]);
        *draft.text_at_mut(&[1, 0], true).unwrap() = "Adams".into();
        let edited = serde_json::to_value(draft.rules().unwrap()).unwrap();
        assert_eq!(
            edited["tree"]["children"][0]["children"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            edited["tree"]["children"][0]["children"][0]["predicate"]["value"],
            129
        );
        assert_eq!(
            edited["tree"]["children"][1]["child"]["predicate"]["value"],
            "Adams"
        );
        assert_eq!(edited["sort"], "year_asc");
        assert_eq!(edited["limit"], 10);
    }
}
