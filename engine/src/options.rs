// SPDX-License-Identifier: GPL-3.0-only

//! The options that the maker of a scene gave it. Strangers wrote them, in the `project.json` of the scene.

use std::{
    collections::{BTreeMap, HashMap},
    ops::RangeInclusive,
    path::Path,
};

use serde_json::Value;

use crate::steam;

/// One of 20 wallpapers had 182. Nobody looks through more than this.
const MOST: usize = 1000;
/// Letters of a name. Some makers write whole letters to their readers.
const LONGEST: usize = 200;

/// A longer text without a value is no title, it explains something.
const TITLE: usize = 40;
/// Where no step is given
const STEPS: f32 = 100.0;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Only its label is shown, like that of a note
    Title,
    Note,
    Switch,
    Slider {
        range: RangeInclusive<f32>,
        step: f32,
    },
    /// What it is called, and its value
    Choice(Vec<(String, String)>),
    /// Red, green and blue from 0 to 1, with spaces
    Color,
    Text,
}

/// One of the scene's own options
#[derive(Debug, Clone, PartialEq)]
pub struct Own {
    /// What the scene calls it
    pub name: String,
    pub label: String,
    pub kind: Kind,
    /// As the scene's player takes it: `true`, `0.5`, `1 0.2 0` or a text
    pub value: String,
    /// A new part starts here.
    part: bool,
    /// When it matters, as its maker wrote it
    when: String,
}

impl Own {
    /// What only tells something
    pub fn is_title(&self) -> bool {
        matches!(self.kind, Kind::Title | Kind::Note)
    }

    /// Its value with these changes
    pub fn now<'a>(&'a self, changed: &'a BTreeMap<String, String>) -> &'a str {
        changed.get(&self.name).unwrap_or(&self.value)
    }

    /// Whether this is the value that the scene has for it
    pub fn is_normal(&self, value: &str) -> bool {
        let number = |text: &str| text.parse::<f32>().ok();
        let paint = |text: &str| color(text).map(|color| color.map(|part| (part * 255.0).round()));
        match self.kind {
            Kind::Slider { .. } => number(value) == number(&self.value),
            Kind::Color => paint(value) == paint(&self.value),
            _ => value == self.value,
        }
    }
}

/// All options that can be shown, in the order of their maker
pub fn read(project: &Path, words: &HashMap<String, String>) -> Vec<Own> {
    let about = steam::json(project).unwrap_or_default();
    let Some(all) = about["general"]["properties"].as_object() else {
        return Vec::new();
    };
    let place = |own: &Value| {
        let index = own["index"].as_f64().unwrap_or_default();
        (own["order"].as_f64().unwrap_or(index + 100.0), index) // that is how they belong together
    };
    let mut all: Vec<_> = all.iter().collect();
    all.sort_by(|one, other| place(one.1).partial_cmp(&place(other.1)).expect("numbers"));
    let all = all.into_iter().filter(|(name, _)| *name != "schemecolor"); // for the colors of Windows
    all.filter_map(|(name, own)| one(name, own, words))
        .take(MOST)
        .collect()
}

fn one(name: &str, about: &Value, words: &HashMap<String, String>) -> Option<Own> {
    let text = |value: &Value| value.as_str().map(String::from);
    let number = |value: &Value| value.as_f64().map(|number| number as f32);
    let value = &about["value"];
    let mut label = label(about["text"].as_str().unwrap_or_default(), words);
    let kind = match about["type"].as_str() {
        Some("bool") => Kind::Switch,
        Some("slider") => {
            let (least, most) = (number(&about["min"])?, number(&about["max"])?);
            let whole = [least, most, number(value)?]
                .iter()
                .all(|number| number.fract() == 0.0);
            let step = number(&about["step"]).filter(|step| *step > 0.0);
            let step = step.unwrap_or(if whole && about["fraction"] != true {
                1.0
            } else {
                (most - least) / STEPS
            });
            (least < most && (most - least).is_finite()).then_some(Kind::Slider {
                range: least..=most,
                step,
            })?
        }
        Some("combo") => {
            let choices = about["options"]
                .as_array()?
                .iter()
                .take(MOST)
                .filter_map(|choice| {
                    let named = choice["label"].as_str().unwrap_or_default();
                    Some((self::label(named, words), plain(&choice["value"])?))
                });
            Kind::Choice(choices.collect())
        }
        Some("color") => Kind::Color,
        Some("textinput") => Kind::Text,
        // Without a kind it is a title, or what Wallpaper Engine saved a whole set of values in.
        Some("group" | "text" | "Text") | None if value.as_str().is_none_or(str::is_empty) => {
            if !label.chars().any(char::is_alphanumeric) {
                return None;
            }
            if about["type"] == "group" || label.chars().count() <= TITLE {
                Kind::Title
            } else {
                Kind::Note
            }
        }
        _ => return None,
    };
    if label.is_empty() {
        label = name.into();
    }
    let value = match kind {
        Kind::Title | Kind::Note => String::new(),
        Kind::Switch => (value == true).to_string(),
        Kind::Color => (text(value).filter(|text| color(text).is_some())).unwrap_or("1 1 1".into()),
        _ => plain(value).unwrap_or_default(),
    };
    Some(Own {
        name: name.into(),
        label,
        kind,
        value,
        part: about["type"] == "group",
        when: text(&about["condition"]).unwrap_or_default(),
    })
}

/// A text or a number as a text
fn plain(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => None,
    }
}

/// `1 0.5 0`
pub fn color(text: &str) -> Option<[f32; 3]> {
    let parts: Option<Vec<f32>> = (text.split_whitespace())
        .map(|part| part.parse().ok().filter(|part: &f32| part.is_finite()))
        .collect();
    parts?.try_into().ok()
}

/// Makers write labels in HTML, or take one of Wallpaper Engine's own words.
fn label(text: &str, words: &HashMap<String, String>) -> String {
    let mut plain = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let (before, tag) = rest.split_at(start);
        plain += before;
        let is_tag =
            tag[1..].starts_with(|next: char| next.is_ascii_alphabetic() || "/!".contains(next));
        let end = tag.find('>').filter(|_| is_tag);
        plain.push(if end.is_some() { ' ' } else { '<' });
        rest = &tag[end.unwrap_or(0) + 1..];
    }
    plain += rest;
    for (code, letter) in [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ] {
        plain = plain.replace(code, letter);
    }
    let mut label = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(known) = words.get(&label) {
        label.clone_from(known);
    } else if let Some(word) = label.strip_prefix("ui_") {
        let word = word
            .rsplit_once("properties_")
            .map_or(word, |(_, word)| word);
        label = word.replace('_', " ");
    }
    if label.chars().count() > LONGEST {
        label = label.chars().take(LONGEST - 1).chain(['…']).collect();
    }
    label
}

/// Those that matter with these changes. A clock that is off needs no color.
pub fn shown<'a>(all: &'a [Own], changed: &BTreeMap<String, String>) -> Vec<&'a Own> {
    let values: HashMap<_, _> = (all.iter())
        .map(|own| (&*own.name, own.now(changed)))
        .collect();
    let mut shown: Vec<_> = (all.iter())
        .filter(|own| matters(&own.when, &values).unwrap_or(true))
        .collect();
    // From the end: a title needs something below it, up to the next part.
    let mut needed = false;
    let mut keep: Vec<_> = (shown.iter().rev())
        .map(|own| {
            needed |= !own.is_title();
            let keep = needed;
            needed &= !own.part;
            keep
        })
        .collect();
    shown.retain(|_| keep.pop() == Some(true));
    shown
}

/// Whether `a.value == true && b.value != 2` is so. `None` if it is something else, then nobody knows.
fn matters(when: &str, values: &HashMap<&str, &str>) -> Option<bool> {
    let when = when.trim().trim_end_matches(';');
    if when.is_empty() {
        return Some(true);
    }
    let all = |all: &str| {
        let each: Option<Vec<_>> = all
            .split("&&")
            .map(|one| holds(one.trim(), values))
            .collect();
        each.map(|each| !each.contains(&false))
    };
    let any: Option<Vec<_>> = when.split("||").map(all).collect();
    any.map(|any| any.contains(&true))
}

/// What `a.value`, `'text'` or `7` is
fn value<'a>(what: &'a str, values: &HashMap<&'a str, &'a str>) -> Option<&'a str> {
    let what = what.trim();
    if let Some(name) = what.strip_suffix(".value") {
        return values.get(name).copied();
    }
    let quoted = |quote| what.strip_prefix(quote)?.strip_suffix(quote);
    let text = quoted('\'').or_else(|| quoted('"'));
    text.or_else(|| number(what).map(|_| what))
}

fn holds(what: &str, values: &HashMap<&str, &str>) -> Option<bool> {
    // The longer ones first
    for (sign, holds) in [
        ("===", (|one, other| one == other) as fn(f64, f64) -> bool),
        ("!==", |one, other| one != other),
        ("==", |one, other| one == other),
        ("!=", |one, other| one != other),
        (">=", |one, other| one >= other),
        ("<=", |one, other| one <= other),
        (">", |one, other| one > other),
        ("<", |one, other| one < other),
    ] {
        if let Some((one, other)) = what.split_once(sign) {
            let (one, other) = (value(one, values)?, value(other, values)?);
            return match (number(one), number(other)) {
                (Some(one), Some(other)) => Some(holds(one, other)),
                _ if sign.starts_with('!') => Some(one != other),
                _ if sign.starts_with('=') => Some(one == other),
                _ => None,
            };
        }
    }
    let not = what.strip_prefix('!');
    let on = value(not.unwrap_or(what), values)?;
    Some((!on.is_empty() && number(on) != Some(0.0)) != not.is_some())
}

/// Like JavaScript, for which `true` is 1
fn number(text: &str) -> Option<f64> {
    match text {
        "true" => Some(1.0),
        "false" => Some(0.0),
        _ => text.parse().ok(),
    }
}

/// How Wallpaper Engine calls what makers named with one of its own words, like `ui_editor_properties_font`
pub fn words(assets: &Path) -> HashMap<String, String> {
    let words = steam::json(&assets.with_file_name("locale/ui_en-us.json"));
    let words = words
        .as_ref()
        .and_then(Value::as_object)
        .into_iter()
        .flatten();
    words
        .filter_map(|(name, word)| Some((name.clone(), word.as_str()?.into())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    /// A scene with these properties
    fn project(name: &str, properties: &str) -> PathBuf {
        let file = format!("kosmicengine-options-{}-{name}.json", std::process::id());
        let file = std::env::temp_dir().join(file);
        let text = format!(r#"{{"general": {{"properties": {properties}}}}}"#);
        fs::write(&file, text).unwrap();
        file
    }

    fn of(name: &str, properties: &str) -> Vec<Own> {
        let file = project(name, properties);
        let words = [("ui_editor_properties_font".into(), "Font".into())];
        let all = read(&file, &words.into());
        fs::remove_file(file).unwrap();
        all
    }

    fn names(all: &[Own], changed: &[(&str, &str)]) -> Vec<String> {
        let changed = changed
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()));
        let shown = shown(all, &changed.collect());
        shown.into_iter().map(|own| own.name.clone()).collect()
    }

    #[test]
    fn every_kind_has_its_value() {
        let all = of(
            "kinds",
            r#"{
            "head": {"index": 0, "order": 100, "text": "Clock", "type": "group", "value": ""},
            "on": {"index": 1, "order": 101, "text": "Show it", "type": "bool", "value": true},
            "loud": {"fraction": true, "index": 2, "max": 1, "min": 0, "order": 102, "precision": 2, "step": 0.1, "text": "Loud", "type": "slider", "value": 0.75},
            "size": {"fraction": false, "index": 3, "max": 250, "min": 0, "order": 103, "text": "Size", "type": "slider", "value": 91},
            "season": {"index": 4, "options": [{"label": "Winter", "value": "1"}, {"label": "ui_editor_properties_font", "value": "2"}], "order": 104, "text": "Season", "type": "combo", "value": "2"},
            "paint": {"index": 5, "order": 105, "text": "Paint", "type": "color", "value": "1 0.5 0"},
            "says": {"index": 6, "order": 106, "text": "Says", "type": "textinput", "value": "___"}
            }"#,
        );
        let own = |name: &str, label: &str, kind, value: &str| Own {
            name: name.into(),
            label: label.into(),
            kind,
            value: value.into(),
            part: name == "head",
            when: String::new(),
        };
        let choices = [("Winter", "1"), ("Font", "2")];
        let choices = choices.map(|(label, value)| (label.into(), value.into()));
        let small = Kind::Slider {
            range: 0.0..=1.0,
            step: 0.1,
        };
        let large = Kind::Slider {
            range: 0.0..=250.0,
            step: 1.0,
        };
        assert_eq!(
            all,
            [
                own("head", "Clock", Kind::Title, ""),
                own("on", "Show it", Kind::Switch, "true"),
                own("loud", "Loud", small, "0.75"),
                own("size", "Size", large, "91"),
                own("season", "Season", Kind::Choice(choices.into()), "2"),
                own("paint", "Paint", Kind::Color, "1 0.5 0"),
                own("says", "Says", Kind::Text, "___"),
            ]
        );
    }

    /// Only what differs is saved.
    #[test]
    fn a_value_can_be_the_normal_one_in_other_words() {
        let all = of(
            "normal",
            r#"{"loud": {"max": 1, "min": 0, "order": 1, "text": "", "type": "slider", "value": 0.30000001192092896},
            "paint": {"order": 2, "text": "", "type": "color", "value": "1 0.50196078 0"},
            "on": {"order": 3, "text": "", "type": "bool", "value": true},
            "says": {"order": 4, "text": "", "type": "textinput", "value": "1.0"}}"#,
        );
        for (which, value, normal) in [
            (0, "0.3", true),
            (0, "0.31", false),
            (1, "1 0.5019608 0", true),
            (1, "1 0.5058824 0", false),
            (1, "blue", false),
            (2, "true", true),
            (2, "false", false),
            (3, "1.0", true),
            (3, "1", false), // letters, and no number
        ] {
            assert_eq!(all[which].is_normal(value), normal, "{value}");
        }
        let changed = BTreeMap::from([("says".to_string(), "hello".to_string())]);
        assert_eq!(
            (all[3].now(&changed), all[2].now(&changed)),
            ("hello", "true")
        );
    }

    #[test]
    fn they_come_in_the_order_of_their_maker() {
        let all = of(
            "order",
            r#"{"a": {"index": 9, "order": 109, "text": "a", "type": "bool", "value": true},
            "b": {"index": 3, "text": "b", "type": "bool", "value": true},
            "c": {"index": 1, "order": 101, "text": "c", "type": "bool", "value": true}}"#,
        );
        assert_eq!(names(&all, &[]), ["c", "b", "a"]);
    }

    #[test]
    fn labels_lose_their_html() {
        for (text, label) in [
            ("<h4><strong>Clock</h4></strong>", "Clock"),
            (
                "  - Snow<br><small>  (Default: 1)</small>",
                "- Snow (Default: 1)",
            ),
            ("a < b &amp; c &gt; d&nbsp;e", "a < b & c > d e"),
            ("<font color='#ff0000'>Red</font>", "Red"),
            ("delim (\\\\n for more)", "delim (\\n for more)"),
            ("ui_editor_properties_font", "Font"),
            ("ui_editor_properties_clock_size", "clock size"),
            ("星空", "星空"),
            ("", "x"), // better than nothing
        ] {
            let option = format!(r#"{{"x": {{"text": "{text}", "type": "bool", "value": true}}}}"#);
            assert_eq!(of("labels", &option)[0].label, label, "{text}");
        }
        let long = format!(
            r#"{{"x": {{"text": "{}", "type": "bool", "value": true}}}}"#,
            "é".repeat(9000)
        );
        assert_eq!(of("labels", &long)[0].label.chars().count(), LONGEST);
    }

    #[test]
    fn what_does_not_matter_now_is_hidden() {
        let hidden = |when: &str, changed: &[(&str, &str)]| {
            let all = format!(
                r#"{{"on": {{"text": "on", "type": "bool", "value": true}},
                "kind": {{"text": "kind", "type": "combo", "options": [], "value": "1"}},
                "size": {{"text": "size", "type": "slider", "min": 0, "max": 9, "value": 3}},
                "x": {{"condition": "{when}", "text": "x", "type": "bool", "value": true}}}}"#
            );
            !names(&of("when", &all), changed).contains(&"x".to_string())
        };
        for when in [
            "",
            "on.value",
            "on.value == true",
            "on.value==true && kind.value == 1;",
            "on.value == 1 && kind.value == '1'",
            "kind.value != 2",
            "!off.value || size.value > 2", // one that is not there
            "size.value >= 3 && size.value <= 3",
            "kind.value == 2 || size.value == 3",
            "(on.value == false) && nobody.knows(this)", // not understood
            "sin(size.value) == 7",
        ] {
            assert!(!hidden(when, &[]), "{when}");
        }
        for when in [
            "false",
            "!on.value",
            "on.value == false",
            "on.value && kind.value == 2",
            "kind.value != 1",
            r#"kind.value === \"2\""#,
            "size.value > 3",
            "kind.value == 2 || size.value < 3",
        ] {
            assert!(hidden(when, &[]), "{when}");
        }
        assert!(hidden("on.value == true", &[("on", "false")]));
        assert!(!hidden("kind.value == 2", &[("kind", "2")]));
    }

    #[test]
    fn headings_need_something_below_them() {
        let all = of(
            "headings",
            r#"{"gifts": {"index": 0, "text": "Send me money", "type": "text"},
            "clock": {"index": 1, "text": "Clock", "type": "group"},
            "on": {"index": 2, "text": "on", "type": "bool", "value": true},
            "style": {"index": 3, "text": "Style"},
            "color": {"index": 4, "condition": "on.value", "text": "color", "type": "color", "value": "1 1 1"},
            "empty": {"index": 5, "text": "<img src='a'>————", "type": "text"},
            "bye": {"index": 6, "text": "Bye", "type": "group"}}"#,
        );
        assert_eq!(names(&all, &[]), ["clock", "on", "style", "color"]);
        assert_eq!(names(&all, &[("on", "false")]), ["clock", "on"]);
    }

    #[test]
    fn a_long_title_is_a_note() {
        let all = of(
            "notes",
            r#"{"clock": {"index": 0, "text": "<h4>Clock</h4>"},
            "tip": {"index": 1, "text": "You can use the arrow keys for exact numbers, and much more.", "type": "text"},
            "on": {"index": 2, "text": "on", "type": "bool", "value": true}}"#,
        );
        let kinds: Vec<_> = shown(&all, &BTreeMap::new())
            .into_iter()
            .map(|own| &own.kind)
            .collect();
        assert_eq!(kinds, [&Kind::Title, &Kind::Note, &Kind::Switch]);
    }

    #[test]
    fn what_cant_be_changed_here_is_left_out() {
        let all = of(
            "others",
            r#"{"schemecolor": {"text": "ui_browse_properties_scheme_color", "type": "color", "value": "1 1 1"},
            "picture": {"text": "Picture", "type": "scenetexture", "value": ""},
            "key": {"text": "Key", "type": "usershortcut", "value": ""},
            "file": {"text": "File", "type": "file"},
            "preset": {"text": "Preset", "value": "summer"},
            "later": {"text": "Later", "type": "something new", "value": 1}}"#,
        );
        assert_eq!(all, []);
    }

    /// Strangers write these files.
    #[test]
    fn survives_nonsense() {
        for properties in [
            "7",
            "[]",
            "null",
            r#"{"a": 1, "b": null, "c": []}"#,
            r#"{"a": {"type": 7, "text": {}, "value": []}}"#,
            r#"{"a": {"type": "slider", "text": "no range", "value": 1}}"#,
            r#"{"a": {"type": "slider", "text": "backwards", "min": 9, "max": 1, "value": 1}}"#,
            r#"{"a": {"type": "slider", "text": "nowhere", "min": 1e400, "max": 1e999, "value": 1}}"#,
            r#"{"a": {"type": "combo", "text": "no choice", "value": "1"}}"#,
        ] {
            assert_eq!(of("nonsense", properties), [], "{properties}");
        }
        let all = of(
            "strange",
            r#"{"on": {"type": "bool", "text": "on", "value": "yes", "order": "first", "condition": 7},
            "size": {"type": "slider", "text": "size", "min": "0", "max": 2, "value": 99, "step": -1, "fraction": true},
            "paint": {"type": "color", "text": "paint", "value": "red"}}"#,
        );
        let value = |name: &str| {
            all.iter()
                .find(|own| own.name == name)
                .map(|own| own.value.as_str())
        };
        assert_eq!(
            (value("on"), value("size"), value("paint")),
            (Some("false"), None, Some("1 1 1"))
        );

        let many = (0..100_000)
            .map(|i| format!(r#""{i}": {{"type": "bool", "text": "{i}", "value": true}}"#));
        let many = format!("{{{}}}", many.collect::<Vec<_>>().join(","));
        assert!(of("many", &many).len() <= MOST); // or none of them, if the file is too large
        assert_eq!(read(Path::new("/missing"), &HashMap::new()), []);
    }

    #[test]
    fn knows_the_words_of_wallpaper_engine() {
        let engine =
            std::env::temp_dir().join(format!("kosmicengine-words-{}", std::process::id()));
        fs::create_dir_all(engine.join("locale")).unwrap();
        let text =
            r#"{"ui_ok": "OK", "ui_list": ["no text"], "ui_editor_properties_font": "Font"}"#;
        fs::write(engine.join("locale/ui_en-us.json"), text).unwrap();
        let known = words(&engine.join("assets"));
        fs::remove_dir_all(engine).unwrap();
        assert_eq!(
            (known.len(), known["ui_editor_properties_font"].as_str()),
            (2, "Font")
        );
        assert!(words(Path::new("/missing/assets")).is_empty());
    }
}
