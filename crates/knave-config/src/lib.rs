//! Canonical Knave configuration loading, validation, and atomic writing.

mod layers;
pub mod quick_settings;
mod recovery;
mod writers;

use std::{
    env,
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

pub mod appearance;
pub mod bar;
pub mod gesture;
pub mod lock;
pub mod notifications;
pub mod updates;
pub mod wallpaper;
pub use appearance::WindowAppearance;
pub use wallpaper::{DataDirectories, EffectiveWallpaper, WallpaperSource};

pub const GTK_BUTTON_LAYOUT_STANDARD: &str = ":minimize,maximize,close";
pub const GTK_BUTTON_LAYOUT_NONE: &str = ":";

/// Wayland preferences for launched applications, with inherited overrides.
pub fn wayland_application_environment() -> impl Iterator<Item = (&'static str, OsString)> {
    [
        ("XDG_SESSION_TYPE", "wayland"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
        ("MOZ_ENABLE_WAYLAND", "1"),
        ("QT_QPA_PLATFORM", "wayland;xcb"),
        ("GDK_BACKEND", "wayland,x11"),
    ]
    .into_iter()
    .map(|(key, default)| (key, env::var_os(key).unwrap_or_else(|| default.into())))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowControlsPolicy {
    #[default]
    Auto,
    Standard,
    None,
}

impl WindowControlsPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Standard => "standard",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[derive(Default)]
pub enum SessionBackend {
    #[default]
    Auto,
    Tty,
    Winit,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionConfig {
    #[serde(default)]
    pub backend: SessionBackend,
    #[serde(default = "default_true")]
    pub restart_on_failure: bool,
    #[serde(default)]
    pub window_controls: WindowControlsPolicy,
    #[serde(default)]
    pub startup: Vec<StartupCommand>,
}

/// A process launched once the compositor and shell are ready.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StartupCommand {
    /// Executable followed by its arguments; no shell interpretation is applied.
    pub command: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            backend: SessionBackend::default(),
            restart_on_failure: true,
            window_controls: WindowControlsPolicy::default(),
            startup: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ShellConfig {
    #[serde(default)]
    pub wallpaper: WallpaperConfig,
    #[serde(default = "default_true")]
    pub start_bar: bool,
    #[serde(default = "default_true")]
    pub start_overview_service: bool,
    /// Desktop-file IDs shown in the Overview dock, in user-selected order.
    #[serde(default)]
    pub pinned_apps: Vec<String>,
    /// Status bar layout, position, height, outputs, and module options.
    #[serde(default)]
    pub bar: bar::BarConfig,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WallpaperConfig {
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub fit: WallpaperFit,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WallpaperFit {
    #[default]
    Cover,
    Contain,
    Stretch,
}
impl WallpaperFit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Stretch => "stretch",
        }
    }
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            wallpaper: WallpaperConfig::default(),
            start_bar: true,
            start_overview_service: true,
            pinned_apps: Vec::new(),
            bar: bar::BarConfig::default(),
        }
    }
}
/// Side of the workspace occupied by the master window.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MasterPosition {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

impl MasterPosition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Left => Self::Top,
            Self::Top => Self::Right,
            Self::Right => Self::Bottom,
            Self::Bottom => Self::Left,
        }
    }

    pub fn previous(self) -> Self {
        match self {
            Self::Left => Self::Bottom,
            Self::Bottom => Self::Right,
            Self::Right => Self::Top,
            Self::Top => Self::Left,
        }
    }

    /// Whether the master and stack areas sit side-by-side (`left`/`right`).
    pub fn is_horizontal_split(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Where newly opened tiled windows are inserted in master-and-stack order.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NewWindowPlacement {
    Master,
    StackStart,
    #[default]
    StackEnd,
    BeforeFocused,
    AfterFocused,
}

impl NewWindowPlacement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::StackStart => "stack_start",
            Self::StackEnd => "stack_end",
            Self::BeforeFocused => "before_focused",
            Self::AfterFocused => "after_focused",
        }
    }
}

/// Master-and-stack tiling defaults under `[compositor.layout]`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub master_percent: u8,
    pub master_position: MasterPosition,
    pub new_window: NewWindowPlacement,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            master_percent: default_master_percent(),
            master_position: MasterPosition::default(),
            new_window: NewWindowPlacement::default(),
        }
    }
}

/// Walk order that focus-switching cycle shortcuts use across windows.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusCycleOrder {
    /// Master first, then stack windows top to bottom: the visible layout order.
    Layout,
    /// Most recently focused window first.
    Mru,
}

impl FocusCycleOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Layout => "layout",
            Self::Mru => "mru",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct KeyboardConfig {
    pub layout: String,
    pub variant: String,
    pub options: String,
    pub repeat_delay_ms: u16,
    pub repeat_rate: u16,
}
impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            layout: String::new(),
            variant: String::new(),
            options: String::new(),
            repeat_delay_ms: 200,
            repeat_rate: 25,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CompositorInputConfig {
    #[serde(default = "default_true")]
    pub tap_to_click: bool,
    /// Natural (content-follows-fingers) scrolling for touchpads.
    #[serde(default = "default_true")]
    pub touchpad_natural_scroll: bool,
    /// Natural scrolling for mice, trackballs, and pointing sticks.
    #[serde(default)]
    pub mouse_natural_scroll: bool,
    /// Move keyboard focus to the window under the pointer while it moves.
    /// `false` keeps focus on click only.
    #[serde(default = "default_true")]
    pub focus_follows_mouse: bool,
    /// Allow clients to bind the virtual-keyboard Wayland protocol.
    #[serde(default = "default_true")]
    pub allow_virtual_keyboard: bool,
    /// Allow clients to create compositor-routed virtual pointers.
    #[serde(default = "default_true")]
    pub allow_virtual_pointer: bool,
}

impl Default for CompositorInputConfig {
    fn default() -> Self {
        Self {
            tap_to_click: true,
            touchpad_natural_scroll: true,
            mouse_natural_scroll: false,
            focus_follows_mouse: true,
            allow_virtual_keyboard: true,
            allow_virtual_pointer: true,
        }
    }
}

/// Pointer acceleration profile applied to a matched input device.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceAccelProfile {
    Adaptive,
    Flat,
}

impl DeviceAccelProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adaptive => "adaptive",
            Self::Flat => "flat",
        }
    }
}

/// Scroll method applied to a matched input device.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceScrollMethod {
    NoScroll,
    TwoFinger,
    Edge,
    OnButtonDown,
}

impl DeviceScrollMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoScroll => "no_scroll",
            Self::TwoFinger => "two_finger",
            Self::Edge => "edge",
            Self::OnButtonDown => "on_button_down",
        }
    }
}

/// Click method applied to a matched input device.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClickMethod {
    ButtonAreas,
    Clickfinger,
}

impl DeviceClickMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ButtonAreas => "button_areas",
            Self::Clickfinger => "clickfinger",
        }
    }
}

/// Variable Refresh Rate policy for a matched output.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VrrMode {
    #[default]
    Off,
    On,
    Fullscreen,
}

impl VrrMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Fullscreen => "fullscreen",
        }
    }
}

/// Activation policy for compositor Game Mode optimizations.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GameModePolicy {
    /// Disable Game Mode optimizations.
    Off,
    /// Activate automatically for fullscreen surfaces tagged as `game`.
    #[default]
    Auto,
    /// Force Game Mode optimizations on for active outputs.
    On,
}

impl GameModePolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::On => "on",
        }
    }
}

/// Settings under `[compositor.game_mode]`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct GameModeConfig {
    /// Activation policy (`off`, `auto`, or `on`).
    pub mode: GameModePolicy,
    /// Allow `wp_tearing_control_v1` async hints when Game Mode is active and
    /// the output backend supports async page flips.
    pub allow_tearing: bool,
    /// Automatically enable VRR while Game Mode is active on a fullscreen game.
    pub auto_vrr: bool,
    /// Enforce `wp_fifo_v1` and `wp_commit_timing_v1` frame-pacing barriers.
    pub frame_pacing: bool,
}

impl Default for GameModeConfig {
    fn default() -> Self {
        Self {
            mode: GameModePolicy::Auto,
            allow_tearing: true,
            auto_vrr: true,
            frame_pacing: true,
        }
    }
}

/// Parsed `WIDTHxHEIGHT` or `WIDTHxHEIGHT@HZ` display mode selector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParsedOutputMode {
    pub width: u16,
    pub height: u16,
    pub refresh_mhz: Option<u32>,
}

/// Parse an output mode selector such as `"1920x1080"` or `"2560x1440@144"`.
pub fn parse_output_mode(value: &str) -> Result<ParsedOutputMode, String> {
    if value.trim() != value || value.is_empty() {
        return Err("must be formatted as WIDTHxHEIGHT or WIDTHxHEIGHT@HZ".into());
    }
    let (resolution, refresh) = match value.split_once('@') {
        Some((res, hz)) => (res, Some(hz)),
        None => (value, None),
    };
    let Some((width, height)) = resolution.split_once('x') else {
        return Err(format!(
            "{value:?} must be formatted as WIDTHxHEIGHT or WIDTHxHEIGHT@HZ"
        ));
    };
    let parse_dim = |raw: &str, axis: &str| -> Result<u16, String> {
        let dim = raw
            .parse::<u16>()
            .map_err(|_| format!("{value:?} has invalid {axis}"))?;
        if dim == 0 {
            return Err(format!("{value:?} {axis} must be greater than 0"));
        }
        Ok(dim)
    };
    let width = parse_dim(width, "width")?;
    let height = parse_dim(height, "height")?;
    let refresh_mhz = match refresh {
        None => None,
        Some(raw) => {
            let hz = raw
                .parse::<f64>()
                .map_err(|_| format!("{value:?} has invalid refresh rate"))?;
            if !hz.is_finite() || !(1.0..=1000.0).contains(&hz) {
                return Err(format!(
                    "{value:?} refresh rate must be between 1 and 1000 Hz"
                ));
            }
            Some((hz * 1000.0).round() as u32)
        }
    };
    Ok(ParsedOutputMode {
        width,
        height,
        refresh_mhz,
    })
}

/// Workspace count and growth policy for an output in per-monitor mode.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MonitorWorkspaceConfig {
    pub count: u32,
    pub dynamic: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<u32>,
}

/// One `[[compositor.output.display]]` rule for a display output.
///
/// `name` is matched case-insensitively against the output connector name
/// (such as `eDP-1`, `DP-1`, or `HDMI-A-1`) and supports `*` and `?` wildcards.
/// Later matching rules override earlier ones for any field they set.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CompositorOutputConfig {
    pub name: String,
    /// Optional mode selector (`WIDTHxHEIGHT` or `WIDTHxHEIGHT@HZ`); omitted
    /// keeps the connector's preferred mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vrr: Option<VrrMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces: Option<MonitorWorkspaceConfig>,
}

/// One `[[compositor.device]]` rule for a libinput device.
///
/// `name` is matched case-insensitively against the runtime device name and
/// supports the `*` and `?` wildcards. Every other field is optional; an unset
/// field leaves the underlying libinput value untouched. When several rules
/// match the same device they apply in file order, so a later rule overrides an
/// earlier one. `enabled = false` stops libinput delivering events from the
/// device without detaching it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CompositorDeviceConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tap_to_click: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tap_and_drag: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drag_lock: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub natural_scroll: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_while_typing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub middle_emulation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_handed: Option<bool>,
    /// Pointer acceleration speed in -1.0..=1.0; `0.0` is the device default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitivity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accel_profile: Option<DeviceAccelProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_method: Option<DeviceScrollMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_button: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_method: Option<DeviceClickMethod>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CompositorBinding {
    pub keys: String,
    pub dispatch: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// Workspace switching policy for extended displays.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    #[default]
    Independent,
    Synchronized,
    GloballyUnique,
}

/// Policy for next/previous navigation; explicit workspace selection is unaffected.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CompositorWorkspaceConfig {
    #[serde(default)]
    pub mode: WorkspaceMode,
    /// Number of fixed workspaces at the start of the workspace list.
    #[serde(default = "default_predefined_workspaces")]
    pub predefined: u32,
    #[serde(default)]
    pub skip_empty: bool,
}

/// Initial window behavior. Rules run once when a window first opens.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowRuleApply {
    #[default]
    OnOpen,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowPlacement {
    Tiled,
    Floating,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowRuleActions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<WindowPlacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub center: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stay_on_top: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u8>,
}

/// Preferences applied to every window with this exact app_id.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowApplicationRule {
    pub app_id: String,
    #[serde(flatten)]
    pub set: WindowRuleActions,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowRuleMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_regex: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "match")]
    pub matcher: WindowRuleMatch,
    pub set: WindowRuleActions,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowRulesConfig {
    #[serde(default)]
    pub apply: WindowRuleApply,
    #[serde(default)]
    pub application: Vec<WindowApplicationRule>,
    #[serde(default)]
    pub rule: Vec<WindowRule>,
}

pub const MAX_PREDEFINED_WORKSPACES: u32 = 4095;

fn default_predefined_workspaces() -> u32 {
    1
}

impl Default for CompositorWorkspaceConfig {
    fn default() -> Self {
        Self {
            mode: WorkspaceMode::Independent,
            predefined: default_predefined_workspaces(),
            skip_empty: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct TitlebarConfig {
    pub enabled: bool,
}

impl Default for TitlebarConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Multi-monitor arrangement when explicit per-monitor positions are unset.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputLayout {
    #[default]
    Horizontal,
    Vertical,
}

impl OutputLayout {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }
}

/// Output rotation and reflection, matching Wayland `wl_output.transform`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum OutputTransform {
    #[default]
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "90")]
    Rotate90,
    #[serde(rename = "180")]
    Rotate180,
    #[serde(rename = "270")]
    Rotate270,
    #[serde(rename = "flipped")]
    Flipped,
    #[serde(rename = "flipped-90")]
    Flipped90,
    #[serde(rename = "flipped-180")]
    Flipped180,
    #[serde(rename = "flipped-270")]
    Flipped270,
}

impl OutputTransform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Rotate90 => "90",
            Self::Rotate180 => "180",
            Self::Rotate270 => "270",
            Self::Flipped => "flipped",
            Self::Flipped90 => "flipped-90",
            Self::Flipped180 => "flipped-180",
            Self::Flipped270 => "flipped-270",
        }
    }

    pub const fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90 | Self::Rotate270 | Self::Flipped90 | Self::Flipped270
        )
    }
}

/// Optional per-monitor overrides under `[[compositor.output.display]]`,
/// matched case-insensitively against the connector name (e.g. `eDP-1`, `DP-1`,
/// `HDMI-A-1`). Mode and VRR rules support `*` and `?` wildcards. When several
/// entries match the same output they apply in file order, so a later entry
/// overrides only the fields it specifies.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct DisplayConfig {
    pub name: String,
    /// Optional mode selector (`WIDTHxHEIGHT` or `WIDTHxHEIGHT@HZ`); omitted
    /// keeps the connector's preferred mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vrr: Option<VrrMode>,
    /// Enable HDR output when the DRM connector supports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    /// SDR reference white luminance in nits while in HDR mode (80..=1000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdr_brightness: Option<f64>,
    /// Enable `wp_color_management_v1` linear/FP16 rendering on this output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_management: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<OutputTransform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[i32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces: Option<MonitorWorkspaceConfig>,
}

/// Effective layout overrides after merging matching `[[compositor.output.display]]` entries.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ResolvedDisplay {
    pub transform: Option<OutputTransform>,
    pub scale: Option<f64>,
    pub position: Option<[i32; 2]>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct OutputConfig {
    /// Mirror the primary output's workspace onto the secondary output.
    pub mirror: bool,
    /// Multi-monitor arrangement when explicit per-monitor positions are unset.
    pub layout: OutputLayout,
    /// Optional per-monitor overrides matched by Wayland/DRM output name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub display: Vec<DisplayConfig>,
}

impl OutputConfig {
    /// Merge all matching `display` entries for `name` (case-insensitive) in file order.
    pub fn resolved_display(&self, name: &str) -> ResolvedDisplay {
        let mut resolved = ResolvedDisplay::default();
        for entry in &self.display {
            if entry.name.eq_ignore_ascii_case(name) {
                if entry.transform.is_some() {
                    resolved.transform = entry.transform;
                }
                if entry.scale.is_some() {
                    resolved.scale = entry.scale;
                }
                if entry.position.is_some() {
                    resolved.position = entry.position;
                }
            }
        }
        resolved
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CompositorConfig {
    /// Logical-to-buffer output scale. Villain rounds to the nearest 1/120.
    #[serde(default = "default_output_scale")]
    pub scale: f64,
    #[serde(default)]
    pub workspace: CompositorWorkspaceConfig,
    #[serde(default)]
    pub window_rules: WindowRulesConfig,
    #[serde(default)]
    pub gesture: gesture::GestureConfig,
    #[serde(default)]
    pub appearance: WindowAppearance,
    #[serde(default)]
    pub titlebar: TitlebarConfig,
    #[serde(default)]
    pub output: OutputConfig,
    #[serde(default)]
    pub game_mode: GameModeConfig,
    #[serde(default = "default_locked_power_off_seconds")]
    pub locked_power_off_seconds: u32,
    #[serde(default = "default_idle_lock_seconds")]
    pub idle_lock_seconds: u32,
    #[serde(default)]
    pub layout: LayoutConfig,
    #[serde(default = "default_modkey")]
    pub modkey: String,
    /// Order focus-switching cycle shortcuts walk a workspace's windows in.
    #[serde(default = "default_focus_cycle_order")]
    pub focus_cycle_order: FocusCycleOrder,
    /// Switch to the workspace selected for each newly opened window.
    #[serde(default = "default_switch_to_new_window_workspace")]
    pub switch_to_new_window_workspace: bool,
    #[serde(default)]
    pub environment_file: Option<String>,
    #[serde(default)]
    pub keyboard: KeyboardConfig,
    #[serde(default)]
    pub input: CompositorInputConfig,
    /// Per-device overrides, matched by name and applied in order.
    #[serde(default)]
    pub device: Vec<CompositorDeviceConfig>,
    #[serde(default)]
    pub bind: Vec<CompositorBinding>,
}

fn default_locked_power_off_seconds() -> u32 {
    60
}
fn default_idle_lock_seconds() -> u32 {
    600
}
fn default_master_percent() -> u8 {
    50
}

fn default_output_scale() -> f64 {
    1.0
}

fn default_modkey() -> String {
    "Super".into()
}

fn default_focus_cycle_order() -> FocusCycleOrder {
    FocusCycleOrder::Layout
}

fn default_switch_to_new_window_workspace() -> bool {
    true
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            scale: default_output_scale(),
            workspace: CompositorWorkspaceConfig::default(),
            window_rules: WindowRulesConfig::default(),
            gesture: gesture::GestureConfig::default(),
            appearance: WindowAppearance::default(),
            titlebar: TitlebarConfig::default(),
            output: OutputConfig::default(),
            game_mode: GameModeConfig::default(),
            idle_lock_seconds: default_idle_lock_seconds(),
            locked_power_off_seconds: default_locked_power_off_seconds(),
            layout: LayoutConfig::default(),
            modkey: default_modkey(),
            focus_cycle_order: default_focus_cycle_order(),
            switch_to_new_window_workspace: default_switch_to_new_window_workspace(),
            environment_file: None,
            keyboard: KeyboardConfig::default(),
            input: CompositorInputConfig::default(),
            device: Vec::new(),
            bind: Vec::new(),
        }
    }
}

/// Desktop dark/light preference shared by the shell, compositor and portal.
///
/// Knave has no authoritative system source, so `system` resolves to dark.
/// Consumers use [`Theme::effective`] so every surface agrees on one scheme.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

impl Theme {
    /// Stable lowercase spelling used in configuration and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Concrete scheme Knave renders: `system` resolves to dark.
    pub fn effective(self) -> Theme {
        match self {
            Self::Light => Self::Light,
            Self::System | Self::Dark => Self::Dark,
        }
    }

    /// Whether the effective scheme is light.
    pub fn is_light(self) -> bool {
        self.effective() == Self::Light
    }

    /// `org.freedesktop.appearance` `color-scheme` of the effective scheme:
    /// 1 (prefer dark) or 2 (prefer light), never 0 (no preference).
    pub fn color_scheme(self) -> u8 {
        if self.is_light() { 2 } else { 1 }
    }
}

/// Requested contrast strength for desktop UI chrome.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ContrastPreference {
    #[default]
    Standard,
    High,
}
impl ContrastPreference {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::High => "high",
        }
    }
}

/// Whether desktop UI chrome uses a color accent or a neutral palette.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChromaPreference {
    #[default]
    FullColor,
    Monochrome,
}
impl ChromaPreference {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FullColor => "full-color",
            Self::Monochrome => "monochrome",
        }
    }
}

/// Desktop appearance preference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppearanceConfig {
    pub theme: Theme,
    pub theme_name: String,
    pub contrast: ContrastPreference,
    pub chroma: ChromaPreference,
}

impl AppearanceConfig {
    /// Concrete dark/light scheme for every Knave surface and the portal.
    pub fn effective_theme(&self) -> Theme {
        self.theme.effective()
    }

    pub fn high_contrast(&self) -> bool {
        self.contrast == ContrastPreference::High
    }
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            theme_name: "knave".into(),
            contrast: ContrastPreference::Standard,
            chroma: ChromaPreference::FullColor,
        }
    }
}

impl Serialize for AppearanceConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Selection<'a> {
            theme: &'a str,
            mode: Theme,
            contrast: ContrastPreference,
            chroma: ChromaPreference,
        }
        #[derive(Serialize)]
        struct Output<'a> {
            theme: Selection<'a>,
        }
        Output {
            theme: Selection {
                theme: &self.theme_name,
                mode: self.theme,
                contrast: self.contrast,
                chroma: self.chroma,
            },
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AppearanceConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Selection {
            #[serde(default = "default_theme_name")]
            theme: String,
            #[serde(default)]
            mode: Theme,
            #[serde(default)]
            contrast: ContrastPreference,
            #[serde(default)]
            chroma: ChromaPreference,
        }
        #[derive(Deserialize, Default)]
        struct Input {
            theme: Option<Selection>,
        }
        let input = Input::deserialize(deserializer)?;
        Ok(match input.theme {
            Some(Selection {
                theme,
                mode,
                contrast,
                chroma,
            }) => Self {
                theme: mode,
                theme_name: theme,
                contrast,
                chroma,
            },
            None => Self::default(),
        })
    }
}
fn default_theme_name() -> String {
    "knave".into()
}

/// Portal backend settings. Color scheme, contrast and accent mirror
/// [`AppearanceConfig`] so the portal cannot disagree with Knave surfaces.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PortalConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub reduced_motion: bool,
}
impl Default for PortalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reduced_motion: false,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Config {
    #[serde(default)]
    pub quick_settings: quick_settings::QuickSettingsConfig,
    #[serde(default)]
    pub notifications: notifications::NotificationConfig,
    #[serde(default)]
    pub updates: updates::UpdatesConfig,
    #[serde(default)]
    pub lock: lock::LockConfig,
    #[serde(default)]
    pub portal: PortalConfig,
    #[serde(default)]
    pub appearance: AppearanceConfig,
    #[serde(default)]
    pub compositor: CompositorConfig,
    #[serde(default)]
    pub session: SessionConfig,
    #[serde(default)]
    pub shell: ShellConfig,
}

impl Config {
    pub fn effective_gtk_button_layout(&self) -> &'static str {
        match self.session.window_controls {
            WindowControlsPolicy::Auto => {
                if self.compositor.titlebar.enabled {
                    GTK_BUTTON_LAYOUT_STANDARD
                } else {
                    GTK_BUTTON_LAYOUT_NONE
                }
            }
            WindowControlsPolicy::Standard => GTK_BUTTON_LAYOUT_STANDARD,
            WindowControlsPolicy::None => GTK_BUTTON_LAYOUT_NONE,
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.appearance.theme_name.is_empty()
            || !self
                .appearance
                .theme_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(ConfigError::Invalid(
                "appearance.theme.theme must be a simple theme name".into(),
            ));
        }
        self.notifications.validate()?;
        self.quick_settings.validate()?;
        self.lock.validate()?;
        if self.session.startup.len() > 64 {
            return Err(ConfigError::Invalid(
                "session.startup must contain at most 64 commands".into(),
            ));
        }
        let keyboard = &self.compositor.keyboard;
        if keyboard.repeat_rate > 200 || keyboard.repeat_delay_ms > 5000 {
            return Err(ConfigError::Invalid(
                "keyboard repeat_rate must be 0–200 and repeat_delay_ms 0–5000".into(),
            ));
        }
        if [&keyboard.layout, &keyboard.variant, &keyboard.options]
            .iter()
            .any(|s| s.len() > 1024 || s.chars().any(char::is_control))
        {
            return Err(ConfigError::Invalid(
                "keyboard XKB fields must be at most 1024 bytes without control characters".into(),
            ));
        }
        if !keyboard.layout.is_empty()
            && (keyboard.layout.split(',').any(str::is_empty)
                || keyboard.layout.split(',').count() > 4
                || keyboard.variant.split(',').count() > keyboard.layout.split(',').count())
        {
            return Err(ConfigError::Invalid(
                "expected one to four keyboard layouts and at most one variant per layout".into(),
            ));
        }
        for (index, startup) in self.session.startup.iter().enumerate() {
            if startup.command.is_empty()
                || startup.command[0].trim().is_empty()
                || startup.command.iter().any(|part| part.contains('\0'))
            {
                return Err(ConfigError::Invalid(format!(
                    "session.startup[{index}].command must have a non-empty executable and contain no NUL characters"
                )));
            }
        }
        if self.compositor.locked_power_off_seconds > 86400 {
            return Err(ConfigError::Invalid(
                "compositor.locked_power_off_seconds must be 0–86400".into(),
            ));
        }

        if self.compositor.idle_lock_seconds > 86400 {
            return Err(ConfigError::Invalid(
                "compositor.idle_lock_seconds must be 0–86400".into(),
            ));
        }
        if !(10..=90).contains(&self.compositor.layout.master_percent) {
            return Err(ConfigError::Invalid(
                "compositor.layout.master_percent must be between 10 and 90".into(),
            ));
        }
        if !self.compositor.scale.is_finite() || !(1.0..=4.0).contains(&self.compositor.scale) {
            return Err(ConfigError::Invalid(
                "compositor.scale must be finite and between 1 and 4".into(),
            ));
        }
        if self.compositor.output.display.len() > 64 {
            return Err(ConfigError::Invalid(
                "compositor.output.display must contain at most 64 entries".into(),
            ));
        }
        for (index, display) in self.compositor.output.display.iter().enumerate() {
            if display.name.trim().is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "compositor.output.display[{index}].name must not be empty"
                )));
            }
            if let Some(mode) = &display.mode {
                parse_output_mode(mode).map_err(|error| {
                    ConfigError::Invalid(format!("compositor.output.display[{index}].mode {error}"))
                })?;
            }
            if let Some(sdr_brightness) = display.sdr_brightness
                && (!sdr_brightness.is_finite() || !(80.0..=1000.0).contains(&sdr_brightness))
            {
                return Err(ConfigError::Invalid(format!(
                    "compositor.output.display[{index}].sdr_brightness must be finite and between 80 and 1000"
                )));
            }
            if let Some(scale) = display.scale
                && (!scale.is_finite() || !(1.0..=4.0).contains(&scale))
            {
                return Err(ConfigError::Invalid(format!(
                    "compositor.output.display[{index}].scale must be finite and between 1 and 4"
                )));
            }
            if let Some([x, y]) = display.position
                && (!(-100_000..=100_000).contains(&x) || !(-100_000..=100_000).contains(&y))
            {
                return Err(ConfigError::Invalid(format!(
                    "compositor.output.display[{index}].position must be within -100000..=100000"
                )));
            }
        }
        if !(1..=MAX_PREDEFINED_WORKSPACES).contains(&self.compositor.workspace.predefined) {
            return Err(ConfigError::Invalid(
                "compositor.workspace.predefined must be between 1 and 4095".into(),
            ));
        }
        self.compositor.appearance.validate()?;
        self.compositor.gesture.validate()?;
        let numbered_rule_limit = match self.compositor.workspace.mode {
            WorkspaceMode::Independent => self.compositor.workspace.predefined,
            WorkspaceMode::Synchronized | WorkspaceMode::GloballyUnique => 10,
        };
        for (index, rule) in self.compositor.window_rules.rule.iter().enumerate() {
            let matcher = &rule.matcher;
            if matcher
                .app_id
                .as_deref()
                .unwrap_or_default()
                .trim()
                .is_empty()
                && matcher
                    .title_contains
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
                && matcher
                    .title_regex
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
            {
                return Err(ConfigError::Invalid(format!(
                    "compositor.window_rules.rule[{index}].match needs at least one condition"
                )));
            }
            if let Some(pattern) = &matcher.title_regex {
                if pattern.len() > 1024 {
                    return Err(ConfigError::Invalid(format!(
                        "compositor.window_rules.rule[{index}].match.title_regex exceeds 1024 bytes"
                    )));
                }
                regex::RegexBuilder::new(pattern)
                    .size_limit(1 << 20)
                    .dfa_size_limit(1 << 20)
                    .build()
                    .map_err(|error| ConfigError::Invalid(format!(
                        "compositor.window_rules.rule[{index}].match.title_regex is invalid: {error}"
                    )))?;
            }
            validate_window_rule_actions(
                &rule.set,
                &format!("rule[{index}].set"),
                numbered_rule_limit,
            )?;
        }
        for (index, rule) in self.compositor.window_rules.application.iter().enumerate() {
            if rule.app_id.trim().is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "compositor.window_rules.application[{index}].app_id must not be empty"
                )));
            }
            validate_window_rule_actions(
                &rule.set,
                &format!("application[{index}]"),
                numbered_rule_limit,
            )?;
        }
        if let Some(image) = &self.shell.wallpaper.image
            && (!Path::new(image).is_absolute() || image.contains('\0'))
        {
            return Err(ConfigError::Invalid(
                "shell.wallpaper.image must be an absolute path".into(),
            ));
        }
        if self.shell.pinned_apps.len() > 64 {
            return Err(ConfigError::Invalid(
                "shell.pinned_apps must contain at most 64 desktop-file IDs".into(),
            ));
        }
        let mut pinned_apps = std::collections::HashSet::new();
        for (index, app) in self.shell.pinned_apps.iter().enumerate() {
            let app = app.trim();
            if app.is_empty()
                || app != self.shell.pinned_apps[index]
                || app.contains(['\0', '/', '\\'])
            {
                return Err(ConfigError::Invalid(format!(
                    "shell.pinned_apps[{index}] must be a desktop-file ID"
                )));
            }
            if !pinned_apps.insert(app.to_lowercase()) {
                return Err(ConfigError::Invalid(format!(
                    "shell.pinned_apps contains duplicate desktop-file ID {app:?}"
                )));
            }
        }
        self.shell.bar.validate()?;
        if self.compositor.modkey.trim().is_empty() {
            return Err(ConfigError::Invalid("compositor.modkey is empty".into()));
        }
        for output in &self.compositor.output.display {
            if output.name.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "compositor.output.display.name must not be empty".into(),
                ));
            }
            if let Some(workspaces) = &output.workspaces {
                if !(1..=MAX_PREDEFINED_WORKSPACES).contains(&workspaces.count) {
                    return Err(ConfigError::Invalid(
                        "compositor.output.display.workspaces.count must be between 1 and 4095"
                            .into(),
                    ));
                }
                if !workspaces.ids.is_empty()
                    && self.compositor.workspace.mode != WorkspaceMode::GloballyUnique
                {
                    return Err(ConfigError::Invalid(
                        "explicit workspace IDs require globally_unique workspace mode".into(),
                    ));
                }
                if workspaces.ids.len() > workspaces.count as usize
                    || workspaces.ids.iter().any(|id| !(1..=4096).contains(id))
                {
                    return Err(ConfigError::Invalid(
                        "workspace IDs must be between 1 and 4096 and fit within the configured count".into(),
                    ));
                }
                let mut unique = std::collections::HashSet::new();
                if !workspaces.ids.iter().all(|id| unique.insert(id)) {
                    return Err(ConfigError::Invalid(
                        "workspace IDs must be unique within an output rule".into(),
                    ));
                }
            }
            if let Some(mode) = &output.mode {
                parse_output_mode(mode).map_err(|error| {
                    ConfigError::Invalid(format!("compositor.output.display.mode {error}"))
                })?;
            }
        }
        for device in &self.compositor.device {
            if device.name.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "compositor.device.name must not be empty".into(),
                ));
            }
            if let Some(sensitivity) = device.sensitivity
                && (!sensitivity.is_finite() || !(-1.0..=1.0).contains(&sensitivity))
            {
                return Err(ConfigError::Invalid(
                    "compositor.device.sensitivity must be between -1.0 and 1.0".into(),
                ));
            }
        }
        Ok(())
    }
}

fn validate_window_rule_actions(
    actions: &WindowRuleActions,
    path: &str,
    predefined_workspaces: u32,
) -> Result<(), ConfigError> {
    let max_workspace = predefined_workspaces.min(10);
    if actions
        .workspace
        .is_some_and(|workspace| workspace == 0 || u32::from(workspace) > max_workspace)
    {
        return Err(ConfigError::Invalid(format!(
            "compositor.window_rules.{path}.workspace must be between 1 and {max_workspace} (the configured retained workspace range)"
        )));
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not determine Knave configuration path: {0}")]
    Path(String),
    #[error("could not read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("could not parse {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("could not parse editable document {path}: {source}")]
    Document {
        path: PathBuf,
        source: toml_edit::TomlError,
    },
    #[error("invalid Knave configuration: {0}")]
    Invalid(String),
    #[error("could not write {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
}
pub struct ConfigDocument {
    recovered: bool,
    path: PathBuf,
    document: DocumentMut,
    system: Vec<PathBuf>,
    effective_source: Option<String>,
    config: Config,
}

impl ConfigDocument {
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        Self::load_layers(path.into(), Vec::new())
    }

    fn load_layers(path: PathBuf, system: Vec<PathBuf>) -> Result<Self, ConfigError> {
        let document = layers::read(&path)?;
        let (config, effective_source) = layers::effective(&path, &document, &system)?;
        Ok(Self {
            path,
            document,
            system,
            effective_source,
            config,
            recovered: false,
        })
    }

    pub fn at_default_path() -> Result<Self, ConfigError> {
        Self::load_layers(config_path()?, layers::system_paths())
    }

    /// System configuration candidates in descending XDG priority.
    pub fn system_paths() -> Vec<PathBuf> {
        layers::system_paths()
    }

    pub fn default_path() -> Result<PathBuf, ConfigError> {
        config_path()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn source(&self) -> String {
        self.document.to_string()
    }

    /// The merged explicit settings, before applying built-in defaults.
    pub fn effective_source(&self) -> String {
        self.effective_source
            .clone()
            .unwrap_or_else(|| self.source())
    }

    /// Validate a proposed replacement for the user document against its system layers.
    pub fn with_user_source(&self, source: &str) -> Result<Self, ConfigError> {
        let document = source.parse().map_err(|source| ConfigError::Document {
            path: self.path.clone(),
            source,
        })?;
        let (config, effective_source) = layers::effective(&self.path, &document, &self.system)?;
        Ok(Self {
            recovered: self.recovered,
            path: self.path.clone(),
            document,
            system: self.system.clone(),
            effective_source,
            config,
        })
    }

    pub fn write(&mut self, config: Config) -> Result<(), ConfigError> {
        config.validate()?;
        if self.recovered {
            return Err(ConfigError::Invalid(
                "repair the original configuration before saving".into(),
            ));
        }
        let _lock = writers::lock(&self.path)?;
        self.write_locked(config)
    }

    fn write_locked(&mut self, config: Config) -> Result<(), ConfigError> {
        let mut current = Self::load_layers(self.path.clone(), self.system.clone())?;
        let merged = writers::merge(&self.config, config, &current.config)?;
        merged.validate()?;
        if current.system.is_empty() {
            apply_config(&mut current.document, &merged, &current.config);
        } else {
            layers::apply_user_changes(&mut current.document, &current.config, &merged)?;
            let (effective, source) =
                layers::effective(&current.path, &current.document, &current.system)?;
            if effective != merged {
                return Err(ConfigError::Invalid(
                    "the change cannot be represented as a user override of the system configuration".into(),
                ));
            }
            current.effective_source = source;
        }
        atomic_write(&self.path, current.source().as_bytes())?;
        current.config = merged;
        *self = current;
        Ok(())
    }

    pub fn init() -> Result<PathBuf, ConfigError> {
        let path = Self::default_path()?;
        let system = layers::system_paths();
        if system.is_empty() {
            Self::write_default_at(&path)?;
        } else {
            let _lock = writers::lock(&path)?;
            check_new_config(&path)?;
            let document = DocumentMut::new();
            layers::effective(&path, &document, &system)?;
            atomic_write(&path, b"# Add user overrides for Knave here.\n")?;
        }
        Ok(path)
    }

    pub fn write_default_at(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let path = path.into();
        let _lock = writers::lock(&path)?;
        check_new_config(&path)?;
        let mut document = Self::load(path.clone())?;
        document.write_locked(Config::default())?;
        Ok(document)
    }
}

fn check_new_config(path: &Path) -> Result<(), ConfigError> {
    if path.exists() || path.is_symlink() {
        return Err(ConfigError::Invalid(format!(
            "configuration already exists at {}",
            path.display()
        )));
    }
    Ok(())
}

/// Apply typed settings to the TOML document while retaining unrecognized keys.
fn apply_config(document: &mut DocumentMut, config: &Config, previous: &Config) {
    if let Some(table) = document
        .get("quick_settings")
        .and_then(Item::as_inline_table)
        .cloned()
    {
        document["quick_settings"] = Item::Table(table.into_table());
    }
    let quick = toml::to_string(&config.quick_settings)
        .expect("validated settings serialize")
        .parse::<DocumentMut>()
        .expect("settings TOML");
    if let Some(table) = document
        .get_mut("quick_settings")
        .and_then(Item::as_table_mut)
    {
        if config.quick_settings.charge_limit.is_none() {
            table.remove("charge_limit");
        }
        if let Some(night) = table.get_mut("night_light").and_then(Item::as_table_mut) {
            if config.quick_settings.night_light.start.is_none() {
                night.remove("start");
            }
            if config.quick_settings.night_light.end.is_none() {
                night.remove("end");
            }
        }
    }
    merge_known_table(document.as_item_mut(), "quick_settings", quick.as_table());

    notifications::apply(document, &config.notifications);
    updates::apply(document, &config.updates);
    if config.lock != previous.lock {
        lock::apply(document, &config.lock);
    }
    // Harness/config serializers may normalize the projection to an inline table.
    if let Some(table) = document
        .get("compositor")
        .and_then(Item::as_inline_table)
        .cloned()
    {
        document["compositor"] = Item::Table(table.into_table());
    }
    set_table_value(
        document,
        "shell",
        "wallpaper",
        Item::Table({
            let mut wallpaper = document
                .get("shell")
                .and_then(|s| s.get("wallpaper"))
                .cloned()
                .unwrap_or_else(|| Item::Table(Table::new()));
            wallpaper["fit"] = value(config.shell.wallpaper.fit.as_str());
            if let Some(image) = &config.shell.wallpaper.image {
                wallpaper["image"] = value(image.clone());
            } else {
                wallpaper
                    .as_table_like_mut()
                    .expect("validated wallpaper table")
                    .remove("image");
            }
            wallpaper.as_table().cloned().unwrap_or_else(|| {
                let mut table = Table::new();
                for (key, value) in wallpaper
                    .as_table_like()
                    .expect("validated wallpaper table")
                    .iter()
                {
                    table.insert(key, value.clone());
                }
                table
            })
        }),
    );
    if let Some(inline) = document
        .get("appearance")
        .and_then(Item::as_inline_table)
        .cloned()
    {
        document["appearance"] = Item::Table(inline.into_table());
    } else if !document.get("appearance").is_some_and(Item::is_table) {
        document["appearance"] = Item::Table(Table::new());
    }
    if !document["appearance"]
        .get("theme")
        .is_some_and(Item::is_table_like)
    {
        document["appearance"]["theme"] = Item::Table(Table::new());
    }
    document["appearance"]["theme"]["theme"] = value(config.appearance.theme_name.clone());
    document["appearance"]["theme"]["mode"] = value(config.appearance.theme.as_str());
    document["appearance"]["theme"]["contrast"] = value(config.appearance.contrast.as_str());
    document["appearance"]["theme"]["chroma"] = value(config.appearance.chroma.as_str());
    set_table_value(document, "portal", "enabled", value(config.portal.enabled));
    set_table_value(
        document,
        "portal",
        "reduced_motion",
        value(config.portal.reduced_motion),
    );
    set_table_value(
        document,
        "compositor",
        "scale",
        value(config.compositor.scale),
    );
    set_table_value(
        document,
        "compositor",
        "locked_power_off_seconds",
        value(i64::from(config.compositor.locked_power_off_seconds)),
    );

    set_table_value(
        document,
        "compositor",
        "idle_lock_seconds",
        value(i64::from(config.compositor.idle_lock_seconds)),
    );
    let mut layout = Table::new();
    layout["master_percent"] = value(i64::from(config.compositor.layout.master_percent));
    layout["master_position"] = value(config.compositor.layout.master_position.as_str());
    layout["new_window"] = value(config.compositor.layout.new_window.as_str());
    merge_known_table(&mut document["compositor"], "layout", &layout);
    set_table_value(
        document,
        "compositor",
        "modkey",
        value(config.compositor.modkey.clone()),
    );
    set_table_value(
        document,
        "compositor",
        "focus_cycle_order",
        value(config.compositor.focus_cycle_order.as_str()),
    );
    set_table_value(
        document,
        "compositor",
        "switch_to_new_window_workspace",
        value(config.compositor.switch_to_new_window_workspace),
    );
    if let Some(environment_file) = &config.compositor.environment_file {
        set_table_value(
            document,
            "compositor",
            "environment_file",
            value(environment_file.clone()),
        );
    } else if let Some(compositor) = document["compositor"].as_table_mut() {
        compositor.remove("environment_file");
    }
    set_table_value(
        document,
        "compositor",
        "input",
        Item::Table({
            let mut input = Table::new();
            input["tap_to_click"] = value(config.compositor.input.tap_to_click);
            input["touchpad_natural_scroll"] =
                value(config.compositor.input.touchpad_natural_scroll);
            input["mouse_natural_scroll"] = value(config.compositor.input.mouse_natural_scroll);
            input["focus_follows_mouse"] = value(config.compositor.input.focus_follows_mouse);
            input["allow_virtual_keyboard"] = value(config.compositor.input.allow_virtual_keyboard);
            input["allow_virtual_pointer"] = value(config.compositor.input.allow_virtual_pointer);
            input
        }),
    );
    let mut devices = ArrayOfTables::new();
    for device in &config.compositor.device {
        let mut table = Table::new();
        table["name"] = value(device.name.clone());
        if let Some(enabled) = device.enabled {
            table["enabled"] = value(enabled);
        }
        if let Some(tap_to_click) = device.tap_to_click {
            table["tap_to_click"] = value(tap_to_click);
        }
        if let Some(tap_and_drag) = device.tap_and_drag {
            table["tap_and_drag"] = value(tap_and_drag);
        }
        if let Some(drag_lock) = device.drag_lock {
            table["drag_lock"] = value(drag_lock);
        }
        if let Some(natural_scroll) = device.natural_scroll {
            table["natural_scroll"] = value(natural_scroll);
        }
        if let Some(disable_while_typing) = device.disable_while_typing {
            table["disable_while_typing"] = value(disable_while_typing);
        }
        if let Some(middle_emulation) = device.middle_emulation {
            table["middle_emulation"] = value(middle_emulation);
        }
        if let Some(left_handed) = device.left_handed {
            table["left_handed"] = value(left_handed);
        }
        if let Some(sensitivity) = device.sensitivity {
            table["sensitivity"] = value(sensitivity);
        }
        if let Some(accel_profile) = device.accel_profile {
            table["accel_profile"] = value(accel_profile.as_str());
        }
        if let Some(scroll_method) = device.scroll_method {
            table["scroll_method"] = value(scroll_method.as_str());
        }
        if let Some(scroll_button) = device.scroll_button {
            table["scroll_button"] = value(i64::from(scroll_button));
        }
        if let Some(click_method) = device.click_method {
            table["click_method"] = value(click_method.as_str());
        }
        devices.push(table);
    }
    document["compositor"]["device"] = Item::ArrayOfTables(devices);
    let defaults = WindowAppearance::default();
    let mut appearance = toml::to_string(&config.compositor.appearance)
        .expect("validated appearance is serializable")
        .parse::<DocumentMut>()
        .expect("serialized appearance is TOML");
    // Theme-derived window colors and focused shadows stay implicit during
    // unrelated settings writes. Existing source tables remain untouched by
    // the leaf merge, while nondefault values are still serialized.
    for (profile, current, default, previous) in [
        (
            "focused",
            &config.compositor.appearance.focused,
            &defaults.focused,
            &previous.compositor.appearance.focused,
        ),
        (
            "unfocused",
            &config.compositor.appearance.unfocused,
            &defaults.unfocused,
            &previous.compositor.appearance.unfocused,
        ),
    ] {
        let table = appearance[profile]
            .as_table_mut()
            .expect("serialized focus profile is a table");
        if current.border_color == default.border_color
            && previous.border_color == default.border_color
        {
            table.remove("border_color");
        }
        if profile == "focused"
            && current.shadows == default.shadows
            && previous.shadows == default.shadows
        {
            table.remove("shadows");
        }
    }
    merge_known_table(
        &mut document["compositor"],
        "appearance",
        appearance.as_table(),
    );
    if config.compositor.keyboard != previous.compositor.keyboard {
        let k = &config.compositor.keyboard;
        let mut table = Table::new();
        table["layout"] = value(k.layout.clone());
        table["variant"] = value(k.variant.clone());
        table["options"] = value(k.options.clone());
        table["repeat_rate"] = value(i64::from(k.repeat_rate));
        table["repeat_delay_ms"] = value(i64::from(k.repeat_delay_ms));
        merge_known_table(&mut document["compositor"], "keyboard", &table);
    }
    let mut titlebar = Table::new();
    titlebar["enabled"] = value(config.compositor.titlebar.enabled);
    merge_known_table(&mut document["compositor"], "titlebar", &titlebar);
    if config.compositor.output != previous.compositor.output {
        let mut output = Table::new();
        output["mirror"] = value(config.compositor.output.mirror);
        output["layout"] = value(config.compositor.output.layout.as_str());
        if !config.compositor.output.display.is_empty()
            || !previous.compositor.output.display.is_empty()
        {
            let mut displays = ArrayOfTables::new();
            for display in &config.compositor.output.display {
                let mut table = Table::new();
                table["name"] = value(display.name.clone());
                if let Some(mode) = &display.mode {
                    table["mode"] = value(mode.clone());
                }
                if let Some(vrr) = display.vrr {
                    table["vrr"] = value(vrr.as_str());
                }
                if let Some(hdr) = display.hdr {
                    table["hdr"] = value(hdr);
                }
                if let Some(sdr_brightness) = display.sdr_brightness {
                    table["sdr_brightness"] = value(sdr_brightness);
                }
                if let Some(color_management) = display.color_management {
                    table["color_management"] = value(color_management);
                }
                if let Some(transform) = display.transform {
                    table["transform"] = value(transform.as_str());
                }
                if let Some(scale) = display.scale {
                    table["scale"] = value(scale);
                }
                if let Some([x, y]) = display.position {
                    let mut pos = Array::new();
                    pos.push(i64::from(x));
                    pos.push(i64::from(y));
                    table["position"] = Item::Value(pos.into());
                }
                if let Some(workspaces) = &display.workspaces {
                    let mut policy = Table::new();
                    policy["count"] = value(i64::from(workspaces.count));
                    policy["dynamic"] = value(workspaces.dynamic);
                    if !workspaces.ids.is_empty() {
                        let ids: toml_edit::Array =
                            workspaces.ids.iter().map(|id| i64::from(*id)).collect();
                        policy["ids"] = value(ids);
                    }
                    table["workspaces"] = Item::Table(policy);
                }
                displays.push(table);
            }
            output["display"] = Item::ArrayOfTables(displays);
        }
        merge_known_table(&mut document["compositor"], "output", &output);
    }
    if config.compositor.game_mode != previous.compositor.game_mode {
        let gm = &config.compositor.game_mode;
        let mut table = Table::new();
        table["mode"] = value(gm.mode.as_str());
        table["allow_tearing"] = value(gm.allow_tearing);
        table["auto_vrr"] = value(gm.auto_vrr);
        table["frame_pacing"] = value(gm.frame_pacing);
        merge_known_table(&mut document["compositor"], "game_mode", &table);
    }
    let mut workspace = Table::new();
    workspace["mode"] = value(match config.compositor.workspace.mode {
        WorkspaceMode::Independent => "independent",
        WorkspaceMode::Synchronized => "synchronized",
        WorkspaceMode::GloballyUnique => "globally_unique",
    });
    workspace["skip_empty"] = value(config.compositor.workspace.skip_empty);
    workspace["predefined"] = value(i64::from(config.compositor.workspace.predefined));
    merge_known_table(&mut document["compositor"], "workspace", &workspace);
    let window_rules = toml::to_string(&config.compositor.window_rules)
        .expect("validated window rules are serializable")
        .parse::<DocumentMut>()
        .expect("serialized window rules are TOML");
    merge_known_table(
        &mut document["compositor"],
        "window_rules",
        window_rules.as_table(),
    );
    gesture::write(&mut document["compositor"], &config.compositor.gesture);
    let mut bindings = ArrayOfTables::new();
    for binding in &config.compositor.bind {
        let mut table = Table::new();
        table["keys"] = value(binding.keys.clone());
        table["dispatch"] = value(binding.dispatch.clone());
        let mut args = Array::new();
        for arg in &binding.args {
            args.push(arg.clone());
        }
        table["args"] = Item::Value(args.into());
        bindings.push(table);
    }
    document["compositor"]["bind"] = Item::ArrayOfTables(bindings);
    set_table_value(
        document,
        "session",
        "backend",
        value(format!("{:?}", config.session.backend).to_lowercase()),
    );
    set_table_value(
        document,
        "session",
        "restart_on_failure",
        value(config.session.restart_on_failure),
    );
    set_table_value(
        document,
        "session",
        "window_controls",
        value(config.session.window_controls.as_str()),
    );
    let mut startup = ArrayOfTables::new();
    for entry in &config.session.startup {
        let mut table = Table::new();
        let mut command = Array::new();
        for part in &entry.command {
            command.push(part.as_str());
        }
        table["command"] = Item::Value(command.into());
        startup.push(table);
    }
    document["session"]["startup"] = Item::ArrayOfTables(startup);
    set_table_value(
        document,
        "shell",
        "start_bar",
        value(config.shell.start_bar),
    );
    set_table_value(
        document,
        "shell",
        "start_overview_service",
        value(config.shell.start_overview_service),
    );
    let existing_pins = document
        .get("shell")
        .and_then(Item::as_table)
        .and_then(|shell| shell.get("pinned_apps"))
        .and_then(Item::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(toml_edit::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    if existing_pins.as_deref() != Some(config.shell.pinned_apps.as_slice()) {
        let mut pinned_apps = Array::new();
        for app in &config.shell.pinned_apps {
            pinned_apps.push(app.as_str());
        }
        set_table_value(
            document,
            "shell",
            "pinned_apps",
            Item::Value(pinned_apps.into()),
        );
    }
    bar::write(&mut document["shell"], &config.shell.bar);
}

fn set_table_value(document: &mut DocumentMut, section: &str, key: &str, item: Item) {
    if !document.get(section).is_some_and(Item::is_table) {
        document[section] = Item::Table(Table::new());
    }
    document[section]
        .as_table_mut()
        .expect("section was initialized as a table")[key] = item;
}

// Merge leaves so unknown nested source data survives settings writes.
fn merge_known_table(parent: &mut Item, key: &str, source: &Table) {
    if parent
        .as_table_like()
        .and_then(|table| table.get(key))
        .is_none()
    {
        parent[key] = Item::Table(Table::new());
    }
    merge_table_leaves(&mut parent[key], source);
}

fn merge_table_leaves(destination: &mut Item, source: &Table) {
    let target = destination
        .as_table_like_mut()
        .expect("parsed settings table");
    for (key, value) in source.iter() {
        if let Some(table) = value.as_table() {
            if target.get(key).is_none() {
                target.insert(key, Item::Table(Table::new()));
            }
            merge_table_leaves(target.get_mut(key).expect("table initialized"), table);
        } else if let Some(tables) = value.as_array_of_tables() {
            if target.get(key).and_then(Item::as_array_of_tables).is_none() {
                target.insert(key, Item::ArrayOfTables(ArrayOfTables::new()));
            }
            merge_array_of_tables(
                target.get_mut(key).expect("array of tables initialized"),
                tables,
            );
        } else if value.as_array().is_some_and(Array::is_empty)
            && target
                .get(key)
                .is_some_and(|item| item.as_array_of_tables().is_some())
        {
            merge_array_of_tables(
                target.get_mut(key).expect("existing array of tables"),
                &ArrayOfTables::new(),
            );
        } else {
            if let Some(existing) = target.get_mut(key) {
                replace_value_preserving_decor(existing, value);
            } else {
                target.insert(key, value.clone());
            }
        }
    }
}

fn replace_value_preserving_decor(destination: &mut Item, source: &Item) {
    if let (Some(existing), Some(source)) = (destination.as_value_mut(), source.as_value()) {
        let decor = existing.decor().clone();
        let mut value = source.clone();
        *value.decor_mut() = decor;
        *existing = value;
    } else {
        *destination = source.clone();
    }
}

fn merge_array_of_tables(destination: &mut Item, source: &ArrayOfTables) {
    let target = destination
        .as_array_of_tables_mut()
        .expect("window-rule entries are an array of tables");
    while target.len() > source.len() {
        target.remove(target.len() - 1);
    }
    for (index, source_table) in source.iter().enumerate() {
        if let Some(destination_table) = target.get_mut(index) {
            let mut entry = Item::Table(destination_table.clone());
            merge_table_leaves(&mut entry, source_table);
            *destination_table = entry.as_table().expect("merged entry is a table").clone();
        } else {
            target.push(source_table.clone());
        }
    }
}

fn atomic_write(path: &Path, contents: &[u8]) -> Result<(), ConfigError> {
    // Resolve before choosing the temporary directory so rename stays on the target filesystem.
    let failure = |source| ConfigError::Write {
        path: path.to_owned(),
        source,
    };
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => fs::canonicalize(path).map_err(failure)?,
        Ok(_) => path.to_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.to_owned(),
        Err(e) => return Err(failure(e)),
    };
    let path = target.as_path();
    use std::os::unix::fs::PermissionsExt;
    let permissions = match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Some(fs::Permissions::from_mode(
            meta.permissions().mode() & 0o777,
        )),
        Ok(_) => {
            return Err(failure(std::io::Error::other(
                "configuration target is not a regular file",
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(failure(e)),
    };
    let mode = permissions.as_ref().map_or(0o600, |p| p.mode());
    replace_file(path, contents, mode, permissions)
}

fn atomic_write_mode(path: &Path, contents: &[u8], mode: u32) -> Result<(), ConfigError> {
    replace_file(path, contents, mode, None)
}

fn replace_file(
    path: &Path,
    contents: &[u8],
    mode: u32,
    permissions: Option<fs::Permissions>,
) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let failure = |source| ConfigError::Write {
        path: path.to_owned(),
        source,
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|source| ConfigError::Write {
            path: path.to_path_buf(),
            source: std::io::Error::other(source),
        })?
        .as_nanos();
    use std::os::unix::fs::OpenOptionsExt;
    let temporary = path.with_extension(format!("tmp.{}.{}", std::process::id(), stamp));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temporary)
            .map_err(|source| ConfigError::Write {
                path: temporary.clone(),
                source,
            })?;
        if let Some(mode) = permissions {
            file.set_permissions(mode).map_err(failure)?;
        }
        file.write_all(contents)
            .map_err(|source| ConfigError::Write {
                path: temporary.clone(),
                source,
            })?;
        file.sync_all().map_err(|source| ConfigError::Write {
            path: temporary.clone(),
            source,
        })?;
        fs::rename(&temporary, path).map_err(|source| ConfigError::Write {
            path: path.to_path_buf(),
            source,
        })?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(failure)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn config_path() -> Result<PathBuf, ConfigError> {
    if let Some(path) = std::env::var_os("KNAVE_CONFIG") {
        return Ok(path.into());
    }
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(path.join("knave/config.toml"));
    }
    let home =
        std::env::var_os("HOME").ok_or_else(|| ConfigError::Path("HOME is not set".into()))?;
    Ok(PathBuf::from(home).join(".config/knave/config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_apps_reject_paths_and_preserve_array_comments_on_unrelated_writes() {
        let mut config = Config::default();
        for path in [
            "/usr/share/applications/firefox.desktop",
            "apps\\firefox.desktop",
        ] {
            config.shell.pinned_apps = vec![path.into()];
            assert!(
                config.validate().is_err(),
                "accepted path-shaped ID {path:?}"
            );
        }
        config.shell.pinned_apps = vec!["firefox.desktop".into()];
        config.validate().unwrap();

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            "[shell]\npinned_apps = [\n  \"firefox.desktop\", # keep this note\n  # \"disabled.desktop\",\n]\n",
        )
        .unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        let mut config = document.config().clone();
        config.shell.start_bar = false;
        document.write(config).unwrap();
        assert!(document.source().contains("# keep this note"));
        assert!(document.source().contains("# \"disabled.desktop\","));
    }

    #[test]
    fn compositor_policy_defaults_validate_and_preserve_unknown_options() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            "[compositor]\nunknown_option = 7\n[compositor.input]\nunknown_input = true\n",
        )
        .unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(
            document.config().compositor.focus_cycle_order,
            FocusCycleOrder::Layout
        );
        assert!(document.config().compositor.input.focus_follows_mouse);
        assert!(document.config().compositor.input.allow_virtual_keyboard);
        let mut config = document.config().clone();
        config.compositor.focus_cycle_order = FocusCycleOrder::Mru;
        config.compositor.input.focus_follows_mouse = false;
        config.compositor.input.allow_virtual_keyboard = false;
        document.write(config).unwrap();
        let reloaded = ConfigDocument::load(&path).unwrap();
        assert_eq!(
            reloaded.config().compositor.focus_cycle_order,
            FocusCycleOrder::Mru
        );
        assert!(!reloaded.config().compositor.input.focus_follows_mouse);
        assert!(!reloaded.config().compositor.input.allow_virtual_keyboard);
        assert!(document.source().contains("unknown_option = 7"));
        assert!(document.source().contains("focus_follows_mouse = false"));
        assert!(document.source().contains("allow_virtual_keyboard = false"));
    }

    #[test]
    fn locked_power_timeout_defaults_validates_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[compositor]\nunknown_layout_option = 42\n").unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().compositor.locked_power_off_seconds, 60);
        let mut config = document.config().clone();
        for invalid in [86401, u32::MAX] {
            config.compositor.locked_power_off_seconds = invalid;
            assert!(document.write(config.clone()).is_err());
        }
        for valid in [0, 600, 86400] {
            config.compositor.locked_power_off_seconds = valid;
            document.write(config.clone()).unwrap();
            assert_eq!(
                ConfigDocument::load(&path)
                    .unwrap()
                    .config()
                    .compositor
                    .locked_power_off_seconds,
                valid
            );
            assert!(document.source().contains("unknown_layout_option = 42"));
        }
    }
    #[test]
    fn idle_timeout_defaults_validates_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[compositor]\nunknown_layout_option = 42\n").unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().compositor.idle_lock_seconds, 600);
        let mut config = document.config().clone();
        for invalid in [86401, u32::MAX] {
            config.compositor.idle_lock_seconds = invalid;
            assert!(document.write(config.clone()).is_err());
        }
        for valid in [0, 600, 86400] {
            config.compositor.idle_lock_seconds = valid;
            document.write(config.clone()).unwrap();
            assert_eq!(
                ConfigDocument::load(&path)
                    .unwrap()
                    .config()
                    .compositor
                    .idle_lock_seconds,
                valid
            );
            assert!(document.source().contains("unknown_layout_option = 42"));
        }
    }

    #[test]
    fn keyboard_settings_round_trip_and_keep_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[compositor.keyboard]\nextra = 42\n").unwrap();
        let mut doc = ConfigDocument::load(&path).unwrap();
        let mut config = doc.config().clone();
        assert_eq!(config.compositor.keyboard, KeyboardConfig::default());
        config.compositor.keyboard = KeyboardConfig {
            layout: "us,de".into(),
            variant: ",nodeadkeys".into(),
            options: "grp:alt_shift_toggle".into(),
            repeat_rate: 0,
            repeat_delay_ms: 350,
        };
        doc.write(config.clone()).unwrap();
        assert_eq!(
            ConfigDocument::load(&path)
                .unwrap()
                .config()
                .compositor
                .keyboard,
            config.compositor.keyboard
        );
        assert!(doc.source().contains("extra = 42"));
        config.compositor.keyboard.repeat_rate = 201;
        assert!(doc.write(config.clone()).is_err());
        config.compositor.keyboard.repeat_rate = 25;
        config.compositor.keyboard.layout = "us,,de".into();
        assert!(doc.write(config).is_err());
    }

    #[test]
    fn layout_config_defaults_validates_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            "[compositor]\nunknown_layout_option = 42\n[compositor.layout]\nfuture_option = true\n",
        )
        .unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().compositor.layout.master_percent, 50);
        assert_eq!(
            document.config().compositor.layout.master_position,
            MasterPosition::Left
        );
        assert_eq!(
            document.config().compositor.layout.new_window,
            NewWindowPlacement::StackEnd
        );
        let mut config = document.config().clone();
        for invalid in [0, 9, 91, 255] {
            config.compositor.layout.master_percent = invalid;
            assert!(document.write(config.clone()).is_err());
        }
        for (percent, position, new_window) in [
            (10, MasterPosition::Right, NewWindowPlacement::Master),
            (60, MasterPosition::Top, NewWindowPlacement::StackStart),
            (
                75,
                MasterPosition::Bottom,
                NewWindowPlacement::BeforeFocused,
            ),
            (90, MasterPosition::Left, NewWindowPlacement::AfterFocused),
            (50, MasterPosition::Left, NewWindowPlacement::StackEnd),
        ] {
            config.compositor.layout = LayoutConfig {
                master_percent: percent,
                master_position: position,
                new_window,
            };
            document.write(config.clone()).unwrap();
            let reloaded = ConfigDocument::load(&path).unwrap();
            assert_eq!(
                reloaded.config().compositor.layout,
                config.compositor.layout
            );
            assert!(document.source().contains("unknown_layout_option = 42"));
            assert!(document.source().contains("future_option = true"));
        }
    }

    #[test]
    fn compositor_scale_defaults_validates_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[compositor]\ncustom_output_option = 42\n").unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().compositor.scale, 1.0);
        let mut config = document.config().clone();
        for invalid in [f64::NAN, f64::INFINITY, 0.99, 4.01] {
            config.compositor.scale = invalid;
            assert!(document.write(config.clone()).is_err());
        }
        for valid in [1.0, 1.25, 1.5, 4.0] {
            config.compositor.scale = valid;
            document.write(config.clone()).unwrap();
            assert_eq!(
                ConfigDocument::load(&path)
                    .unwrap()
                    .config()
                    .compositor
                    .scale,
                valid
            );
            assert!(document.source().contains("custom_output_option = 42"));
        }
    }

    #[test]
    fn portal_defaults_validate_and_preserve_unknown_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[portal]\ncustom_option = 42\n").unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().portal, PortalConfig::default());
        let mut config = document.config().clone();
        config.portal.reduced_motion = true;
        document.write(config.clone()).unwrap();
        assert!(document.source().contains("custom_option = 42"));
        for removed in ["color_scheme", "accent_color", "high_contrast"] {
            assert!(!document.source().contains(removed), "{removed}");
        }
        assert!(
            ConfigDocument::load(&path)
                .unwrap()
                .config()
                .portal
                .reduced_motion
        );
    }

    #[test]
    fn theme_defaults_to_system_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[appearance]\ncustom_option = 42\n").unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().appearance.theme, Theme::System);
        assert_eq!(
            document.config().appearance.contrast,
            ContrastPreference::Standard
        );
        assert_eq!(
            document.config().appearance.chroma,
            ChromaPreference::FullColor
        );

        let mut config = document.config().clone();
        config.appearance.theme = Theme::Dark;
        document.write(config.clone()).unwrap();
        assert!(document.source().contains("custom_option = 42"));
        assert_eq!(
            ConfigDocument::load(&path)
                .unwrap()
                .config()
                .appearance
                .theme,
            Theme::Dark
        );

        config.appearance.theme = Theme::Light;
        document.write(config).unwrap();
        assert_eq!(
            ConfigDocument::load(&path)
                .unwrap()
                .config()
                .appearance
                .theme,
            Theme::Light
        );
    }

    #[test]
    fn named_theme_round_trips_and_preserves_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[appearance.theme]\ntheme = 'dracula'\nmode = 'light'\ncontrast = 'high'\nchroma = 'monochrome'\nextra = 42\n",
        )
        .unwrap();
        let mut doc = ConfigDocument::load(&path).unwrap();
        assert_eq!(doc.config().appearance.theme_name, "dracula");
        assert_eq!(doc.config().appearance.theme, Theme::Light);
        assert_eq!(doc.config().appearance.contrast, ContrastPreference::High);
        assert_eq!(doc.config().appearance.chroma, ChromaPreference::Monochrome);
        doc.write(doc.config().clone()).unwrap();
        assert!(doc.source().contains("extra = 42"));
        assert_eq!(ConfigDocument::load(&path).unwrap().config(), doc.config());
        let mut invalid = doc.config().clone();
        invalid.appearance.theme_name = "../outside".into();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn inline_named_theme_keeps_unknown_fields_when_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[appearance]\ntheme = { theme = 'test', mode = 'dark', custom = 7 }\n",
        )
        .unwrap();
        let mut doc = ConfigDocument::load(&path).unwrap();
        let mut config = doc.config().clone();
        config.appearance.theme = Theme::Light;
        doc.write(config).unwrap();
        assert!(doc.source().contains("custom = 7"));
        assert_eq!(
            ConfigDocument::load(&path)
                .unwrap()
                .config()
                .appearance
                .theme,
            Theme::Light
        );
    }

    #[test]
    fn inline_appearance_preserves_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "appearance = { theme = { theme = 'knave', mode = 'dark' }, custom = 7 }\n",
        )
        .unwrap();
        let mut doc = ConfigDocument::load(&path).unwrap();
        doc.write(doc.config().clone()).unwrap();
        assert!(doc.source().contains("custom = 7"));
        assert_eq!(
            ConfigDocument::load(&path)
                .unwrap()
                .config()
                .appearance
                .theme,
            Theme::Dark
        );
    }

    #[test]
    fn theme_effective_scheme_resolves_system_to_dark() {
        assert_eq!(Theme::System.effective(), Theme::Dark);
        assert_eq!(Theme::Dark.effective(), Theme::Dark);
        assert_eq!(Theme::Light.effective(), Theme::Light);
        assert!(!Theme::System.is_light());
        assert!(Theme::Light.is_light());
        assert_eq!(Theme::System.color_scheme(), 1);
        assert_eq!(Theme::Dark.color_scheme(), 1);
        assert_eq!(Theme::Light.color_scheme(), 2);
    }

    #[test]
    fn unknown_theme_value_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[appearance]\ntheme = \"midnight\"\n").unwrap();
        assert!(ConfigDocument::load(&path).is_err());
    }

    #[test]
    fn legacy_scalar_theme_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[appearance]\ntheme = \"dark\"\n").unwrap();
        assert!(ConfigDocument::load(&path).is_err());
    }

    #[test]
    fn wallpaper_round_trip_clear_and_validation_preserve_unknown_options() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[shell.wallpaper]\nfuture_option = 42\n").unwrap();
        let mut doc = ConfigDocument::load(&path).unwrap();
        let mut config = doc.config().clone();
        assert!(config.shell.wallpaper.image.is_none());
        config.shell.wallpaper.image = Some("relative.png".into());
        assert!(doc.write(config.clone()).is_err());
        config.shell.wallpaper.image = Some("/tmp/wallpaper.png".into());
        config.shell.wallpaper.fit = WallpaperFit::Contain;
        doc.write(config.clone()).unwrap();
        assert_eq!(
            ConfigDocument::load(&path)
                .unwrap()
                .config()
                .shell
                .wallpaper,
            config.shell.wallpaper
        );
        config.shell.wallpaper.image = None;
        doc.write(config).unwrap();
        assert!(doc.source().contains("future_option = 42"));
        assert!(
            ConfigDocument::load(path)
                .unwrap()
                .config()
                .shell
                .wallpaper
                .image
                .is_none()
        );
    }

    #[test]
    fn workspace_navigation_defaults_and_round_trip_preserve_source() {
        assert_eq!(Config::default().compositor.workspace.predefined, 1);
        assert!(!Config::default().compositor.workspace.skip_empty);
        for (name, source) in [
            (
                "table",
                "[compositor.workspace]\nskip_empty = true\nfuture_option = 42\n",
            ),
            (
                "inline",
                "compositor = { workspace = {skip_empty = true, future_option = 42} }\n",
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join(format!("{name}.toml"));
            fs::write(&path, source).unwrap();
            let mut document = ConfigDocument::load(&path).unwrap();
            assert!(document.config().compositor.workspace.skip_empty);
            let mut config = document.config().clone();
            config.compositor.workspace.skip_empty = false;
            document.write(config).unwrap();
            assert!(document.source().contains("future_option = 42"));
            assert!(
                !ConfigDocument::load(path)
                    .unwrap()
                    .config()
                    .compositor
                    .workspace
                    .skip_empty
            );
        }
        assert!(toml::from_str::<Config>("[compositor.workspace]\nskip_empty = 'true'\n").is_err());
        let mut config = Config::default();
        config.compositor.workspace.predefined = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn defaults_validate() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn startup_command_entries_round_trip_and_reject_empty_executables() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            "[[session.startup]]\ncommand = [\"kitty\"]\n\
             [[session.startup]]\ncommand = [\"xterm\", \"-fa\", \"monospace\"]\n",
        )
        .unwrap();

        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().session.startup.len(), 2);
        document.write(document.config().clone()).unwrap();
        assert_eq!(
            ConfigDocument::load(path).unwrap().config().session.startup,
            vec![
                StartupCommand {
                    command: vec!["kitty".into()],
                },
                StartupCommand {
                    command: vec!["xterm".into(), "-fa".into(), "monospace".into()],
                },
            ]
        );

        let mut config = Config::default();
        config
            .session
            .startup
            .push(StartupCommand { command: vec![] });
        assert!(config.validate().is_err());
    }

    #[test]
    fn overview_service_can_be_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[shell]\nstart_overview_service = false\n").unwrap();

        let document = ConfigDocument::load(&path).unwrap();
        assert!(!document.config().shell.start_overview_service);
    }

    #[test]
    fn unknown_toml_is_preserved_when_known_values_change() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            "custom_value = \"keep\"\n[session]\nbackend = \"auto\"\n",
        )
        .unwrap();

        let mut document = ConfigDocument::load(&path).unwrap();
        let mut config = document.config().clone();
        config.session.restart_on_failure = false;
        config.compositor.bind.push(CompositorBinding {
            keys: "MOD+Q".into(),
            dispatch: "close".into(),
            args: vec!["--force".into()],
        });

        document.write(config).unwrap();

        let output = fs::read_to_string(path).unwrap();
        assert!(output.contains("custom_value = \"keep\""));
        assert!(output.contains("restart_on_failure = false"));
        assert!(output.contains("[compositor]"));
        assert!(output.contains("[[compositor.bind]]"));
        assert!(output.contains(r#"args = ["--force"]"#));
    }
    #[test]
    fn clearing_optional_environment_file_removes_known_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[compositor]\nenvironment_file = \"environment\"\n").unwrap();

        let mut document = ConfigDocument::load(&path).unwrap();
        let mut config = document.config().clone();
        config.compositor.environment_file = None;
        document.write(config).unwrap();

        let output = fs::read_to_string(path).unwrap();
        assert!(!output.contains("environment_file"));
    }

    #[test]
    fn output_rules_round_trip_validate_and_preserve_unknown_options() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            r#"[compositor]
future_option = 9

[[compositor.output.display]]
name = "eDP-1"
mode = "1920x1080@120"
vrr = "on"

[[compositor.output.display]]
name = "DP-*"
mode = "2560x1440"
vrr = "fullscreen"
"#,
        )
        .unwrap();

        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().compositor.output.display.len(), 2);
        assert_eq!(document.config().compositor.output.display[0].name, "eDP-1");
        assert_eq!(
            document.config().compositor.output.display[0]
                .mode
                .as_deref(),
            Some("1920x1080@120")
        );
        assert_eq!(
            document.config().compositor.output.display[0].vrr,
            Some(VrrMode::On)
        );
        assert_eq!(document.config().compositor.output.display[1].name, "DP-*");
        assert_eq!(
            document.config().compositor.output.display[1]
                .mode
                .as_deref(),
            Some("2560x1440")
        );
        assert_eq!(
            document.config().compositor.output.display[1].vrr,
            Some(VrrMode::Fullscreen)
        );

        assert_eq!(
            parse_output_mode("1920x1080").unwrap(),
            ParsedOutputMode {
                width: 1920,
                height: 1080,
                refresh_mhz: None,
            }
        );
        assert_eq!(
            parse_output_mode("1920x1080@59.94").unwrap(),
            ParsedOutputMode {
                width: 1920,
                height: 1080,
                refresh_mhz: Some(59_940),
            }
        );
        for bad_mode in [
            "",
            "1920",
            "0x1080",
            "1920x0",
            "1920x1080@",
            "1920x1080@0",
            "1920x1080@NaN",
            "1920x1080@1001",
            " 1920x1080",
        ] {
            let mut bad = document.config().clone();
            bad.compositor.output.display[0].mode = Some(bad_mode.into());
            assert!(bad.validate().is_err(), "expected {bad_mode:?} to fail");
        }

        let mut invalid = document.config().clone();
        invalid.compositor.output.display[0].name = "   ".into();
        assert!(invalid.validate().is_err());

        assert!(
            toml::from_str::<Config>(
                "[[compositor.output.display]]\nname = \"DP-1\"\nvrr = \"auto\"\n"
            )
            .is_err()
        );

        let mut edited = document.config().clone();
        edited.compositor.output.display[0] = DisplayConfig {
            name: "HDMI-A-1".into(),
            mode: Some("3840x2160@60".into()),
            vrr: Some(VrrMode::Off),
            hdr: None,
            sdr_brightness: None,
            color_management: None,
            transform: None,
            scale: None,
            position: None,
            workspaces: None,
        };
        document.write(edited).unwrap();

        let reloaded = ConfigDocument::load(&path).unwrap();
        assert_eq!(
            reloaded.config().compositor.output.display[0].name,
            "HDMI-A-1"
        );
        assert_eq!(
            reloaded.config().compositor.output.display[0]
                .mode
                .as_deref(),
            Some("3840x2160@60")
        );
        assert_eq!(
            reloaded.config().compositor.output.display[0].vrr,
            Some(VrrMode::Off)
        );
        assert_eq!(
            reloaded.config().compositor.output.display[1]
                .mode
                .as_deref(),
            Some("2560x1440")
        );
        assert_eq!(
            reloaded.config().compositor.output.display[1].vrr,
            Some(VrrMode::Fullscreen)
        );
        assert!(reloaded.source().contains("future_option = 9"));
    }

    #[test]
    fn absent_output_rules_write_no_table() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let mut document = ConfigDocument::load(&path).unwrap();
        document.write(Config::default()).unwrap();
        assert!(!document.source().contains("output"));
    }

    #[test]
    fn device_rules_round_trip_validate_and_preserve_unknown_options() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            r#"[compositor]
future_option = 7

[[compositor.device]]
name = "Example Touchpad"
sensitivity = 0.4

[[compositor.device]]
name = "*Receiver Mouse"
enabled = false
"#,
        )
        .unwrap();

        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(document.config().compositor.device.len(), 2);
        let touchpad = &document.config().compositor.device[0];
        assert_eq!(touchpad.name, "Example Touchpad");
        assert_eq!(touchpad.sensitivity, Some(0.4));
        assert_eq!(touchpad.enabled, None);

        let mut config = document.config().clone();
        for invalid in [f64::NAN, 1.5, -1.5] {
            config.compositor.device[0].sensitivity = Some(invalid);
            assert!(config.validate().is_err());
        }
        config.compositor.device[0].sensitivity = Some(-1.0);
        config.compositor.device[0].name = "   ".into();
        assert!(config.validate().is_err());

        config.compositor.device[0] = CompositorDeviceConfig {
            name: "AT Translated Set 2 keyboard".into(),
            enabled: Some(false),
            tap_to_click: None,
            tap_and_drag: None,
            drag_lock: None,
            natural_scroll: None,
            disable_while_typing: None,
            middle_emulation: None,
            left_handed: None,
            sensitivity: None,
            accel_profile: Some(DeviceAccelProfile::Flat),
            scroll_method: Some(DeviceScrollMethod::TwoFinger),
            scroll_button: Some(272),
            click_method: Some(DeviceClickMethod::Clickfinger),
        };
        document.write(config).unwrap();

        let reloaded = ConfigDocument::load(&path).unwrap();
        let device = &reloaded.config().compositor.device[0];
        assert_eq!(device.name, "AT Translated Set 2 keyboard");
        assert_eq!(device.enabled, Some(false));
        assert_eq!(device.accel_profile, Some(DeviceAccelProfile::Flat));
        assert_eq!(device.scroll_method, Some(DeviceScrollMethod::TwoFinger));
        assert_eq!(device.scroll_button, Some(272));
        assert_eq!(device.click_method, Some(DeviceClickMethod::Clickfinger));
        assert_eq!(reloaded.config().compositor.device.len(), 2);
        // Unknown keys outside a rewritten device rule survive.
        assert!(reloaded.source().contains("future_option = 7"));
    }

    #[test]
    fn window_rules_parse_validate_and_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            r#"
[compositor.window_rules]
apply = "on_open"
[compositor.workspace]
predefined = 3
[[compositor.window_rules.application]]
app_id = "firefox"
workspace = 3
vendor_option = 7 # Vendor metadata is not part of the typed schema and must survive writes.
[[compositor.window_rules.rule]]
name = "Firefox picture-in-picture"
[compositor.window_rules.rule.match]
app_id = "firefox"
title_regex = '(?i)picture[\s-]*in[\s-]*picture'
[compositor.window_rules.rule.set]
placement = "floating"
center = true
stay_on_top = true
"#,
        )
        .unwrap();

        let mut document = ConfigDocument::load(&path).unwrap();
        assert_eq!(
            document.config().compositor.window_rules.application[0].app_id,
            "firefox"
        );
        assert_eq!(
            document.config().compositor.window_rules.application[0]
                .set
                .workspace,
            Some(3)
        );
        assert_eq!(
            document.config().compositor.window_rules.rule[0]
                .matcher
                .title_regex
                .as_deref(),
            Some(r"(?i)picture[\s-]*in[\s-]*picture")
        );
        document.write(document.config().clone()).unwrap();
        let reloaded = ConfigDocument::load(&path).unwrap();
        assert_eq!(
            reloaded.config().compositor.window_rules,
            document.config().compositor.window_rules
        );
        assert!(
            reloaded
                .source()
                .contains("Vendor metadata is not part of the typed schema")
        );
        assert!(reloaded.source().contains("vendor_option = 7"));

        let mut invalid = reloaded.config().clone();
        invalid.compositor.window_rules.rule[0].matcher.title_regex = Some("(".into());
        assert!(
            invalid
                .validate()
                .unwrap_err()
                .to_string()
                .contains("title_regex is invalid")
        );
        invalid.compositor.window_rules.rule[0].matcher.title_regex = Some("x".repeat(1025));
        assert!(
            invalid
                .validate()
                .unwrap_err()
                .to_string()
                .contains("exceeds 1024 bytes")
        );
        invalid.compositor.window_rules.rule[0].matcher.title_regex = Some("valid".into());
        invalid.compositor.window_rules.application[0].set.workspace = Some(4);
        assert!(
            invalid
                .validate()
                .unwrap_err()
                .to_string()
                .contains("workspace must be between 1 and 3")
        );
    }

    #[test]
    fn absent_device_rules_write_no_table() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let mut document = ConfigDocument::load(&path).unwrap();
        document.write(Config::default()).unwrap();
        assert!(!document.source().contains("device"));
    }

    #[test]
    fn titlebar_and_window_controls_defaults_round_trip_and_preserve_unknown_keys() {
        let defaults = Config::default();
        assert!(defaults.compositor.titlebar.enabled);
        assert_eq!(defaults.session.window_controls, WindowControlsPolicy::Auto);
        assert_eq!(
            defaults.effective_gtk_button_layout(),
            GTK_BUTTON_LAYOUT_STANDARD
        );

        for (titlebar_enabled, policy, expected) in [
            (true, WindowControlsPolicy::Auto, GTK_BUTTON_LAYOUT_STANDARD),
            (false, WindowControlsPolicy::Auto, GTK_BUTTON_LAYOUT_NONE),
            (
                true,
                WindowControlsPolicy::Standard,
                GTK_BUTTON_LAYOUT_STANDARD,
            ),
            (
                false,
                WindowControlsPolicy::Standard,
                GTK_BUTTON_LAYOUT_STANDARD,
            ),
            (true, WindowControlsPolicy::None, GTK_BUTTON_LAYOUT_NONE),
            (false, WindowControlsPolicy::None, GTK_BUTTON_LAYOUT_NONE),
        ] {
            let mut config = Config::default();
            config.compositor.titlebar.enabled = titlebar_enabled;
            config.session.window_controls = policy;
            assert_eq!(config.effective_gtk_button_layout(), expected);
        }

        for (name, source) in [
            (
                "table",
                "[compositor.titlebar]\nenabled = false\nfuture_option = 42\n[session]\nwindow_controls = \"standard\"\n",
            ),
            (
                "inline",
                "compositor = { titlebar = { enabled = false, future_option = 42 } }\n[session]\nwindow_controls = \"standard\"\n",
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join(format!("{name}.toml"));
            fs::write(&path, source).unwrap();
            let mut document = ConfigDocument::load(&path).unwrap();
            assert!(!document.config().compositor.titlebar.enabled);
            assert_eq!(
                document.config().session.window_controls,
                WindowControlsPolicy::Standard
            );
            assert_eq!(
                document.config().effective_gtk_button_layout(),
                GTK_BUTTON_LAYOUT_STANDARD
            );

            let mut config = document.config().clone();
            config.compositor.titlebar.enabled = true;
            config.session.window_controls = WindowControlsPolicy::None;
            document.write(config).unwrap();
            assert!(document.source().contains("future_option = 42"));

            let reloaded = ConfigDocument::load(&path).unwrap();
            assert!(reloaded.config().compositor.titlebar.enabled);
            assert_eq!(
                reloaded.config().session.window_controls,
                WindowControlsPolicy::None
            );
            assert_eq!(
                reloaded.config().effective_gtk_button_layout(),
                GTK_BUTTON_LAYOUT_NONE
            );
        }

        assert!(toml::from_str::<Config>("[session]\nwindow_controls = \"invalid\"\n").is_err());
        assert!(toml::from_str::<Config>("[compositor.titlebar]\nenabled = \"no\"\n").is_err());
    }

    #[test]
    fn output_mirror_defaults_round_trip_and_preserve_unknown_keys() {
        let defaults = Config::default();
        assert!(!defaults.compositor.output.mirror);
        assert_eq!(defaults.compositor.output.layout, OutputLayout::Horizontal);
        assert!(defaults.compositor.output.display.is_empty());

        let temp_dir =
            std::env::temp_dir().join(format!("knave-config-output-mirror-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("config.toml");

        fs::write(
            &path,
            "[compositor.output]\nmirror = true\nlayout = \"vertical\"\nfuture_option = 7\n\n[[compositor.output.display]]\nname = \"DP-1\"\ntransform = \"90\"\nscale = 1.5\nposition = [0, -1080]\n\n[[compositor.output.display]]\nname = \"dp-1\"\nscale = 2.0\n",
        )
        .unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        assert!(document.config().compositor.output.mirror);
        assert_eq!(
            document.config().compositor.output.layout,
            OutputLayout::Vertical
        );
        let resolved = document.config().compositor.output.resolved_display("DP-1");
        assert_eq!(resolved.transform, Some(OutputTransform::Rotate90));
        assert_eq!(resolved.scale, Some(2.0));
        assert_eq!(resolved.position, Some([0, -1080]));
        let mut updated = document.config().clone();
        updated.compositor.output.mirror = false;
        updated.compositor.output.layout = OutputLayout::Horizontal;
        updated.compositor.output.display = vec![DisplayConfig {
            name: "HDMI-A-1".into(),
            mode: None,
            vrr: None,
            hdr: None,
            sdr_brightness: None,
            color_management: None,
            transform: Some(OutputTransform::Flipped270),
            scale: Some(1.25),
            position: Some([1920, 0]),
            workspaces: None,
        }];
        document.write(updated).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("future_option = 7"), "{saved}");
        assert!(saved.contains("mirror = false"), "{saved}");
        assert!(saved.contains("layout = \"horizontal\""), "{saved}");
        assert!(saved.contains("transform = \"flipped-270\""), "{saved}");
        let reloaded = ConfigDocument::load(&path).unwrap();
        assert!(!reloaded.config().compositor.output.mirror);
        assert_eq!(
            reloaded.config().compositor.output.layout,
            OutputLayout::Horizontal
        );
        assert_eq!(reloaded.config().compositor.output.display.len(), 1);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn game_mode_and_hdr_display_options_validate_and_roundtrip() {
        let dir = env::temp_dir().join(format!("knave-config-gm-hdr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "[compositor.game_mode]\nmode = \"auto\"\nallow_tearing = true\nauto_vrr = false\nframe_pacing = true\nfuture_gm = 1\n\n[[compositor.output.display]]\nname = \"DP-1\"\nhdr = true\nsdr_brightness = 250.0\ncolor_management = true\n",
        )
        .unwrap();
        let mut doc = ConfigDocument::load(&path).unwrap();
        assert_eq!(doc.config().compositor.game_mode.mode, GameModePolicy::Auto);
        assert!(!doc.config().compositor.game_mode.auto_vrr);
        assert_eq!(doc.config().compositor.output.display[0].hdr, Some(true));
        assert_eq!(
            doc.config().compositor.output.display[0].sdr_brightness,
            Some(250.0)
        );
        assert_eq!(
            doc.config().compositor.output.display[0].color_management,
            Some(true)
        );

        let mut updated = doc.config().clone();
        updated.compositor.game_mode.mode = GameModePolicy::On;
        updated.compositor.output.display[0].sdr_brightness = Some(300.0);
        doc.write(updated).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("future_gm = 1"), "{saved}");
        let reloaded = ConfigDocument::load(&path).unwrap();
        assert_eq!(
            reloaded.config().compositor.game_mode.mode,
            GameModePolicy::On
        );
        assert_eq!(
            reloaded.config().compositor.output.display[0].sdr_brightness,
            Some(300.0)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_display_invalid_values_rejected() {
        assert!(toml::from_str::<Config>("[compositor.output]\nmirror = \"yes\"\n").is_err());
        assert!(toml::from_str::<Config>("[compositor.output]\nlayout = \"diagonal\"\n").is_err());
        assert!(
            toml::from_str::<Config>(
                "[[compositor.output.display]]\nname = \"DP-1\"\ntransform = \"45\"\n"
            )
            .is_err()
        );
        for invalid in [
            "[[compositor.output.display]]\nname = \"  \"\n",
            "[[compositor.output.display]]\nname = \"DP-1\"\nscale = 0.5\n",
            "[[compositor.output.display]]\nname = \"DP-1\"\nscale = 5.0\n",
            "[[compositor.output.display]]\nname = \"DP-1\"\nposition = [200000, 0]\n",
            "[[compositor.output.display]]\nname = \"DP-1\"\nsdr_brightness = 40.0\n",
            "[[compositor.output.display]]\nname = \"DP-1\"\nsdr_brightness = 1500.0\n",
        ] {
            let config: Config = toml::from_str(invalid).unwrap();
            assert!(config.validate().is_err(), "{invalid}");
        }
    }
}

#[cfg(test)]
mod appearance_tests;

#[cfg(test)]
mod atomic_save_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn settings_save_keeps_relative_symlink_and_target_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("config.toml");
        let target = dir.path().join("dotfiles/settings.toml");
        fs::create_dir(target.parent().unwrap()).unwrap();
        fs::write(&target, "# local settings\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        symlink("dotfiles/settings.toml", &link).unwrap();
        let mut doc = ConfigDocument::load(&link).unwrap();
        let mut config = doc.config().clone();
        config.compositor.modkey = "Alt".into();
        doc.write(config).unwrap();
        assert_eq!(
            fs::read_link(&link).unwrap(),
            Path::new("dotfiles/settings.toml")
        );
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            ConfigDocument::load(&target)
                .unwrap()
                .config()
                .compositor
                .modkey,
            "Alt"
        );
    }
    #[test]
    fn recovery_copy_replaces_links_without_touching_their_targets() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("backup");
        let target = dir.path().join("existing");
        fs::write(&target, b"keep").unwrap();
        symlink(&target, &link).unwrap();
        atomic_write_mode(&link, b"private", 0o600).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(!link.is_symlink());
        assert_eq!(
            fs::metadata(&link).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    #[test]
    fn settings_save_refuses_dangling_links() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("config.toml");
        symlink("missing", &link).unwrap();
        assert!(atomic_write(&link, b"").is_err());
        assert!(link.is_symlink());
    }
}
