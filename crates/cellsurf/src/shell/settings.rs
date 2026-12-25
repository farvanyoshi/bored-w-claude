//! `:settings`, a list of the choices most people change, and `:set`. Both
//! write `~/.cellsurf/config`.

use cs_term::color::ColorDepth;
use cs_term::probe::Protocol;

use super::lineedit::LineEdit;
use super::{zoom_factor, Menu, MenuAction, Prompt, Shell};
use crate::args::search_template;

struct Setting {
    key: &'static str,
    label: &'static str,
    /// What Enter goes through; none for a value that is typed.
    choices: &'static [&'static str],
    /// In force at once.
    now: bool,
}

const fn setting(
    key: &'static str,
    label: &'static str,
    choices: &'static [&'static str],
    now: bool,
) -> Setting {
    Setting {
        key,
        label,
        choices,
        now,
    }
}

const ENGINES: &[&str] = if cfg!(feature = "cef") {
    &["cef", "native"]
} else {
    &["native"]
};

#[rustfmt::skip]
const SETTINGS: &[Setting] = &[
    setting("search", "search engine", &["duckduckgo", "google", "bing", "brave", "startpage"], true),
    setting("restore", "reopen tabs at start", &["yes", "no"], true),
    setting("homepage", "homepage", &[], true),
    setting("zoom", "zoom of new tabs", &["0.75", "1", "1.25", "1.5", "2"], true),
    setting("engine", "engine of new tabs", ENGINES, true),
    setting("javascript", "scripts (native engine)", &["true", "false"], false),
    setting("protocol", "graphics", &["auto", "kitty", "sixel", "iterm2", "blocks"], true),
    setting("colors", "colours", &["auto", "full", "256", "16"], true),
    setting("low_data", "low data (auto: over SSH)", &["auto", "on", "off"], true),
    setting("block", "block ads and trackers", &["yes", "no"], true),
    setting("location", "location told to sites", &[], false),
];

/// The choice after `current`.
fn next(choices: &[&'static str], current: &str) -> &'static str {
    let at = choices.iter().position(|c| *c == current);
    choices[at.map_or(0, |i| (i + 1) % choices.len())]
}

impl Shell {
    /// What holds for `key`, as it would be written.
    fn setting_value(&self, key: &str) -> String {
        if let Some(v) = self.config.get(key) {
            return v.to_string();
        }
        match key {
            "search" => "duckduckgo",
            "restore" => "yes",
            "homepage" => "start",
            "zoom" => "1",
            "engine" => &self.default_engine,
            "javascript" => "true",
            "block" => "yes",
            "protocol" | "colors" | "low_data" => "auto",
            _ => "",
        }
        .to_string()
    }

    pub(super) fn show_settings(&mut self, selected: usize) {
        let items = SETTINGS
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let value = self.setting_value(s.key);
                let later = if s.now { "" } else { "  (next start)" };
                let line = format!("{:<25}{value}{later}", s.label);
                (line, MenuAction::Setting(i))
            })
            .collect();
        self.menu = Some(Menu {
            title: " Settings — Enter changes · Esc close ".into(),
            items,
            selected,
            anchor: None,
            list: None,
            scroll: 0,
        });
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// Enter on row `i`: the next choice, or a line to type the value in.
    pub(super) fn change_setting(&mut self, i: usize) {
        let s = &SETTINGS[i];
        if s.choices.is_empty() {
            let line = format!("set {} {}", s.key, self.setting_value(s.key));
            self.prompt = Some(Prompt::Command(LineEdit::new(&line)));
            return;
        }
        let value = next(s.choices, &self.setting_value(s.key));
        self.set(s.key, value);
        self.show_settings(i);
    }

    /// `:set KEY VALUE`.
    pub(super) fn set_command(&mut self, arg: &str) {
        if arg.is_empty() {
            return self.show_settings(0);
        }
        let (key, value) = arg.split_once(' ').unwrap_or((arg, ""));
        let value = value.trim();
        if !SETTINGS.iter().any(|s| s.key == key) {
            return self.flash_error(format!("no setting {key} (:settings lists them)"));
        }
        // no value takes the setting back, where there is none by default
        if value.is_empty() && key != "location" {
            let now = self.setting_value(key);
            return self.flash(format!("{key} = {now}"));
        }
        self.set(key, value);
    }

    /// Check `value`, put it in force where that can be done, and save it.
    fn set(&mut self, key: &str, value: &str) {
        if let Err(why) = self.apply_setting(key, value) {
            return self.flash_error(why);
        }
        let stored = (value != "auto" && !value.is_empty()).then_some(value);
        match self.config.set(key, stored) {
            Ok(()) => self.flash(format!("{key} = {value}")),
            Err(e) => self.flash_error(format!("can't save the setting: {e}")),
        }
    }

    fn apply_setting(&mut self, key: &str, value: &str) -> Result<(), String> {
        // (the file's comments start at " #")
        if value.chars().any(char::is_control) || value.starts_with('#') || value.contains(" #") {
            return Err("that can't be written in the config file".into());
        }
        let yes_no = ["yes", "no", "true", "false", "on", "off", "1", "0"];
        match key {
            "search" if search_template(value).is_none() => {
                return Err("search: a name from :settings, or an address with %s".into());
            }
            "low_data" => {
                let on = match value {
                    "auto" => crate::session::over_ssh(),
                    v if yes_no.contains(&v) => matches!(v, "yes" | "true" | "on" | "1"),
                    _ => return Err("low_data: auto, on or off".into()),
                };
                self.session.borrow_mut().low_data = on;
                self.on_resize();
            }
            "restore" | "javascript" | "block" if !yes_no.contains(&value) => {
                return Err(format!("{key}: yes or no"));
            }
            "homepage" => self.homepage = value.to_string(),
            "block" => cs_block::shared().set_on(matches!(value, "yes" | "true" | "on" | "1")),
            "zoom" => {
                let z = value.trim_end_matches('%').parse::<f32>();
                self.default_zoom = zoom_factor(z.map_err(|_| "zoom: a number")?);
            }
            "engine" => {
                if !ENGINES.contains(&value) {
                    return Err(format!("engine: {}", ENGINES.join(" or ")));
                }
                self.engine_index(value)?;
                self.default_engine = value.to_string();
            }
            "protocol" if value != "auto" => {
                let p = Protocol::parse(value).ok_or("protocol: kitty, sixel, iterm2 or blocks")?;
                self.session.borrow_mut().set_protocol(p);
                self.on_resize();
            }
            "colors" => {
                let colors = match value {
                    "auto" => None,
                    v => Some(ColorDepth::parse(v).ok_or("colors: auto, full, 256 or 16")?),
                };
                self.colors = colors.unwrap_or_else(|| self.detected_colors());
                self.on_resize();
            }
            "location" if !value.is_empty() => {
                let mut tried = self.config.clone();
                tried.values.insert(key.into(), value.into());
                tried.location().ok_or("location: latitude, longitude")?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_go_round() {
        let c = &["a", "b", "c"];
        assert_eq!(next(c, "a"), "b");
        assert_eq!(next(c, "c"), "a");
        assert_eq!(next(c, "typed by hand"), "a");
    }

    #[test]
    fn every_search_choice_is_one() {
        for name in SETTINGS[0].choices {
            assert!(search_template(name).is_some(), "{name}");
        }
    }
}
