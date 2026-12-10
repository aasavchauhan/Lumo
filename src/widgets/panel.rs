//! The Widgets tab: three tiles side by side.

use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;

use super::drives::{self, Drive, LINE_H};
use super::sky::{self, Sky};
use super::timer::{self, State, Timer, left_text, now_ms};
use super::weather::{self, DAYS, DayAhead, Report, Trouble, degrees, degrees_unit};
use crate::config::{Rgba, TempUnit, Theme};
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::popups::PopupKind;
use crate::settings::edit::{save_key, toml_string};
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{arc, Align, Painter, TextStyle};

const GAP: f32 = 8.0;
const DRIVES_W: f32 = 148.0;
const TIMER_W: f32 = 132.0;
const PAD: f32 = 14.0;
const RADIUS: f32 = 16.0;
const TILE_ALPHA: u8 = 0x12;
const BUTTON_ALPHA: u8 = 0x1C;
const DRIVES_HEAD: f32 = 22.0;
const TICK_MS: u32 = 1000;
const FRESH_MS: u64 = 30 * 60_000;
/// After a failure, opening the tab again tries once more.
const RETRY_MS: u64 = 20_000;
const RING: f32 = 104.0;
const RING_W: f32 = 6.0;
const MINUTES: [u32; 4] = [5, 15, 25, 60];

const GLYPH_EDIT: char = '\u{E70F}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_STOP: char = '\u{E711}';
const GLYPH_DONE: char = '\u{E73E}';

#[derive(Clone, Debug, PartialEq)]
pub enum WidgetAction {
    /// Type (another) place for the weather.
    EditPlace,
    SwitchUnit,
    Start(u32),
    PauseOrGoOn,
    Stop,
}

#[derive(Default)]
pub struct WidgetsPanel {
    /// The place from the settings, as typed.
    place: String,
    units: TempUnit,
    field: Field,
    editing: bool,
    report: Option<Report>,
    trouble: Option<Trouble>,
    /// When the weather was last asked for, and whether an answer is due.
    asked: Option<u64>,
    waiting: bool,
    drives: Vec<Drive>,
    timer: Timer,
    popups: Vec<PopupKind>,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn style(size: f32, weight: u16, color: Rgba) -> TextStyle {
    TextStyle { size, weight, color, ..TextStyle::default() }
}

fn button(p: &mut Painter, r: RectF, a: WidgetAction, hits: &mut Vec<HitRegion>) {
    let c = faint(p.theme.text, BUTTON_ALPHA);
    p.round_rect(r, r.h.min(r.w) / 2.0, c);
    hits.push(HitRegion { rect: r, action: Action::Widget(a), drag: false });
}

/// Whether to ask for the weather again on opening the tab.
fn stale(asked: Option<u64>, failed: bool, now: u64) -> bool {
    let keep = if failed { RETRY_MS } else { FRESH_MS };
    asked.is_none_or(|t| now.saturating_sub(t) >= keep)
}

impl WidgetsPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Follows the settings; another place makes the old report worthless.
    fn follow(&mut self, ctx: &Ctx) {
        let w = &ctx.cfg.widgets;
        self.units = w.units;
        if self.place != w.place.trim() {
            self.place = w.place.trim().to_string();
            self.report = None;
            self.trouble = None;
            self.asked = None;
        }
    }

    fn ask(&mut self, ctx: &Ctx) {
        if self.place.is_empty() || !stale(self.asked, self.trouble.is_some(), now_ms()) {
            return;
        }
        self.asked = Some(now_ms());
        self.waiting = true;
        weather::fetch(self.place.clone(), ctx.tx.clone());
    }

    fn stop_editing(&mut self) {
        self.editing = false;
        self.field.release();
    }

    fn draw_weather(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        let inner = r.inset(PAD);
        match &self.report {
            Some(w) if !self.editing => self.draw_report(p, inner, w, &theme, hits),
            _ => self.draw_ask(p, inner, &theme, hits),
        }
    }

    fn draw_report(&self, p: &mut Painter, r: RectF, w: &Report, theme: &Theme, hits: &mut Vec<HitRegion>) {
        let head = RectF { h: 18.0, w: r.w - 22.0, ..r };
        p.text(&w.place, head, &style(12.5, 600, theme.text));
        let edit = RectF { x: r.x + r.w - 20.0, y: r.y - 2.0, w: 22.0, h: 22.0 };
        p.icon(GLYPH_EDIT, edit, 11.0, theme.subtext);
        hits.push(HitRegion { rect: edit, action: Action::Widget(WidgetAction::EditPlace), drag: false });

        let f = weather::fahrenheit(self.units, &w.country);
        let temp = RectF { y: r.y + 19.0, w: r.w - 62.0, h: 50.0, ..r };
        p.text(&degrees_unit(w.now, f), temp, &style(38.0, 600, theme.text));
        hits.push(HitRegion { rect: temp, action: Action::Widget(WidgetAction::SwitchUnit), drag: false });
        sky::draw(p, RectF { x: r.x + r.w - 58.0, y: r.y + 18.0, w: 58.0, h: 58.0 }, w.sky, w.is_day);
        let words = format!("{}, feels like {}", w.words, degrees(w.feels, f));
        p.text(&words, RectF { y: r.y + 70.0, h: 16.0, ..r }, &style(11.5, 400, theme.text));
        let span = |d: &DayAhead, to: &str| format!("{} {to} {}", degrees(d.low, f), degrees(d.high, f));
        if let Some(today) = w.days.first() {
            p.text(&format!("Today {}", span(today, "to")), RectF { y: r.y + 86.0, h: 16.0, ..r }, &style(11.5, 400, theme.subtext));
        }

        let cw = r.w / DAYS as f32;
        let small = TextStyle { align: Align::Center, ..style(11.0, 600, theme.subtext) };
        for (i, d) in w.days.iter().skip(1).take(DAYS).enumerate() {
            let c = RectF { x: r.x + i as f32 * cw, y: r.y + 109.0, w: cw, h: r.h - 109.0 };
            p.text(&d.day.text("ddd"), RectF { h: 16.0, ..c }, &small);
            sky::draw(p, RectF { y: c.y + 18.0, h: 26.0, ..c }, d.sky, true);
            p.text(&span(d, "–"), RectF { y: c.y + 47.0, h: 16.0, ..c }, &TextStyle { color: theme.text, ..small });
        }
    }

    /// No weather yet: ask for a place, or say what is going on.
    fn draw_ask(&self, p: &mut Painter, r: RectF, theme: &Theme, hits: &mut Vec<HitRegion>) {
        sky::draw(p, RectF { y: r.y + 4.0, h: 56.0, ..r }, Sky::Partly, true);
        let mid = |size, weight, color| TextStyle { align: Align::Center, ..style(size, weight, color) };
        p.text("Weather", RectF { y: r.y + 66.0, h: 20.0, ..r }, &mid(14.0, 600, theme.text));
        let loading = self.waiting && !self.editing;
        let note = match self.trouble {
            _ if loading => "Looking outside…",
            _ if self.editing => "Press Enter to save",
            Some(Trouble::NoSuchPlace) => "No place by that name",
            Some(Trouble::Offline) => "The weather service didn't answer",
            None => "Type your town to see it here",
        };
        p.text(note, RectF { y: r.y + 86.0, h: 18.0, ..r }, &mid(11.5, 400, theme.subtext));
        if loading {
            return;
        }
        let f = RectF { y: r.y + 120.0, h: 30.0, ..r };
        p.round_rect(f, f.h / 2.0, faint(theme.text, if self.field.active() { 0x2C } else { BUTTON_ALPHA }));
        let hint = if self.place.is_empty() { "Town or city" } else { self.place.as_str() };
        self.field.draw(p, RectF { x: f.x + 14.0, w: f.w - 28.0, ..f }, hint, 12.5);
        hits.push(HitRegion { rect: f, action: Action::Widget(WidgetAction::EditPlace), drag: false });
    }

    fn draw_drives(&self, p: &mut Painter, r: RectF) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        let inner = r.inset(PAD);
        let head = RectF { h: 18.0, ..inner };
        let right = TextStyle { align: Align::Right, ..style(11.0, 400, theme.subtext) };
        p.text("Drives", head, &style(12.5, 600, theme.text));
        let inner = RectF { y: inner.y + DRIVES_HEAD, h: inner.h - DRIVES_HEAD, ..inner };
        let cells = drives::cells(self.drives.len(), inner);
        let left_out = self.drives.len() - cells.len();
        if left_out > 0 {
            p.text(&format!("+{left_out} more"), head, &right);
        }
        for (d, cell) in self.drives.iter().zip(&cells) {
            let top = cell.y + (cell.h - LINE_H) / 2.0;
            let line = RectF { y: top, h: 16.0, ..*cell };
            let wide = cell.w == inner.w;
            let name = if wide { format!("Drive {}", d.letter) } else { d.letter.to_string() };
            let free = if wide { format!("{} free", d.free) } else { d.free.clone() };
            p.text(&name, line, &style(11.5, 400, theme.text));
            p.text(&free, line, &right);
            p.progress(RectF { y: top + LINE_H - 5.0, h: 4.0, ..*cell }, d.value, theme.accent);
        }
    }

    fn draw_timer(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        let inner = r.inset(PAD);
        let mid = |size, weight, color| TextStyle { align: Align::Center, ..style(size, weight, color) };
        if self.timer.state == State::Idle {
            p.text("Timer", RectF { h: 18.0, ..inner }, &mid(13.0, 600, theme.text));
            let (w, h) = ((inner.w - GAP) / 2.0, (inner.h - 28.0 - GAP) / 2.0);
            for (i, m) in MINUTES.into_iter().enumerate() {
                let (col, row) = ((i % 2) as f32, (i / 2) as f32);
                let b = RectF { x: inner.x + col * (w + GAP), y: inner.y + 28.0 + row * (h + GAP), w, h };
                p.round_rect(b, 14.0, faint(theme.text, BUTTON_ALPHA));
                p.text(&m.to_string(), RectF { y: b.y + b.h / 2.0 - 20.0, h: 24.0, ..b }, &mid(18.0, 600, theme.text));
                p.text("min", RectF { y: b.y + b.h / 2.0 + 3.0, h: 14.0, ..b }, &mid(10.5, 400, theme.subtext));
                hits.push(HitRegion { rect: b, action: Action::Widget(WidgetAction::Start(m)), drag: false });
            }
            return;
        }
        let now = now_ms();
        let done = self.timer.state == State::Done;
        let (cx, cy) = (inner.x + inner.w / 2.0, inner.y + RING / 2.0 + 2.0);
        let radius = (RING - RING_W) / 2.0;
        p.stroke(&arc(cx, cy, radius, 1.0), RING_W, faint(theme.accent, if done { 0xFF } else { 0x30 }));
        if !done && self.timer.fraction(now) > 0.0 {
            p.stroke(&arc(cx, cy, radius, self.timer.fraction(now)), RING_W, theme.accent);
        }
        let face = RectF { x: cx - RING / 2.0, y: cy - 16.0, w: RING, h: 32.0 };
        if done {
            p.text("Time's up", face, &mid(14.0, 600, theme.text));
        } else {
            let left = self.timer.left(now).unwrap_or(0);
            p.text(&left_text(left), face, &TextStyle { mono: true, ..mid(if left > 3_600_000 { 16.0 } else { 20.0 }, 600, theme.text) });
        }
        let y = inner.y + inner.h - 32.0;
        let b = |x: f32| RectF { x: x - 16.0, y, w: 32.0, h: 32.0 };
        if done {
            button(p, b(cx), WidgetAction::Stop, hits);
            p.icon(GLYPH_DONE, b(cx), 13.0, theme.text);
        } else {
            let running = matches!(self.timer.state, State::Running { .. });
            button(p, b(cx - 22.0), WidgetAction::PauseOrGoOn, hits);
            p.icon(if running { GLYPH_PAUSE } else { GLYPH_PLAY }, b(cx - 22.0), 13.0, theme.text);
            button(p, b(cx + 22.0), WidgetAction::Stop, hits);
            p.icon(GLYPH_STOP, b(cx + 22.0), 12.0, theme.text);
        }
    }

    fn save_place(&mut self, place: String, ctx: &Ctx) {
        match save_key("widgets", "place", &toml_string(&place)) {
            Ok(_) => {
                self.place = place;
                self.report = None;
                self.trouble = None;
                self.asked = None;
                self.ask(ctx);
            }
            Err(e) => log::debug(&e),
        }
    }
}

impl Panel for WidgetsPanel {
    fn id(&self) -> PanelId {
        PanelId::Widgets
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.follow(ctx);
        if self.report.is_none() {
            if let Some((place, r)) = weather::last_report() {
                if place == self.place {
                    self.report = Some(r);
                    self.trouble = None;
                    self.asked = Some(now_ms());
                }
            }
        }
        self.ask(ctx);
        self.drives = drives::read();
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.stop_editing();
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let weather = RectF { w: area.w - DRIVES_W - TIMER_W - 2.0 * GAP, ..area };
        let drives = RectF { x: weather.x + weather.w + GAP, w: DRIVES_W, ..area };
        let timer = RectF { x: drives.x + DRIVES_W + GAP, w: TIMER_W, ..area };
        self.draw_weather(p, weather, hits);
        self.draw_drives(p, drives);
        self.draw_timer(p, timer, hits);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Widget(a) = a else { return false };
        match a {
            WidgetAction::EditPlace => {
                if !self.editing {
                    self.editing = true;
                    self.field.text.clear();
                }
                self.field.focus(ctx.hwnd);
            }
            WidgetAction::SwitchUnit => {
                let country = self.report.as_ref().map_or("", |r| r.country.as_str());
                let to = if weather::fahrenheit(self.units, country) { TempUnit::Celsius } else { TempUnit::Fahrenheit };
                match save_key("widgets", "units", &toml_string(to.name())) {
                    Ok(_) => self.units = to,
                    Err(e) => log::debug(&e),
                }
            }
            WidgetAction::Start(m) => {
                self.timer = self.timer.start(*m, now_ms());
                timer::remember(self.timer);
                timer::wait(self.timer, ctx.tx.clone());
            }
            WidgetAction::PauseOrGoOn => {
                self.timer = self.timer.pause_or_go_on(now_ms());
                timer::remember(self.timer);
                timer::wait(self.timer, ctx.tx.clone());
            }
            WidgetAction::Stop => {
                self.timer = self.timer.stop();
                timer::remember(self.timer);
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Weather { place, answer } if *place == self.place => {
                self.waiting = false;
                match answer {
                    Ok(r) => {
                        self.report = Some(r.clone());
                        self.trouble = None;
                    }
                    Err(t) => self.trouble = Some(*t),
                }
                true
            }
            AppEvent::TimerEnded(run) => {
                let Some(t) = self.timer.ended(*run) else { return false };
                self.timer = t;
                timer::remember(t);
                self.popups.push(PopupKind::Timer { minutes: t.minutes });
                unsafe {
                    let _ = MessageBeep(MB_ICONINFORMATION);
                }
                true
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        Some(TICK_MS)
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        if !self.field.active() {
            return false;
        }
        match c {
            '\r' => {
                let text = self.field.text.trim().to_string();
                self.stop_editing();
                if !text.is_empty() {
                    self.save_place(text, ctx);
                }
            }
            '\u{1b}' => self.stop_editing(),
            c => self.field.type_char(c),
        }
        true
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }

    fn countdown(&self) -> Option<String> {
        matches!(self.timer.state, State::Running { .. }).then(|| left_text(self.timer.left(now_ms()).unwrap_or(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Foundation::Numerics::Vector2;

    #[test]
    fn weather_is_asked_again_after_half_an_hour_or_sooner_after_a_failure() {
        assert!(stale(None, false, 0));
        assert!(!stale(Some(0), false, FRESH_MS - 1));
        assert!(stale(Some(0), false, FRESH_MS));
        assert!(!stale(Some(0), true, RETRY_MS - 1));
        assert!(stale(Some(0), true, RETRY_MS));
    }

    #[test]
    fn the_ring_starts_at_the_top_and_ends_where_its_part_ends() {
        let near = |p: Vector2, x: f32, y: f32| (p.x - x).abs() < 0.01 && (p.y - y).abs() < 0.01;
        let quarter = arc(0.0, 0.0, 10.0, 0.25);
        assert!(near(quarter[0], 0.0, -10.0) && near(*quarter.last().unwrap(), 10.0, 0.0));
        assert!(near(*arc(0.0, 0.0, 10.0, 1.0).last().unwrap(), 0.0, -10.0));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_widgets() {
        use super::super::sky::Sky;
        use super::super::weather::DayAhead;
        let day = |n: u8, sky, high, low| DayAhead { day: crate::calendar::dates::Day { year: 2026, month: 12, day: n }, sky, high, low };
        let days = vec![day(7, Sky::Partly, 9.0, 3.0), day(8, Sky::Clear, 11.0, 2.0), day(9, Sky::Rain, 8.0, 5.0), day(10, Sky::Cloudy, 7.0, 4.0), day(11, Sky::Snow, 1.0, -3.0)];
        let report = Report { place: "Lisbon".into(), country: "PT".into(), now: 8.0, feels: 6.0, sky: Sky::Partly, words: "Partly cloudy", is_day: true, days };
        let drive = |letter, free: &str, value| Drive { letter, free: free.into(), value };
        let mut w = WidgetsPanel { report: Some(report), place: "Lisbon".into(), ..WidgetsPanel::new() };
        w.drives = vec![drive('C', "182 GB", 0.62), drive('D', "640 GB", 0.34)];
        crate::ui::painter::shot::tab(PanelId::Widgets, |p, area, hits| w.draw(p, area, hits));
    }
}
