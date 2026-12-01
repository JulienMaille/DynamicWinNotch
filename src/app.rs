//! Application state machine: hover / click / pin logic, spring targets, workers, rendering.
//!
//! The main loop calls `update()` after every batch of OS messages. `update()` never blocks and
//! returns what the loop should do next:
//!   * `Next::Frame`  - something is animating, wait for the next vsync and call again;
//!   * `Next::At(d)`  - nothing moves, sleep until the next deadline (or any message);
//!   * `Next::Idle`   - nothing scheduled at all.
//! A collapsed, silent island therefore costs ~0 CPU: no polling, no timers except one tiny
//! 4-second housekeeping tick.

use crate::clip::{self, ClipCmd, ClipFlags, ClipItem};
use crate::config::{self, gb, sev, Config, Dnd, ExpandOn, FullscreenMode, ShelfExpire, ShelfMode};
use crate::ffi::{
    PostQuitMessage, HANDLE, VK_BACK, VK_CAPITAL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_TAB, VK_UP,
    WM_LBUTTONUP, WM_RBUTTONUP,
};
use crate::gfx::{pixmap_from_rgba, Canvas};
use crate::history::{Entry, History, Kind};
use crate::launcher::{self, Launcher};
use crate::layout::{
    self, Geo, Hit, Rect, Tab, CLIP_VISIBLE_ROWS, COLLAPSED, EXPANDED, PEEK, TAB_COUNT, TIMER_PRESETS, VISIBLE_ROWS,
};
use crate::devices::{self, BtEvent, InUse};
use crate::media::{self, Cmd, MediaView, Msg, Shared};
use crate::notify;
use crate::power::{PowerEvent, Watcher};
use crate::settings::{self, Action};
use crate::shelf::{self, Added, Item, Shelf};
use crate::sound::{self, Sound, Sounds};
use crate::spring::Spring;
use crate::sys::{self, Sampler};
use crate::timer::{add_reminder, next_reminder_wake, take_due, Stopwatch, Timer, REMIND_PRESETS};
use crate::ui::{self, LauncherScene, PeekInfo, PeekKind, PowerIcon, Scene, TimerMode, TimerView};
use crate::util::{clamp01, fmt_bytes, single_line};
use crate::win::{self, Btn, Ev, Tray, Win};
use crate::{fps, ping};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub enum Next {
    Frame,
    At(Duration),
    Idle,
}

const DEFAULT_ACCENT: (u8, u8, u8) = (122, 168, 255);
const PEEK_MS: u64 = 3200;
const TIMER_PEEK_MS: u64 = 6000;
const VOLUME_PEEK_MS: u64 = 1500;
const LOCK_PEEK_MS: u64 = 1300;
/// Lock-key state is read this long after the key-down, once Windows has flipped it.
const LOCK_SETTLE: Duration = Duration::from_millis(60);
/// A dual-mode Bluetooth device shows up as classic and LE: one peek is enough.
const BT_DEDUP: Duration = Duration::from_secs(3);
/// "Saved" note in the Settings header: fully visible for this long, then it fades out.
const SAVED_HOLD: f32 = 1.0;
const SAVED_FADE: f32 = 0.6;
const FLASH_SECS: f32 = 0.8;
const SAMPLE_EVERY: Duration = Duration::from_secs(1);
const HOUSEKEEPING_EVERY: Duration = Duration::from_secs(4);
/// Bigger files are only linked on the shelf, even in "copies" mode (copying would stall the island).
const SHELF_COPY_MAX: u64 = 512 * 1024 * 1024;
/// Launcher: wait this long after the last keystroke before asking the file index.
const FILE_DEBOUNCE: Duration = Duration::from_millis(140);
/// Launcher: rescan the Start Menu on open when the last scan is older than this.
const APPS_STALE: Duration = Duration::from_secs(60);
/// Launcher: if the window has not got the keyboard by then, close instead of lingering unusable.
const FOCUS_CHECK: Duration = Duration::from_millis(300);
/// Paste: earliest Ctrl+V after the focus went back, poll step, and when to give up.
const PASTE_MIN: Duration = Duration::from_millis(40);
const PASTE_POLL: Duration = Duration::from_millis(15);
const PASTE_GIVE_UP: Duration = Duration::from_millis(800);

/// A launcher "paste" that waits for the clipboard worker to finish writing, then types Ctrl+V.
#[derive(Clone, Copy)]
struct PasteJob {
    /// Clipboard change counter before the write; a different value means the write landed.
    seq0: u32,
    started: Instant,
    next: Instant,
}

pub struct App {
    cfg: Config,
    geo: Geo,
    win: Win,
    cv: Canvas,
    tray: Tray,

    // Springs: pill width / height, collapsed->peek blend, tab slide, clipboard scroll,
    // press "squash", and the three system gauges.
    sw: Spring,
    sh: Spring,
    peek_s: Spring,
    tab_s: Spring,
    scroll_s: Spring,
    sscroll_s: Spring,
    shelf_s: Spring,
    press_s: Spring,
    gauge: [Spring; 3],

    expanded: bool,
    pinned: bool,
    tab: Tab,
    peek: Option<(PeekInfo, Instant)>,
    hover_since: Option<Instant>,
    leave_since: Option<Instant>,
    press_until: Option<Instant>,
    hover: Hit,
    /// Cursor in logical pixels relative to the window's top-left corner.
    cursor: (f32, f32),
    scroll_target: f32,
    sscroll_target: f32,
    shelf_target: f32,
    /// Settings tab: the open category (`None` = the home page with the category cards).
    settings_cat: Option<settings::Cat>,
    flash: Option<(usize, Instant)>,
    /// Built-in and user sounds (`sound.rs`).
    sounds: Sounds,

    /// The Shelf tab (`shelf.rs`): files waiting to be dragged out again.
    shelf: Shelf,
    /// A file drag is over the island right now.
    drag_over: bool,
    /// Shelf tile that was pressed and not yet released / dragged: (index, pointer at press).
    tile_press: Option<(usize, (f32, f32))>,

    media: MediaView,
    media_tx: Sender<Msg>,
    media_shared: Arc<Mutex<Shared>>,
    clip: History,
    clip_tx: Sender<ClipCmd>,
    clip_rx: Receiver<ClipItem>,
    clip_flags: Arc<ClipFlags>,
    sampler: Sampler,
    fps: fps::Tracker,
    frames: Option<fps::FrameStats>,
    pinger: ping::Pinger,
    timer: Timer,
    timer_mode: TimerMode,
    stopwatch: Stopwatch,
    reminders: Vec<u64>,
    last_timer_secs: u64,
    power: Watcher,
    autostart: bool,
    saved_at: Option<Instant>,
    last_sample: Instant,

    /// Clipboard search box.
    search: String,
    search_active: bool,

    // ---- launcher (`launcher.rs`; Win32 parts in `win.rs`)
    launcher: Launcher,
    lau_open: bool,
    /// 0..1 blend of the launcher's content over the island's.
    lau_s: Spring,
    /// The overlay window is at its tall launcher size (until everything has settled again).
    lau_tall: bool,
    /// The window that had the keyboard before the launcher opened (0 = none).
    lau_prev: HANDLE,
    lau_apps: Vec<launcher::AppEntry>,
    lau_scanned: Option<Instant>,
    lau_files: Vec<String>,
    lau_shared: Arc<Mutex<launcher::Shared>>,
    /// The index worker; exists only while the launcher is open.
    lau_tx: Option<Sender<win::IndexReq>>,
    /// Number of the newest file query; answers for older ones are ignored.
    lau_gen: u64,
    lau_query_due: Option<Instant>,
    lau_cursor: (f32, f32),
    lau_focus_check: Option<Instant>,
    paste: Option<PasteJob>,

    notify_tx: Sender<notify::Msg>,
    notify_shared: Arc<Mutex<notify::Shared>>,
    notify_seen_gen: u64,
    /// The "notifications blocked" hint was already shown since peeks were switched on.
    notify_hint_shown: bool,

    privacy: Arc<Mutex<InUse>>,
    in_use: InUse,
    bt: Arc<Mutex<Vec<BtEvent>>>,
    last_bt: Option<(BtEvent, Instant)>,
    /// Last reported screen brightness (the first report after start-up is only a baseline).
    brightness: Option<u32>,
    /// Caps / Num Lock key pressed: read its new state at this instant.
    lock_check: Option<(u16, Instant)>,

    /// Click-through "game bar" shown over full-screen apps when `fullscreen_mode` is
    /// `GameBar` instead of the normal hide behaviour.
    game_bar: bool,

    start: Instant,
    last_step: Instant,
    last_render: Instant,
    last_periodic: Instant,
    last_housekeeping: Instant,
    dirty: bool,
    was_moving: bool,
    trimmed: bool,
    /// The last frame had a scrolling title, so it needs ~30 fps while on screen.
    marquee: bool,
    fs_hidden: bool,
}

fn ms(v: u32) -> Duration {
    Duration::from_millis(v as u64)
}

/// `Hit::Seek` carries the pointer fraction, which changes constantly; it is the same target.
fn same_hit(a: Hit, b: Hit) -> bool {
    match (a, b) {
        (Hit::Seek(_), Hit::Seek(_)) => true,
        _ => a == b,
    }
}

impl App {
    pub fn new(cfg: Config) -> Option<App> {
        let win = Win::create()?;
        let mut cv = Canvas::new(win.size_px.0 as u32, win.size_px.1 as u32, win.scale);
        cv.text_scale = win.text_scale;
        let tray = Tray::add(win.hwnd);
        win.listen_clipboard();
        win.register_drop_target();
        win.register_hotkey(cfg.hotkey);
        let launcher_hotkey_ok = win.register_launcher_hotkey(cfg.launcher_hotkey);
        win.watch_lock_keys(cfg.lock_peek);
        devices::spawn_volume(win.hwnd);
        let privacy = devices::spawn_privacy(win.hwnd);
        let bt = devices::spawn_bluetooth(win.hwnd);
        let (media_tx, media_shared) = media::spawn(win.hwnd, cfg.album_art);
        let clip_flags = ClipFlags::new(cfg.clip_images, cfg.privacy_filter);
        let (clip_tx, clip_rx) = clip::spawn(win.hwnd, clip_flags.clone());
        let _ = clip_tx.send(ClipCmd::Read); // seed the history with whatever is on the clipboard now
        // Best-effort: silently does nothing if access to the notification listener is denied
        // (common for an unpackaged .exe) - see notify.rs.
        let (notify_tx, notify_shared) = notify::spawn(win.hwnd, cfg.notifications);

        let now = Instant::now();
        let tab = cfg.start_tab;
        let mut clip = History::new(cfg.history_size);
        clip.set_budget(cfg.image_budget_mb as usize * 1024 * 1024);
        let sounds = Sounds::new(&cfg);
        let shelf = load_shelf(&cfg);
        let mut app = App {
            geo: layout::geo(cfg.style),
            clip,
            cfg,
            win,
            cv,
            tray,
            sw: Spring::new(COLLAPSED.0, 380.0, 0.80),
            sh: Spring::new(COLLAPSED.1, 340.0, 0.66),
            peek_s: Spring::new(0.0, 300.0, 1.0),
            tab_s: Spring::new(tab.index() as f32, 320.0, 0.85),
            scroll_s: Spring::new(0.0, 260.0, 1.0),
            sscroll_s: Spring::new(0.0, 260.0, 1.0),
            shelf_s: Spring::new(0.0, 260.0, 1.0),
            press_s: Spring::new(0.0, 520.0, 0.55),
            gauge: [Spring::new(0.0, 110.0, 1.0); 3],
            expanded: false,
            pinned: false,
            tab,
            peek: None,
            hover_since: None,
            leave_since: None,
            press_until: None,
            hover: Hit::None,
            cursor: (-1000.0, -1000.0),
            scroll_target: 0.0,
            sscroll_target: 0.0,
            shelf_target: 0.0,
            settings_cat: None,
            flash: None,
            sounds,
            shelf,
            drag_over: false,
            tile_press: None,
            media: MediaView::new(),
            media_tx,
            media_shared,
            clip_tx,
            clip_rx,
            clip_flags,
            sampler: Sampler::new(),
            fps: fps::Tracker::new(),
            frames: None,
            pinger: ping::Pinger::new(),
            timer: Timer::default(),
            timer_mode: TimerMode::default(),
            stopwatch: Stopwatch::default(),
            reminders: Vec::new(),
            last_timer_secs: u64::MAX,
            power: Watcher::new(sys::power_now()),
            autostart: win::autostart_enabled(),
            saved_at: None,
            last_sample: now,
            search: String::new(),
            search_active: false,
            launcher: Launcher::new(),
            lau_open: false,
            lau_s: Spring::new(0.0, 300.0, 1.0),
            lau_tall: false,
            lau_prev: 0,
            lau_apps: Vec::new(),
            lau_scanned: None,
            lau_files: Vec::new(),
            lau_shared: Arc::new(Mutex::new(launcher::Shared::default())),
            lau_tx: None,
            lau_gen: 0,
            lau_query_due: None,
            lau_cursor: (-1000.0, -1000.0),
            lau_focus_check: None,
            paste: None,
            notify_tx,
            notify_hint_shown: false,
            notify_shared,
            notify_seen_gen: 0,
            privacy,
            in_use: InUse::default(),
            bt,
            last_bt: None,
            lock_check: None,
            brightness: None,
            game_bar: false,
            start: now,
            last_step: now,
            last_render: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            last_periodic: now,
            last_housekeeping: now,
            dirty: true,
            was_moving: false,
            trimmed: false,
            marquee: false,
            fs_hidden: false,
        };
        if !launcher_hotkey_ok {
            app.launcher_hotkey_taken(now);
        }
        Some(app)
    }

    pub fn shutdown(&mut self) {
        if self.cfg.shelf_expire == ShelfExpire::OnQuit {
            purge(self.shelf.clear());
        }
        save_shelf(&self.shelf);
        self.tray.remove();
        let _ = self.media_tx.send(Msg::Quit);
        let _ = self.notify_tx.send(notify::Msg::Quit);
        self.win.destroy();
    }

    pub fn arm_timer(&self, d: Duration) {
        self.win.arm_timer(d.as_millis().min(u32::MAX as u128) as u32);
    }

    pub fn disarm_timer(&self) {
        self.win.disarm_timer();
    }

    // ------------------------------------------------------------ main step
    pub fn update(&mut self) -> Next {
        let now = Instant::now();
        self.cursor = self.win.cursor_logical();
        self.process_events(now);
        self.update_tile_press(now);
        self.update_timers(now);
        self.update_hover(now);
        self.apply_targets();
        let moving = self.step_springs(now);
        if moving {
            self.dirty = true;
        }
        if self.lau_tall && !self.lau_open && !self.any_moving() {
            self.finish_launcher_close();
        }
        self.update_periodic(now);
        let hover_mode = !self.expanded && !self.lau_tall && self.cfg.expand_on == ExpandOn::Hover;
        // A file drag can only reach the island if the window is hit-testable: while the button
        // is held with the pointer on the collapsed island, stop being click-through.
        let drag_armed = self.cfg.shelf_peek && !self.game_bar && win::lmb_down() && self.hot_rect().contains(self.cursor.0, self.cursor.1);
        self.win.set_click_through(self.game_bar || (hover_mode && self.peek_link().is_none() && !drag_armed));

        // Render at most `fps_cap` times per second.
        let min_iv = Duration::from_secs_f32(1.0 / self.cfg.fps_cap.max(1) as f32);
        let mut wait_render = None;
        if self.dirty {
            if !self.win.is_visible() {
                self.dirty = false; // hidden behind a full-screen app: nothing to paint
            } else {
                let since = now.saturating_duration_since(self.last_render);
                if since + Duration::from_millis(1) >= min_iv {
                    self.render(now);
                } else {
                    wait_render = Some(min_iv - since);
                }
            }
        }

        let still_moving = self.any_moving();
        self.was_moving = still_moving;
        if still_moving {
            return Next::Frame;
        }
        if let Some(d) = wait_render {
            return Next::At(d);
        }
        if !self.expanded && self.peek.is_none() && !self.dirty && !self.trimmed {
            win::trim_memory();
            self.trimmed = true;
        }
        match self.next_deadline(now) {
            Some(d) => Next::At(d),
            None => Next::Idle,
        }
    }

    fn any_moving(&self) -> bool {
        !(self.sw.at_rest()
            && self.sh.at_rest()
            && self.peek_s.at_rest()
            && self.tab_s.at_rest()
            && self.scroll_s.at_rest()
            && self.sscroll_s.at_rest()
            && self.shelf_s.at_rest()
            && self.press_s.at_rest()
            && self.lau_s.at_rest()
            && self.gauge.iter().all(|g| g.at_rest()))
    }

    fn step_springs(&mut self, now: Instant) -> bool {
        let mut dt = now.saturating_duration_since(self.last_step).as_secs_f32();
        if !self.was_moving {
            dt = dt.min(1.0 / 60.0); // first frame after idle: do not jump ahead
        }
        self.last_step = now;
        let mut moving = false;
        for s in [
            &mut self.sw,
            &mut self.sh,
            &mut self.peek_s,
            &mut self.tab_s,
            &mut self.scroll_s,
            &mut self.sscroll_s,
            &mut self.shelf_s,
            &mut self.press_s,
            &mut self.lau_s,
        ] {
            if !s.at_rest() {
                s.step(dt);
                moving = true;
            }
        }
        for s in self.gauge.iter_mut() {
            if !s.at_rest() {
                s.step(dt);
                moving = true;
            }
        }
        moving
    }

    fn apply_targets(&mut self) {
        let want_peek = !self.expanded && !self.lau_open && self.peek.is_some();
        let (w, h) = if self.lau_open {
            (launcher::PANEL_W, self.launcher.height())
        } else if self.expanded {
            EXPANDED
        } else if want_peek {
            PEEK
        } else {
            COLLAPSED
        };
        self.sw.set_target(w);
        self.sh.set_target(h);
        self.peek_s.set_target(if want_peek { 1.0 } else { 0.0 });
        self.lau_s.set_target(if self.lau_open { 1.0 } else { 0.0 });
        self.tab_s.set_target(self.tab.index() as f32);
        let max_scroll = self.filtered_clip().len().saturating_sub(CLIP_VISIBLE_ROWS) as f32;
        self.scroll_target = self.scroll_target.clamp(0.0, max_scroll);
        self.scroll_s.set_target(self.scroll_target);
        let max_s = settings::Page::new(self.settings_cat, &self.cfg).max_scroll();
        self.sscroll_target = self.sscroll_target.clamp(0.0, max_s);
        self.sscroll_s.set_target(self.sscroll_target);
        self.shelf_target = self.shelf_target.clamp(0.0, shelf::max_scroll(self.shelf.len()));
        self.shelf_s.set_target(self.shelf_target);
    }

    // ------------------------------------------------------- hover / modes
    /// Hot zone (logical window coordinates) that opens the island: the pill plus a small margin,
    /// reaching up to the screen edge so a fast flick to y = 0 still counts.
    fn hot_rect(&self) -> Rect {
        let (w, h) = if self.peek.is_some() { PEEK } else { COLLAPSED };
        let base = layout::pill_rect(self.cfg.style, w, h);
        Rect::new(base.x - 8.0, 0.0, base.w + 16.0, base.bottom() + 4.0)
    }

    fn update_hover(&mut self, now: Instant) {
        if self.lau_open {
            // The launcher owns the pointer: no island hover / collapse logic; a moving pointer
            // selects the row under it.
            self.hover_since = None;
            self.leave_since = None;
            self.hover = Hit::None;
            self.update_launcher_hover();
            return;
        }
        if !self.win.is_visible() || self.game_bar {
            // Click-through and mouse-blind by design while the game bar is up.
            self.hover_since = None;
            return;
        }
        let (cx, cy) = self.cursor;
        if !self.expanded && self.peek_link().is_some() {
            // A clickable notification peek: hovering must not turn it into the expanded island.
            self.hover_since = None;
        } else if !self.expanded {
            if self.hot_rect().contains(cx, cy) {
                let since = *self.hover_since.get_or_insert(now);
                if self.cfg.expand_on == ExpandOn::Hover && now.saturating_duration_since(since) >= ms(self.cfg.hover_delay_ms) {
                    self.expand();
                }
            } else {
                self.hover_since = None;
            }
        } else {
            let zone = self.geo.pill.inflate(10.0);
            if self.pinned || zone.contains(cx, cy) {
                self.leave_since = None;
            } else {
                let since = *self.leave_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= ms(self.cfg.collapse_delay_ms) {
                    self.collapse();
                }
            }
            let h = if self.expanded && self.sh.pos > EXPANDED.1 * 0.8 {
                self.hit_at(cx, cy)
            } else {
                Hit::None
            };
            if !same_hit(h, self.hover) {
                self.hover = h;
                self.dirty = true;
            }
        }
    }

    /// Absolute history indices of the entries that match the current search text, in display
    /// order. `Hit::Row` carries a position into *this* list, never a raw history index.
    fn filtered_clip(&self) -> Vec<usize> {
        self.clip.filter(&self.search)
    }

    /// What is under (x, y) on the current tab (logical window coordinates).
    fn hit_at(&self, x: f32, y: f32) -> Hit {
        let (scroll, rows) = match self.tab {
            Tab::Settings => (self.sscroll_s.pos, 0),
            Tab::Clipboard => (self.scroll_s.pos, self.filtered_clip().len()),
            Tab::Shelf => (self.shelf_s.pos, self.shelf.len()),
            _ => (self.scroll_s.pos, self.clip.len()),
        };
        let page = settings::Page::new(self.settings_cat, &self.cfg);
        layout::hit_test(&self.geo, self.tab, x, y, scroll, rows, &page)
    }

    fn expand(&mut self) {
        if self.expanded || self.lau_open {
            return;
        }
        self.expanded = true;
        self.sounds.stop(); // opening the island also dismisses a ringing alarm
        self.sounds.ui(Sound::Open, Instant::now());
        self.peek = None;
        self.hover_since = None;
        self.leave_since = None;
        self.trimmed = false;
        self.dirty = true;
        if self.tab == Tab::System {
            self.sample_now();
        }
        if self.tab == Tab::Shelf {
            self.shelf_prune();
        }
    }

    fn collapse(&mut self) {
        self.expanded = false;
        self.sounds.ui(Sound::Close, Instant::now());
        self.hover = Hit::None;
        self.leave_since = None;
        self.trimmed = false;
        self.dirty = true;
    }

    fn toggle_pin(&mut self) {
        self.pinned = !self.pinned;
        if self.pinned {
            self.expand();
        } else {
            self.leave_since = None; // the hover logic starts the collapse countdown if needed
        }
        self.dirty = true;
    }

    fn set_tab(&mut self, t: Tab) {
        if t == self.tab {
            return;
        }
        if self.tab == Tab::Clipboard {
            self.search_active = false; // leaving the tab drops the search box's keyboard focus
        }
        self.tab = t;
        if t == Tab::System {
            self.sample_now();
        }
        if t == Tab::Shelf {
            self.shelf_prune();
        }
        if t == Tab::Settings {
            self.autostart = win::autostart_enabled(); // may have been changed from the tray menu
            self.open_settings_cat(None); // always start on the category cards
        }
        self.dirty = true;
    }

    fn start_peek(&mut self, info: PeekInfo, for_ms: u64, now: Instant) {
        if self.expanded || self.lau_open {
            return;
        }
        let quiet = matches!(
            info.kind,
            PeekKind::Track | PeekKind::Clip | PeekKind::Notification | PeekKind::Bluetooth(_) | PeekKind::Privacy(_)
        );
        if quiet && self.dnd_active() {
            return;
        }
        self.peek = Some((info, now + Duration::from_millis(for_ms)));
        self.trimmed = false;
        self.dirty = true;
    }

    fn dnd_active(&self) -> bool {
        match self.cfg.dnd {
            Dnd::Off => false,
            Dnd::On => true,
            Dnd::Games => self.game_bar || self.fs_hidden || win::fullscreen_app_active(),
        }
    }

    /// An event sound (`bit` = its chip in Settings > Sounds). Quiet events respect Do not disturb,
    /// exactly like their peeks do.
    fn event_sound(&mut self, bit: u8, s: Sound, quiet: bool, now: Instant) {
        if quiet && self.dnd_active() {
            return;
        }
        self.sounds.event(bit, s, now);
    }

    /// Open a Settings category (`None` = back to the cards) from the top.
    fn open_settings_cat(&mut self, cat: Option<settings::Cat>) {
        self.settings_cat = cat;
        self.sscroll_target = 0.0;
        self.sscroll_s.snap(0.0);
        self.hover = Hit::None;
        self.dirty = true;
    }

    /// AUMID of the app the current (notification) peek opens when clicked.
    fn peek_link(&self) -> Option<&str> {
        self.peek.as_ref().and_then(|(p, _)| p.open.as_deref())
    }

    // ------------------------------------------------------------- devices
    fn on_volume(&mut self, pct: u32, muted: bool, now: Instant) {
        if !self.cfg.volume_peek {
            return;
        }
        let line2 = if muted { "Muted".to_string() } else { format!("{pct}%") };
        let mut info = PeekInfo::new(PeekKind::Volume(muted), "Volume".to_string(), line2);
        info.level = Some(pct as f32 / 100.0);
        self.start_peek(info, VOLUME_PEEK_MS, now);
    }

    fn on_brightness(&mut self, pct: u32, now: Instant) {
        // Registration (and power-plan switches) re-send the current value: only real changes peek.
        let changed = self.brightness.is_some_and(|b| b != pct);
        self.brightness = Some(pct);
        if !changed || !self.cfg.brightness_peek {
            return;
        }
        let mut info = PeekInfo::new(PeekKind::Brightness, "Brightness".to_string(), format!("{pct}%"));
        info.level = Some(pct as f32 / 100.0);
        self.start_peek(info, VOLUME_PEEK_MS, now);
    }

    fn on_lock_settled(&mut self, vk: u16, now: Instant) {
        if !self.cfg.lock_peek {
            return;
        }
        let on = win::lock_key_on(vk);
        let caps = vk == VK_CAPITAL;
        let l1 = if caps { "Caps Lock" } else { "Num Lock" };
        let info = PeekInfo::new(PeekKind::Lock(caps, on), l1.to_string(), if on { "On" } else { "Off" }.to_string());
        self.start_peek(info, LOCK_PEEK_MS, now);
    }

    fn on_privacy(&mut self, now: Instant) {
        let cur = self.privacy.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let prev = std::mem::replace(&mut self.in_use, cur.clone());
        self.dirty = true;
        if !self.cfg.privacy_dot {
            return;
        }
        if let (Some(app), None) = (&cur.cam, &prev.cam) {
            let info = PeekInfo::new(PeekKind::Privacy(true), "Camera in use".to_string(), app.clone());
            self.start_peek(info, PEEK_MS, now);
        } else if let (Some(app), None) = (&cur.mic, &prev.mic) {
            let info = PeekInfo::new(PeekKind::Privacy(false), "Microphone in use".to_string(), app.clone());
            self.start_peek(info, PEEK_MS, now);
        }
    }

    fn on_bluetooth(&mut self, now: Instant) {
        let events = std::mem::take(&mut *self.bt.lock().unwrap_or_else(|e| e.into_inner()));
        for ev in events {
            let dup = self.last_bt.as_ref().is_some_and(|(e, t)| *e == ev && now.saturating_duration_since(*t) < BT_DEDUP);
            if dup || !self.cfg.bt_peek {
                continue;
            }
            let line2 = if ev.connected { "Connected" } else { "Disconnected" };
            let info = PeekInfo::new(PeekKind::Bluetooth(ev.connected), ev.name.clone(), line2.to_string());
            self.event_sound(sev::BLUETOOTH, Sound::Bluetooth, true, now);
            self.start_peek(info, PEEK_MS, now);
            self.last_bt = Some((ev, now));
        }
    }

    // ------------------------------------------------------------- sampling
    fn sample_now(&mut self) {
        self.update_game_workers();
        self.sampler.sample();
        self.frames = self.fps.stats();
        self.last_sample = Instant::now();
        let s = &self.sampler.stats;
        self.gauge[0].set_target(s.cpu / 100.0);
        self.gauge[1].set_target(s.ram_pct / 100.0);
        self.gauge[2].set_target(s.battery.map_or(0.0, |b| b as f32 / 100.0));
        self.dirty = true;
    }

    /// Network counters follow the "Live network speed" setting; the ETW frame tracker and the
    /// pinger only run while the game bar is on screen and shows their readout.
    fn update_game_workers(&mut self) {
        let items = self.cfg.game_items;
        self.sampler.set_net(self.cfg.net_speed);
        self.fps.set(self.game_bar && items & gb::FRAMES != 0);
        self.pinger.set(self.game_bar && items & gb::PING != 0, &self.cfg.ping_host);
        if self.fps.state != fps::State::Running {
            self.frames = None;
        }
    }

    // --------------------------------------------------------------- timers
    fn update_timers(&mut self, now: Instant) {
        if let Some((_, until)) = &self.peek {
            if now >= *until {
                self.peek = None;
                self.dirty = true;
            }
        }
        if let Some((vk, t)) = self.lock_check {
            if now >= t {
                self.lock_check = None;
                self.on_lock_settled(vk, now);
            }
        }
        if let Some(t) = self.press_until {
            if now >= t {
                self.press_until = None;
                self.press_s.set_target(0.0);
            }
        }
        if let Some((_, t0)) = self.flash {
            if now.saturating_duration_since(t0).as_secs_f32() > FLASH_SECS {
                self.flash = None;
                self.dirty = true;
            }
        }
        let want_sample = (self.expanded && self.tab == Tab::System) || self.game_bar;
        if want_sample && now.saturating_duration_since(self.last_sample) >= SAMPLE_EVERY {
            self.sample_now();
        }
        self.update_timer(now);
        self.update_launcher_timers(now);
        if let Some(t0) = self.saved_at {
            if now.saturating_duration_since(t0).as_secs_f32() > SAVED_HOLD + SAVED_FADE {
                self.saved_at = None;
                self.dirty = true;
            }
        }
        if now.saturating_duration_since(self.last_housekeeping) >= HOUSEKEEPING_EVERY {
            self.last_housekeeping = now;
            self.housekeeping();
        }
    }

    /// Milliseconds on the app clock (what `Timer` is driven with).
    fn clock_ms(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.start).as_millis() as u64
    }

    fn update_timer(&mut self, now: Instant) {
        let t = self.clock_ms(now);
        if self.timer.tick(t) {
            self.on_timer_done(now);
        }
        // The shown time only changes once per second: repaint exactly then, whichever mode
        // is currently on screen (the countdown, or the stopwatch while it is running).
        let secs = match self.timer_mode {
            TimerMode::Stopwatch => self.stopwatch.elapsed(t) / 1000,
            _ => self.timer.display_secs(t),
        };
        if secs != self.last_timer_secs {
            self.last_timer_secs = secs;
            if self.timer.running() || (self.timer_mode == TimerMode::Stopwatch && self.stopwatch.running()) {
                self.dirty = true;
            }
        }
        let due = take_due(&mut self.reminders, t);
        if !due.is_empty() {
            self.on_reminder_due(due.len(), now);
        }
    }

    fn on_timer_done(&mut self, now: Instant) {
        self.sounds.alarm(now);
        let secs = self.timer.total_ms() / 1000;
        let len = if secs % 60 == 0 { format!("{} min", secs / 60) } else { launcher::fmt_duration(secs) };
        let info = PeekInfo::new(PeekKind::Timer, "Timer finished".to_string(), len);
        self.start_peek(info, TIMER_PEEK_MS, now);
        self.dirty = true;
    }

    fn on_reminder_due(&mut self, count: usize, now: Instant) {
        self.sounds.reminder(now);
        let line2 = if count == 1 { "Reminder".to_string() } else { format!("{count} reminders") };
        let info = PeekInfo::new(PeekKind::Timer, "Time's up".to_string(), line2);
        self.start_peek(info, TIMER_PEEK_MS, now);
        self.dirty = true;
    }

    /// Cycle Countdown -> Stopwatch -> Reminders -> Countdown (the Timer tab's "Clear" slot).
    fn cycle_timer_mode(&mut self) {
        self.timer_mode = match self.timer_mode {
            TimerMode::Countdown => TimerMode::Stopwatch,
            TimerMode::Stopwatch => TimerMode::Reminders,
            TimerMode::Reminders => TimerMode::Countdown,
        };
        self.last_timer_secs = u64::MAX;
        self.dirty = true;
    }

    fn timer_view(&self, now: Instant) -> TimerView {
        let t = self.clock_ms(now);
        let (running, finished, secs, frac) = match self.timer_mode {
            TimerMode::Countdown => (self.timer.running(), self.timer.finished(), self.timer.display_secs(t), self.timer.fraction(t)),
            TimerMode::Stopwatch => (self.stopwatch.running(), false, self.stopwatch.elapsed(t) / 1000, 1.0),
            TimerMode::Reminders => (false, false, 0, 1.0),
        };
        let reminders = self.reminders.iter().map(|&due| due.saturating_sub(t).div_ceil(1000)).collect();
        TimerView {
            mode: self.timer_mode,
            running,
            finished,
            secs,
            frac,
            // A launcher timer in seconds (`timer 90s`) highlights no minute preset.
            total_min: if self.timer.total_ms() % 60_000 == 0 { (self.timer.total_ms() / 60_000) as u32 } else { 0 },
            reminders,
        }
    }

    // --------------------------------------------------------- notifications
    fn on_notify(&mut self, now: Instant) {
        let (gen, notif, access) = {
            let g = self.notify_shared.lock().unwrap_or_else(|e| e.into_inner());
            (g.generation, g.latest.clone(), g.access)
        };
        let blocked = matches!(access, notify::Access::Denied | notify::Access::Unsupported);
        if self.cfg.notifications && blocked && !self.notify_hint_shown {
            self.notify_hint_shown = true;
            let line2 = if access == notify::Access::Denied {
                "Allow it: Settings \u{203a} Privacy \u{203a} Notifications \u{203a} desktop apps"
            } else {
                "This Windows version has no notification listener"
            };
            let info =
                PeekInfo::new(PeekKind::Notification, "Notification access blocked".to_string(), line2.to_string());
            self.start_peek(info, PEEK_MS * 2, now);
        }
        if gen == self.notify_seen_gen {
            return;
        }
        self.notify_seen_gen = gen;
        if !self.cfg.notifications {
            return;
        }
        if let Some(n) = notif {
            let line2 = if n.body.is_empty() { n.app.clone() } else { format!("{} \u{b7} {}", n.app, single_line(&n.body, 60)) };
            let title = if n.title.is_empty() { n.app.clone() } else { single_line(&n.title, 60) };
            let mut info = PeekInfo::new(PeekKind::Notification, title, line2);
            info.open = Some(n.aumid).filter(|a| !a.is_empty());
            self.event_sound(sev::NOTIFY, Sound::Notify, true, now);
            self.start_peek(info, PEEK_MS, now);
        }
    }

    /// Hide for full-screen apps, or show a tiny click-through game bar instead - keep the
    /// window above other topmost windows either way.
    fn housekeeping(&mut self) {
        if !self.shelf.is_empty() && shelf::expiry_secs(self.cfg.shelf_expire).is_some() {
            self.shelf_prune();
        }
        let fullscreen = self.cfg.hide_fullscreen && win::fullscreen_app_active();
        if fullscreen && self.lau_open {
            self.close_launcher(false);
        }
        match self.cfg.fullscreen_mode {
            FullscreenMode::GameBar => {
                if fullscreen != self.game_bar {
                    self.game_bar = fullscreen;
                    self.update_game_workers();
                    self.dirty = true;
                }
                if self.fs_hidden {
                    self.fs_hidden = false;
                    self.win.set_visible(true);
                }
                self.win.raise();
            }
            FullscreenMode::Hide => {
                if self.game_bar {
                    self.game_bar = false;
                    self.update_game_workers();
                    self.dirty = true;
                }
                if fullscreen != self.fs_hidden {
                    self.fs_hidden = fullscreen;
                    self.win.set_visible(!fullscreen);
                    if !fullscreen {
                        self.dirty = true;
                    }
                }
                if !fullscreen {
                    self.win.raise();
                }
            }
        }
    }

    /// How often the (otherwise static) frame must be repainted right now.
    fn periodic_interval(&self) -> Option<Duration> {
        if !self.win.is_visible() {
            return None;
        }
        if self.lau_open {
            return Some(Duration::from_millis(250)); // the caret in the search field blinks
        }
        let m = &self.media.info;
        let playing = m.has_session && m.playing;
        if self.expanded {
            if self.flash.is_some() || self.saved_at.is_some() || (self.marquee && self.tab == Tab::Media) {
                Some(Duration::from_millis(33))
            } else if self.tab == Tab::Media && playing && m.dur_ms > 0 {
                Some(Duration::from_millis(250)) // progress bar + elapsed time
            } else {
                None
            }
        } else if playing && self.cfg.equalizer && !(m.title.is_empty() && m.artist.is_empty()) {
            Some(Duration::from_millis(50)) // equalizer bars
        } else {
            None
        }
    }

    fn update_periodic(&mut self, now: Instant) {
        if let Some(p) = self.periodic_interval() {
            if now.saturating_duration_since(self.last_periodic) >= p {
                self.last_periodic = now;
                self.dirty = true;
            }
        }
    }

    fn next_deadline(&self, now: Instant) -> Option<Duration> {
        let mut best: Option<Instant> = None;
        let mut consider = |t: Instant| {
            best = Some(match best {
                Some(b) if b <= t => b,
                _ => t,
            });
        };
        if !self.expanded && self.cfg.expand_on == ExpandOn::Hover {
            if let Some(t) = self.hover_since {
                consider(t + ms(self.cfg.hover_delay_ms));
            }
        }
        if self.expanded && !self.pinned {
            if let Some(t) = self.leave_since {
                consider(t + ms(self.cfg.collapse_delay_ms));
            }
        }
        if let Some((_, until)) = &self.peek {
            consider(*until);
        }
        if let Some((_, t)) = self.lock_check {
            consider(t);
        }
        if let Some(t) = self.press_until {
            consider(t);
        }
        if let Some(p) = self.periodic_interval() {
            consider(self.last_periodic + p);
        }
        if (self.expanded && self.tab == Tab::System) || self.game_bar {
            consider(self.last_sample + SAMPLE_EVERY);
        }
        if let Some(w) = self.timer.next_wake_ms(self.clock_ms(now)) {
            consider(now + Duration::from_millis(w));
        }
        if self.timer_mode == TimerMode::Stopwatch && self.stopwatch.running() {
            let t = self.clock_ms(now);
            let to_boundary = match self.stopwatch.elapsed(t) % 1000 {
                0 => 1000,
                r => 1000 - r,
            };
            consider(now + Duration::from_millis(to_boundary + 2));
        }
        if let Some(w) = next_reminder_wake(&self.reminders, self.clock_ms(now)) {
            consider(now + Duration::from_millis(w));
        }
        if let Some(t0) = self.saved_at {
            consider(t0 + Duration::from_secs_f32(SAVED_HOLD + SAVED_FADE + 0.02));
        }
        if let Some(t) = self.lau_query_due {
            consider(t);
        }
        if let Some(t) = self.lau_focus_check {
            consider(t);
        }
        if let Some(job) = self.paste {
            consider(job.next);
        }
        consider(self.last_housekeeping + HOUSEKEEPING_EVERY);
        best.map(|t| t.saturating_duration_since(now))
    }

    // --------------------------------------------------------------- events
    fn process_events(&mut self, now: Instant) {
        let scale = self.win.scale;
        while let Some(ev) = win::pop() {
            match ev {
                Ev::Mouse => {} // the cursor is re-read at the top of every update
                Ev::Down(btn, x, y) => self.on_down(btn, x as f32 / scale, y as f32 / scale, now),
                Ev::Wheel(d) => self.on_wheel(d),
                Ev::HWheel(d) => self.on_hwheel(d),
                Ev::MediaChanged => self.on_media(now),
                Ev::ClipUpdate => {
                    let _ = self.clip_tx.send(ClipCmd::Read);
                }
                Ev::ClipReady => self.on_clip_ready(now),
                Ev::Tray(m) => {
                    if m == WM_LBUTTONUP {
                        self.toggle_pin();
                    } else if m == WM_RBUTTONUP {
                        self.tray_menu();
                    }
                }
                Ev::Hotkey => {
                    if !self.lau_open {
                        self.toggle_pin();
                    }
                }
                Ev::LauncherHotkey => {
                    if self.lau_open {
                        self.close_launcher(true);
                    } else {
                        self.open_launcher(now);
                    }
                }
                Ev::LauncherData => self.on_launcher_data(),
                Ev::DisplayChange => {
                    if self.win.reposition() {
                        self.cv.resize(self.win.size_px.0 as u32, self.win.size_px.1 as u32, self.win.scale);
                    }
                    self.cv.text_scale = self.win.text_scale;
                    self.dirty = true;
                }
                Ev::TaskbarCreated => self.tray.re_add(),
                Ev::Power => self.on_power(now),
                Ev::Char(c) if self.lau_open => self.on_launcher_char(c, now),
                Ev::Key(vk) if self.lau_open => self.on_launcher_key(vk, now),
                Ev::Char(c) => self.on_search_char(c),
                Ev::Key(vk) => self.on_search_key(vk),
                Ev::LostFocus => {
                    self.search_active = false;
                    // Clicking another window (or Alt+Tab) closes the launcher; a stray focus
                    // message while this window still owns the keyboard does not.
                    if self.lau_open && !self.win.is_foreground() {
                        self.close_launcher(false);
                    }
                }
                Ev::Notify => self.on_notify(now),
                Ev::Volume(pct, muted) => self.on_volume(pct, muted, now),
                Ev::Brightness(pct) => self.on_brightness(pct, now),
                Ev::Lock(vk) => self.lock_check = Some((vk, now + LOCK_SETTLE)),
                Ev::Privacy => self.on_privacy(now),
                Ev::Bluetooth => self.on_bluetooth(now),
                Ev::DragEnter => self.on_drag_enter(),
                Ev::DragLeave => {
                    self.drag_over = false;
                    self.dirty = true;
                }
                Ev::Dropped => {
                    self.drag_over = false;
                    let files = win::take_dropped();
                    self.shelf_add(files, now);
                }
            }
        }
    }

    // ---------------------------------------------------------------- shelf
    /// A file drag reached the island: show the shelf (if "Open shelf on file drag" is on).
    fn on_drag_enter(&mut self) {
        self.drag_over = true;
        if self.cfg.shelf_peek {
            self.set_tab(Tab::Shelf);
            self.expand();
        }
        self.dirty = true;
    }

    /// Put dropped files on the shelf (links, or private copies in "copies" mode).
    fn shelf_add(&mut self, paths: Vec<String>, now: Instant) {
        let t = unix_now();
        let dir = config::shelf_dir();
        let mut added = 0;
        for p in paths {
            let Some(mut item) = shelf::scan(Path::new(&p), t) else { continue };
            if self.cfg.shelf_mode == ShelfMode::Copies && !item.dir && item.size <= SHELF_COPY_MAX {
                if let Some(copy) = dir.as_deref().and_then(|d| shelf::copy_into(d, Path::new(&p)).ok()) {
                    if let Some(c) = copy.to_str() {
                        item = Item::new(c, item.size, false, t, true);
                    }
                }
                // A failed copy simply stays a link.
            }
            match self.shelf.add(item.clone()) {
                Added::New(old) => {
                    added += 1;
                    purge(old.into_iter().collect());
                }
                Added::Duplicate => purge(vec![item]), // a fresh copy of something already there
            }
        }
        if added > 0 {
            self.sounds.ui(Sound::Shelf, now);
            self.shelf_target = shelf::max_scroll(self.shelf.len()); // show the newest
            save_shelf(&self.shelf);
            if self.expanded {
                self.set_tab(Tab::Shelf);
            }
        }
        self.dirty = true;
    }

    fn shelf_remove(&mut self, i: usize) {
        if let Some(it) = self.shelf.remove(i) {
            purge(vec![it]);
            save_shelf(&self.shelf);
        }
        self.dirty = true;
    }

    fn shelf_clear(&mut self) {
        purge(self.shelf.clear());
        save_shelf(&self.shelf);
        self.shelf_target = 0.0;
        self.dirty = true;
    }

    /// Forget items whose file has disappeared, and items past their expiry.
    fn shelf_prune(&mut self) {
        let mut gone = self.shelf.take_expired(unix_now(), self.cfg.shelf_expire);
        gone.extend(self.shelf.take_missing(|i| Path::new(&i.path).exists()));
        if !gone.is_empty() {
            purge(gone);
            save_shelf(&self.shelf);
            self.dirty = true;
        }
    }

    /// A pressed shelf tile becomes a click (release in place: open the file) or a drag-out
    /// (the pointer moved with the button held: hand the file to whatever app is under it).
    fn update_tile_press(&mut self, now: Instant) {
        let Some((i, down)) = self.tile_press else { return };
        let released = !win::lmb_down();
        if !released && !shelf::drag_started(down, self.cursor) {
            return;
        }
        self.tile_press = None;
        let Some(it) = self.shelf.get(i).cloned() else { return };
        if !Path::new(&it.path).exists() {
            self.shelf_remove(i);
            return;
        }
        if released {
            self.sounds.ui(Sound::Tick, now);
            win::open_in_editor(Path::new(&it.path));
        } else {
            win::drag_out(&it.path);
            self.dirty = true;
        }
    }

    // ---------------------------------------------------------- clip search
    fn on_search_char(&mut self, c: char) {
        if !self.search_active {
            return;
        }
        // One extra line of defence beyond the OS-level length limits further up the chain.
        if self.search.chars().count() < 60 {
            self.search.push(c);
            self.scroll_target = 0.0;
            self.dirty = true;
        }
    }

    fn on_search_key(&mut self, vk: usize) {
        if !self.search_active {
            return;
        }
        if vk == VK_BACK {
            if self.search.pop().is_some() {
                self.scroll_target = 0.0;
                self.dirty = true;
            }
        } else if vk == VK_ESCAPE {
            self.search.clear();
            self.search_active = false;
            self.scroll_target = 0.0;
            self.dirty = true;
        } else if vk == VK_RETURN {
            self.search_active = false;
            self.dirty = true;
        }
    }

    fn on_down(&mut self, btn: Btn, x: f32, y: f32, now: Instant) {
        self.sounds.stop(); // any click on the island silences a ringing alarm
        if self.lau_open {
            self.on_launcher_down(btn, x, y, now);
            return;
        }
        if !self.expanded && btn == Btn::Left && self.hot_rect().contains(x, y) {
            if let Some(aumid) = self.peek_link().map(str::to_string) {
                win::open_app(&aumid);
                self.peek = None;
                self.dirty = true;
                return;
            }
        }
        if !self.expanded {
            // Click mode: the collapsed pill itself receives the click.
            if btn == Btn::Left && self.cfg.expand_on == ExpandOn::Click && self.hot_rect().contains(x, y) {
                self.expand();
            }
            return;
        }
        let hit = self.hit_at(x, y);
        if hit == Hit::None {
            return;
        }
        if hit != Hit::Search && self.search_active {
            self.search_active = false; // clicking anything else drops the search box's focus
        }
        // Tiny "squash" feedback for any press inside the pill; released by a timer, so a button
        // released outside the window cannot leave it stuck.
        self.press_s.set_target(1.0);
        self.press_until = Some(now + Duration::from_millis(110));
        // Click sound. Settings controls and the search box make their own (or no) sound.
        if btn == Btn::Left && !matches!(hit, Hit::Set(..) | Hit::Seek(_) | Hit::Search | Hit::Tile(_)) {
            self.sounds.ui(Sound::Tick, now);
        }

        match (btn, hit) {
            (Btn::Left, Hit::Tab(i)) => self.set_tab(Tab::from_index(i)),
            (Btn::Left, Hit::Pin) => self.toggle_pin(),
            (Btn::Left, Hit::Tile(i)) => self.tile_press = Some((i, (x, y))),
            (Btn::Left, Hit::TileX(i)) | (Btn::Middle, Hit::Tile(i)) => self.shelf_remove(i),
            (Btn::Left, Hit::Clear) => {
                if self.tab == Tab::Timer {
                    self.cycle_timer_mode();
                } else if self.tab == Tab::Shelf {
                    self.shelf_clear();
                } else {
                    self.clip.clear_unpinned();
                    self.scroll_target = 0.0;
                }
            }
            (Btn::Left, Hit::Search) => {
                self.search_active = true;
                self.win.focus_for_typing();
            }
            (Btn::Left, Hit::Prev) => self.media_cmd(Cmd::Prev),
            (Btn::Left, Hit::Next) => self.media_cmd(Cmd::Next),
            (Btn::Left, Hit::Play) => {
                if self.media.info.has_session {
                    // Optimistic flip so the button reacts instantly; the real state follows.
                    self.media.info.pos_ms = self.media.pos_ms(now);
                    self.media.at = now;
                    self.media.info.playing = !self.media.info.playing;
                }
                self.media_cmd(Cmd::TogglePlay);
            }
            (Btn::Left, Hit::Seek(f)) => {
                let (can_seek, dur) = (self.media.info.can_seek, self.media.info.dur_ms);
                if can_seek && dur > 0 {
                    let target = (f * dur as f32) as i64;
                    self.media_cmd(Cmd::Seek(target));
                    self.media.info.pos_ms = target;
                    self.media.at = now;
                }
            }
            (Btn::Left, Hit::Row(pos)) => {
                if let Some(&abs) = self.filtered_clip().get(pos) {
                    self.copy_row(abs, now);
                }
            }
            (Btn::Left, Hit::Set(row, sub)) => self.on_setting(row, sub as usize, now),
            (Btn::Left, Hit::Cat(i)) => self.open_settings_cat(Some(settings::Cat::from_index(i as usize))),
            (Btn::Left, Hit::Back) => self.open_settings_cat(None),
            (Btn::Left, Hit::Preset(i)) => match self.timer_mode {
                TimerMode::Countdown => {
                    self.timer.start_preset(TIMER_PRESETS[i.min(TIMER_PRESETS.len() - 1)], self.clock_ms(now));
                    self.last_timer_secs = u64::MAX;
                }
                TimerMode::Reminders => {
                    let mins = REMIND_PRESETS[i.min(REMIND_PRESETS.len() - 1)];
                    let t = self.clock_ms(now);
                    add_reminder(&mut self.reminders, t, mins);
                }
                TimerMode::Stopwatch => {}
            },
            (Btn::Left, Hit::TimerToggle) => match self.timer_mode {
                TimerMode::Countdown => {
                    self.timer.toggle(self.clock_ms(now));
                    self.last_timer_secs = u64::MAX;
                }
                TimerMode::Stopwatch => {
                    self.stopwatch.toggle(self.clock_ms(now));
                    self.last_timer_secs = u64::MAX;
                }
                TimerMode::Reminders => {}
            },
            (Btn::Left, Hit::TimerMinus) => {
                if self.timer_mode == TimerMode::Countdown {
                    self.timer.adjust(-1, self.clock_ms(now));
                }
            }
            (Btn::Left, Hit::TimerPlus) => {
                if self.timer_mode == TimerMode::Countdown {
                    self.timer.adjust(1, self.clock_ms(now));
                }
            }
            (Btn::Left, Hit::TimerReset) => match self.timer_mode {
                TimerMode::Countdown => self.timer.reset(),
                TimerMode::Stopwatch => self.stopwatch.reset(),
                TimerMode::Reminders => self.reminders.clear(),
            },
            (Btn::Right, Hit::Row(pos)) => {
                if let Some(&abs) = self.filtered_clip().get(pos) {
                    self.clip.toggle_pin(abs);
                }
            }
            (Btn::Middle, Hit::Row(pos)) => {
                if let Some(&abs) = self.filtered_clip().get(pos) {
                    self.clip.remove(abs);
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn on_wheel(&mut self, delta: i32) {
        if self.lau_open {
            if delta != 0 {
                self.launcher.scroll_by(-(delta.signum() as isize) * 2);
                self.dirty = true;
            }
            return;
        }
        if !self.expanded || delta == 0 {
            return;
        }
        let (x, y) = self.cursor;
        if !self.geo.pill.contains(x, y) {
            return;
        }
        let notches = delta as f32 / 120.0;
        if y < self.geo.content.y {
            // Over the tab strip: the wheel flips tabs.
            let next = (self.tab.index() as i32 - notches.signum() as i32).clamp(0, TAB_COUNT as i32 - 1) as usize;
            self.set_tab(Tab::from_index(next));
        } else if self.tab == Tab::Clipboard {
            let max = self.filtered_clip().len().saturating_sub(CLIP_VISIBLE_ROWS) as f32;
            self.scroll_target = (self.scroll_target - notches).clamp(0.0, max);
        } else if self.tab == Tab::Shelf {
            self.shelf_target = (self.shelf_target - notches).clamp(0.0, shelf::max_scroll(self.shelf.len()));
        } else if self.tab == Tab::Settings {
            let max = settings::Page::new(self.settings_cat, &self.cfg).max_scroll();
            self.sscroll_target = (self.sscroll_target - notches).clamp(0.0, max);
        } else if self.tab == Tab::Timer && self.timer_mode == TimerMode::Countdown {
            let now = Instant::now();
            self.timer.adjust(notches.signum() as i32, self.clock_ms(now));
            self.last_timer_secs = u64::MAX;
        }
        self.dirty = true;
    }

    /// Swipe / horizontal scroll: moves the shelf strip left or right (vertical wheel also works).
    fn on_hwheel(&mut self, delta: i32) {
        if !self.expanded || self.lau_open || delta == 0 || self.tab != Tab::Shelf {
            return;
        }
        let (x, y) = self.cursor;
        if !self.geo.pill.contains(x, y) || y < self.geo.content.y {
            return;
        }
        let notches = delta as f32 / 120.0;
        self.shelf_target = (self.shelf_target + notches).clamp(0.0, shelf::max_scroll(self.shelf.len()));
        self.dirty = true;
    }

    fn media_cmd(&self, c: Cmd) {
        let _ = self.media_tx.send(Msg::Cmd(c));
    }

    fn on_media(&mut self, now: Instant) {
        let (info, art_update) = {
            let mut g = self.media_shared.lock().unwrap_or_else(|e| e.into_inner());
            (g.info.clone(), g.art_update.take())
        };
        let prev_track = self.media.info.track_id;
        self.media.info = info;
        self.media.at = now;
        if let Some(update) = art_update {
            match update {
                Some(a) => {
                    self.media.art = pixmap_from_rgba(a.rgba, a.side, a.side);
                    self.media.accent = Some(a.accent);
                }
                None => {
                    self.media.art = None;
                    self.media.accent = None;
                }
            }
        }
        let m = &self.media.info;
        if self.cfg.auto_peek && m.has_session && m.playing && m.track_id != prev_track && !m.title.is_empty() {
            let (l1, l2) = (m.title.clone(), if m.artist.is_empty() { m.app.clone() } else { m.artist.clone() });
            self.start_peek(PeekInfo::new(PeekKind::Track, l1, l2), PEEK_MS, now);
        }
        self.dirty = true;
    }

    fn on_clip_ready(&mut self, now: Instant) {
        // The first read after launch only seeds the history with what is already on the
        // clipboard; announcing that as "Copied" would be wrong.
        let seeding = now.saturating_duration_since(self.start) < Duration::from_secs(2);
        while let Ok(item) = self.clip_rx.try_recv() {
            let changed = match item {
                ClipItem::Text(t) => self.clip.push(&t),
                ClipItem::Files(paths) => self.clip.push_files(&paths),
                ClipItem::Image(img) => self.clip.push_image(img),
            };
            if changed {
                if !seeding {
                    self.event_sound(sev::COPY, Sound::Copy, true, now);
                    if self.cfg.auto_peek {
                        if let Some(e) = self.clip.newest() {
                            let info = peek_for_entry(e);
                            self.start_peek(info, PEEK_MS, now);
                        }
                    }
                }
                self.dirty = true;
            }
        }
        if self.lau_open {
            self.refresh_launcher(true); // history indices moved
        }
    }

    /// Put history row `i` back on the clipboard and move it to the front.
    fn copy_row(&mut self, i: usize, now: Instant) {
        let Some(e) = self.clip.get(i) else { return };
        let cmd = match &e.image {
            Some(img) => ClipCmd::WriteImage(img.clone()),
            None => ClipCmd::Write(e.text.clone()),
        };
        let _ = self.clip_tx.send(cmd);
        let idx = self.clip.bump(i);
        self.flash = Some((idx, now));
    }

    // ------------------------------------------------------------- settings
    fn on_setting(&mut self, row: usize, sub: usize, now: Instant) {
        // `row` is a position on the page that is open, not an index into all rows.
        let page = settings::Page::new(self.settings_cat, &self.cfg);
        let Some(&id) = page.rows.as_slice().get(row) else {
            return;
        };
        let old = self.cfg.clone();
        match settings::apply(&mut self.cfg, self.autostart, id, sub) {
            Action::Nothing => {}
            Action::Changed => {
                self.apply_config(&old); // also rebuilds the sounds when a sound setting changed
                config::save(&self.cfg);
                self.saved_at = Some(now);
                self.setting_sound(id, sub, now);
            }
            Action::Autostart(on) => {
                win::set_autostart(on);
                self.autostart = win::autostart_enabled();
                self.sounds.ui(Sound::Tick, now);
            }
            Action::OpenConfig => {
                config::save(&self.cfg); // the file then shows exactly what the UI shows
                if let Some(p) = config::ensure_template() {
                    win::open_in_editor(&p);
                }
            }
            Action::OpenSounds => {
                if let Some(p) = sound::prepare_folder() {
                    win::open_in_editor(&p);
                }
            }
            Action::Reload => self.reload_config(),
        }
        self.dirty = true;
    }

    /// Audible feedback for a changed setting: settings that are about sound let you hear the
    /// result, everything else gives the normal click.
    fn setting_sound(&mut self, id: settings::Id, sub: usize, now: Instant) {
        use settings::Id;
        match id {
            Id::SoundsOn | Id::SoundVolume | Id::SoundPack => self.sounds.preview(Sound::Notify, now),
            Id::AlarmTone => self.sounds.preview_alarm(now),
            Id::EventSounds => {
                if let Some(&(bit, s)) = sound::EVENT_SOUNDS.get(sub) {
                    self.sounds.event(bit, s, now); // plays only when the chip is now on
                }
            }
            _ => self.sounds.ui(Sound::Tick, now),
        }
    }

    /// Make the running app match `self.cfg`; `old` is what was in effect before.
    fn apply_config(&mut self, old: &Config) {
        let c = &self.cfg;
        self.clip.set_cap(c.history_size);
        self.clip.set_budget(c.image_budget_mb as usize * 1024 * 1024);
        self.clip_flags.images.store(c.clip_images, std::sync::atomic::Ordering::Relaxed);
        self.clip_flags.privacy.store(c.privacy_filter, std::sync::atomic::Ordering::Relaxed);
        if c.style != old.style {
            self.geo = layout::geo(c.style);
        }
        if c.hotkey != old.hotkey {
            self.win.register_hotkey(c.hotkey);
        }
        if c.lock_peek != old.lock_peek {
            self.win.watch_lock_keys(c.lock_peek);
        }
        if c.album_art != old.album_art {
            let _ = self.media_tx.send(Msg::SetArt(c.album_art));
            if !c.album_art {
                self.media.art = None;
                self.media.accent = None;
            } else {
                let _ = self.media_tx.send(Msg::Refresh);
            }
        }
        if sound::config_differs(old, c) {
            self.sounds.rebuild(c);
        }
        if c.notifications != old.notifications {
            let _ = self.notify_tx.send(notify::Msg::Enable(c.notifications));
            self.notify_hint_shown = false;
            if c.notifications {
                self.on_notify(Instant::now()); // access may already be known to be blocked
            }
        }
        self.update_game_workers();
        // Keep the Settings page inside its range if the history shrank, etc.
        self.scroll_target = self.scroll_target.min(self.clip.len().saturating_sub(VISIBLE_ROWS) as f32);
        self.trimmed = false;
        self.dirty = true;
    }

    // ---------------------------------------------------------------- power
    fn on_power(&mut self, now: Instant) {
        let ev = self.power.update(sys::power_now());
        if !self.cfg.power_alerts {
            return;
        }
        let pct_text = |p: Option<u8>| p.map_or(String::new(), |v| format!("{v}%"));
        let level = |p: Option<u8>| p.map(|v| v as f32 / 100.0);
        let (icon, l1, l2, lvl) = match ev {
            Some(PowerEvent::Plugged(p)) => (PowerIcon::Plugged, "Charger connected".to_string(), pct_text(p), level(p)),
            Some(PowerEvent::Unplugged(p)) => (PowerIcon::Unplugged, "On battery".to_string(), pct_text(p), level(p)),
            Some(PowerEvent::Low(p)) => (PowerIcon::Low, "Battery low".to_string(), format!("{p}% left"), level(Some(p))),
            Some(PowerEvent::Critical(p)) => {
                (PowerIcon::Low, "Battery critical".to_string(), format!("{p}% \u{b7} plug in now"), level(Some(p)))
            }
            Some(PowerEvent::Full) => (PowerIcon::Full, "Fully charged".to_string(), "100%".to_string(), Some(1.0)),
            None => return,
        };
        let mut info = PeekInfo::new(PeekKind::Power(icon), l1, l2);
        info.level = lvl;
        self.event_sound(sev::POWER, Sound::Power, false, now);
        self.start_peek(info, PEEK_MS, now);
        if self.expanded && self.tab == Tab::System {
            self.sample_now(); // refresh the battery ring right away
        }
    }

    fn tray_menu(&mut self) {
        let autostart = win::autostart_enabled();
        let launcher_label = match self.cfg.launcher_hotkey {
            Some(h) => format!("Launcher  ({})", h.render()),
            None => "Launcher".to_string(),
        };
        let items = [
            (1usize, "Pin open  (Ctrl+Alt+N)", self.pinned),
            (8, launcher_label.as_str(), false),
            (6, "Open settings", false),
            (2, "Start with Windows", autostart),
            (0, "", false),
            (3, "Reload config", false),
            (4, "Open config file", false),
            (7, "Open sounds folder", false),
            (0, "", false),
            (5, "Quit", false),
        ];
        match win::popup_menu(self.win.hwnd, &items) {
            1 => self.toggle_pin(),
            2 => {
                win::set_autostart(!autostart);
                self.autostart = win::autostart_enabled();
            }
            3 => self.reload_config(),
            4 => {
                if let Some(p) = config::ensure_template() {
                    win::open_in_editor(&p);
                }
            }
            7 => {
                if let Some(p) = sound::prepare_folder() {
                    win::open_in_editor(&p);
                }
            }
            5 => unsafe { PostQuitMessage(0) },
            8 => self.open_launcher(Instant::now()),
            6 => {
                self.set_tab(Tab::Settings);
                if !self.pinned {
                    self.toggle_pin();
                }
            }
            _ => {}
        }
    }

    fn reload_config(&mut self) {
        let old = std::mem::replace(&mut self.cfg, config::load());
        self.apply_config(&old);
        self.sounds.rebuild(&self.cfg); // also picks up .wav files added or removed meanwhile
        self.win.register_hotkey(self.cfg.hotkey);
        if !self.win.register_launcher_hotkey(self.cfg.launcher_hotkey) {
            self.launcher_hotkey_taken(Instant::now());
        }
        if self.cfg.launcher_hotkey.is_none() {
            self.close_launcher(true);
        }
    }

    // ------------------------------------------------------------- launcher
    fn launcher_hotkey_taken(&mut self, now: Instant) {
        let name = self.cfg.launcher_hotkey.map_or_else(String::new, |h| h.render());
        let info = PeekInfo::new(
            PeekKind::Notification,
            "Launcher hotkey unavailable".to_string(),
            format!("{name} is taken \u{b7} see config.ini"),
        );
        self.start_peek(info, PEEK_MS * 2, now);
    }

    /// Spring the pill out into the search panel and give it the keyboard.
    fn open_launcher(&mut self, now: Instant) {
        if self.lau_open || !self.win.is_visible() || self.game_bar || self.cfg.launcher_hotkey.is_none() {
            return;
        }
        self.sounds.stop();
        self.sounds.ui(Sound::Open, now);
        self.search_active = false;
        self.peek = None;
        self.hover_since = None;
        self.leave_since = None;
        self.hover = Hit::None;
        self.launcher.reset();
        self.lau_files.clear();
        self.lau_query_due = None;
        self.lau_gen += 1;
        self.lau_cursor = self.cursor;
        // The window is only as tall as the island needs; the panel needs more room.
        if self.win.set_logical_height(launcher::WIN_H_OPEN) {
            self.cv.resize(self.win.size_px.0 as u32, self.win.size_px.1 as u32, self.win.scale);
        }
        self.lau_tall = true;
        self.lau_open = true;
        // Apps come from a Start Menu scan on the index worker (only when the list is stale).
        let tx = win::spawn_index_worker(self.win.hwnd, self.lau_shared.clone());
        if self.lau_scanned.map_or(true, |t| now.saturating_duration_since(t) > APPS_STALE) {
            let _ = tx.send(win::IndexReq::Scan);
            self.lau_scanned = Some(now);
        }
        self.lau_tx = Some(tx);
        self.lau_prev = self.win.take_focus();
        self.lau_focus_check = Some(now + FOCUS_CHECK);
        self.trimmed = false;
        self.refresh_launcher(false);
        self.dirty = true;
    }

    /// Spring back into the pill. `restore_focus`: hand the keyboard back to the window that had
    /// it (not wanted after the user clicked another window, which has the keyboard already).
    fn close_launcher(&mut self, restore_focus: bool) {
        if !self.lau_open {
            return;
        }
        self.lau_open = false;
        self.lau_tx = None; // ends the index worker: nothing runs while the launcher is closed
        self.lau_query_due = None;
        self.lau_focus_check = None;
        self.lau_files = Vec::new();
        self.sounds.ui(Sound::Close, Instant::now());
        if restore_focus {
            win::restore_focus(self.lau_prev);
        }
        self.lau_prev = 0;
        self.trimmed = false;
        self.dirty = true;
    }

    /// The panel has folded back into the pill: shrink the window again and drop the results.
    fn finish_launcher_close(&mut self) {
        self.lau_tall = false;
        self.launcher.reset();
        if self.win.set_logical_height(layout::WIN_H) {
            self.cv.resize(self.win.size_px.0 as u32, self.win.size_px.1 as u32, self.win.scale);
        }
        self.trimmed = false;
        self.dirty = true;
    }

    /// Rebuild the rows from the query and what the index has delivered so far. `keep`: the query
    /// did not change (late results), so a selection the user made stays.
    fn refresh_launcher(&mut self, keep: bool) {
        let q = self.launcher.query().to_string();
        let clips: Vec<(usize, String)> = match launcher::parse_query(&q) {
            launcher::Query::Search(t) => self
                .clip
                .filter(t)
                .into_iter()
                .take(launcher::MAX_CLIPS)
                .filter_map(|i| self.clip.get(i).map(|e| (i, single_line(&e.preview, 90))))
                .collect(),
            launcher::Query::Command(_) => Vec::new(),
        };
        let items = launcher::build_items(&q, &launcher::Sources { apps: &self.lau_apps, files: &self.lau_files, clips: &clips });
        self.launcher.set_items(items, keep);
        self.dirty = true;
    }

    fn on_launcher_query_changed(&mut self, now: Instant) {
        self.lau_gen += 1; // answers for the older text are stale
        let wants_files = match launcher::parse_query(self.launcher.query()) {
            launcher::Query::Search(t) => launcher::files_sql(t, 1).is_some(),
            launcher::Query::Command(_) => false,
        };
        if wants_files {
            self.lau_query_due = Some(now + FILE_DEBOUNCE);
        } else {
            self.lau_query_due = None;
            self.lau_files.clear();
        }
        self.refresh_launcher(false);
    }

    fn on_launcher_char(&mut self, c: char, now: Instant) {
        if self.launcher.push_char(c) {
            self.on_launcher_query_changed(now);
        }
    }

    fn on_launcher_key(&mut self, vk: usize, now: Instant) {
        match vk {
            VK_ESCAPE => self.close_launcher(true),
            VK_RETURN => self.run_selected(now),
            VK_BACK => {
                if self.launcher.backspace() {
                    self.on_launcher_query_changed(now);
                }
            }
            VK_DOWN | VK_TAB => self.launcher.move_selection(1),
            VK_UP => self.launcher.move_selection(-1),
            VK_NEXT => self.launcher.page_selection(1),
            VK_PRIOR => self.launcher.page_selection(-1),
            VK_HOME => self.launcher.select_edge(false),
            VK_END => self.launcher.select_edge(true),
            _ => {}
        }
        self.dirty = true;
    }

    fn on_launcher_down(&mut self, btn: Btn, x: f32, y: f32, now: Instant) {
        if btn != Btn::Left {
            return;
        }
        let mt = layout::margin_top(self.cfg.style);
        if let Some(i) = self.launcher.item_at(mt, x, y) {
            self.launcher.select(i);
            if let Some(item) = self.launcher.items().get(i).cloned() {
                self.run_action(item.action, now);
            }
            return;
        }
        // A click that lands in the window but beside the panel closes it.
        let panel = layout::pill_rect(self.cfg.style, launcher::PANEL_W, self.launcher.height());
        if !panel.contains(x, y) {
            self.close_launcher(true);
        }
    }

    /// A moving pointer selects the row under it; a still one leaves the keyboard selection alone.
    fn update_launcher_hover(&mut self) {
        let (cx, cy) = self.cursor;
        if (cx, cy) == self.lau_cursor {
            return;
        }
        self.lau_cursor = (cx, cy);
        let mt = layout::margin_top(self.cfg.style);
        if let Some(i) = self.launcher.item_at(mt, cx, cy) {
            if i != self.launcher.selected_index() {
                self.launcher.select(i);
                self.dirty = true;
            }
        }
    }

    fn run_selected(&mut self, now: Instant) {
        if let Some(item) = self.launcher.selected().cloned() {
            self.run_action(item.action, now);
        }
    }

    fn run_action(&mut self, action: launcher::Action, now: Instant) {
        use launcher::Action as A;
        match action {
            A::Nothing => {}
            // The keyboard goes back first: the launched window then takes it from there.
            A::Launch(path) | A::Open(path) => {
                self.close_launcher(true);
                win::open_in_editor(Path::new(&path));
            }
            A::Web(url) => {
                self.close_launcher(true);
                win::open_url(&url);
            }
            A::Paste(i) => {
                self.close_launcher(true);
                self.paste_row(i, now);
            }
            A::Run(cmd) => {
                self.close_launcher(true);
                self.run_command(cmd, now);
            }
        }
    }

    /// Put history row `i` on the clipboard and type Ctrl+V into the window that had the keyboard.
    /// The write happens on the clipboard worker, so Ctrl+V waits until the clipboard changed.
    fn paste_row(&mut self, i: usize, now: Instant) {
        let Some(e) = self.clip.get(i) else { return };
        let cmd = match &e.image {
            Some(img) => ClipCmd::WriteImage(img.clone()),
            None => ClipCmd::Write(e.text.clone()),
        };
        let seq0 = win::clipboard_seq();
        let _ = self.clip_tx.send(cmd);
        self.clip.bump(i);
        self.paste = Some(PasteJob { seq0, started: now, next: now + PASTE_MIN });
    }

    fn run_command(&mut self, cmd: launcher::Command, now: Instant) {
        use launcher::Command as C;
        match cmd {
            C::Timer(secs) => {
                self.timer_mode = TimerMode::Countdown;
                let t = self.clock_ms(now);
                self.timer.start_secs(secs, t);
                self.last_timer_secs = u64::MAX;
                let info = PeekInfo::new(PeekKind::Timer, "Timer started".to_string(), launcher::fmt_duration(secs));
                self.start_peek(info, PEEK_MS, now);
            }
            C::Settings => {
                self.set_tab(Tab::Settings);
                if !self.pinned {
                    self.toggle_pin();
                } else {
                    self.expand();
                }
            }
            C::ClearClipboard => {
                self.clip.clear_unpinned();
                self.scroll_target = 0.0;
                let _ = self.clip_tx.send(ClipCmd::Clear);
                let info = PeekInfo::new(PeekKind::Clip, "Clipboard cleared".to_string(), "history and clipboard".to_string());
                self.start_peek(info, PEEK_MS, now);
            }
        }
        self.dirty = true;
    }

    /// The worker posted new data: a Start Menu scan and / or file hits.
    fn on_launcher_data(&mut self) {
        let (apps, files) = {
            let mut sh = self.lau_shared.lock().unwrap_or_else(|e| e.into_inner());
            (sh.apps.take(), sh.files.take())
        };
        let mut changed = false;
        if let Some(a) = apps {
            self.lau_apps = a;
            changed = true;
        }
        if let Some((gen, hits)) = files {
            if self.lau_open && gen == self.lau_gen {
                self.lau_files = hits;
                changed = true;
            }
        }
        if changed && self.lau_open {
            self.refresh_launcher(true);
        }
    }

    /// Debounced file query, focus check and the pending paste.
    fn update_launcher_timers(&mut self, now: Instant) {
        if let Some(t) = self.lau_query_due {
            if now >= t {
                self.lau_query_due = None;
                if let (Some(tx), launcher::Query::Search(text)) = (&self.lau_tx, launcher::parse_query(self.launcher.query())) {
                    let _ = tx.send(win::IndexReq::Files(self.lau_gen, text.to_string()));
                }
            }
        }
        if let Some(t) = self.lau_focus_check {
            if now >= t {
                self.lau_focus_check = None;
                // The keyboard never arrived (another app holds the foreground lock): do not
                // leave a panel that cannot be typed into on screen.
                if self.lau_open && !self.win.is_foreground() {
                    self.close_launcher(false);
                }
            }
        }
        if let Some(job) = self.paste {
            if now >= job.next {
                let waited = now.saturating_duration_since(job.started);
                if win::clipboard_seq() != job.seq0 && !self.win.is_foreground() {
                    win::send_ctrl_v();
                    self.paste = None;
                } else if waited > PASTE_GIVE_UP {
                    self.paste = None; // the write never landed: pasting would paste the old clipboard
                } else {
                    self.paste = Some(PasteJob { next: now + PASTE_POLL, ..job });
                }
            }
        }
    }

    // --------------------------------------------------------------- render
    fn render(&mut self, now: Instant) {
        let press = self.press_s.pos;
        let w = (self.sw.pos * (1.0 - 0.012 * press)).max(40.0);
        let h = (self.sh.pos * (1.0 - 0.020 * press)).max(20.0);
        let pill = layout::pill_rect(self.cfg.style, w, h);
        let mut t_open = clamp01((self.sh.pos - COLLAPSED.1) / (EXPANDED.1 - COLLAPSED.1));
        let lau_mix = clamp01(self.lau_s.pos);
        if self.lau_tall {
            t_open = t_open.max(lau_mix); // the notch ears and the shadow follow the launcher too
        }
        let flash = self
            .flash
            .map(|(i, t0)| (i, clamp01(1.0 - now.saturating_duration_since(t0).as_secs_f32() / FLASH_SECS)));
        let accent = self.cfg.accent.or(self.media.accent).unwrap_or(DEFAULT_ACCENT);

        let scene = Scene {
            cfg: &self.cfg,
            geo: &self.geo,
            pill,
            t_open,
            peek_mix: clamp01(self.peek_s.pos),
            tab_pos: self.tab_s.pos,
            hover: self.hover,
            pinned: self.pinned,
            now: now.saturating_duration_since(self.start).as_secs_f32(),
            media: &self.media,
            media_pos_ms: self.media.pos_ms(now),
            clip: &self.clip,
            scroll: self.scroll_s.pos,
            sscroll: self.sscroll_s.pos,
            scat: self.settings_cat,
            autostart: self.autostart,
            saved: self.saved_at.map_or(0.0, |t0| {
                let e = now.saturating_duration_since(t0).as_secs_f32();
                clamp01(1.0 - (e - SAVED_HOLD) / SAVED_FADE)
            }),
            timer: self.timer_view(now),
            flash,
            gauges: [self.gauge[0].pos, self.gauge[1].pos, self.gauge[2].pos],
            stats: &self.sampler.stats,
            accent,
            peek: self.peek.as_ref().map(|(p, _)| p),
            search: &self.search,
            search_active: self.search_active,
            game_bar: self.game_bar,
            frames: self.frames,
            fps_state: self.fps.state,
            ping_ms: self.pinger.ms(),
            mic_on: self.cfg.privacy_dot && self.in_use.mic.is_some(),
            cam_on: self.cfg.privacy_dot && self.in_use.cam.is_some(),
            shelf: &self.shelf,
            shelf_scroll: self.shelf_s.pos,
            unix_now: unix_now(),
            drag_over: self.drag_over,
            launcher: (self.lau_tall && lau_mix > 0.001).then_some(LauncherScene { state: &self.launcher, mix: lau_mix }),
        };
        self.marquee = ui::draw(&mut self.cv, &scene);
        self.win.present(self.cv.pm.data());
        self.last_render = now;
        self.dirty = false;
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Delete the private copies behind removed shelf items (links are never touched).
fn purge(items: Vec<Item>) {
    if let Some(dir) = config::shelf_dir() {
        for it in &items {
            shelf::remove_owned(it, &dir);
        }
    }
}

/// The shelf as it was left, minus what expired or vanished meanwhile.
fn load_shelf(cfg: &Config) -> Shelf {
    let mut s = config::shelf_list()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| shelf::from_text(&t))
        .unwrap_or_default();
    if cfg.shelf_expire == ShelfExpire::OnQuit {
        purge(s.clear()); // a crash skipped the clean-up at quit
    } else {
        purge(s.take_expired(unix_now(), cfg.shelf_expire));
        purge(s.take_missing(|i| Path::new(&i.path).exists()));
    }
    save_shelf(&s);
    s
}

fn save_shelf(s: &Shelf) {
    let Some(p) = config::shelf_list() else { return };
    if s.is_empty() {
        let _ = std::fs::remove_file(&p);
        return;
    }
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("txt.tmp");
    if std::fs::write(&tmp, shelf::to_text(s)).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// The "Copied ..." peek for a freshly added clipboard entry.
fn peek_for_entry(e: &Entry) -> PeekInfo {
    let mut info = match e.kind {
        Kind::Text => PeekInfo::new(PeekKind::Clip, "Copied".to_string(), single_line(&e.text, 80)),
        Kind::Link(_) => PeekInfo::new(PeekKind::Clip, "Copied link".to_string(), single_line(&e.preview, 80)),
        Kind::Color((r, g, b)) => {
            let mut i = PeekInfo::new(PeekKind::Clip, "Copied colour".to_string(), format!("#{r:02X}{g:02X}{b:02X}"));
            i.color = Some((r, g, b));
            i
        }
        Kind::Files(n) => {
            let title = if n == 1 { "Copied file".to_string() } else { format!("Copied {n} files") };
            PeekInfo::new(PeekKind::Clip, title, single_line(&e.preview, 80))
        }
        Kind::Image => {
            let (line2, thumb) = match &e.image {
                Some(img) => (
                    format!("{}\u{d7}{} \u{b7} {}", img.w, img.h, fmt_bytes(img.raw_len)),
                    pixmap_from_rgba(img.thumb.clone(), img.thumb_w, img.thumb_h),
                ),
                None => (String::new(), None),
            };
            let mut i = PeekInfo::new(PeekKind::Clip, "Copied image".to_string(), line2);
            i.thumb = thumb;
            i
        }
    };
    if info.line2.is_empty() {
        info.line2 = " ".to_string();
    }
    info
}
