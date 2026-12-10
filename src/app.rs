//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! The closed island (collapsed pill or slim line) is click-through: a 100 ms
//! poll watches the cursor and opens the island after it rests there for
//! `hover_delay_ms`. The open island takes mouse input normally.

use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_LWIN};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, KillTimer, PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SPI_SETDESKWALLPAPER, SW_SHOWNORMAL, SWP_NOACTIVATE, SetTimer, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE, WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_HOTKEY, WM_KEYDOWN, WM_MOUSEMOVE, WM_SYSCHAR, WM_SYSKEYUP, WM_MOUSEWHEEL, WM_RBUTTONUP, WM_TIMER,
};
use windows::core::{HSTRING, Result, w};

use crate::config::{self, Config, ConfigHolder, Dodge, FollowMode};
use crate::events::{
    AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_EVENT, WM_APP_FOREGROUND, WM_APP_PICKER, WM_APP_PREVIEW, WM_APP_QUIT, WM_APP_SHOW, WM_APP_TRAY,
};
use crate::layout::{RectF, RectI, SizeClass, corner_radius, frame_rect, island_rect, island_size_dip};
use crate::log;
use crate::monitors::{self, MonitorInfo};

use crate::music::panel::MusicPanel;
use crate::panels::{Ctx, Panel, PanelId, panel_order};
use crate::popups::sources::{self, AudioWatch, BluetoothWatch};
use crate::popups::volume_keys::{self, VolumeKeys};
use crate::setup::identity::Outcome;
use crate::popups::{self as popup, PopupKind, PopupQueue};
use crate::preview::{Preview, Signal};
use crate::presence::{HoverDwell, Presence, hover_zone, presence, rest_size};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::search::panel::SearchAction;
use crate::taskbar::{self, clock};
use crate::tools::{self, News, capture, picker::{self, Picked, Picker}};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Painter, TextCache, TextStyle, draw_on};
use crate::ui::tabs::{draw_tabs, draw_update};
use crate::update::{self, Finished, Status};
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, overlay};

const TIMER_COLLAPSE: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_POPUP: usize = 3;
/// Twice a second while the open panel shows something that moves (seek bar, lyrics).
const TIMER_TICK: usize = 4;
/// Waits after a clipboard change before reading it, so the copying app
/// can finish writing (reading at once makes its write fail).
const TIMER_CLIP: usize = 5;
const CLIP_SETTLE_MS: u32 = 150;
/// Windows' volume popup can come a little after ours.
const OSD_AWAY_MS: u64 = 2500;
/// The idle island's clock moves on.
const TIMER_IDLE: usize = 6;
/// Now and then, with "Change every day" on: is there a new wallpaper?
const TIMER_DAILY: usize = 7;
/// The file preview follows the selection.
const TIMER_PREVIEW: usize = 8;
/// The island closes before a screenshot asked for in it.
const TIMER_SHOT: usize = 9;
const SHOT_WAIT_MS: u32 = 450;
const GLYPH_UPDATE: char = '\u{E896}';
const GLYPH_BELL_OFF: char = '\u{E7ED}';
/// Windows have settled after another one came to the front.
const TIMER_SETTLE: usize = 11;
const SETTLE_MS: u32 = 400;
/// Asks again for keys another program had.
const TIMER_KEYS: usize = 10;
const DAILY_MS: u32 = 30 * 60_000;
/// The idle island while a timer runs.
const COUNTDOWN_MS: u32 = 1000;
/// The idle island's text (DIP), and the gap between time and day.
const IDLE_TEXT: f32 = 12.5;
const IDLE_GAP: f32 = 8.0;
/// Pointer travel (DIP) with the button down that turns a click into a drag.
const DRAG_START_DIP: f32 = 6.0;
/// Live activity on the closed island: art at the left, bars at the right (DIP).
const LIVE_ART: f32 = 22.0;
const LIVE_BARS_W: f32 = 19.5;
const LIVE_BARS_H: f32 = 14.0;
const LIVE_PAD: f32 = 7.0;
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 100;
/// From Win32_UI_Controls; defined here to avoid pulling in that whole feature.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Content fades: out fast when closing, in once the shape has mostly grown.
const FADE_OUT_MS: i64 = 90;
const FADE_IN_MS: i64 = 160;
const FADE_IN_DELAY_MS: i64 = 90;

pub struct App {
    pub cfg: ConfigHolder,
    config_text: String,
    tx: EventSender,
    rx: Receiver<AppEvent>,
    dev: RenderDevice,
    visual: IslandVisual,
    /// The music's colour the island is tinted with, while it plays.
    tinted: Option<crate::config::Rgba>,
    text: TextCache,
    monitor: MonitorInfo,
    monitor_count: usize,
    size: SizeClass,
    presence: Presence,
    dwell: HoverDwell,
    /// Where the window currently is (physical px).
    window_rect: RectI,
    /// Where the island is heading (physical px).
    target_rect: RectI,
    paused: bool,
    polling: bool,
    tracking_leave: bool,
    collapse_pending: bool,
    panels: Vec<Box<dyn Panel>>,
    active: usize,
    hits: Vec<HitRegion>,
    /// The seek bar being dragged (DIP rect), while the button is down.
    /// A slider or seek bar being dragged: its rect and its action.
    dragging: Option<(RectF, Action)>,
    /// Something that can be dragged out is pressed (DIP point): moving
    /// 6 DIP does this.
    press: Option<(f32, f32, Action)>,
    /// The active panel follows the pointer until the button is up.
    pressed_in: bool,
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
    popups: PopupQueue,
    /// Popups that wait until the island can show them.
    waiting: Vec<PopupKind>,
    audio: Option<AudioWatch>,
    bluetooth: Option<BluetoothWatch>,
    /// Holds the volume keys so only the notch shows the volume popup.
    volume_keys: Option<VolumeKeys>,
    /// Opened from the dock: stays open until this tick (ms) or until the
    /// pointer arrives, as it starts far from the island.
    held_until: Option<u64>,
    brightness: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
    /// The first brightness broadcast after registering is the current value.
    brightness_primed: bool,
    caps_registered: bool,
    hotkeys: Hotkeys,
    refused: Refused,
    preview: Option<Preview>,
    picker: Option<Picker>,
    /// The screenshot waiting for the island to close is of the whole screen.
    shot_whole: bool,
    /// The wallpaper section a new picture comes from every day.
    daily_from: Option<crate::wallpaper::sources::Section>,
    /// The calendar was opened for want of music, not picked.
    stood_in: bool,
    tray: Tray,
    taskbar_created: u32,
    /// Single-instance mutex; released early on Restart.
    mutex: HANDLE,
}

/// Corner radius (px), whether the top is flush with the screen edge, and
/// shoulder width (px) for a state.
/// Whether an event that changed the panels needs the island redrawn. The slim
/// line only shows the music colour, so it redraws just when that changes.
fn needs_redraw(size: SizeClass, changed: bool, before: Option<crate::config::Rgba>, after: Option<crate::config::Rgba>) -> bool {
    changed && (size != SizeClass::Slim || before != after)
}

fn shape_of(island: &crate::config::IslandCfg, size: SizeClass, scale: f32) -> (f32, Option<crate::render::shoulder::Edge>, f32) {
    let hang = island.shape == crate::config::Shape::Hanging || size == SizeClass::Slim;
    let edge = hang.then_some(crate::render::shoulder::Edge::Top);
    (corner_radius(island, size, scale), edge, crate::layout::shoulder_dip(island, size) * scale)
}

/// The closed island with nothing going on: the time, the day (or what is
/// left of a running timer), and a dot for unread notifications.
fn draw_idle(p: &mut Painter, area: RectF, theme: &crate::config::Theme, dot: Option<crate::panels::StripIndicator>, countdown: Option<String>) {
    let time = clock::clock_text().0;
    let soft_color = if countdown.is_some() { theme.accent } else { theme.subtext };
    let day = countdown.unwrap_or_else(clock::day_text);
    let bold = TextStyle { size: IDLE_TEXT, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: IDLE_TEXT, color: soft_color, ..TextStyle::default() };
    let (tw, dw) = (p.text_width(&time, &bold).ceil() + 1.0, p.text_width(&day, &soft).ceil() + 1.0);
    let mark = if dot.is_some() { 14.0 } else { 0.0 };
    let x = area.x + ((area.w - tw - IDLE_GAP - dw - mark) / 2.0).max(8.0);
    p.text(&time, RectF { x, y: area.y, w: tw, h: area.h }, &bold);
    p.text(&day, RectF { x: x + tw + IDLE_GAP, y: area.y, w: dw, h: area.h }, &soft);
    if let Some(d) = dot {
        p.icon(d.glyph, RectF { x: x + tw + IDLE_GAP + dw + 2.0, y: area.y, w: 12.0, h: area.h }, 9.0, d.color);
    }
}

fn make_panel(id: PanelId, tx: &EventSender) -> Box<dyn Panel> {
    match id {
        PanelId::Home => Box::new(crate::home::panel::HomePanel::new()),
        PanelId::Music => Box::new(MusicPanel::new(tx.clone())),
        PanelId::Ai => Box::new(crate::ai::panel::AiPanel::default()),
        PanelId::Calendar => Box::new(crate::calendar::panel::CalendarPanel::new(tx)),
        PanelId::Notes => Box::new(crate::notes::panel::NotesPanel::new()),
        PanelId::Shelf => Box::new(crate::shelf::panel::ShelfPanel::new()),
        PanelId::ScreenTime => Box::new(crate::screentime::panel::TimePanel::new()),
        PanelId::Widgets => Box::new(crate::widgets::panel::WidgetsPanel::new()),
        PanelId::Wallpapers => Box::new(crate::wallpaper::panel::WallPanel::new()),
        PanelId::Search => Box::new(crate::search::panel::SearchPanel::new()),
        PanelId::Tools => Box::new(tools::panel::ToolsPanel::new()),
        PanelId::TaskMgr => Box::new(crate::taskmgr::panel::TaskPanel::new()),
        PanelId::Clipboard => Box::new(crate::clipboard::panel::ClipPanel::new()),
        PanelId::Notifications => Box::new(crate::notifications::panel::NotifPanel::new(tx)),
        PanelId::Controls => Box::new(crate::controls::panel::ControlsPanel::new()),
    }
}

fn panel_ids(cfg: &Config) -> Vec<PanelId> {
    let order = panel_order(&cfg.panels);
    if order.is_empty() { vec![PanelId::Music] } else { order }
}

/// Builds panels in config order, reusing existing ones (they keep their
/// state and background services).
fn arrange_panels(ids: &[PanelId], mut old: Vec<Box<dyn Panel>>, tx: &EventSender) -> Vec<Box<dyn Panel>> {
    ids.iter()
        .map(|id| match old.iter().position(|p| p.id() == *id) {
            Some(i) => old.swap_remove(i),
            None => make_panel(*id, tx),
        })
        .collect()
}

fn read_config_text() -> String {
    std::fs::read_to_string(config::config_path()).unwrap_or_default()
}

impl App {
    pub fn new(cfg: Config, tx: EventSender, rx: Receiver<AppEvent>, mutex: HANDLE) -> Result<Self> {
        let hwnd = tx.hwnd();
        let dev = RenderDevice::new()?;
        let mut visual = IslandVisual::new(&dev, hwnd)?;
        visual.content_from_island();
        visual.set_theme(cfg.active_theme())?;
        let monitor = choose_monitor(&cfg).unwrap_or(MonitorInfo {
            id: String::new(),
            rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            primary: true,
        });
        let tray = Tray::add(hwnd);
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        crate::calendar::feeds::set_notes(cfg.calendar.notes);
        let panels = arrange_panels(&panel_ids(&cfg), Vec::new(), &tx);
        config::watch::spawn(config::data_dir(), tx.clone());
        let mut app = App {
            cfg: ConfigHolder { current: cfg },
            config_text: read_config_text(),
            tx,
            rx,
            dev,
            visual,
            tinted: None,
            text: TextCache::default(),
            monitor,
            monitor_count: monitors::enumerate().len(),
            size: SizeClass::Collapsed,
            presence: Presence::Normal,
            dwell: HoverDwell::default(),
            window_rect: RectI::default(),
            target_rect: RectI::default(),
            paused: false,
            polling: false,
            tracking_leave: false,
            collapse_pending: false,
            panels,
            active: 0,
            hits: Vec::new(),
            dragging: None,
            press: None,
            pressed_in: false,
            half_char: None,
            popups: PopupQueue::default(),
            waiting: Vec::new(),
            audio: None,
            bluetooth: None,
            volume_keys: None,
            held_until: None,
            brightness: None,
            brightness_primed: false,
            caps_registered: false,
            hotkeys: Hotkeys::default(),
            refused: Refused::default(),
            preview: None,
            picker: None,
            shot_whole: false,
            daily_from: None,
            stood_in: false,
            tray,
            taskbar_created,
            mutex,
        };
        app.resize_content()?;
        overlay::set_click_through(hwnd, true);
        taskbar::sync(&app.cfg.current, &app.dev, &app.tx);
        app.update_foreground_watch();
        app.presence = app.compute_presence();
        app.place(app.rest_size(), false)?;
        app.redraw();
        app.apply_visibility();
        app.update_sources();
        popup::osd::watch();
        app.tell_tabs();
        crate::shelf::drop::accept(hwnd, app.tx.clone());
        if let Err(e) = crate::clipboard::watch::listen(hwnd) {
            log::debug(&format!("clipboard listener failed: {e}"));
        }
        app.apply_autostart();
        app.look_at_wallpaper(false);
        match update::finish() {
            Some(Finished::New) => app.note(GLYPH_UPDATE, "Updated", concat!("This is Lumo ", env!("CARGO_PKG_VERSION"))),
            Some(Finished::Not) => app.push_popup(PopupKind::Error("The update couldn't be put in place. Nothing has changed.".into())),
            None => {}
        }
        Ok(app)
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    fn update_sources(&mut self) {
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || (t.enabled && t.mic) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("audio watch failed: {e}")))
                    .ok();
            }
        } else {
            self.audio = None;
        }
        if p.caps_lock != self.caps_registered {
            if p.caps_lock {
                self.caps_registered = sources::register_caps_lock(hwnd).is_ok();
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if p.bluetooth {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}")))
                    .ok();
            }
        } else {
            self.bluetooth = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        self.update_daily();
        update::sync(self.cfg.current.general.updates, &self.tx);
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW));
        }
    }

    /// Asks Windows for the keys in the settings.
    fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                Job::Search if has(PanelId::Search) => self.cfg.current.search.key,
                Job::Screenshot if has(PanelId::Tools) => self.cfg.current.screenshots.key,
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(format!("{key} is taken by another app. Pick other keys in Settings, Tabs.")));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
    }

    /// The search key: opens the Search tab ready to type, or closes it.
    fn toggle_search(&mut self) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Search) else { return };
        if self.size == SizeClass::Expanded && self.active == idx && self.panels[idx].holds_open() {
            self.collapse();
            return;
        }
        if self.show_tab(PanelId::Search) {
            self.panel_action(&Action::Search(SearchAction::Focus));
        }
    }

    /// The screenshot key, or the Tools tab once the island has closed.
    fn take_shot(&mut self, whole: bool) {
        // Pressed again: never mind.
        if self.picker.take().is_some() {
            return;
        }
        let at = if whole { self.monitor.rect } else { capture::whole() };
        let grabbed = capture::grab(at).and_then(|shot| {
            if whole {
                capture::save(shot, self.tx.clone());
            } else {
                self.picker = Some(Picker::open(shot, self.hwnd(), &self.dev, &self.text, self.cfg.current.active_theme())?);
            }
            Ok(())
        });
        if let Err(e) = grabbed {
            log::debug(&format!("screenshot failed: {e}"));
            self.note(tools::panel::GLYPH_TROUBLE, "No screenshot", "Windows didn't allow it just now");
        }
    }

    fn on_picker(&mut self, s: picker::Signal, lparam: LPARAM) {
        let Some(p) = &mut self.picker else { return };
        let Some(end) = p.on_signal(s, lparam, &self.dev, &self.text, self.cfg.current.active_theme()) else { return };
        self.picker = None;
        if let Picked::Part(shot) = end {
            capture::save(shot, self.tx.clone());
        }
    }

    fn note(&mut self, glyph: char, title: &str, detail: &str) {
        self.push_popup(PopupKind::Note { glyph, title: title.into(), detail: detail.into() });
    }

    /// News for the Tools tab: what the island itself does about it.
    fn on_tool(&mut self, n: &News) {
        match n {
            News::DragIn => {
                self.select_tab(PanelId::Tools);
            }
            News::Files(_) => {
                if self.show_tab(PanelId::Tools) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            News::Shot(Ok(s)) => {
                use crate::clipboard::watch::{Payload, write};
                let copied = self.cfg.current.screenshots.copy
                    && write(self.hwnd(), Payload::Image { png: &s.png, dib: &s.dib }).inspect_err(|e| log::debug(&format!("screenshot copy failed: {e}"))).is_ok();
                let detail = if copied { "Copied, and kept in the Tools tab" } else { "Kept in the Tools tab" };
                self.note(tools::panel::GLYPH_SHOT, "Screenshot taken", detail);
            }
            News::Shot(Err(e)) => {
                log::debug(&format!("screenshot not kept: {e}"));
                self.note(tools::panel::GLYPH_TROUBLE, "No screenshot", "It couldn't be saved");
            }
            News::Shots(_) | News::Progress { .. } | News::Converted { .. } => {}
        }
    }

    /// Files dragged over the island: the shelf shows where to drop them.
    fn on_shelf(&mut self, n: &crate::shelf::News) {
        use crate::shelf::News;
        let (News::Over { x, y, .. } | News::Dropped { x, y, .. }) = n else { return };
        if !self.show_tab(PanelId::Shelf) {
            return;
        }
        if matches!(n, News::Dropped { .. }) {
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        }
        let s = self.monitor.scale;
        let (x, y) = ((x - self.target_rect.left) as f32 / s, (y - self.target_rect.top) as f32 / s);
        self.with_active(|p, _| p.on_hover(x, y));
    }

    /// Opens the island on a tab; false when it can't open now.
    fn show_tab(&mut self, id: PanelId) -> bool {
        if self.size == SizeClass::Expanded {
            self.select_tab(id);
        } else if let Some(idx) = self.panels.iter().position(|p| p.id() == id) {
            // Straight onto the tab (expanding opens it).
            self.active = idx;
            self.stood_in = false;
            self.expand();
        }
        self.size == SizeClass::Expanded && self.panels[self.active].id() == id
    }

    /// Looks for the picture of the day now and then while that is on.
    fn update_daily(&mut self) {
        let from = self.cfg.current.wallpapers.section();
        if from == self.daily_from {
            return;
        }
        self.daily_from = from;
        unsafe {
            if from.is_some() {
                SetTimer(Some(self.hwnd()), TIMER_DAILY, DAILY_MS, None);
                self.tx.send(AppEvent::DailyWallpaper);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DAILY);
            }
        }
    }

    /// The volume keys are ours exactly while the notch would show their
    /// popup; otherwise Windows handles them and shows its own.
    fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume
            && !self.paused
            && self.presence != Presence::Hidden
            && self.size != SizeClass::Expanded;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    fn now_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    fn push_popup(&mut self, k: PopupKind) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            if k.can_wait() {
                self.waiting.push(k);
            }
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        self.popups.push(k, Self::now_ms(), dur);
        self.show_current_popup();
    }

    /// The island can be seen again, closed: what has waited for that.
    fn show_waiting(&mut self) {
        for k in std::mem::take(&mut self.waiting) {
            self.push_popup(k);
        }
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        let showing = self.popups.current(now).map(PopupKind::size);
        let Some(size) = showing else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.size.is_popup() {
                if self.cursor_inside() {
                    self.expand();
                } else {
                    let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
                    if let Err(e) = self.place(self.rest_size(), true) {
                        log::debug(&format!("popup close failed: {e}"));
                    }
                }
            }
            return;
        };
        if self.size != size {
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars(None);
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}"));
                return;
            }
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
        } else {
            self.redraw();
        }
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// The size the island takes while closed.
    fn rest_size(&self) -> SizeClass {
        let live = self.panels.iter().any(|p| p.live().is_some());
        rest_size(self.presence, live, self.cfg.current.island.idle)
    }

    /// Whether music started or ended while closed, for another size.
    fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        closed && !self.paused && self.presence != Presence::Hidden && self.size != self.rest_size()
    }

    /// The closed island takes its new size.
    fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("rest size failed: {e}"));
        }
    }

    /// The content surface is always expanded-size; the island clip reveals part of it.
    fn resize_content(&mut self) -> Result<()> {
        let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Expanded);
        let s = self.monitor.scale;
        self.visual.resize_content(&self.dev, (w * s).ceil(), (h * s).ceil())
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        let island = &self.cfg.current.island;
        let scale = self.monitor.scale;
        let target = island_rect(self.monitor.rect, scale, island, size);
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = frame_rect(self.monitor.rect, scale, island);
        let moved = self.window_rect != frame;
        if moved {
            self.move_window(frame)?;
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        self.visual.set_shape(tsize, offset, radius, hang, shoulder, animate && !moved)?;
        self.size = size;
        self.target_rect = target;
        self.update_volume_keys();
        Ok(())
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        unsafe {
            SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE)?;
        }
        self.window_rect = r;
        Ok(())
    }

    /// A shape animation finished: fade the closed island's content back in.
    fn finish_shrink(&mut self) {
        if let Err(e) = self.visual.settle_content() {
            log::debug(&format!("content settle failed: {e}"));
        }
        if self.size != SizeClass::Expanded {
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, 0);
        }
        self.update_bars();
    }

    /// Where the island's top-left is in the window (pixels): the window has
    /// room for every size.
    fn island_origin(&self) -> (i32, i32) {
        (self.target_rect.left - self.window_rect.left, self.target_rect.top - self.window_rect.top)
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        let theme = self.cfg.current.active_theme().clone();
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        // Draw inside the body: a hanging notch's shoulders take the outer columns.
        let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
        let full = RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch };
        let size = self.size;
        let active = self.active;
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let popup_kind = self.popups.current(Self::now_ms()).cloned();
        let live = self.panels.iter().find_map(|p| p.live());
        // Without a picture there is no colour of its own to take.
        self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some()).map(|l| l.color));
        let panels = &mut self.panels;
        let mut hits = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            match size {
                SizeClass::Expanded => {
                    let area = draw_tabs(p, full, &order, order[active], &mut hits);
                    if matches!(update::status(), Status::Ready(_)) {
                        draw_update(p, full, order.len(), &mut hits);
                    }
                    panels[active].draw(p, area, &mut hits);
                }
                SizeClass::Slim => {
                    // No room for art here: the line glows in the music's colour.
                    if let Some(l) = &live {
                        let c = l.color;
                        p.round_rect(full, full.h / 2.0, crate::config::Rgba(c.0, c.1, c.2, 0xCC));
                    }
                }
                SizeClass::Idle => {
                    let dot = panels.iter().find_map(|p| p.strip_indicator());
                    draw_idle(p, full, &theme, dot, panels.iter().find_map(|p| p.countdown()));
                }
                SizeClass::Level | SizeClass::Popup if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        popup::draw(p, full, k);
                    }
                }
                SizeClass::Collapsed if live.is_some() => {
                    if let Some(l) = &live {
                        let r = RectF { x: full.x + LIVE_PAD, y: (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                        match &l.art {
                            Some(bmp) => p.image(bmp, r, 7.0),
                            None => p.icon('\u{E8D6}', r, 13.0, l.color),
                        }
                    }
                }
                // A popup on its way out has nothing left to show.
                SizeClass::Level | SizeClass::Popup => {}
                SizeClass::Collapsed => {
                    let indicators: Vec<_> = panels.iter().filter_map(|p| p.strip_indicator()).collect();
                    let mut x = full.x + full.w - 14.0 - 16.0 * indicators.len() as f32;
                    for ind in indicators {
                        p.icon(ind.glyph, RectF { x, y: 0.0, w: 16.0, h: full.h }, 11.0, ind.color);
                        x += 16.0;
                    }
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("redraw failed: {e}"));
        }
        self.hits = hits;
        self.update_tick();
    }

    /// Runs the redraw timer only while the open panel needs it, at its rate.
    fn update_tick(&self) {
        let want = if self.size == SizeClass::Expanded { self.panels[self.active].tick_ms() } else { None };
        unsafe {
            if let Some(ms) = want {
                SetTimer(Some(self.hwnd()), TIMER_TICK, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
            }
            if self.size == SizeClass::Idle {
                let counting = self.panels.iter().any(|p| p.countdown().is_some());
                SetTimer(Some(self.hwnd()), TIMER_IDLE, if counting { COUNTDOWN_MS } else { clock::delay_now() }, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_IDLE);
            }
        }
    }

    /// Equaliser bars on the closed pill while something plays.
    fn update_bars(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let show = self.size == SizeClass::Collapsed && !self.paused && self.presence != Presence::Hidden;
        let place = match (show, live) {
            (true, Some(l)) => {
                let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Collapsed);
                let sh = crate::layout::shoulder_dip(&self.cfg.current.island, SizeClass::Collapsed);
                let s = self.monitor.scale;
                Some(((w - sh - LIVE_PAD - 4.0 - LIVE_BARS_W) * s, (h - LIVE_BARS_H) / 2.0 * s, LIVE_BARS_H * s, s, l.color))
            }
            _ => None,
        };
        if let Err(e) = self.visual.set_bars(place) {
            log::debug(&format!("bars failed: {e}"));
        }
    }

    /// Gives an event to every panel; redraws if any of them changed.
    fn route_to_panels(&mut self, e: &AppEvent) {
        let hwnd = self.tx.hwnd();
        let before = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        let mut changed = false;
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            changed |= p.on_event(e, &mut ctx);
        }
        let after = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        // About to change size: drawn again once it has.
        if !self.rest_changed() {
            if needs_redraw(self.size, changed, before, after) {
                self.redraw();
            }
            self.update_bars();
        }
        self.refresh_rest();
        let popups: Vec<PopupKind> = self.panels.iter_mut().flat_map(|p| p.take_popups()).collect();
        for k in popups {
            self.push_popup(k);
        }
    }

    fn expand(&mut self) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            return;
        }
        // Reminders behind the one showing come once it is closed again.
        self.waiting.extend(self.popups.clear());
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        overlay::set_click_through(self.hwnd(), false);
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            return;
        }
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        self.look_at_wallpaper(false);
        let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
    }

    fn collapse(&mut self) {
        self.collapse_pending = false;
        self.held_until = None;
        if self.size != SizeClass::Expanded {
            return;
        }
        overlay::set_click_through(self.hwnd(), true);
        self.dwell.block_until_leave();
        self.dragging = None;
        self.press = None;
        self.pressed_in = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        self.with_active(|p, ctx| p.on_close(ctx));
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("collapse failed: {e}"));
        }
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        f(self.panels[self.active].as_mut(), &mut ctx)
    }

    /// Gives an action to the Music tab (the Home tab's play buttons).
    fn forward_music(&mut self, a: &Action) -> bool {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Music) else { return false };
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        self.panels[idx].on_action(a, &mut ctx)
    }

    /// The dock's battery was clicked: the notch's Quick Controls, or
    /// Windows' own quick settings when the notch can't show them.
    fn open_controls(&mut self) {
        let tab = self.panels.iter().position(|p| p.id() == PanelId::Controls);
        let can = tab.is_some() && !self.paused && self.presence != Presence::Hidden;
        let open = self.size == SizeClass::Expanded;
        match (controls_action(can), tab) {
            // A second click closes it, like Windows' own quick settings.
            (ControlsAction::Notch, Some(idx)) if open && self.active == idx => self.collapse(),
            (ControlsAction::Notch, Some(_)) if open => self.select_tab(PanelId::Controls),
            (ControlsAction::Notch, Some(idx)) => {
                // Collapsed: open straight onto the tab (expand opens it).
                self.active = idx;
                self.expand();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(unsafe { GetTickCount64() } + DOCK_HOLD_MS);
                }
            }
            _ => crate::controls::system::send_keys(&[VK_LWIN.0, u16::from(b'A')]),
        }
    }

    /// Opened by the pointer: Home first, or the calendar instead of an
    /// empty Music tab when Home is not there.
    fn pick_first_tab(&mut self) {
        let at = |id| self.panels.iter().position(|p| p.id() == id);
        if let Some(home) = at(PanelId::Home) {
            self.active = home;
            self.stood_in = false;
            return;
        }
        let playing = self.panels.iter().any(|p| p.live().is_some());
        (self.active, self.stood_in) = first_tab(self.active, at(PanelId::Music), at(PanelId::Calendar), playing, self.stood_in);
    }

    fn select_tab(&mut self, id: PanelId) {
        self.stood_in = false;
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        if idx == self.active {
            return;
        }
        self.with_active(|p, ctx| p.on_close(ctx));
        self.active = idx;
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
    }

    /// A mouse message's point, from the island's top-left (pixels).
    fn island_px(&self, lparam: LPARAM) -> (i32, i32) {
        let (ox, oy) = self.island_origin();
        ((lparam.0 & 0xFFFF) as i16 as i32 - ox, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - oy)
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = self.island_px(lparam);
        (x as f32 / self.monitor.scale, y as f32 / self.monitor.scale)
    }

    fn drag_to(&mut self, x: f32, done: bool) {
        let Some((r, base)) = &self.dragging else { return };
        let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
        let a = drag_action(base, f, done);
        self.panel_action(&a);
    }

    fn panel_action(&mut self, a: &Action) {
        if self.with_active(|p, ctx| p.on_action(a, ctx)) {
            self.redraw();
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let Some(hit) = hit_test(&self.hits, x_px as f32 / s, y_px as f32 / s).cloned() else { return };
        let redraw = match &hit.action {
            Action::SelectTab(id) => {
                self.select_tab(*id);
                // Clicked to search: type at once.
                *id == PanelId::Search && self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx))
            }
            Action::Update => {
                self.install_update();
                false
            }
            #[allow(unreachable_patterns)]
            a => {
                let handled = self.with_active(|p, ctx| p.on_action(a, ctx));
                if !handled && matches!(a, Action::Music(_)) {
                    // The Home tab's play buttons reach the Music tab's session.
                    self.forward_music(a)
                } else {
                    handled
                }
            }
        };
        if redraw {
            self.redraw();
        }
    }

    pub fn on_event(&mut self, e: AppEvent) {
        taskbar::on_event(&e);
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_controls(),
            AppEvent::CloseIsland => self.collapse(),
            AppEvent::Tool(n) => {
                self.on_tool(&n);
                self.route_to_panels(&AppEvent::Tool(n));
            }
            AppEvent::Shelf(n) => {
                self.on_shelf(&n);
                self.route_to_panels(&AppEvent::Shelf(n));
            }
            AppEvent::Screenshot { whole } => {
                self.collapse();
                self.shot_whole = whole;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SHOT, SHOT_WAIT_MS, None);
                }
            }
            AppEvent::Preview(n) => {
                if let Some(p) = &mut self.preview {
                    p.on_news(n, &self.dev, self.cfg.current.active_theme());
                }
            }
            AppEvent::WallpaperColours => self.on_wallpaper_colours(),
            AppEvent::Update(s) => self.on_update(s),
            AppEvent::Identity(ref how) => {
                self.on_identity(how);
                self.route_to_panels(&e);
            }
            AppEvent::ShowRequested => self.set_paused(false),
            AppEvent::ConfigError(e) => {
                log::debug(&format!("config.toml: {e}"));
                self.push_popup(PopupKind::Error(e.to_string()));
            }
            AppEvent::AudioDeviceChanged => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
            }
            AppEvent::Volume { level, muted } if self.cfg.current.popups.volume => {
                self.push_popup(PopupKind::Volume { level, muted });
            }
            AppEvent::MicMuted(m) if self.cfg.current.popups.mic => self.push_popup(PopupKind::Mic(m)),
            AppEvent::CapsLock(on) if self.cfg.current.popups.caps_lock => self.push_popup(PopupKind::Caps(on)),
            AppEvent::Brightness(b) if self.cfg.current.popups.brightness => {
                self.push_popup(PopupKind::Brightness(b));
            }
            AppEvent::BluetoothConnected { name, battery } if self.cfg.current.popups.bluetooth => {
                self.push_popup(PopupKind::Bluetooth { name, battery });
            }
            AppEvent::Media(_)
            | AppEvent::Lyrics { .. }
            | AppEvent::Weather { .. }
            | AppEvent::TimerEnded(_)
            | AppEvent::ReminderDue
            | AppEvent::CalendarsChanged
            | AppEvent::EventSoon { .. }
            | AppEvent::Wallpaper(_)
            | AppEvent::DailyWallpaper
            | AppEvent::Search(_)
            | AppEvent::TaskSample(_)
            | AppEvent::ClipboardChanged
            | AppEvent::Notifications(_)
            | AppEvent::NotificationAccess(_)
            | AppEvent::Controls(_) => self.route_to_panels(&e),
            AppEvent::Volume { .. }
            | AppEvent::MicMuted(_)
            | AppEvent::CapsLock(_)
            | AppEvent::Brightness(_)
            | AppEvent::BluetoothConnected { .. }
            | AppEvent::TrayChanged => {}
        }
    }

    /// Re-reads config.toml; on a parse error the last good config stays.
    fn reload_config(&mut self) {
        let text = read_config_text();
        if text == self.config_text {
            return;
        }
        self.config_text = text;
        if let Err(e) = self.cfg.reload(&self.config_text) {
            self.on_event(AppEvent::ConfigError(e));
            return;
        }
        self.apply_config();
        self.apply_autostart();
        self.look_at_wallpaper(false);
    }

    /// The desktop's picture has other colours: the config means them now.
    fn on_wallpaper_colours(&mut self) {
        if self.cfg.reload(&self.config_text).is_ok() && self.cfg.current.theme == config::WALLPAPER_THEME {
            self.apply_config();
        }
        crate::settings::window::reread();
    }

    /// Looks whether the island's colours still are the desktop's.
    fn look_at_wallpaper(&self, changed: bool) {
        if self.cfg.current.theme == config::WALLPAPER_THEME {
            crate::wallpaper::colours::look(changed, self.tx.clone());
        }
    }

    fn apply_autostart(&self) {
        if let Err(e) = crate::autostart::apply(self.cfg.current.general.start_with_windows) {
            log::debug(&format!("start with windows failed: {e}"));
        }
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.active_theme().clone();
        match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        }
    }

    fn set_island_theme(&mut self) {
        if let Err(e) = self.visual.set_theme(&self.island_theme()) {
            log::debug(&format!("theme failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        if want != self.tinted {
            self.tinted = want;
            self.set_island_theme();
        }
    }

    fn apply_config(&mut self) {
        self.set_island_theme();
        crate::calendar::feeds::set_notes(self.cfg.current.calendar.notes);
        let cfg = &self.cfg.current;
        taskbar::sync(cfg, &self.dev, &self.tx);
        let new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        if new_order != old_order {
            let active_id = old_order.get(self.active).copied();
            let old = std::mem::take(&mut self.panels);
            self.panels = arrange_panels(&new_order, old, &self.tx);
            self.active = active_id.and_then(|id| self.panels.iter().position(|p| p.id() == id)).unwrap_or(0);
        }
        self.update_foreground_watch();
        self.tell_tabs();
        self.presence = self.compute_presence();
        if self.size != SizeClass::Expanded {
            self.size = self.rest_size();
        }
        self.refresh_monitor();
        self.apply_visibility();
        self.update_sources();
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.collapse();
        }
        self.apply_visibility();
        self.refresh_rest();
    }

    /// Shows/hides the window for pause and fullscreen, and runs the poll only
    /// while the island is visible.
    fn apply_visibility(&mut self) {
        let show = !self.paused && self.presence != Presence::Hidden;
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        self.set_polling(show);
        for p in self.panels.iter_mut() {
            p.on_visibility(show);
        }
    }

    fn set_polling(&mut self, on: bool) {
        if on == self.polling {
            return;
        }
        self.polling = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
            }
        }
    }

    fn refresh_monitor(&mut self) {
        self.monitor_count = monitors::enumerate().len();
        if let Some(m) = choose_monitor(&self.cfg.current) {
            self.monitor = m;
        }
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
    }

    /// Dragged files go to the tabs there are.
    fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.dodge != Dodge::Off || taskbar::enabled() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let (fullscreen, maximized) = foreground::screen_state(&foreground::app_windows(screen), screen);
        presence(fullscreen, maximized, cfg)
    }

    fn on_foreground(&mut self) {
        let new = self.compute_presence();
        if new == self.presence {
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = new;
        if new == Presence::Hidden {
            self.collapse();
        } else if self.size != SizeClass::Expanded {
            let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
            // Coming back from hidden: jump, don't animate from a stale shape.
            if let Err(e) = self.place(self.rest_size(), !was_hidden) {
                log::debug(&format!("presence place failed: {e}"));
            }
            if was_hidden {
                self.redraw();
                let _ = self.visual.set_content_opacity(1.0);
            }
        }
        let _ = self.visual.set_bars(None);
        self.apply_visibility();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        if self.dragging.is_some() || self.pressed_in || self.picker.is_some() {
            return;
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = self.cfg.current.island.hover_delay_ms;
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        if self.dwell.update(inside, now, delay) {
            self.pick_first_tab();
            self.expand();
            return;
        }
        if !self.waiting.is_empty() {
            self.show_waiting();
        }
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 && !inside {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
        // For the card of the theme made from it.
        crate::wallpaper::colours::look(false, self.tx.clone());
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::Restart => unsafe {
                // Release the single-instance mutex so the new copy can start.
                let _ = CloseHandle(self.mutex);
                self.mutex = HANDLE::default();
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
                self.quit();
            },
            TrayCommand::Quit => self.quit(),
            TrayCommand::Update => self.install_update(),
            TrayCommand::ShowWindowsTaskbar => match crate::settings::edit::save_key("taskbar", "enabled", "false") {
                // Act at once; the config watcher's reload then finds nothing to change.
                Ok(cfg) => taskbar::sync(&cfg, &self.dev, &self.tx),
                Err(e) => {
                    log::debug(&format!("taskbar off failed: {e}"));
                    self.push_popup(PopupKind::Error(e));
                }
            },
        }
    }

    /// The setup takes over, and starts the new version.
    fn install_update(&mut self) {
        match update::install() {
            Ok(()) => self.quit(),
            Err(e) => self.push_popup(PopupKind::Error(e)),
        }
    }

    fn on_update(&mut self, s: Status) {
        let version = match &s {
            Status::Ready(o) => o.version.clone(),
            _ => String::new(),
        };
        if update::note(s) {
            self.note(GLYPH_UPDATE, "Update ready", &format!("{version}: open the island and click Update"));
        }
        crate::settings::window::refresh();
        self.redraw();
    }

    /// Notifications were set up, or not.
    fn on_identity(&mut self, how: &Outcome) {
        match how {
            // It counts from the next start on.
            Outcome::Done => self.run_tray(TrayCommand::Restart),
            Outcome::Declined => self.note(GLYPH_BELL_OFF, "Not set up", "Permission wasn't given"),
            Outcome::Failed(e) => self.push_popup(PopupKind::Error(format!("Notifications couldn't be set up: {e}"))),
        }
    }

    /// Not at once: destroying the window frees what is running here.
    fn quit(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    /// The tray icon's menu, at the cursor.
    fn show_app_menu(&mut self) {
        if let Some(cmd) = self.tray.show_menu(self.paused, taskbar::enabled(), matches!(update::status(), Status::Ready(_))) {
            self.run_tray(cmd);
        }
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd(),
            dwHoverTime: 0,
        };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    /// The area that counts as "on the island" right now.
    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded {
            hover_zone(self.target_rect, self.monitor.rect.top)
        } else {
            self.target_rect
        }
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }

    /// Returns `Some` when the message was fully handled.
    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_EVENT => {
                while let Ok(e) = self.rx.try_recv() {
                    self.on_event(e);
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                if wparam.0 == 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                self.finish_shrink();
                Some(LRESULT(0))
            }
            WM_APP_FOREGROUND => {
                // Once more in a moment: some change after they have said so.
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                if self.dragging.is_none() && self.size == SizeClass::Expanded && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                // The next minute (redrawing sets the timer again).
                self.redraw();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DAILY => {
                self.route_to_panels(&AppEvent::DailyWallpaper);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR if self.size == SizeClass::Expanded => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_APP_PICKER => {
                if let Some(s) = picker::Signal::from_id(wparam.0) {
                    self.on_picker(s, lparam);
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SHOT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SHOT);
                }
                self.take_shot(self.shot_whole);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Search) if self.picker.is_none() => self.toggle_search(),
                    Some(Job::Screenshot) => self.take_shot(false),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if self.size == SizeClass::Expanded => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                if self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                self.panels[self.active].on_hover((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.pressed_in = false;
                None
            }
            WM_MOUSEMOVE if self.pressed_in => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.track_leave();
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if !self.cursor_inside() && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                self.show_current_popup();
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(on) = sources::caps_lock_from_raw_input(lparam) {
                    self.on_event(AppEvent::CapsLock(on));
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP => {
                if self.dragging.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.pressed_in) {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if self.size == SizeClass::Expanded {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP || mouse == WM_LBUTTONUP {
                    self.show_app_menu();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
        if !self.mutex.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
        }
    }
}

/// The character a `WM_CHAR` completes: some (emoji) come as two.
fn joined(half: &mut Option<u16>, unit: u16) -> Option<char> {
    let first = half.take();
    if (0xD800..0xDC00).contains(&unit) {
        *half = Some(unit);
        return None;
    }
    char::decode_utf16(first.into_iter().chain([unit])).last()?.ok()
}

fn choose_monitor(cfg: &Config) -> Option<MonitorInfo> {
    let list = monitors::enumerate();
    let cursor = monitors::cursor_monitor().map(|m| m.id);
    monitors::pick_monitor(cfg.general.follow, cfg.general.fixed_monitor.as_deref(), cursor.as_deref(), &list).cloned()
}

/// Opens config.toml in the default editor, creating an empty one if missing.
fn open_settings_file() {
    let path = config::config_path();
    if !path.exists() {
        let _ = std::fs::write(&path, "# Lumo settings. Empty = all defaults. See README for every option.\n");
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// Loads config at startup; on error returns defaults plus the error.
pub fn load_startup_config() -> (Config, Option<config::ConfigError>) {
    match config::parse(&read_config_text()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

/// How long the notch, opened from the dock, waits for the pointer.
const DOCK_HOLD_MS: u64 = 5_000;

/// Whether an island opened from the dock is still waiting for the pointer.
fn held_open(until: Option<u64>, now: u64) -> bool {
    until.is_some_and(|t| now < t)
}

/// The tab to open with `active` last used, and whether the calendar stands
/// in for Music: it does while nothing plays, until music is back.
fn first_tab(active: usize, music: Option<usize>, calendar: Option<usize>, playing: bool, stood_in: bool) -> (usize, bool) {
    match (music, calendar) {
        (Some(m), Some(c)) if active == m && !playing => (c, true),
        (Some(m), Some(c)) if active == c && playing && stood_in => (m, false),
        _ => (active, stood_in),
    }
}

/// What a click on the dock's battery opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ControlsAction {
    /// The notch, on its Quick Controls tab.
    Notch,
    /// Windows' quick settings (Win+A).
    WindowsQuickSettings,
}

/// `notch_can`: the notch has its Quick Controls tab and can open now.
fn controls_action(notch_can: bool) -> ControlsAction {
    if notch_can { ControlsAction::Notch } else { ControlsAction::WindowsQuickSettings }
}

/// The music's colour the island takes (`[music] tint`): closed only, so
/// the open island's text stays easy to read whatever the colour.
fn music_colour(live: Option<crate::config::Rgba>, on: bool, size: SizeClass) -> Option<crate::config::Rgba> {
    live.filter(|_| on && size != SizeClass::Expanded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Rgba;

    #[test]
    fn the_music_colour_is_on_the_closed_island_only() {
        let c = Some(Rgba(250, 250, 250, 255));
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
            assert_eq!(music_colour(c, true, size), c, "{size:?}");
        }
        assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
        assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
        assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
    }

    #[test]
    fn notch_opened_from_the_dock_waits_for_the_pointer() {
        assert!(held_open(Some(6_000), 1_000));
        assert!(!held_open(Some(6_000), 6_000));
        assert!(!held_open(None, 1_000));
    }

    #[test]
    fn the_calendar_stands_in_for_silent_music_only() {
        let (m, c) = (Some(0), Some(1));
        assert_eq!(first_tab(0, m, c, false, false), (1, true));
        assert_eq!(first_tab(1, m, c, true, true), (0, false));
        // Picked by hand, it stays; other tabs always do.
        assert_eq!(first_tab(1, m, c, true, false), (1, false));
        assert_eq!(first_tab(4, m, c, false, false), (4, false));
        assert_eq!(first_tab(0, m, None, false, false), (0, false));
    }

    #[test]
    fn battery_opens_the_notch_tab_or_windows_quick_settings() {
        assert_eq!(controls_action(true), ControlsAction::Notch);
        assert_eq!(controls_action(false), ControlsAction::WindowsQuickSettings);
    }

    #[test]
    fn characters_that_come_in_two_are_put_together() {
        let mut half = None;
        assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
        assert_eq!(joined(&mut half, 0xDC4D), None);
    }

    #[test]
    fn slim_line_redraws_when_the_music_colour_changes() {
        let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
        assert!(needs_redraw(SizeClass::Slim, true, a, b));
        assert!(needs_redraw(SizeClass::Slim, true, None, a));
        assert!(!needs_redraw(SizeClass::Slim, true, a, a));
        assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
        assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, None, None));
    }
}
