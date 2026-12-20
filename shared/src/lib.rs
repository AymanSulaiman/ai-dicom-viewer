//! Types that cross the Tauri IPC boundary. Compiled into both the native core and the WebAssembly UI,
//! so renaming a field is a compile error on both sides instead of a silent `undefined` in the UI.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The Feedback dialog opens a prefilled issue here; the core only opens URLs under `{FEEDBACK_REPO}/issues/new?`.
pub const FEEDBACK_REPO: &str = "https://github.com/AymanSulaiman/ai-dicom-viewer"; // no trailing slash

/// Planes by data axis: `Axial` = the acquired stack, `Coronal` = cut at a fixed row, `Sagittal` = cut at a fixed column.
/// The UI shows the true anatomical names from `PlaneInfo`, which differ for non-axial acquisitions.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug, Default, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Plane {
    #[default]
    Axial,
    Coronal,
    Sagittal,
}

impl Plane {
    pub const ALL: [Plane; 3] = [Plane::Axial, Plane::Coronal, Plane::Sagittal];
    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Slab {
    #[default]
    None,
    Mip,
    Minip,
    Avg,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SeriesInfo {
    pub id: String,
    pub images: usize,
    pub rows: u32,
    pub cols: u32,
    /// Header fields shown locally (PHI included). Only `LLM_SAFE_TAGS` ever reach a model.
    pub tags: HashMap<String, String>,
}

impl SeriesInfo {
    pub fn tag(&self, k: &str) -> Option<&str> {
        self.tags.get(k).map(String::as_str).filter(|v| !v.is_empty())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PlaneInfo {
    pub name: String,
    pub enabled: bool,
    pub count: usize,
    pub w: usize,
    pub h: usize,
    pub sx: f32,
    pub sy: f32,
    /// mm between consecutive images of this plane
    pub step: f32,
    /// orientation labels at the screen edges; empty when orientation is unknown
    pub top: String,
    pub bottom: String,
    pub left: String,
    pub right: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Planes {
    pub axial: PlaneInfo,
    pub coronal: PlaneInfo,
    pub sagittal: PlaneInfo,
}

impl Planes {
    pub fn get(&self, p: Plane) -> &PlaneInfo {
        match p {
            Plane::Axial => &self.axial,
            Plane::Coronal => &self.coronal,
            Plane::Sagittal => &self.sagittal,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct VolumeInfo {
    pub spacing: [f32; 3],
    pub calibrated: bool,
    pub window_center: f32,
    pub window_width: f32,
    pub invert: bool,
    pub exact: bool,
    pub min: f32,
    pub max: f32,
    pub failed: Vec<usize>,
    pub locations: Vec<f32>,
    pub warnings: Vec<String>,
    pub planes: Planes,
    pub info: SeriesInfo,
    /// Reformats draw the highest stack index at the top: axial index i is reformat row (count - 1 - i).
    #[serde(default)]
    pub rows_reversed: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ChatEvent {
    Thinking { text: String },
    Delta { text: String },
    Done,
    Error { message: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Finding {
    /// 1-based slice number in the swept plane
    pub slice: usize,
    /// what the model says is visible there (unverified)
    pub finding: String,
    pub location: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SweepEvent {
    Progress { done: usize, total: usize, step: usize },
    Finding(Finding),
    Done { unreadable: usize },
    Error { message: String },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AskArgs {
    pub question: String,
    pub plane: Plane,
    pub index: usize,
    pub center: f32,
    pub width: f32,
    pub invert: bool,
    pub slab: Slab,
    pub slab_mm: f32,
    /// "slice" | "neighbors" | "overview"
    pub context: String,
    /// "local" (on-device) | "cloud" (bring your own API key or server)
    pub provider: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SweepArgs {
    pub plane: Plane,
    pub center: f32,
    pub width: f32,
    pub invert: bool,
    pub provider: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CloudStatus {
    pub has_key: bool,
    pub model: String,
    /// display name of the provider, e.g. "Anthropic (Claude)"
    #[serde(default)]
    pub provider: String,
}

/// Which cloud provider answers in cloud mode. `id` "anthropic" (or empty) uses Anthropic's own API;
/// every other id uses the OpenAI-compatible chat-completions format at `base_url`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CloudProvider {
    pub id: String,
    pub base_url: String,
    pub model: String,
}

/// Payload of the `model-status` event.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ModelStatus {
    /// "idle" | "loading" | "ready" | "error"
    pub state: String,
    pub model: String,
    pub device: String,
    pub message: String,
}
