//! Tiny `key = value` config file: `%APPDATA%\NotchIsland\config.ini`.
//! Missing file or unknown keys are fine; every value is clamped to a sane range.

use crate::launcher::Hotkey;
use crate::layout::{Style, Tab};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpandOn {
    Hover,
    Click,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullscreenMode {
    /// Hide the island entirely (previous, still-default behaviour).
    Hide,
    /// Shrink to a small always-click-through bar showing live CPU/GPU/RAM.
    GameBar,
}

/// Game-bar readouts, stored as a bit set in `Config::game_items`.
pub mod gb {
    pub const FPS: u16 = 1 << 0;
    pub const LOW1: u16 = 1 << 1;
    pub const LOW01: u16 = 1 << 2;
    pub const FRAMETIME: u16 = 1 << 3;
    pub const CPU: u16 = 1 << 4;
    pub const GPU: u16 = 1 << 5;
    pub const RAM: u16 = 1 << 6;
    pub const PING: u16 = 1 << 7;
    pub const NET: u16 = 1 << 8;
    /// Readouts that need the present-event (ETW) frame tracker.
    pub const FRAMES: u16 = FPS | LOW1 | LOW01 | FRAMETIME;
    pub const DEFAULT: u16 = FPS | LOW1 | CPU | GPU | RAM;
    /// Config-file names, in display order.
    pub const NAMES: [(&str, u16); 9] = [
        ("fps", FPS),
        ("low1", LOW1),
        ("low01", LOW01),
        ("frametime", FRAMETIME),
        ("cpu", CPU),
        ("gpu", GPU),
        ("ram", RAM),
        ("ping", PING),
        ("net", NET),
    ];

    pub fn parse(v: &str) -> u16 {
        v.split([',', ' ', ';'])
            .filter_map(|t| NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(t.trim())).map(|(_, b)| *b))
            .fold(0, |a, b| a | b)
    }

    pub fn render(bits: u16) -> String {
        let v: Vec<&str> = NAMES.iter().filter(|(_, b)| bits & b != 0).map(|(n, _)| *n).collect();
        if v.is_empty() {
            "none".into()
        } else {
            v.join(",")
        }
    }
}

/// Do-not-disturb: mutes the informational peeks (track, clipboard, notification, Bluetooth,
/// mic / camera). Volume, lock-key, timer and battery peeks are direct feedback and stay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dnd {
    Off,
    On,
    /// Only while a full-screen app or game is running.
    Games,
}

/// Character of the generated (built-in) sounds. Your own `.wav` files in the sounds folder
/// override the generated ones whatever the pack is - see `sound.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundPack {
    /// Round sine tones.
    Soft,
    /// Brighter, glassy triangle tones.
    Glass,
    /// Chunky 8-bit square tones.
    Retro,
}

/// Which alarm plays when the timer ends (and, once, for a reminder).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlarmTone {
    Off,
    Chime,
    Beep,
    Bell,
}

/// How often the timer alarm repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlarmRepeat {
    Once,
    Three,
    /// Repeats for up to 30 s, or until you click / open the island.
    Loop,
}

/// What the Shelf stores for a dropped file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShelfMode {
    /// Only the path: costs no disk space, but the original must stay where it is.
    Links,
    /// A private copy in `%APPDATA%\NotchIsland\shelf` (files only; folders stay links).
    Copies,
}

/// When shelf items disappear by themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShelfExpire {
    Never,
    Hour,
    Day,
    /// The shelf is emptied when the island quits (and at the next start, after a crash).
    OnQuit,
}

/// Event sounds, stored as a bit set in `Config::sound_events`.
pub mod sev {
    pub const NOTIFY: u8 = 1 << 0;
    pub const POWER: u8 = 1 << 1;
    pub const COPY: u8 = 1 << 2;
    pub const BLUETOOTH: u8 = 1 << 3;
    pub const ALL: u8 = NOTIFY | POWER | COPY | BLUETOOTH;
    /// Config-file names, in display order.
    pub const NAMES: [(&str, u8); 4] =
        [("notify", NOTIFY), ("power", POWER), ("copy", COPY), ("bluetooth", BLUETOOTH)];

    pub fn parse(v: &str) -> u8 {
        v.split([',', ' ', ';'])
            .filter_map(|t| NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(t.trim())).map(|(_, b)| *b))
            .fold(0, |a, b| a | b)
    }

    pub fn render(bits: u8) -> String {
        let v: Vec<&str> = NAMES.iter().filter(|(_, b)| bits & b != 0).map(|(n, _)| *n).collect();
        if v.is_empty() {
            "none".into()
        } else {
            v.join(",")
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub expand_on: ExpandOn,
    pub style: Style,
    pub start_tab: Tab,
    pub hover_delay_ms: u32,
    pub collapse_delay_ms: u32,
    pub history_size: usize,
    pub album_art: bool,
    pub equalizer: bool,
    pub auto_peek: bool,
    pub privacy_filter: bool,
    pub hotkey: bool,
    pub hide_fullscreen: bool,
    pub fps_cap: u32,
    /// `None` = derive from album art.
    pub accent: Option<(u8, u8, u8)>,
    /// Keep images from the clipboard (stored compressed, bounded by `image_budget_mb`).
    pub clip_images: bool,
    /// Memory budget for clipboard images, in MiB (compressed size).
    pub image_budget_mb: u32,
    /// Peek when the charger is plugged / unplugged and when the battery runs low.
    pub power_alerts: bool,
    /// Master switch for every sound.
    pub sounds: bool,
    /// Volume of the island's own sounds, 0-100.
    pub sound_volume: u32,
    pub sound_pack: SoundPack,
    /// Small clicks when you use the island (tabs, buttons, settings) and open / close sounds.
    pub ui_sounds: bool,
    /// Which events make a sound (`sev::*` bits).
    pub sound_events: u8,
    pub alarm_tone: AlarmTone,
    pub alarm_repeat: AlarmRepeat,
    /// Peek on new Windows toast notifications. Requires notification-listener access, which is
    /// commonly denied to an unpackaged .exe - see the README.
    pub notifications: bool,
    /// What happens to the island while a full-screen app/game/presentation owns the screen.
    pub fullscreen_mode: FullscreenMode,
    /// Live upload / download speed on the System tab (Performance setting).
    pub net_speed: bool,
    /// Which readouts the game bar shows (`gb::*` bits).
    pub game_items: u16,
    /// Host pinged once a second while the game bar shows ping.
    pub ping_host: String,
    /// Peek with a level bar when the master volume changes.
    pub volume_peek: bool,
    /// Peek with a level bar when the (laptop) screen brightness changes.
    pub brightness_peek: bool,
    /// Peek when Caps Lock / Num Lock is switched.
    pub lock_peek: bool,
    /// Peek when a Bluetooth device connects or disconnects.
    pub bt_peek: bool,
    /// Coloured dot while an app uses the microphone (orange) or camera (green).
    pub privacy_dot: bool,
    pub dnd: Dnd,
    /// Open the Shelf when you drag a file towards the island.
    pub shelf_peek: bool,
    pub shelf_mode: ShelfMode,
    pub shelf_expire: ShelfExpire,
    /// Global hotkey that toggles the launcher; `None` = launcher off.
    pub launcher_hotkey: Option<Hotkey>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            expand_on: ExpandOn::Hover,
            style: Style::Notch,
            start_tab: Tab::Media,
            hover_delay_ms: 80,
            collapse_delay_ms: 450,
            history_size: 30,
            album_art: true,
            equalizer: true,
            auto_peek: true,
            privacy_filter: true,
            hotkey: true,
            hide_fullscreen: true,
            fps_cap: 60,
            accent: None,
            clip_images: true,
            image_budget_mb: 64,
            power_alerts: true,
            sounds: true,
            sound_volume: 60,
            sound_pack: SoundPack::Soft,
            ui_sounds: true,
            sound_events: sev::ALL,
            alarm_tone: AlarmTone::Chime,
            alarm_repeat: AlarmRepeat::Three,
            notifications: false,
            fullscreen_mode: FullscreenMode::Hide,
            net_speed: true,
            game_items: gb::DEFAULT,
            ping_host: "1.1.1.1".into(),
            volume_peek: true,
            brightness_peek: true,
            lock_peek: true,
            bt_peek: true,
            privacy_dot: true,
            dnd: Dnd::Off,
            shelf_peek: true,
            shelf_mode: ShelfMode::Links,
            shelf_expire: ShelfExpire::Day,
            launcher_hotkey: Some(Hotkey::DEFAULT),
        }
    }
}

fn truthy(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn parse_hex(v: &str) -> Option<(u8, u8, u8)> {
    let h = v.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some((p(0)?, p(2)?, p(4)?))
}

pub fn parse(text: &str) -> Config {
    let mut c = Config::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "expand_on" => {
                c.expand_on = if v.eq_ignore_ascii_case("click") { ExpandOn::Click } else { ExpandOn::Hover }
            }
            "style" => {
                c.style = if v.eq_ignore_ascii_case("island") { Style::Island } else { Style::Notch }
            }
            "start_tab" => {
                if let Some(t) = Tab::parse(v) {
                    c.start_tab = t;
                }
            }
            "hover_delay_ms" => c.hover_delay_ms = v.parse::<u32>().unwrap_or(c.hover_delay_ms).min(2000),
            "collapse_delay_ms" => {
                c.collapse_delay_ms = v.parse::<u32>().unwrap_or(c.collapse_delay_ms).clamp(100, 5000)
            }
            "history_size" => c.history_size = v.parse::<usize>().unwrap_or(c.history_size).clamp(5, 200),
            "album_art" => c.album_art = truthy(v),
            "equalizer" => c.equalizer = truthy(v),
            "auto_peek" => c.auto_peek = truthy(v),
            "privacy_filter" => c.privacy_filter = truthy(v),
            "hotkey" => c.hotkey = truthy(v),
            "hide_fullscreen" => c.hide_fullscreen = truthy(v),
            "fps_cap" => c.fps_cap = v.parse::<u32>().unwrap_or(c.fps_cap).clamp(15, 240),
            "accent" => c.accent = if v.eq_ignore_ascii_case("auto") { None } else { parse_hex(v) },
            "clip_images" => c.clip_images = truthy(v),
            "image_budget_mb" => c.image_budget_mb = v.parse::<u32>().unwrap_or(c.image_budget_mb).clamp(8, 512),
            "power_alerts" => c.power_alerts = truthy(v),
            // Old key from before the Sounds page: "0" silences the timer alarm.
            "timer_sound" => {
                if !truthy(v) {
                    c.alarm_tone = AlarmTone::Off;
                }
            }
            "sounds" => c.sounds = truthy(v),
            "sound_volume" => c.sound_volume = v.parse::<u32>().unwrap_or(c.sound_volume).min(100),
            "sound_pack" => {
                c.sound_pack = match v.to_ascii_lowercase().as_str() {
                    "glass" => SoundPack::Glass,
                    "retro" => SoundPack::Retro,
                    _ => SoundPack::Soft,
                }
            }
            "ui_sounds" => c.ui_sounds = truthy(v),
            "sound_events" => c.sound_events = sev::parse(v),
            "alarm_tone" => {
                c.alarm_tone = match v.to_ascii_lowercase().as_str() {
                    "off" | "none" | "0" => AlarmTone::Off,
                    "beep" => AlarmTone::Beep,
                    "bell" => AlarmTone::Bell,
                    _ => AlarmTone::Chime,
                }
            }
            "alarm_repeat" => {
                c.alarm_repeat = match v.to_ascii_lowercase().as_str() {
                    "once" | "1" => AlarmRepeat::Once,
                    "loop" | "until_clicked" => AlarmRepeat::Loop,
                    _ => AlarmRepeat::Three,
                }
            }
            "notifications" => c.notifications = truthy(v),
            "fullscreen_mode" => {
                c.fullscreen_mode = if v.eq_ignore_ascii_case("gamebar") || v.eq_ignore_ascii_case("game_bar") {
                    FullscreenMode::GameBar
                } else {
                    FullscreenMode::Hide
                }
            }
            "net_speed" => c.net_speed = truthy(v),
            "volume_peek" => c.volume_peek = truthy(v),
            "brightness_peek" => c.brightness_peek = truthy(v),
            "lock_peek" => c.lock_peek = truthy(v),
            "bt_peek" => c.bt_peek = truthy(v),
            "privacy_dot" => c.privacy_dot = truthy(v),
            "dnd" => {
                c.dnd = match v.to_ascii_lowercase().as_str() {
                    "on" | "1" | "true" | "yes" => Dnd::On,
                    "games" | "game" | "fullscreen" => Dnd::Games,
                    _ => Dnd::Off,
                }
            }
            "shelf_peek" => c.shelf_peek = truthy(v),
            "shelf_mode" => {
                c.shelf_mode =
                    if v.eq_ignore_ascii_case("copies") || v.eq_ignore_ascii_case("copy") { ShelfMode::Copies } else { ShelfMode::Links }
            }
            "shelf_expire" => {
                c.shelf_expire = match v.to_ascii_lowercase().as_str() {
                    "never" | "off" | "0" => ShelfExpire::Never,
                    "1h" | "hour" => ShelfExpire::Hour,
                    "quit" | "on_quit" | "exit" => ShelfExpire::OnQuit,
                    _ => ShelfExpire::Day,
                }
            }
            "launcher_hotkey" => {
                if matches!(v.to_ascii_lowercase().as_str(), "off" | "none" | "0" | "no" | "disabled") {
                    c.launcher_hotkey = None;
                } else if let Some(h) = Hotkey::parse(v) {
                    c.launcher_hotkey = Some(h);
                }
            }
            "gamebar_items" => c.game_items = gb::parse(v),
            "ping_host" if !v.is_empty() && v.len() <= 253 && !v.contains(char::is_whitespace) => {
                c.ping_host = v.to_string()
            }
            _ => {}
        }
    }
    c
}

pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("NotchIsland").join("config.ini"))
}

/// Folder for your own sound files: `%APPDATA%\NotchIsland\sounds`.
pub fn sounds_dir() -> Option<PathBuf> {
    Some(path()?.parent()?.join("sounds"))
}

/// Folder for the shelf's private copies: `%APPDATA%\NotchIsland\shelf`.
pub fn shelf_dir() -> Option<PathBuf> {
    Some(path()?.parent()?.join("shelf"))
}

/// The shelf's item list (paths only), so the shelf survives a restart.
pub fn shelf_list() -> Option<PathBuf> {
    Some(path()?.parent()?.join("shelf.txt"))
}

pub fn load() -> Config {
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| parse(&t))
        .unwrap_or_default()
}

fn b(v: bool) -> u8 {
    v as u8
}

/// The config file as text, with comments. Used for the first-run file and whenever the
/// Settings tab saves, so the file on disk always documents every key.
pub fn render(c: &Config) -> String {
    let accent = match c.accent {
        Some((r, g, bl)) => format!("#{r:02X}{g:02X}{bl:02X}"),
        None => "auto".to_string(),
    };
    format!(
        "\
# Notch Island settings. Lines starting with # are comments.
# Most of these can also be changed in the Settings tab; use the tray menu -> \"Reload config\"
# after editing this file by hand.

# hover = expands when the pointer touches the notch, click = expands on click.
expand_on = {expand}

# notch  = fused to the top edge with concave ears (like a hardware notch)
# island = floating pill, a few pixels below the top edge
style = {style}

# Tab shown first: media | clipboard | system | timer | shelf | settings
start_tab = {tab}

# Milliseconds the pointer must rest on the notch before it expands (hover mode).
hover_delay_ms = {hover}

# Milliseconds after the pointer leaves before the island collapses.
collapse_delay_ms = {collapse}

# Clipboard entries kept in memory (pinned entries do not count). History is never written to disk.
history_size = {history}

# Keep images copied to the clipboard (1/0). Stored compressed, in memory only.
clip_images = {images}

# Memory budget for clipboard images in MiB (8-512, compressed size). Oldest unpinned images go first.
image_budget_mb = {budget}

# Fetch and show album art (1/0).
album_art = {art}

# Animated equalizer bars in the collapsed pill while media is playing (1/0).
# Costs a few redraws per second only while music plays.
equalizer = {eq}

# Briefly widen the pill on track change and on new clipboard content (1/0).
auto_peek = {peek}

# Peek when the charger is plugged in / removed and when the battery is low (1/0).
power_alerts = {power}

# ---- Sounds ------------------------------------------------------------------------------
# Want your own sounds? Tray menu -> \"Open sounds folder\", drop a .wav in with one of these
# names (tick, open, close, notify, power, copy, bluetooth, alarm, reminder, shelf) and choose
# \"Reload config\". A file there always wins over the generated sound.

# Master switch for every sound (1/0).
sounds = {sounds}

# Volume of the island's own sounds, 0-100.
sound_volume = {sndvol}

# Character of the generated sounds: soft | glass | retro
sound_pack = {sndpack}

# Small clicks on tabs, buttons and settings, plus open / close sounds (1/0).
ui_sounds = {uisounds}

# Events that make a sound, comma separated: notify, power, copy, bluetooth - or \"none\"
sound_events = {sndevents}

# Timer alarm: off | chime | beep | bell. A reminder plays the same tone once.
alarm_tone = {alarmtone}

# How often the timer alarm repeats: once | 3 | loop (loop = up to 30 s, or until you click the island)
alarm_repeat = {alarmrepeat}

# Skip clipboard content that password managers flag as sensitive (1/0).
privacy_filter = {privacy}

# Ctrl+Alt+N toggles the island pinned open (1/0).
hotkey = {hotkey}

# ---- Launcher ----------------------------------------------------------------------------
# A search panel that springs out of the notch: apps (Start Menu), files (Windows Search index),
# Google and your clipboard history; start with > for commands (timer 5m, instellingen, klembord
# wissen). This global hotkey opens and closes it. Modifiers ctrl, alt, shift, win plus one key
# (a-z, 0-9, f1-f24, space, enter, tab, `, ...), e.g. ctrl+alt+space or win+shift+k. \"off\" turns the
# launcher off. If another program already owns the combination, the island says so - pick another.
launcher_hotkey = {launcher}

# Hide the island while a full-screen app, game or presentation is running (1/0).
hide_fullscreen = {hide}

# What happens instead of hiding, if hide_fullscreen is on and this is \"gamebar\":
# hide    = the island disappears completely (default)
# gamebar = it shrinks to a tiny click-through bar with live FPS / CPU / GPU / RAM (gamebar_items), never reacts to
#           the mouse and never expands - so it never gets in the way of a game.
fullscreen_mode = {fsmode}

# Game-bar readouts, comma separated, in any combination:
# fps, low1 (1% low), low01 (0.1% low), frametime, cpu, gpu, ram, ping, net  - or \"none\"
gamebar_items = {gbitems}

# Host for the game bar's ping readout (IPv4 address or name, e.g. your game server).
ping_host = {pinghost}

# Live upload / download speed on the System tab (1/0). Off = network counters are never opened.
net_speed = {netspeed}

# Peek on new Windows toast notifications (1/0). Needs notification-listener permission, which
# an unpackaged .exe like this one is commonly denied - see the README. Off by default.
notifications = {notif}

# Peek with a level bar when the volume changes (1/0).
volume_peek = {volpeek}

# Peek with a level bar when the screen brightness changes (1/0). Laptop panels; external
# monitors usually do not report brightness to Windows.
brightness_peek = {brightpeek}

# Peek when Caps Lock / Num Lock is switched (1/0).
lock_peek = {lockpeek}

# Peek when a Bluetooth device (earbuds, controller, ...) connects or disconnects (1/0).
bt_peek = {btpeek}

# Dot on the collapsed island while an app uses the microphone (orange) or camera (green) (1/0).
privacy_dot = {privdot}

# Do not disturb: off | on | games (only while a full-screen app runs). Mutes track, clipboard,
# notification, Bluetooth and mic / camera peeks; volume, lock keys, timer and battery stay.
dnd = {dnd}

# ---- Shelf -------------------------------------------------------------------------------
# Drag a file onto the island and it waits on the Shelf tab; drag it out into any app later.
# Open the Shelf automatically when you drag a file towards the island (1/0).
shelf_peek = {shelfpeek}

# What the shelf keeps of a dropped file: links | copies
# links  = just the path (no disk space; the original must stay where it is)
# copies = a private copy in %APPDATA%\\NotchIsland\\shelf (files only; folders stay links)
shelf_mode = {shelfmode}

# When shelf items clear themselves: never | 1h | 1d | quit
shelf_expire = {shelfexpire}

# Animation frame cap (15-240). The loop is vsync-paced, so this only limits very high refresh rates.
fps_cap = {fps}

# auto = taken from the album art, or a fixed colour such as #7AA8FF
accent = {accent}
",
        expand = if c.expand_on == ExpandOn::Click { "click" } else { "hover" },
        style = if c.style == Style::Island { "island" } else { "notch" },
        tab = c.start_tab.label().to_ascii_lowercase(),
        hover = c.hover_delay_ms,
        collapse = c.collapse_delay_ms,
        history = c.history_size,
        images = b(c.clip_images),
        budget = c.image_budget_mb,
        art = b(c.album_art),
        eq = b(c.equalizer),
        peek = b(c.auto_peek),
        power = b(c.power_alerts),
        sounds = b(c.sounds),
        sndvol = c.sound_volume,
        sndpack = match c.sound_pack {
            SoundPack::Soft => "soft",
            SoundPack::Glass => "glass",
            SoundPack::Retro => "retro",
        },
        uisounds = b(c.ui_sounds),
        sndevents = sev::render(c.sound_events),
        alarmtone = match c.alarm_tone {
            AlarmTone::Off => "off",
            AlarmTone::Chime => "chime",
            AlarmTone::Beep => "beep",
            AlarmTone::Bell => "bell",
        },
        alarmrepeat = match c.alarm_repeat {
            AlarmRepeat::Once => "once",
            AlarmRepeat::Three => "3",
            AlarmRepeat::Loop => "loop",
        },
        privacy = b(c.privacy_filter),
        hotkey = b(c.hotkey),
        launcher = c.launcher_hotkey.map_or_else(|| "off".to_string(), |h| h.render()),
        hide = b(c.hide_fullscreen),
        fsmode = if c.fullscreen_mode == FullscreenMode::GameBar { "gamebar" } else { "hide" },
        notif = b(c.notifications),
        fps = c.fps_cap,
        accent = accent,
        gbitems = gb::render(c.game_items),
        pinghost = c.ping_host,
        volpeek = b(c.volume_peek),
        brightpeek = b(c.brightness_peek),
        lockpeek = b(c.lock_peek),
        btpeek = b(c.bt_peek),
        privdot = b(c.privacy_dot),
        dnd = match c.dnd {
            Dnd::Off => "off",
            Dnd::On => "on",
            Dnd::Games => "games",
        },
        netspeed = b(c.net_speed),
        shelfpeek = b(c.shelf_peek),
        shelfmode = if c.shelf_mode == ShelfMode::Copies { "copies" } else { "links" },
        shelfexpire = match c.shelf_expire {
            ShelfExpire::Never => "never",
            ShelfExpire::Hour => "1h",
            ShelfExpire::Day => "1d",
            ShelfExpire::OnQuit => "quit",
        },
    )
}

/// Write the default file if there is no config yet; returns the file path.
pub fn ensure_template() -> Option<PathBuf> {
    let p = path()?;
    if !p.exists() {
        std::fs::create_dir_all(p.parent()?).ok()?;
        std::fs::write(&p, render(&Config::default())).ok()?;
    }
    Some(p)
}

/// Persist the settings (called by the Settings tab after a change).
pub fn save(c: &Config) -> bool {
    let Some(p) = path() else { return false };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Write beside the file and rename, so a crash cannot leave a half-written config.
    let tmp = p.with_extension("ini.tmp");
    std::fs::write(&tmp, render(c)).is_ok() && std::fs::rename(&tmp, &p).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_empty() {
        assert_eq!(parse(""), Config::default());
    }

    #[test]
    fn default_file_parses_to_defaults() {
        assert_eq!(parse(&render(&Config::default())), Config::default());
    }

    #[test]
    fn render_round_trips_every_field() {
        let c = Config {
            expand_on: ExpandOn::Click,
            style: Style::Island,
            start_tab: Tab::Settings,
            hover_delay_ms: 140,
            collapse_delay_ms: 900,
            history_size: 70,
            album_art: false,
            equalizer: false,
            auto_peek: false,
            privacy_filter: false,
            hotkey: false,
            hide_fullscreen: false,
            fps_cap: 120,
            accent: Some((1, 2, 250)),
            clip_images: false,
            image_budget_mb: 200,
            power_alerts: false,
            sounds: false,
            sound_volume: 35,
            sound_pack: SoundPack::Retro,
            ui_sounds: false,
            sound_events: sev::POWER | sev::BLUETOOTH,
            alarm_tone: AlarmTone::Bell,
            alarm_repeat: AlarmRepeat::Loop,
            notifications: true,
            fullscreen_mode: FullscreenMode::GameBar,
            net_speed: false,
            game_items: gb::FPS | gb::LOW01 | gb::PING | gb::NET,
            ping_host: "eu.game.example".into(),
            volume_peek: false,
            brightness_peek: false,
            lock_peek: false,
            bt_peek: false,
            privacy_dot: false,
            dnd: Dnd::Games,
            shelf_peek: false,
            shelf_mode: ShelfMode::Copies,
            shelf_expire: ShelfExpire::OnQuit,
            launcher_hotkey: Some(Hotkey { mods: crate::launcher::modk::WIN | crate::launcher::modk::SHIFT, vk: 0x4B }),
        };
        assert_eq!(parse(&render(&c)), c);
        let off = Config { launcher_hotkey: None, ..Config::default() };
        assert_eq!(parse(&render(&off)), off);
    }

    #[test]
    fn launcher_hotkey_key() {
        use crate::launcher::modk;
        assert_eq!(Config::default().launcher_hotkey, Some(Hotkey::DEFAULT));
        assert_eq!(parse("").launcher_hotkey, Some(Hotkey::DEFAULT));
        let h = parse("launcher_hotkey = Alt + F2").launcher_hotkey.unwrap();
        assert_eq!((h.mods, h.vk), (modk::ALT, 0x71));
        assert_eq!(parse("launcher_hotkey = ctrl+shift+P").launcher_hotkey.unwrap().vk, 0x50);
        // off in any spelling disables it
        assert_eq!(parse("launcher_hotkey = off").launcher_hotkey, None);
        assert_eq!(parse("launcher_hotkey = None").launcher_hotkey, None);
        assert_eq!(parse("launcher_hotkey = 0").launcher_hotkey, None);
        // nonsense (or a key without a modifier) keeps the default instead of breaking the launcher
        assert_eq!(parse("launcher_hotkey = banana").launcher_hotkey, Some(Hotkey::DEFAULT));
        assert_eq!(parse("launcher_hotkey = space").launcher_hotkey, Some(Hotkey::DEFAULT));
        assert_eq!(parse("launcher_hotkey =").launcher_hotkey, Some(Hotkey::DEFAULT));
        // the written file names the key in a form it reads back
        assert!(render(&Config::default()).contains("launcher_hotkey = Ctrl+Alt+Space"));
        assert!(render(&Config { launcher_hotkey: None, ..Config::default() }).contains("launcher_hotkey = off"));
    }

    #[test]
    fn game_items_parse() {
        assert_eq!(gb::parse("fps, LOW1 ,ping,bogus"), gb::FPS | gb::LOW1 | gb::PING);
        assert_eq!(gb::parse("none"), 0);
        assert_eq!(parse(&render(&Config { game_items: 0, ..Config::default() })).game_items, 0);
        assert_eq!(parse("ping_host = a b").ping_host, "1.1.1.1");
    }

    #[test]
    fn new_keys_parse_and_clamp() {
        let c = parse("clip_images = 0\nimage_budget_mb = 1\npower_alerts = no\ntimer_sound = off\nstart_tab = timer");
        assert!(!c.clip_images && !c.power_alerts);
        assert_eq!(c.alarm_tone, AlarmTone::Off); // legacy key still silences the alarm
        assert_eq!(c.image_budget_mb, 8);
        assert_eq!(c.start_tab, Tab::Timer);
        assert_eq!(parse("image_budget_mb = 99999").image_budget_mb, 512);
        let c = parse("notifications = yes\nfullscreen_mode = gamebar");
        assert!(c.notifications);
        assert_eq!(c.fullscreen_mode, FullscreenMode::GameBar);
        assert_eq!(parse("fullscreen_mode = hide").fullscreen_mode, FullscreenMode::Hide);
        assert_eq!(parse("fullscreen_mode = bogus").fullscreen_mode, FullscreenMode::Hide);
    }

    #[test]
    fn sound_keys_parse_and_clamp() {
        let c = parse(
            "sounds = 0\nsound_volume = 900\nsound_pack = GLASS\nui_sounds = no\n\
             sound_events = copy, notify\nalarm_tone = bell\nalarm_repeat = loop",
        );
        assert!(!c.sounds && !c.ui_sounds);
        assert_eq!(c.sound_volume, 100);
        assert_eq!(c.sound_pack, SoundPack::Glass);
        assert_eq!(c.sound_events, sev::COPY | sev::NOTIFY);
        assert_eq!(c.alarm_tone, AlarmTone::Bell);
        assert_eq!(c.alarm_repeat, AlarmRepeat::Loop);
        assert_eq!(parse("sound_events = none").sound_events, 0);
        assert_eq!(parse("alarm_repeat = 3").alarm_repeat, AlarmRepeat::Three);
        assert_eq!(parse("alarm_repeat = once").alarm_repeat, AlarmRepeat::Once);
        assert_eq!(parse("alarm_tone = nonsense").alarm_tone, AlarmTone::Chime);
        // an explicit alarm_tone line after the legacy key wins
        assert_eq!(parse("timer_sound = 0\nalarm_tone = beep").alarm_tone, AlarmTone::Beep);
    }

    #[test]
    fn shelf_keys_parse() {
        let c = parse("shelf_peek = 0\nshelf_mode = Copies\nshelf_expire = 1h");
        assert!(!c.shelf_peek);
        assert_eq!(c.shelf_mode, ShelfMode::Copies);
        assert_eq!(c.shelf_expire, ShelfExpire::Hour);
        assert_eq!(parse("shelf_expire = never").shelf_expire, ShelfExpire::Never);
        assert_eq!(parse("shelf_expire = quit").shelf_expire, ShelfExpire::OnQuit);
        assert_eq!(parse("shelf_expire = 1d").shelf_expire, ShelfExpire::Day);
        assert_eq!(parse("shelf_expire = bogus").shelf_expire, ShelfExpire::Day);
        assert_eq!(parse("shelf_mode = bogus").shelf_mode, ShelfMode::Links);
        assert_eq!(parse("start_tab = shelf").start_tab, Tab::Shelf);
        let d = Config::default();
        assert!(d.shelf_peek && d.shelf_mode == ShelfMode::Links && d.shelf_expire == ShelfExpire::Day);
    }

    #[test]
    fn parses_and_clamps() {
        let c = parse(
            "expand_on = CLICK\nstyle=island\nstart_tab = system\nhover_delay_ms = 99999\n\
             collapse_delay_ms = 1\nhistory_size = 5000\nalbum_art = 0\nfps_cap = 5\naccent = #FF8800\n\
             bogus = 1\n; comment\n[section]\n",
        );
        assert_eq!(c.expand_on, ExpandOn::Click);
        assert_eq!(c.style, Style::Island);
        assert_eq!(c.start_tab, Tab::System);
        assert_eq!(c.hover_delay_ms, 2000);
        assert_eq!(c.collapse_delay_ms, 100);
        assert_eq!(c.history_size, 200);
        assert!(!c.album_art);
        assert_eq!(c.fps_cap, 15);
        assert_eq!(c.accent, Some((0xFF, 0x88, 0x00)));
    }

    #[test]
    fn bad_values_keep_defaults() {
        let c = parse("history_size = lots\naccent = #12\nstart_tab = nope");
        assert_eq!(c, Config::default());
    }
}
