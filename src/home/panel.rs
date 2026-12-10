//! The Home tab: one glanceable dashboard for the whole island.
//!
//! The expanded island is small (560 x 260 by default), so Home shows two
//! rows: a hero row (greeting and clock, and what is playing) and four
//! compact tiles (system rings, screen time, weather, recent clipboard and
//! notes). Every tile is a jump link to its full tab; nothing here
//! duplicates a full tab's controls. A tile with nothing to show says so
//! honestly instead of inventing data.

use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::calendar::dates::Day;
use crate::clipboard::store::{ClipItem, ClipKind, ClipStore};
use crate::config::{data_dir, Rgba, SortBy, TempUnit};
use crate::events::AppEvent;
use crate::kept;
use crate::layout::RectF;
use crate::music::{MediaSnapshot, MusicAction};
use crate::notes::{tidied, Note};
use crate::panels::{Ctx, Panel, PanelId};
use crate::screentime::{time_text, Log};
use crate::taskbar::clock;
use crate::taskmgr::panel::fmt_rate;
use crate::taskmgr::sampler::{Sampler, SystemSample};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{arc, Align, Painter, TextStyle};
use crate::widgets::sky::{self, Sky};
use crate::widgets::timer::{self, left_text, now_ms};
use crate::widgets::weather::{self, Report, Trouble};

const GAP: f32 = 8.0;
const PAD: f32 = 14.0;
const RADIUS: f32 = 16.0;
const TILE_ALPHA: u8 = 0x12;
const TICK_MS: u32 = 1000;
/// The hero row's height; the second row takes the rest.
const HERO_H: f32 = 88.0;
/// The playing tile's width; the greeting tile takes the rest.
const PLAYING_W: f32 = 220.0;
/// A disk rate that reads as a full ring.
const DISK_FULL_BPS: f32 = 100_000_000.0;
/// How long a weather answer counts as fresh (as in the Widgets tab).
const FRESH_MS: u64 = 30 * 60_000;
/// After a failure, asking again waits this long.
const RETRY_MS: u64 = 20_000;

/// The Lumo gradient, as in the Settings sidebar pill.
const GRADIENT: [(f32, Rgba); 5] = [
    (0.0, Rgba(0x2F, 0x70, 0xFD, 0xFF)),
    (0.25, Rgba(0x55, 0x31, 0xF1, 0xFF)),
    (0.5, Rgba(0x91, 0x13, 0xF6, 0xFF)),
    (0.75, Rgba(0xC2, 0x2A, 0xE9, 0xFF)),
    (1.0, Rgba(0xFF, 0x61, 0xBD, 0xFF)),
];

/// The Task Manager tile colours, reused for the system rings.
const C_MEM: Rgba = Rgba(0xB3, 0x8C, 0xFF, 0xFF);
const C_DISK: Rgba = Rgba(0xFF, 0xB8, 0x4D, 0xFF);

const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_NEXT: char = '\u{E76B}';
const GLYPH_TEXT: char = '\u{E8A5}';
const GLYPH_LINK: char = '\u{E71B}';
const GLYPH_IMAGE: char = '\u{EB9F}';
const GLYPH_FILES: char = '\u{E8B7}';
const GLYPH_LOCK: char = '\u{E72E}';
const GLYPH_NOTE: char = '\u{E70B}';

/// "Good morning" and friends, by the hour.
fn greeting(hour: u16) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        17..=20 => "Good evening",
        _ => "Good night",
    }
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn style(size: f32, weight: u16, color: Rgba) -> TextStyle {
    TextStyle { size, weight, color, ..TextStyle::default() }
}

/// Whether to ask for the weather again.
fn stale(asked: Option<u64>, failed: bool, now: u64) -> bool {
    let keep = if failed { RETRY_MS } else { FRESH_MS };
    asked.is_none_or(|t| now.saturating_sub(t) >= keep)
}

/// Where the track is now: the snapshot's position, advanced while playing.
fn position_now(snap: &MediaSnapshot) -> u64 {
    if !snap.playing {
        return snap.position_ms;
    }
    let extra = (now_ms().saturating_sub(snap.updated_at_ms) as f64 * snap.rate.max(0.0)) as u64;
    snap.position_ms.saturating_add(extra).min(snap.duration_ms)
}

fn kind_glyph(kind: ClipKind) -> char {
    match kind {
        ClipKind::Text => GLYPH_TEXT,
        ClipKind::Link => GLYPH_LINK,
        ClipKind::Image => GLYPH_IMAGE,
        ClipKind::Files => GLYPH_FILES,
    }
}

/// One line for a clipboard item: its first line, its files, or its picture.
fn clip_line(item: &ClipItem) -> String {
    match item.kind {
        ClipKind::Image => item.image_file.clone().unwrap_or_else(|| "Image".to_string()),
        ClipKind::Files => item.files.join(", "),
        _ => item.text.as_deref().unwrap_or("").lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string(),
    }
}

/// How many clipboard items to read for the Recent tile.
fn clip_max(ctx: &Ctx) -> usize {
    ctx.cfg.clipboard.max_items.max(1)
}

/// Where the hero row and the four tiles go inside `area`.
struct Grid {
    greet: RectF,
    playing: RectF,
    system: RectF,
    screen: RectF,
    weather: RectF,
    recent: RectF,
}

fn grid(area: RectF) -> Grid {
    let play_w = PLAYING_W.min((area.w - GAP - 120.0).max(120.0));
    let greet = RectF { x: area.x, y: area.y, w: area.w - play_w - GAP, h: HERO_H };
    let playing = RectF { x: greet.x + greet.w + GAP, y: area.y, w: play_w, h: HERO_H };
    let row2_y = area.y + HERO_H + GAP;
    let row2_h = (area.y + area.h - row2_y).max(0.0);
    let tile_w = (area.w - 3.0 * GAP) / 4.0;
    let tile = |i: usize| RectF { x: area.x + i as f32 * (tile_w + GAP), y: row2_y, w: tile_w, h: row2_h };
    Grid { greet, playing, system: tile(0), screen: tile(1), weather: tile(2), recent: tile(3) }
}

#[derive(Default)]
pub struct HomePanel {
    sampler: Option<Sampler>,
    sample: Option<SystemSample>,
    media: Option<MediaSnapshot>,
    log: Log,
    clips: Vec<ClipItem>,
    notes: Vec<Note>,
    place: String,
    units: TempUnit,
    report: Option<Report>,
    trouble: Option<Trouble>,
    asked: Option<u64>,
    waiting: bool,
}

impl HomePanel {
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

    /// Asks for the weather when there is a place and nothing fresh.
    fn ask(&mut self, ctx: &Ctx) {
        if self.place.is_empty() || self.report.is_some() || self.waiting {
            return;
        }
        if let Some((place, r)) = weather::last_report() {
            if place == self.place {
                self.report = Some(r);
                self.trouble = None;
                self.asked = Some(now_ms());
                return;
            }
        }
        if !stale(self.asked, self.trouble.is_some(), now_ms()) {
            return;
        }
        self.asked = Some(now_ms());
        self.waiting = true;
        weather::fetch(self.place.clone(), ctx.tx.clone());
    }

    /// The screen time, clipboard and notes as they stand on disk. Read-only:
    /// Home never writes any of these files.
    fn refresh_snapshots(&mut self, ctx: &Ctx) {
        self.log = kept::load(&data_dir().join("screentime.json"));
        self.clips = ClipStore::load(&data_dir().join("clipboard").join("history.json"), clip_max(ctx)).items;
        self.notes = tidied(&kept::load::<Vec<Note>>(&data_dir().join("notes.json")));
    }

    fn refresh_clips(&mut self, ctx: &Ctx) {
        self.clips = ClipStore::load(&data_dir().join("clipboard").join("history.json"), clip_max(ctx)).items;
    }

    /// The greeting and clock; a running focus timer takes the brand pill's
    /// place at the right. Clicking the tile opens the Calendar.
    fn draw_greeting(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        hits.push(HitRegion { rect: r, action: Action::SelectTab(PanelId::Calendar), drag: false });
        let inner = r.inset(PAD);
        let timer = timer::current();
        let chip_label = match timer.state {
            timer::State::Idle => None,
            timer::State::Done => Some("Time's up".to_string()),
            timer::State::Paused { .. } => Some(format!("Paused {}", left_text(timer.left(now_ms()).unwrap_or(0)))),
            timer::State::Running { .. } => Some(format!("Focus {}", left_text(timer.left(now_ms()).unwrap_or(0)))),
        };
        let right_w = match &chip_label {
            None => 34.0,
            Some(l) => p.text_width(l, &style(12.0, 600, theme.accent)).ceil() + 20.0,
        };
        let hour = unsafe { GetLocalTime() }.wHour;
        let (time, _) = clock::clock_text();
        let head = format!("{} · {}", greeting(hour), clock::day_text());
        p.text(&head, RectF { h: 18.0, w: (inner.w - right_w - 8.0).max(0.0), ..inner }, &TextStyle { ellipsis: true, ..style(13.0, 600, theme.subtext) });
        match chip_label {
            None => {
                p.gradient_round_rect(RectF { x: inner.x + inner.w - 34.0, y: inner.y + 2.0, w: 34.0, h: 13.0 }, 6.5, &GRADIENT);
            }
            Some(label) => {
                let chip = RectF { x: inner.x + inner.w - right_w, y: inner.y - 2.0, w: right_w, h: 24.0 };
                p.round_rect(chip, 12.0, faint(theme.accent, 0x30));
                p.text(&label, chip, &TextStyle { align: Align::Center, ..style(12.0, 600, theme.accent) });
                hits.push(HitRegion { rect: chip, action: Action::SelectTab(PanelId::Widgets), drag: false });
            }
        }
        p.text(&time, RectF { y: inner.y + 20.0, h: 34.0, ..inner }, &style(26.0, 600, theme.text));
    }

    /// What is playing, with play/pause and skip. Clicking the tile itself
    /// opens the Music tab; the buttons reach the Music tab's session.
    fn draw_playing(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        hits.push(HitRegion { rect: r, action: Action::SelectTab(PanelId::Music), drag: false });
        let inner = r.inset(PAD);
        let Some(snap) = self.media.clone() else {
            p.text("Nothing playing", RectF { h: 18.0, ..inner }, &style(14.0, 600, theme.text));
            p.text("Music shows up here when something plays", RectF { y: inner.y + 20.0, h: 16.0, ..inner }, &style(11.5, 400, theme.subtext));
            return;
        };
        let title = if snap.title.is_empty() { "Unknown track".to_string() } else { snap.title.clone() };
        p.text(&title, RectF { h: 18.0, ..inner }, &TextStyle { ellipsis: true, ..style(14.0, 600, theme.text) });
        let artist = if snap.artist.is_empty() { snap.album.clone() } else { snap.artist.clone() };
        p.text(&artist, RectF { y: inner.y + 18.0, h: 16.0, ..inner }, &TextStyle { ellipsis: true, ..style(11.5, 400, theme.subtext) });
        let y = inner.y + inner.h - 24.0;
        let play = RectF { x: inner.x, y, w: 24.0, h: 24.0 };
        p.gradient_round_rect(play, 12.0, &GRADIENT);
        p.icon(if snap.playing { GLYPH_PAUSE } else { GLYPH_PLAY }, play, 11.0, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
        hits.push(HitRegion { rect: play, action: Action::Music(MusicAction::PlayPause), drag: false });
        let next = RectF { x: play.x + play.w + 6.0, y, w: 24.0, h: 24.0 };
        p.round_rect(next, 12.0, faint(theme.text, 0x1C));
        p.icon(GLYPH_NEXT, next, 11.0, theme.text);
        hits.push(HitRegion { rect: next, action: Action::Music(MusicAction::Next), drag: false });
        if snap.duration_ms > 0 {
            let frac = (position_now(&snap) as f32 / snap.duration_ms as f32).clamp(0.0, 1.0);
            let bar = RectF { x: next.x + next.w + 10.0, y: y + 10.0, w: inner.x + inner.w - (next.x + next.w + 10.0), h: 4.0 };
            p.progress(bar, frac, theme.accent);
        }
    }

    /// CPU, RAM and disk rings; the sampler starts when Home opens.
    fn draw_system(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        hits.push(HitRegion { rect: r, action: Action::SelectTab(PanelId::TaskMgr), drag: false });
        let inner = r.inset(PAD);
        p.text("System", RectF { h: 16.0, ..inner }, &style(12.0, 600, theme.text));
        let Some(s) = &self.sample else {
            p.text("Measuring…", RectF { y: inner.y + 20.0, h: 16.0, ..inner }, &style(11.5, 400, theme.subtext));
            return;
        };
        let mem_pct = if s.mem_total > 0 { s.mem_used * 100 / s.mem_total } else { 0 };
        let rows = [
            ("CPU", s.cpu / 100.0, format!("{:.0}%", s.cpu), theme.accent),
            ("RAM", if s.mem_total > 0 { s.mem_used as f32 / s.mem_total as f32 } else { 0.0 }, format!("{mem_pct}%"), C_MEM),
            ("Disk", (s.disk_bps as f32 / DISK_FULL_BPS).clamp(0.0, 1.0), fmt_rate(s.disk_bps), C_DISK),
        ];
        let mut y = inner.y + 16.0;
        for (name, frac, value, color) in rows {
            let (cx, cy) = (inner.x + 8.0, y + 10.0);
            p.stroke(&arc(cx, cy, 8.0, 1.0), 3.0, faint(color, 0x30));
            if frac > 0.0 {
                p.stroke(&arc(cx, cy, 8.0, frac), 3.0, color);
            }
            p.text(name, RectF { x: inner.x + 24.0, y: y + 3.0, w: 34.0, h: 14.0 }, &style(11.0, 400, theme.subtext));
            p.text(&value, RectF { x: inner.x + 24.0, y: y + 3.0, w: inner.w - 24.0, h: 14.0 }, &TextStyle { align: Align::Right, ..style(11.0, 600, theme.text) });
            y += 20.0;
        }
    }

    /// Screen time today, and the app that took most of it.
    fn draw_screen(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        hits.push(HitRegion { rect: r, action: Action::SelectTab(PanelId::ScreenTime), drag: false });
        let inner = r.inset(PAD);
        p.text("Screen time", RectF { h: 16.0, ..inner }, &style(12.0, 600, theme.text));
        let today = Day::today().number();
        let total = self.log.total(today..=today);
        if total == 0 {
            p.text("No data yet", RectF { y: inner.y + 20.0, h: 18.0, ..inner }, &style(14.0, 600, theme.text));
            p.text("Only counted while its tab is open", RectF { y: inner.y + 40.0, h: 32.0, ..inner }, &TextStyle { ellipsis: false, ..style(11.5, 400, theme.subtext) });
            return;
        }
        p.text(&time_text(total), RectF { y: inner.y + 18.0, h: 28.0, ..inner }, &style(20.0, 600, theme.text));
        if let Some(top) = self.log.apps(today..=today).into_iter().next() {
            let line = format!("{} · {}", top.name, time_text(top.front));
            p.text(&line, RectF { y: inner.y + 48.0, h: 16.0, ..inner }, &TextStyle { ellipsis: true, ..style(11.5, 400, theme.subtext) });
        }
    }

    /// The weather now; without a place it asks for one (the Widgets tab
    /// holds the field). Shares the Widgets tab's cached report.
    fn draw_weather(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        hits.push(HitRegion { rect: r, action: Action::SelectTab(PanelId::Widgets), drag: false });
        let inner = r.inset(PAD);
        let Some(w) = &self.report else {
            p.text("Weather", RectF { h: 16.0, ..inner }, &style(12.0, 600, theme.text));
            sky::draw(p, RectF { x: inner.x, y: inner.y + 20.0, w: 40.0, h: 40.0 }, Sky::Partly, true);
            let note = if self.waiting {
                "Looking outside…"
            } else if self.place.is_empty() {
                "Type your town to see it here"
            } else {
                match self.trouble {
                    Some(Trouble::NoSuchPlace) => "No place by that name",
                    Some(Trouble::Offline) => "The weather service didn't answer",
                    None => "Type your town to see it here",
                }
            };
            p.text(note, RectF { y: inner.y + 62.0, h: 16.0, ..inner }, &TextStyle { align: Align::Center, ..style(11.5, 400, theme.subtext) });
            return;
        };
        p.text(&w.place, RectF { h: 16.0, w: inner.w - 20.0, ..inner }, &TextStyle { ellipsis: true, ..style(12.0, 600, theme.text) });
        let f = weather::fahrenheit(self.units, &w.country);
        p.text(&weather::degrees_unit(w.now, f), RectF { y: inner.y + 16.0, w: 64.0, h: 30.0, ..inner }, &style(24.0, 600, theme.text));
        sky::draw(p, RectF { x: inner.x + inner.w - 30.0, y: inner.y + 16.0, w: 30.0, h: 30.0 }, w.sky, w.is_day);
        p.text(w.words, RectF { y: inner.y + 46.0, h: 15.0, ..inner }, &TextStyle { ellipsis: true, ..style(11.5, 400, theme.text) });
        if let Some(today) = w.days.first() {
            let line = format!("Today {} to {}", weather::degrees(today.low, f), weather::degrees(today.high, f));
            p.text(&line, RectF { y: inner.y + 61.0, h: 15.0, ..inner }, &style(11.5, 400, theme.subtext));
        }
    }

    /// The latest clipboard items and the latest note. Private items stay
    /// masked; the note line jumps to Notes, the rest to Clipboard.
    fn draw_recent(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        hits.push(HitRegion { rect: r, action: Action::SelectTab(PanelId::Clipboard), drag: false });
        let inner = r.inset(PAD);
        p.text("Recent", RectF { h: 16.0, ..inner }, &style(12.0, 600, theme.text));
        let mut y = inner.y + 18.0;
        let mut shown = 0;
        for item in self.clips.iter().take(2) {
            let (glyph, text) = if item.private {
                (GLYPH_LOCK, "Private item".to_string())
            } else {
                (kind_glyph(item.kind), clip_line(item))
            };
            p.icon(glyph, RectF { x: inner.x, y, w: 16.0, h: 16.0 }, 11.0, theme.subtext);
            p.text(&text, RectF { x: inner.x + 20.0, y, w: inner.w - 20.0, h: 16.0 }, &TextStyle { ellipsis: true, ..style(11.5, 400, theme.text) });
            y += 18.0;
            shown += 1;
        }
        if let Some(note) = self.notes.first() {
            p.icon(GLYPH_NOTE, RectF { x: inner.x, y, w: 16.0, h: 16.0 }, 11.0, theme.subtext);
            p.text(note.title(), RectF { x: inner.x + 20.0, y, w: inner.w - 20.0, h: 16.0 }, &TextStyle { ellipsis: true, ..style(11.5, 400, theme.text) });
            hits.push(HitRegion { rect: RectF { x: inner.x, y, w: inner.w, h: 16.0 }, action: Action::SelectTab(PanelId::Notes), drag: false });
            shown += 1;
        }
        if shown == 0 {
            p.text("Nothing yet", RectF { y, h: 16.0, ..inner }, &style(12.0, 600, theme.text));
            p.text("Copy something or write a note", RectF { y: y + 18.0, h: 16.0, ..inner }, &style(11.5, 400, theme.subtext));
        }
    }
}

impl Panel for HomePanel {
    fn id(&self) -> PanelId {
        PanelId::Home
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.follow(ctx);
        self.ask(ctx);
        self.refresh_snapshots(ctx);
        if self.sampler.is_none() {
            self.sampler = Some(Sampler::start(ctx.tx.clone(), 1, SortBy::Cpu));
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        if let Some(s) = self.sampler.take() {
            s.stop();
        }
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let g = grid(area);
        self.draw_greeting(p, g.greet, hits);
        self.draw_playing(p, g.playing, hits);
        self.draw_system(p, g.system, hits);
        self.draw_screen(p, g.screen, hits);
        self.draw_weather(p, g.weather, hits);
        self.draw_recent(p, g.recent, hits);
    }

    fn on_action(&mut self, _a: &Action, _ctx: &mut Ctx) -> bool {
        // Tiles jump with SelectTab (handled by the app) and the playing
        // tile's buttons send Music actions the Music tab answers.
        false
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Media(snap) => {
                self.media = snap.clone();
                true
            }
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
            AppEvent::TaskSample(s) if self.sampler.is_some() => {
                self.sample = Some(s.clone());
                true
            }
            AppEvent::ClipboardChanged => {
                self.refresh_clips(ctx);
                true
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        Some(TICK_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greetings_follow_the_hour() {
        assert_eq!(
            (
                greeting(4),
                greeting(5),
                greeting(11),
                greeting(12),
                greeting(16),
                greeting(17),
                greeting(20),
                greeting(21)
            ),
            (
                "Good night",
                "Good morning",
                "Good morning",
                "Good afternoon",
                "Good afternoon",
                "Good evening",
                "Good evening",
                "Good night"
            )
        );
    }

    #[test]
    fn the_grid_fits_the_default_open_island() {
        let area = RectF { x: 16.0, y: 46.0, w: 528.0, h: 202.0 };
        let g = grid(area);
        // Two rows, one gap, inside the area.
        assert_eq!((g.greet.h, g.playing.h), (HERO_H, HERO_H));
        assert_eq!(g.greet.y + g.greet.h + GAP + g.system.h, area.y + area.h);
        assert_eq!(g.playing.x + g.playing.w, area.x + area.w);
        assert_eq!(g.recent.x + g.recent.w, area.x + area.w);
        for r in [g.greet, g.playing, g.system, g.screen, g.weather, g.recent] {
            assert!(r.x >= area.x && r.y >= area.y && r.x + r.w <= area.x + area.w && r.y + r.h <= area.y + area.h, "{r:?}");
        }
    }

    #[test]
    fn weather_is_asked_again_after_half_an_hour_or_sooner_after_a_failure() {
        assert!(stale(None, false, 0));
        assert!(!stale(Some(0), false, FRESH_MS - 1));
        assert!(stale(Some(0), false, FRESH_MS));
        assert!(!stale(Some(0), true, RETRY_MS - 1));
        assert!(stale(Some(0), true, RETRY_MS));
    }

    #[test]
    fn clip_lines_read_like_the_clipboard_tab() {
        let item = |kind, text: &str| ClipItem { id: 1, kind, text: Some(text.into()), files: Vec::new(), image_file: None, pinned: false, at_ms: 0, private: false };
        assert_eq!(clip_line(&item(ClipKind::Text, "\n  hello\nworld")), "hello");
        assert_eq!(clip_line(&item(ClipKind::Link, "https://example.com")), "https://example.com");
        let files = ClipItem { files: vec!["a.txt".into(), "b.txt".into()], ..item(ClipKind::Files, "") };
        assert_eq!(clip_line(&files), "a.txt, b.txt");
    }

    #[test]
    fn a_paused_track_stays_where_it_was() {
        let snap = MediaSnapshot { playing: false, position_ms: 42_000, duration_ms: 180_000, updated_at_ms: 1000, rate: 1.0, ..MediaSnapshot::default() };
        assert_eq!(position_now(&snap), 42_000);
    }
}
