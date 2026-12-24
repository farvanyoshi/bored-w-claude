//! The pickers of form fields: a list for `<select>`, a calendar for dates,
//! and a palette for colours. They hang in the browser's own dialog
//! (`dialogs.rs`); here are what they show and what keys and clicks do.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use cs_api::{ChoiceItem, DialogKind, DialogResponse, Key, KeyInput, ValueKind};
use cs_dom::forms::{
    as_number, civil_from_days, days_from_civil, from_number, month_days, value_form, weekday,
};
use cs_term::text::Style;

use super::caret_line;
use super::dialogs::Press;
use super::lineedit::{EditResult, LineEdit};
use super::overlay::{theme, Hit, Line};

/// The space left of what a picker draws.
const INDENT: usize = 3;
/// How long after a letter the next one still belongs to the same word.
const TYPING: f32 = 1.0;

const DAY_MS: f64 = 86_400_000.0;
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const PALETTE: [[u32; 8]; 5] = [
    [
        0x000000, 0x434343, 0x666666, 0x999999, 0xb7b7b7, 0xd9d9d9, 0xefefef, 0xffffff,
    ],
    [
        0xff0000, 0xff9900, 0xffff00, 0x00ff00, 0x00ffff, 0x0000ff, 0x9900ff, 0xff00ff,
    ],
    [
        0xea9999, 0xf9cb9c, 0xffe599, 0xb6d7a8, 0xa2c4c9, 0x9fc5e8, 0xb4a7d6, 0xd5a6bd,
    ],
    [
        0xcc0000, 0xe69138, 0xf1c232, 0x6aa84f, 0x45818e, 0x3d85c6, 0x674ea7, 0xa64d79,
    ],
    [
        0x660000, 0x783f04, 0x7f6000, 0x274e13, 0x0c343d, 0x073763, 0x20124d, 0x4c1130,
    ],
];

fn button(on: bool) -> Style {
    if on {
        theme::MENU_SEL
    } else {
        theme::MENU
    }
}

fn row(spans: Vec<(String, Style)>, press: Press) -> Line {
    Line {
        spans,
        fill: theme::MENU,
        hit: Hit::Dialog(press),
    }
}

pub enum Picking {
    List(List),
    Value(Value),
}

impl Picking {
    pub fn new(kind: &DialogKind) -> Option<Picking> {
        match kind {
            DialogKind::Choose { items, multiple } => {
                Some(Picking::List(List::new(items.clone(), *multiple)))
            }
            DialogKind::Value {
                of,
                value,
                min,
                max,
            } => Some(Picking::Value(Value::new(*of, value, min, max))),
            _ => None,
        }
    }

    /// The answer of OK, if there is one yet.
    pub fn accept(&mut self) -> Option<DialogResponse> {
        match self {
            Picking::List(l) => l.accept(),
            Picking::Value(v) => v.accept(),
        }
    }

    /// Some(Cancel) closes without an answer.
    pub fn key(&mut self, k: &KeyInput) -> Option<DialogResponse> {
        match k.key {
            Key::Escape => Some(DialogResponse::Cancel),
            Key::Enter => self.accept(),
            _ => match self {
                Picking::List(l) => l.key(k),
                Picking::Value(v) => v.key(k),
            },
        }
    }

    /// A click on line `i` (see [`Picking::lines`]) at column `col` of the
    /// box.
    pub fn click(&mut self, i: usize, col: usize) -> Option<DialogResponse> {
        match self {
            Picking::List(l) => l.click(i),
            Picking::Value(v) => {
                v.click(i, col.saturating_sub(INDENT));
                None
            }
        }
    }

    pub fn wheel(&mut self, dy: i32) {
        match self {
            Picking::List(l) => l.step(dy.signum() as isize * 3),
            Picking::Value(v) => v.turn(dy.signum()),
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Picking::Value(v) = self {
            v.edit.insert_str(text.trim());
            v.follow();
        }
    }

    /// What to draw, in a box `inner` cells wide with `height` rows for a
    /// list.
    pub fn lines(&mut self, inner: usize, height: usize) -> Vec<Line> {
        match self {
            Picking::List(l) => l.lines(height),
            Picking::Value(v) => v.lines(inner),
        }
    }
}

// ------------------------------------------------------------------ lists

pub struct List {
    items: Vec<ChoiceItem>,
    multiple: bool,
    /// The line the cursor is on.
    at: usize,
    /// The first row on show (rows are items and group headings).
    top: usize,
    /// Letters typed to find an item, and when.
    typed: (String, Option<Instant>),
}

impl List {
    fn new(items: Vec<ChoiceItem>, multiple: bool) -> List {
        let first = items.iter().position(|i| i.selected && !i.disabled);
        let at = first.or_else(|| items.iter().position(|i| !i.disabled));
        List {
            at: at.unwrap_or(0),
            items,
            multiple,
            top: 0,
            typed: (String::new(), None),
        }
    }

    fn open(&self, i: usize) -> bool {
        self.items.get(i).is_some_and(|i| !i.disabled)
    }

    /// Move the cursor `by` items that can be chosen.
    fn step(&mut self, by: isize) {
        for _ in 0..by.unsigned_abs() {
            let next = if by > 0 {
                (self.at + 1..self.items.len()).find(|&i| self.open(i))
            } else {
                (0..self.at).rev().find(|&i| self.open(i))
            };
            let Some(next) = next else { return };
            self.at = next;
        }
    }

    fn toggle(&mut self, i: usize) {
        if self.open(i) {
            self.items[i].selected = !self.items[i].selected;
        }
    }

    fn accept(&mut self) -> Option<DialogResponse> {
        let chosen = match self.multiple {
            true => (0..self.items.len())
                .filter(|&i| self.items[i].selected)
                .collect(),
            false if self.open(self.at) => vec![self.at],
            false => return None,
        };
        Some(DialogResponse::Chosen(chosen))
    }

    fn click(&mut self, i: usize) -> Option<DialogResponse> {
        if !self.open(i) {
            return None;
        }
        self.at = i;
        if self.multiple {
            self.toggle(i);
            return None;
        }
        self.accept()
    }

    fn key(&mut self, k: &KeyInput) -> Option<DialogResponse> {
        let (now, last) = (Instant::now(), self.typed.1);
        let typing = last.is_some_and(|t| (now - t).as_secs_f32() < TYPING);
        match k.key {
            Key::Up | Key::BackTab => self.step(-1),
            Key::Down | Key::Tab => self.step(1),
            Key::PageUp => self.step(-10),
            Key::PageDown => self.step(10),
            Key::Home => self.step(-(self.items.len() as isize)),
            Key::End => self.step(self.items.len() as isize),
            Key::Char(' ') if !typing && self.multiple => self.toggle(self.at),
            Key::Char(' ') if !typing => return self.accept(),
            Key::Char(c) if !k.mods.ctrl && !k.mods.alt => {
                if !typing {
                    self.typed.0.clear();
                }
                self.typed.0.extend(c.to_lowercase());
                self.typed.1 = Some(now);
                self.find();
            }
            _ => {}
        }
        None
    }

    /// Go to the next item that starts with what was typed.
    fn find(&mut self) {
        let word = self.typed.0.clone();
        let n = self.items.len();
        // a new word starts after the cursor, more of it where it stands
        let from = self.at + usize::from(word.chars().count() == 1);
        let found = (0..n)
            .map(|i| (from + i) % n)
            .find(|&i| self.open(i) && self.items[i].label.to_lowercase().starts_with(&word));
        if let Some(i) = found {
            self.at = i;
        }
    }

    fn lines(&mut self, height: usize) -> Vec<Line> {
        // the rows: each item, under the heading of its group
        let mut rows: Vec<Option<usize>> = Vec::new();
        let mut heads = Vec::new();
        let mut group = None;
        for (i, item) in self.items.iter().enumerate() {
            if item.group != group {
                group.clone_from(&item.group);
                if let Some(g) = &group {
                    heads.push((rows.len(), g.clone()));
                    rows.push(None);
                }
            }
            rows.push(Some(i));
        }
        let cursor = rows.iter().position(|&r| r == Some(self.at)).unwrap_or(0);
        let height = height.max(1);
        self.top = self
            .top
            .min(rows.len().saturating_sub(height))
            .clamp((cursor + 1).saturating_sub(height), cursor);
        let mut out = Vec::new();
        for (r, &item) in rows.iter().enumerate().skip(self.top).take(height) {
            let Some(i) = item else {
                let head = heads.iter().find(|h| h.0 == r);
                let head = head.map_or("", |h| h.1.as_str());
                out.push(Line::plain(format!("   {head}"), theme::MENU.bold()));
                continue;
            };
            let it = &self.items[i];
            let cursor = if i == self.at { "›" } else { " " };
            let mark = match (self.multiple, it.selected) {
                (true, true) => "[x] ",
                (true, false) => "[ ] ",
                (false, true) => "● ",
                (false, false) => "  ",
            };
            let pad = if it.group.is_some() { "  " } else { "" };
            let style = match it.disabled {
                true => theme::MENU_DIM,
                false => button(i == self.at),
            };
            let line = Line::plain(format!(" {cursor} {pad}{mark}{}", it.label), style);
            out.push(line.with_hit(Hit::Dialog(Press::Pick(i))));
        }
        let keys = match self.multiple {
            true => "↑↓ move · Space mark · Enter done · Esc cancel",
            false => "↑↓ move, or type to find · Enter choose · Esc cancel",
        };
        let more = rows.len() > height;
        if more {
            let at = format!("   {} of {}", self.at + 1, self.items.len());
            out.push(Line::plain(at, theme::MENU_DIM));
        }
        out.push(Line::plain(format!("   {keys}"), theme::MENU_DIM));
        out
    }
}

// ------------------------------------------------------------------ values

pub struct Value {
    of: ValueKind,
    /// The value as text: the truth, which the arrows and clicks write.
    pub edit: LineEdit,
    min: String,
    max: String,
    /// The day in view (days since 1970), and the time of day in minutes.
    day: i64,
    minutes: i64,
    /// The colour under the cursor.
    swatch: (usize, usize),
    note: String,
}

fn type_of(of: ValueKind) -> &'static str {
    match of {
        ValueKind::Date => "date",
        ValueKind::Month => "month",
        ValueKind::Week => "week",
        ValueKind::Time => "time",
        ValueKind::DateTime => "datetime-local",
        ValueKind::Color => "color",
    }
}

/// `#rgb`, `#rrggbb` or those without the sign, as `#rrggbb`.
fn colour(s: &str) -> Option<String> {
    let hex = s.trim().trim_start_matches('#').to_ascii_lowercase();
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 => Some(
            hex.chars()
                .fold("#".to_string(), |s, c| format!("{s}{c}{c}")),
        ),
        6 => Some(format!("#{hex}")),
        _ => None,
    }
}

fn rgb(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

fn today() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| (d.as_secs() / 86_400) as i64)
}

impl Value {
    fn new(of: ValueKind, value: &str, min: &str, max: &str) -> Value {
        let shown = value.replace('T', " ");
        let mut v = Value {
            of,
            edit: LineEdit::new(&shown),
            min: min.to_string(),
            max: max.to_string(),
            day: today(),
            minutes: 12 * 60,
            swatch: (0, 0),
            note: String::new(),
        };
        // an empty field opens near what it takes
        let ty = type_of(of);
        let lowest = as_number(ty, min);
        if let Some(x) = lowest.filter(|_| value.is_empty()) {
            v.show(x);
        }
        if of == ValueKind::Color {
            let now = colour(value).unwrap_or_default();
            for (r, line) in PALETTE.iter().enumerate() {
                for (c, &s) in line.iter().enumerate() {
                    if now == format!("#{s:06x}") {
                        v.swatch = (r, c);
                    }
                }
            }
        }
        v.follow();
        v
    }

    /// Turn to the date or time `x` of [`as_number`].
    fn show(&mut self, x: f64) {
        match self.of {
            ValueKind::Month => {
                let months = x as i64;
                let (y, m) = (1970 + months.div_euclid(12), months.rem_euclid(12) + 1);
                self.day = days_from_civil(y, m as u32, 1);
            }
            ValueKind::Time => self.minutes = (x / 60_000.0) as i64,
            ValueKind::DateTime => {
                self.day = (x / DAY_MS).floor() as i64;
                self.minutes = (x.rem_euclid(DAY_MS) / 60_000.0) as i64;
            }
            ValueKind::Color => {}
            ValueKind::Date | ValueKind::Week => self.day = (x / DAY_MS).floor() as i64,
        }
    }

    /// The view follows the text.
    fn follow(&mut self) {
        let text = self.edit.value();
        if let Some(x) = as_number(type_of(self.of), text.trim()) {
            self.show(x);
        }
    }

    /// The value of the day and time in view.
    fn chosen(&self) -> String {
        let ms = match self.of {
            ValueKind::Month => {
                let (y, m, _) = civil_from_days(self.day);
                ((y - 1970) * 12 + i64::from(m) - 1) as f64
            }
            ValueKind::Time => (self.minutes * 60_000) as f64,
            ValueKind::DateTime => self.day as f64 * DAY_MS + (self.minutes * 60_000) as f64,
            _ => self.day as f64 * DAY_MS,
        };
        from_number(type_of(self.of), ms).unwrap_or_default()
    }

    fn write(&mut self) {
        let text = match self.of {
            ValueKind::Color => format!("#{:06x}", PALETTE[self.swatch.0][self.swatch.1]),
            _ => self.chosen().replace('T', " "),
        };
        self.edit.set(&text);
        self.note.clear();
    }

    /// Is `value` one the field takes?
    fn within(&self, value: &str) -> bool {
        let ty = type_of(self.of);
        let Some(x) = as_number(ty, value) else {
            return true;
        };
        let (min, max) = (as_number(ty, &self.min), as_number(ty, &self.max));
        match (min, max) {
            // a time range may go over midnight
            (Some(a), Some(b)) if a > b => x >= a || x <= b,
            _ => min.is_none_or(|m| x >= m) && max.is_none_or(|m| x <= m),
        }
    }

    fn accept(&mut self) -> Option<DialogResponse> {
        let text = self.edit.value();
        let text = text.trim();
        let answer = |v: String| Some(DialogResponse::Accept(Some(v)));
        if self.of == ValueKind::Color {
            let found = colour(text);
            if found.is_none() {
                self.note = "Write it as #rrggbb".into();
            }
            return found.and_then(answer);
        }
        if text.is_empty() {
            return answer(String::new());
        }
        let ty = type_of(self.of);
        let Some(value) = as_number(ty, text).and_then(|x| from_number(ty, x)) else {
            self.note = format!("Write it as {}", value_form(ty));
            return None;
        };
        if !self.within(&value) {
            self.note = match (self.min.is_empty(), self.max.is_empty()) {
                (false, true) => format!("It must be {} or later", self.min),
                (true, false) => format!("It must be {} or earlier", self.max),
                _ => format!("It must be from {} to {}", self.min, self.max),
            };
            return None;
        }
        answer(value)
    }

    /// Move `n` months, keeping the day of the month where it can.
    fn months(&mut self, n: i64) {
        let (y, m, d) = civil_from_days(self.day);
        let at = y * 12 + i64::from(m) - 1 + n;
        let (y, m) = (at.div_euclid(12), (at.rem_euclid(12) + 1) as u32);
        if (1..=9999).contains(&y) {
            self.day = days_from_civil(y, m, d.min(month_days(y, m)));
        }
    }

    /// The page before or after: a month, a year of months, an hour.
    fn turn(&mut self, by: i32) {
        let by = i64::from(by);
        match self.of {
            ValueKind::Color => return,
            ValueKind::Time => self.minutes = (self.minutes + by * 15).rem_euclid(1440),
            ValueKind::Month => self.months(12 * by),
            _ => self.months(by),
        }
        self.write();
    }

    fn key(&mut self, k: &KeyInput) -> Option<DialogResponse> {
        use ValueKind::*;
        let (across, down) = match k.key {
            Key::Left => (-1, 0),
            Key::Right => (1, 0),
            Key::Up => (0, -1),
            Key::Down => (0, 1),
            Key::PageUp => {
                self.turn(-1);
                return None;
            }
            Key::PageDown => {
                self.turn(1);
                return None;
            }
            _ => {
                if let EditResult::Edited = self.edit.key(k) {
                    self.note.clear();
                    self.follow();
                }
                return None;
            }
        };
        // with nothing there yet, the first arrow takes what is in view
        if !self.edit.value().is_empty() {
            match self.of {
                Date | DateTime => self.day += across + down * 7,
                Week => self.day += (across + down) * 7,
                Month => self.months(across + down * 3),
                Time => self.minutes = (self.minutes + across - down * 60).rem_euclid(1440),
                Color => {
                    let (r, c) = self.swatch;
                    let r = (r as i64 + down).clamp(0, PALETTE.len() as i64 - 1);
                    let c = (c as i64 + across).clamp(0, PALETTE[0].len() as i64 - 1);
                    self.swatch = (r as usize, c as usize);
                }
            }
        }
        self.write();
        None
    }

    /// The first day of the calendar's grid: the Monday on or before the
    /// 1st of the month in view.
    fn grid_start(&self) -> i64 {
        let (y, m, _) = civil_from_days(self.day);
        let first = days_from_civil(y, m, 1);
        first - i64::from(weekday(first))
    }

    fn click(&mut self, line: usize, col: usize) {
        match self.of {
            ValueKind::Color if line >= 1 && line <= PALETTE.len() => {
                let c = col / 4;
                if c >= PALETTE[0].len() {
                    return;
                }
                self.swatch = (line - 1, c);
            }
            ValueKind::Month if line == 0 => return self.turn(if col < 11 { -1 } else { 1 }),
            ValueKind::Month if (1..=4).contains(&line) && col < 18 => {
                let (y, ..) = civil_from_days(self.day);
                let m = (line - 1) * 3 + col / 6 + 1;
                self.day = days_from_civil(y, m as u32, 1);
            }
            ValueKind::Date | ValueKind::DateTime | ValueKind::Week => {
                if line == 0 {
                    return self.turn(if col < 11 { -1 } else { 1 });
                }
                // under the names of the days
                if !(2..8).contains(&line) || col >= 21 {
                    return;
                }
                self.day = self.grid_start() + (line as i64 - 2) * 7 + col as i64 / 3;
            }
            _ => return,
        }
        self.write();
    }

    /// The lines of a calendar, the first being line 0 of [`Value::click`].
    fn calendar(&self) -> Vec<Line> {
        let (y, m, _) = civil_from_days(self.day);
        let title = format!("‹ {:^17} ›", format!("{} {y}", MONTHS[m as usize - 1]));
        let pad = " ".repeat(INDENT);
        let head = |s: String| row(vec![(format!("{pad}{s}"), theme::MENU)], Press::Pick(0));
        let mut out = vec![head(title)];
        out.push(Line::plain(
            format!("{pad}Mo Tu We Th Fr Sa Su"),
            theme::MENU_DIM,
        ));
        let start = self.grid_start();
        for week in 0..6 {
            let mut spans = vec![(pad.clone(), theme::MENU)];
            for d in 0..7 {
                let day = start + week * 7 + d;
                let (_, month, of_month) = civil_from_days(day);
                let on = match self.of {
                    ValueKind::Week => self.day - i64::from(weekday(self.day)) == start + week * 7,
                    _ => day == self.day,
                };
                let inside = from_number("date", day as f64 * DAY_MS)
                    .is_some_and(|date| self.of != ValueKind::Date || self.within(&date));
                let style = match () {
                    _ if on => theme::MENU_SEL,
                    _ if month != m || !inside => theme::MENU_DIM,
                    _ => theme::MENU,
                };
                spans.push((format!("{of_month:>2}"), style));
                spans.push((" ".into(), theme::MENU));
            }
            out.push(row(spans, Press::Pick(week as usize + 2)));
        }
        for (i, line) in out.iter_mut().enumerate().skip(1) {
            line.hit = Hit::Dialog(Press::Pick(i));
        }
        out
    }

    fn lines(&mut self, inner: usize) -> Vec<Line> {
        let pad = " ".repeat(INDENT);
        let mut out = match self.of {
            ValueKind::Date | ValueKind::DateTime | ValueKind::Week => self.calendar(),
            ValueKind::Time => Vec::new(),
            ValueKind::Month => {
                let (y, m, _) = civil_from_days(self.day);
                let title = format!("{pad}‹ {:^14} ›", y);
                let mut out = vec![row(vec![(title, theme::MENU)], Press::Pick(0))];
                for line in 0..4usize {
                    let mut spans = vec![(pad.clone(), theme::MENU)];
                    for i in 0..3 {
                        let n = line * 3 + i;
                        let style = button(n + 1 == m as usize);
                        spans.push((format!(" {} ", &MONTHS[n][..3]), style));
                        spans.push((" ".into(), theme::MENU));
                    }
                    out.push(row(spans, Press::Pick(line + 1)));
                }
                out
            }
            ValueKind::Color => {
                let mut out = vec![Line::plain("", theme::MENU)];
                for (r, line) in PALETTE.iter().enumerate() {
                    let mut spans = vec![(pad.clone(), theme::MENU)];
                    for (c, &s) in line.iter().enumerate() {
                        let [a, b] = if self.swatch == (r, c) {
                            ["[", "]"]
                        } else {
                            [" ", " "]
                        };
                        let ink = Style {
                            fg: Some(rgb(s)),
                            ..theme::MENU
                        };
                        spans.push((a.into(), theme::MENU));
                        spans.push(("██".into(), ink));
                        spans.push((b.into(), theme::MENU));
                    }
                    out.push(row(spans, Press::Pick(r + 1)));
                }
                out
            }
        };
        out.push(Line::plain("", theme::MENU));
        let (txt, cur) = self.edit.view(inner.saturating_sub(12));
        let mut field = caret_line(&pad, &txt, cur, theme::URL_EDIT);
        if let Some(now) = colour(&self.edit.value()) {
            if self.of == ValueKind::Color {
                let n = u32::from_str_radix(&now[1..], 16).unwrap_or(0);
                let ink = Style {
                    fg: Some(rgb(n)),
                    ..theme::MENU
                };
                field.spans.push(("  ".into(), theme::MENU));
                field.spans.push(("████".into(), ink));
            }
        }
        out.push(field);
        if !self.note.is_empty() {
            out.push(Line::plain(
                format!("{pad}{}", self.note),
                theme::MENU.bold(),
            ));
        }
        let keys = match self.of {
            ValueKind::Time => "↑↓ hours · ←→ minutes · or type it",
            ValueKind::Color => "arrows choose · or type #rrggbb",
            ValueKind::DateTime => "arrows: day · PgUp/PgDn: month · type the time",
            ValueKind::Month => "arrows: month · PgUp/PgDn: year · or type it",
            _ => "arrows: day · PgUp/PgDn: month · or type it",
        };
        out.push(Line::plain(format!("{pad}{keys}"), theme::MENU_DIM));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(of: ValueKind, now: &str, min: &str, max: &str) -> Picking {
        Picking::Value(Value::new(of, now, min, max))
    }

    fn press(p: &mut Picking, key: Key) -> Option<DialogResponse> {
        p.key(&KeyInput::new(key))
    }

    fn typed(p: &mut Picking, s: &str) {
        for c in s.chars() {
            press(p, Key::Char(c));
        }
    }

    fn accepted(s: &str) -> Option<DialogResponse> {
        Some(DialogResponse::Accept(Some(s.into())))
    }

    fn items(labels: &[&str]) -> Vec<ChoiceItem> {
        let item = |l: &&str| ChoiceItem {
            label: l.to_string(),
            disabled: l.starts_with('-'),
            ..ChoiceItem::default()
        };
        labels.iter().map(item).collect()
    }

    fn text(p: &mut Picking) -> String {
        let lines = p.lines(60, 8).into_iter();
        lines
            .map(|l| l.spans.into_iter().map(|s| s.0).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn a_calendar_walks_and_takes_what_is_typed() {
        let mut p = value(ValueKind::Date, "2026-12-24", "", "");
        assert!(text(&mut p).contains("December 2026"));
        press(&mut p, Key::Down);
        press(&mut p, Key::Right);
        assert!(p.accept() == accepted("2027-01-01"));
        press(&mut p, Key::PageUp);
        assert!(p.accept() == accepted("2026-12-01"));
        // the day under a click: the second week's Wednesday
        p.click(3, INDENT + 7);
        assert!(p.accept() == accepted("2026-12-09"));
        let mut p = value(ValueKind::Date, "", "2030-05-01", "2030-05-31");
        assert!(text(&mut p).contains("May 2030"));
        typed(&mut p, "2030-06-01");
        assert!(p.accept().is_none());
        assert!(text(&mut p).contains("It must be from 2030-05-01 to 2030-05-31"));
        press(&mut p, Key::Backspace);
        assert!(p.accept().is_none());
        assert!(text(&mut p).contains("Write it as YYYY-MM-DD"));
    }

    #[test]
    fn weeks_months_times_and_colours() {
        let mut p = value(ValueKind::Week, "2026-W52", "", "");
        press(&mut p, Key::Down);
        assert!(p.accept() == accepted("2026-W53"));
        let mut p = value(ValueKind::Month, "2026-11", "", "");
        press(&mut p, Key::Down);
        assert!(p.accept() == accepted("2027-02"));
        let mut p = value(ValueKind::Time, "23:59", "", "");
        press(&mut p, Key::Right);
        press(&mut p, Key::Up);
        assert!(p.accept() == accepted("01:00"));
        let mut p = value(ValueKind::DateTime, "2026-01-02T08:30", "", "");
        press(&mut p, Key::Right);
        assert!(p.accept() == accepted("2026-01-03T08:30"));
        let mut p = value(ValueKind::Color, "#000000", "", "");
        press(&mut p, Key::Down);
        assert!(p.accept() == accepted("#ff0000"));
        p.click(2, INDENT + 4 * 5);
        assert!(p.accept() == accepted("#0000ff"));
        press(&mut p, Key::End);
        for _ in 0..7 {
            press(&mut p, Key::Backspace);
        }
        typed(&mut p, "abc");
        assert!(p.accept() == accepted("#aabbcc"));
    }

    #[test]
    fn a_list_skips_what_is_off_and_finds_by_letters() {
        let mut p = Picking::List(List::new(
            items(&["Apple", "-Banana", "Cherry", "Cloud"]),
            false,
        ));
        press(&mut p, Key::Down);
        assert!(p.accept() == Some(DialogResponse::Chosen(vec![2])));
        typed(&mut p, "cl");
        assert!(p.accept() == Some(DialogResponse::Chosen(vec![3])));
        assert!(p.click(1, 0).is_none());
        assert!(p.click(0, 0) == Some(DialogResponse::Chosen(vec![0])));
        let mut p = Picking::List(List::new(items(&["a", "b", "c"]), true));
        press(&mut p, Key::Char(' '));
        press(&mut p, Key::End);
        assert!(p.click(2, 0).is_none());
        assert!(p.accept() == Some(DialogResponse::Chosen(vec![0, 2])));
        assert!(press(&mut p, Key::Escape) == Some(DialogResponse::Cancel));
    }
}
