//! Private picker request and reply types shared by the portal and Shell.
use serde::{Deserialize, Serialize};
pub const MAX_REQUEST: usize = 2 * 1024 * 1024;
pub const MAX_SOURCES: usize = 64;
pub const MAX_SHORTCUTS: usize = 64;
pub const MAX_BACKGROUND_FIELD: usize = 1024;
pub const MAX_COLOR_PICKER_DIMENSION: u32 = 16384;
pub const MAX_COLOR_PICKER_PIXELS: u64 = 32 * 1024 * 1024;
pub const MAX_COLOR_PICKER_PATH: usize = 4096;
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceKind {
    Monitor,
    Window,
    Workspace { workspace: u32 },
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub width: u32,
    pub height: u32,
    pub preview_png: Option<String>,
    pub kind: SourceKind,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Share,
    Screenshot,
    Sharing,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub request_id: String,
    pub app_id: String,
    pub operation: Operation,
    pub multiple: bool,
    pub sources: Vec<Source>,
}
impl Request {
    pub fn validate(&self) -> Result<(), String> {
        if self.request_id.is_empty()
            || self.request_id.len() > 256
            || self.app_id.len() > 1024
            || self.sources.is_empty()
            || self.sources.len() > MAX_SOURCES
        {
            return Err("unsupported or oversized picker request".into());
        }
        let mut ids = std::collections::HashSet::new();
        let mut workspaces = std::collections::HashSet::new();
        for s in &self.sources {
            if !ids.insert(s.id)
                || matches!(s.kind, SourceKind::Workspace { workspace } if !(1..=32).contains(&workspace))
                || matches!(s.kind, SourceKind::Workspace { workspace } if !workspaces.insert(workspace))
                || s.name.len() > 256
                || s.description.len() > 1024
                || s.width == 0
                || s.height == 0
                || s.width > 16384
                || s.height > 16384
                || s.preview_png.as_ref().is_some_and(|p| p.len() > 192 * 1024)
            {
                return Err("invalid picker source".into());
            }
        }
        Ok(())
    }
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub request_id: String,
    pub selected: Vec<u32>,
}
impl Reply {
    pub fn validate(&self, request: &Request) -> Result<(), String> {
        let mut ids = std::collections::HashSet::new();
        let workspaces_only = !self.selected.is_empty()
            && self.selected.iter().all(|id| {
                request
                    .sources
                    .iter()
                    .any(|s| s.id == *id && matches!(s.kind, SourceKind::Workspace { .. }))
            });
        let has_workspace = self.selected.iter().any(|id| {
            request
                .sources
                .iter()
                .any(|s| s.id == *id && matches!(s.kind, SourceKind::Workspace { .. }))
        });
        if self.request_id != request.request_id
            || (!request.multiple && self.selected.len() > 1 && !workspaces_only)
            || (has_workspace && !workspaces_only)
            || self
                .selected
                .iter()
                .any(|id| !ids.insert(id) || !request.sources.iter().any(|s| s.id == *id))
        {
            return Err("invalid picker reply".into());
        }
        Ok(())
    }
}
/// Request shown by the shell when an application asks to configure shortcuts.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutAssignmentRequest {
    pub request_id: String,
    pub app_id: String,
    pub shortcuts: Vec<ShortcutAssignment>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutAssignment {
    pub id: String,
    pub description: String,
    pub trigger: Option<String>,
}

/// One chosen trigger, or an empty choice when the user cancels.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutAssignmentReply {
    pub request_id: String,
    pub shortcut_id: Option<String>,
    pub trigger: Option<String>,
}

impl ShortcutAssignmentRequest {
    pub fn validate(&self) -> Result<(), String> {
        if self.request_id.is_empty()
            || self.request_id.len() > 256
            || self.app_id.is_empty()
            || self.app_id.len() > 255
            || self.shortcuts.is_empty()
            || self.shortcuts.len() > MAX_SHORTCUTS
            || self.error.as_ref().is_some_and(|error| error.len() > 512)
        {
            return Err("unsupported or oversized shortcut assignment request".into());
        }
        let mut ids = std::collections::HashSet::new();
        for shortcut in &self.shortcuts {
            if shortcut.id.is_empty()
                || shortcut.id.len() > 128
                || shortcut.description.len() > 512
                || shortcut
                    .trigger
                    .as_ref()
                    .is_some_and(|trigger| trigger.len() > 64)
                || !ids.insert(&shortcut.id)
            {
                return Err("invalid shortcut assignment entry".into());
            }
        }
        Ok(())
    }
}

impl ShortcutAssignmentReply {
    pub fn validate(&self, request: &ShortcutAssignmentRequest) -> Result<(), String> {
        if self.request_id != request.request_id {
            return Err("shortcut assignment reply has the wrong request ID".into());
        }
        match (&self.shortcut_id, &self.trigger) {
            (None, None) => Ok(()),
            (Some(id), Some(trigger))
                if request.shortcuts.iter().any(|shortcut| &shortcut.id == id)
                    && !trigger.is_empty()
                    && trigger.len() <= 64 =>
            {
                Ok(())
            }
            _ => Err("invalid shortcut assignment reply".into()),
        }
    }
}

/// Request shown by the shell when an application asks to run in the background.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundRequest {
    pub request_id: String,
    pub app_id: String,
    pub name: String,
    pub reason: String,
}

/// User choice for a background activity request: deny, allow, or allow this run.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundChoice {
    Deny,
    Allow,
    AllowOnce,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundReply {
    pub request_id: String,
    pub choice: BackgroundChoice,
}

impl BackgroundRequest {
    /// Check that the request has a usable ID and fields within the contract limits.
    pub fn validate(&self) -> Result<(), String> {
        if self.request_id.is_empty()
            || self.request_id.len() > 256
            || self.app_id.is_empty()
            || self.app_id.len() > 255
            || self.name.len() > MAX_BACKGROUND_FIELD
            || self.reason.len() > MAX_BACKGROUND_FIELD
        {
            return Err("unsupported or oversized background request".into());
        }
        Ok(())
    }
}

impl BackgroundReply {
    /// Check that this reply belongs to the request that opened the prompt.
    pub fn validate(&self, request: &BackgroundRequest) -> Result<(), String> {
        if self.request_id != request.request_id {
            return Err("background reply has the wrong request ID".into());
        }
        Ok(())
    }
}

/// High-risk portal operation requesting user consent for synthetic input or input capture.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputPermissionKind {
    RemoteDesktop,
    InputCapture,
}

/// Request shown by the shell before granting `RemoteDesktop` or `InputCapture` access.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InputPermissionRequest {
    pub request_id: String,
    pub app_id: String,
    pub kind: InputPermissionKind,
    pub keyboard: bool,
    pub pointer: bool,
    pub touchscreen: bool,
    pub clipboard: bool,
    pub screen_share: bool,
    pub persistent: bool,
}

/// User choice for an input permission consent prompt.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputPermissionChoice {
    Deny,
    Allow,
}

/// Reply returned by the shell for an [`InputPermissionRequest`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InputPermissionReply {
    pub request_id: String,
    pub choice: InputPermissionChoice,
}

impl InputPermissionRequest {
    /// Check that the request has a usable ID, bounded app ID, and at least one input capability.
    pub fn validate(&self) -> Result<(), String> {
        if self.request_id.is_empty()
            || self.request_id.len() > 256
            || self.app_id.len() > 255
            || !(self.keyboard || self.pointer || self.touchscreen || self.screen_share)
        {
            return Err("unsupported or oversized input permission request".into());
        }
        Ok(())
    }
}

impl InputPermissionReply {
    /// Check that this reply belongs to the request that opened the prompt.
    pub fn validate(&self, request: &InputPermissionRequest) -> Result<(), String> {
        if self.request_id != request.request_id {
            return Err("input permission reply has the wrong request ID".into());
        }
        Ok(())
    }
}

/// Request shown by the shell color picker overlay using a captured raw frame.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ColorPickerRequest {
    pub request_id: String,
    pub app_id: String,
    /// Owner-only absolute path to raw captured pixel bytes (`height` rows of `stride` bytes).
    pub frame_path: String,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Raw `wl_shm::Format` value reported by the capture protocol.
    pub format_raw: u32,
}

/// Chosen sRGB color in `[0.0, 1.0]`, or `None` when the user cancelled.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ColorPickerReply {
    pub request_id: String,
    pub color: Option<[f64; 3]>,
}

impl ColorPickerRequest {
    /// Validate request identifiers, path shape, and frame dimensions.
    pub fn validate(&self) -> Result<(), String> {
        if self.request_id.is_empty()
            || self.request_id.len() > 256
            || self.app_id.len() > 1024
            || self.frame_path.is_empty()
            || self.frame_path.len() > MAX_COLOR_PICKER_PATH
            || !self.frame_path.starts_with('/')
            || self.frame_path.contains('\0')
        {
            return Err("unsupported or oversized color picker request".into());
        }
        if self.width == 0
            || self.height == 0
            || self.width > MAX_COLOR_PICKER_DIMENSION
            || self.height > MAX_COLOR_PICKER_DIMENSION
            || u64::from(self.width) * u64::from(self.height) > MAX_COLOR_PICKER_PIXELS
        {
            return Err("invalid color picker frame dimensions".into());
        }
        let min_stride = u64::from(self.width) * 4;
        let stride = u64::from(self.stride);
        if stride < min_stride || stride > min_stride + 4096 {
            return Err("invalid color picker frame stride".into());
        }
        Ok(())
    }
}

impl ColorPickerReply {
    /// Check that the reply matches the request and carries normalized sRGB values.
    pub fn validate(&self, request: &ColorPickerRequest) -> Result<(), String> {
        if self.request_id != request.request_id {
            return Err("color picker reply has the wrong request ID".into());
        }
        if let Some(color) = self.color
            && !color
                .iter()
                .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
        {
            return Err("color picker reply contains out-of-range channel".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_sets_are_one_target_and_cannot_include_other_sources() {
        let make = |id, kind| Source {
            id,
            kind,
            name: format!("source {id}"),
            description: String::new(),
            width: 1280,
            height: 800,
            preview_png: None,
        };
        let request = Request {
            request_id: "set".into(),
            app_id: "app".into(),
            operation: Operation::Share,
            multiple: false,
            sources: vec![
                make(1, SourceKind::Monitor),
                make(2, SourceKind::Workspace { workspace: 1 }),
                make(3, SourceKind::Workspace { workspace: 9 }),
            ],
        };
        assert!(request.validate().is_ok());
        let reply = |selected| Reply {
            request_id: "set".into(),
            selected,
        };
        assert!(reply(vec![2, 3]).validate(&request).is_ok());
        assert!(reply(vec![1, 2]).validate(&request).is_err());
    }

    #[test]
    fn request_and_reply_use_the_current_payload_shape() {
        let request: Request = serde_json::from_str(r#"{"request_id":"current","app_id":"app","operation":"share","multiple":false,"sources":[{"id":1,"name":"screen","description":"","width":800,"height":600,"preview_png":null,"kind":{"type":"monitor"}}]}"#).unwrap();
        assert!(request.validate().is_ok());
        assert!(
            Reply {
                request_id: "current".into(),
                selected: vec![1]
            }
            .validate(&request)
            .is_ok()
        );
        let encoded = serde_json::to_string(&request).unwrap();
        assert!(!encoded.contains("version"));
        assert!(encoded.contains(r#""kind":{"type":"monitor"}"#));
    }
    #[test]
    fn replies_cannot_select_unknown_or_duplicate_sources() {
        let r = Request {
            request_id: "test".into(),
            app_id: "app".into(),
            operation: Operation::Share,
            multiple: true,
            sources: vec![Source {
                id: 1,
                name: "screen".into(),
                description: "".into(),
                width: 1920,
                height: 1080,
                preview_png: None,
                kind: SourceKind::Monitor,
            }],
        };
        for selected in [vec![2], vec![1, 1]] {
            assert!(
                Reply {
                    request_id: r.request_id.clone(),
                    selected
                }
                .validate(&r)
                .is_err()
            );
        }
        assert!(
            Reply {
                request_id: r.request_id.clone(),
                selected: vec![]
            }
            .validate(&r)
            .is_ok()
        );
    }
    #[test]
    fn shortcut_assignment_replies_are_bound_to_the_request() {
        let request = ShortcutAssignmentRequest {
            request_id: "request".into(),
            app_id: "example.app".into(),
            shortcuts: vec![ShortcutAssignment {
                id: "toggle".into(),
                description: "Toggle recording".into(),
                trigger: None,
            }],
            error: None,
        };
        assert!(request.validate().is_ok());
        assert!(
            ShortcutAssignmentReply {
                request_id: "request".into(),
                shortcut_id: Some("toggle".into()),
                trigger: Some("CTRL+F9".into()),
            }
            .validate(&request)
            .is_ok()
        );
        assert!(
            ShortcutAssignmentReply {
                request_id: "request".into(),
                shortcut_id: None,
                trigger: None,
            }
            .validate(&request)
            .is_ok()
        );
        assert!(
            ShortcutAssignmentReply {
                request_id: "other".into(),
                shortcut_id: Some("toggle".into()),
                trigger: Some("CTRL+F9".into()),
            }
            .validate(&request)
            .is_err()
        );
    }

    #[test]
    fn input_permission_request_and_reply_validate() {
        let request = InputPermissionRequest {
            request_id: "rd-1".into(),
            app_id: "org.example.remote".into(),
            kind: InputPermissionKind::RemoteDesktop,
            keyboard: true,
            pointer: true,
            touchscreen: false,
            clipboard: false,
            screen_share: false,
            persistent: false,
        };
        assert!(request.validate().is_ok());
        assert!(
            InputPermissionReply {
                request_id: "rd-1".into(),
                choice: InputPermissionChoice::Allow,
            }
            .validate(&request)
            .is_ok()
        );
        assert!(
            InputPermissionReply {
                request_id: "other".into(),
                choice: InputPermissionChoice::Deny,
            }
            .validate(&request)
            .is_err()
        );
        let empty = InputPermissionRequest {
            keyboard: false,
            pointer: false,
            touchscreen: false,
            screen_share: false,
            ..request.clone()
        };
        assert!(empty.validate().is_err());
        let oversized = InputPermissionRequest {
            app_id: "a".repeat(256),
            ..request
        };
        assert!(oversized.validate().is_err());
    }

    #[test]
    fn color_picker_validates_dimensions_paths_and_reply_bounds() {
        let request = ColorPickerRequest {
            request_id: "pick-1".into(),
            app_id: "example.app".into(),
            frame_path: "/tmp/knave-color-pick-test.raw".into(),
            width: 1280,
            height: 800,
            stride: 1280 * 4,
            format_raw: 1,
        };
        assert!(request.validate().is_ok());

        let mut bad_path = request.clone();
        bad_path.frame_path = "relative.raw".into();
        assert!(bad_path.validate().is_err());

        let mut bad_stride = request.clone();
        bad_stride.stride = 100;
        assert!(bad_stride.validate().is_err());

        let mut huge = request.clone();
        huge.width = 10000;
        huge.height = 10000;
        huge.stride = 40000;
        assert!(huge.validate().is_err());

        assert!(
            ColorPickerReply {
                request_id: "pick-1".into(),
                color: Some([0.0, 0.5, 1.0]),
            }
            .validate(&request)
            .is_ok()
        );
        assert!(
            ColorPickerReply {
                request_id: "pick-1".into(),
                color: None,
            }
            .validate(&request)
            .is_ok()
        );
        assert!(
            ColorPickerReply {
                request_id: "pick-1".into(),
                color: Some([1.1, 0.0, 0.0]),
            }
            .validate(&request)
            .is_err()
        );
        assert!(
            ColorPickerReply {
                request_id: "pick-1".into(),
                color: Some([f64::NAN, 0.0, 0.0]),
            }
            .validate(&request)
            .is_err()
        );
        assert!(
            ColorPickerReply {
                request_id: "other".into(),
                color: None,
            }
            .validate(&request)
            .is_err()
        );
    }
}
