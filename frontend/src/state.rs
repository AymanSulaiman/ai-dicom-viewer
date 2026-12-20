//! App state. Reactive UI state lives in Leptos signals (`Ui`); imperative viewer state (WebGL, slice cache,
//! drag) lives in `Core` behind a RefCell. Rule: never set a signal while `core()` is borrowed.

use crate::viewer::{Ann, Viewer};
use leptos::prelude::*;
use viewer_shared::*;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Wl,
    Pan,
    Zoom,
    Length,
    Roi,
    Angle,
    Arrow,
    Text,
    Crosshair,
    Magnify,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Single,
    /// primary and comparison series side by side, scrolling linked
    Compare,
    /// axial, coronal and sagittal of the primary series with reference lines
    Mpr,
}

/// Which loaded volume a pane shows: 0 = primary (the one the AI sees), 1 = comparison.
pub type Vol = u8;

/// Slice cache key: volume, plane, index, slab mode, slab mm.
pub type Key = (Vol, Plane, usize, Slab, u32);

/// What a pane shows, for overlays (reactive copy of `Pane`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PaneView {
    pub visible: bool,
    pub vol: Vol,
    pub plane: Plane,
    pub display: Option<usize>,
}

/// Hanging protocol: how to lay out a series of a kind (modality + body part) when it opens.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Protocol {
    pub layout: Layout,
    pub plane: Plane,
    pub preset: String,
    pub slab: (Slab, u32),
}

/// One viewport. Up to three exist; the layout decides which are visible and what they show.
pub struct Pane {
    pub viewer: Viewer,
    pub vol: Vol,
    pub plane: Plane,
    pub want: Option<Key>,
}

/// One chat message. All fields are signals, so it is `Copy` and streams update in place.
#[derive(Clone, Copy)]
pub struct Msg {
    pub id: u64,
    pub kind: RwSignal<&'static str>,
    /// HTML, always built from escaped text
    pub body: RwSignal<String>,
    pub raw: RwSignal<String>,
    pub thinking: RwSignal<String>,
    pub typing: RwSignal<bool>,
    pub findings: RwSignal<Vec<Finding>>,
    /// anomaly sweep: (series id, plane, plane name) the findings belong to
    pub nav: RwSignal<Option<(String, Plane, String)>>,
    /// Some(feedback context) once an answer can be rated
    pub actions: RwSignal<Option<String>>,
    pub voted: RwSignal<bool>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub model_id: String,
    pub autoload: bool,
    pub provider: String,
    pub cloud_approved: bool,
    /// saw the welcome screen and acknowledged "not for diagnostic use"
    pub onboarded: bool,
    /// accepted Google's Health AI Developer Foundations terms (asked before the first MedGemma load)
    pub medgemma_terms: bool,
    /// cloud provider, address and model (the key is in the Keychain)
    pub cloud: CloudProvider,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { model_id: String::new(), autoload: false, provider: "local".into(), cloud_approved: false, onboarded: false, medgemma_terms: false, cloud: CloudProvider::default() }
    }
}

#[derive(Clone, Copy)]
pub struct Ui {
    pub series: RwSignal<Vec<SeriesInfo>>,
    /// (message, hint) shown instead of the series list
    pub series_msg: RwSignal<Option<(String, String)>>,
    /// series id → blob URL ("" = no preview)
    pub thumbs: RwSignal<HashMap<String, String>>,
    pub active: RwSignal<Option<String>>,
    pub vol: RwSignal<Option<Arc<VolumeInfo>>>,
    pub plane: RwSignal<Plane>,
    /// the image actually on screen
    pub display: RwSignal<Option<(Plane, usize)>>,
    pub slab: RwSignal<(Slab, u32)>,
    pub tool: RwSignal<Tool>,
    pub cine: RwSignal<bool>,
    pub smooth: RwSignal<bool>,
    /// invert differs from the series default
    pub inv_on: RwSignal<bool>,
    pub loading: RwSignal<bool>,
    pub warn: RwSignal<String>,
    pub drop: RwSignal<bool>,
    pub ai_open: RwSignal<bool>,
    /// bumped whenever viewer state the overlay shows (W/L, zoom, hover) changes
    pub tick: RwSignal<u64>,
    pub preset: RwSignal<String>,
    pub presets: RwSignal<Vec<(String, f64, f64)>>,
    // AI
    pub settings: RwSignal<Settings>,
    /// on-device model (state, text)
    pub local: RwSignal<(String, String)>,
    pub cloud: RwSignal<CloudStatus>,
    pub default_model: RwSignal<String>,
    /// downloaded model ids and bytes on disk
    pub on_disk: RwSignal<Vec<(String, u64)>>,
    pub mem_gb: RwSignal<u64>,
    pub ack: RwSignal<bool>,
    pub busy: RwSignal<bool>,
    pub messages: RwSignal<Vec<Msg>>,
    pub ctx: RwSignal<String>,
    /// scrollbar marks for sweep findings, in % of the series
    pub ticks: RwSignal<Vec<f64>>,
    pub question: RwSignal<String>,
    // dialog fields
    pub f_model: RwSignal<String>,
    pub f_autoload: RwSignal<bool>,
    pub f_approved: RwSignal<bool>,
    pub f_key: RwSignal<String>,
    pub f_cloud: RwSignal<CloudProvider>,
    pub fb_kind: RwSignal<String>,
    pub fb_role: RwSignal<String>,
    pub fb_text: RwSignal<String>,
    pub fb_usage: RwSignal<bool>,
    // HUD
    pub toast: RwSignal<Option<(u64, String)>>,
    pub hit: RwSignal<(u64, &'static str)>,
    pub hud: RwSignal<bool>,
    pub idle: RwSignal<bool>,
    pub tips_off: RwSignal<bool>,
    // layouts, compare, notes, exports, agent
    pub layout: RwSignal<Layout>,
    pub active_pane: RwSignal<usize>,
    pub panes: RwSignal<[PaneView; 3]>,
    pub compare_id: RwSignal<Option<String>>,
    pub vol2: RwSignal<Option<Arc<VolumeInfo>>>,
    pub link: RwSignal<bool>,
    /// key images of the primary series
    pub keys: RwSignal<BTreeSet<(Plane, usize)>>,
    /// text note being typed: (pane, image x, image y, css x, css y)
    pub text_edit: RwSignal<Option<(usize, f64, f64, f64, f64)>>,
    pub text_value: RwSignal<String>,
    /// last saved file, for "Show in Finder"
    pub last_export: RwSignal<Option<String>>,
    pub palette: RwSignal<bool>,
    pub palette_q: RwSignal<String>,
    pub palette_sel: RwSignal<usize>,
    pub palette_msg: RwSignal<String>,
    /// other viewers' libraries on this Mac: (name, folder)
    pub libraries: RwSignal<Vec<(String, String)>>,
    pub protocols: RwSignal<BTreeMap<String, Protocol>>,
}

#[derive(Clone, Copy)]
pub struct Drag {
    pub mode: Tool,
    pub x: f64,
    pub y: f64,
    pub c: f64,
    pub w: f64,
    pub pane: usize,
}

const CACHE_BYTES: usize = 384 << 20;

#[derive(Default)]
pub struct Core {
    /// fixed slots so a pane's index never depends on mount order
    pub panes: [Option<Pane>; 3],
    pub active: usize,
    // LRU via a VecDeque scan, fine for a few hundred slices
    cache: HashMap<Key, Rc<Vec<f32>>>,
    order: VecDeque<Key>,
    bytes: usize,
    pub inflight: HashSet<Key>,
    /// bumps on series/slab change so stale responses are dropped
    pub generation: u64,
    /// current index per volume and plane: panes of the same volume share it (that is what links MPR)
    pub idx: [[usize; 3]; 2],
    pub last_dir: i64,
    pub annotations: HashMap<(Vol, Plane, usize), Vec<Ann>>,
    pub drag: Option<Drag>,
    pub wheel_acc: f64,
    /// (pane, x, y, value)
    pub hover: Option<(usize, f64, f64, Option<f32>)>,
    pub cine: Option<IntervalHandle>,
    pub prefetch_t: Option<TimeoutHandle>,
    pub usage: BTreeMap<String, u64>,
    pub usage_dirty: bool,
    pub msg_seq: u64,
}

impl Core {
    pub fn cached(&mut self, k: &Key) -> Option<Rc<Vec<f32>>> {
        let d = self.cache.get(k)?.clone();
        self.order.retain(|x| x != k);
        self.order.push_back(*k);
        Some(d)
    }
    pub fn has(&self, k: &Key) -> bool {
        self.cache.contains_key(k) || self.inflight.contains(k)
    }
    pub fn remember(&mut self, k: Key, d: Rc<Vec<f32>>) {
        self.bytes += d.len() * 4;
        if let Some(old) = self.cache.insert(k, d) {
            self.bytes -= old.len() * 4;
            self.order.retain(|x| x != &k);
        }
        self.order.push_back(k);
        while self.bytes > CACHE_BYTES && self.order.len() > 1 {
            let o = self.order.pop_front().unwrap();
            if let Some(d) = self.cache.remove(&o) {
                self.bytes -= d.len() * 4;
            }
        }
    }
    /// Forget one volume's slices (the comparison series changed).
    pub fn drop_vol(&mut self, v: Vol) {
        let gone: Vec<Key> = self.cache.keys().filter(|k| k.0 == v).copied().collect();
        for k in gone {
            if let Some(d) = self.cache.remove(&k) {
                self.bytes -= d.len() * 4;
            }
        }
        self.order.retain(|k| k.0 != v);
        self.inflight.retain(|k| k.0 != v);
    }
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.order.clear();
        self.bytes = 0;
        self.inflight.clear();
    }
}

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
    static CORE: RefCell<Core> = RefCell::new(Core::default());
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

pub fn ui() -> Ui {
    UI.with(|u| *u.get().expect("UI not initialised"))
}

pub fn core<R>(f: impl FnOnce(&mut Core) -> R) -> R {
    CORE.with(|c| f(&mut c.borrow_mut()))
}

/// The active pane's viewer.
pub fn with_viewer<R>(f: impl FnOnce(&mut Viewer) -> R) -> Option<R> {
    core(|c| {
        let a = c.active;
        c.panes[a].as_mut().map(|p| f(&mut p.viewer))
    })
}

pub fn with_pane<R>(i: usize, f: impl FnOnce(&mut Pane) -> R) -> Option<R> {
    core(|c| c.panes.get_mut(i)?.as_mut().map(f))
}

/// Window/level, invert and smoothing are shared by every pane (so MPR and comparisons read alike).
pub fn with_all_viewers(mut f: impl FnMut(&mut Viewer)) {
    core(|c| c.panes.iter_mut().flatten().for_each(|p| f(&mut p.viewer)));
}

/// Coalesce redraws into one per animation frame.
pub fn redraw() {
    if PENDING.with(|p| p.replace(true)) {
        return;
    }
    request_animation_frame(|| {
        PENDING.with(|p| p.set(false));
        core(|c| c.panes.iter().flatten().for_each(|p| p.viewer.render()));
    });
}

/// Recompute overlay text.
pub fn refresh() {
    ui().tick.update(|t| *t += 1);
}

pub fn load_json<T: DeserializeOwned + Default>(key: &str) -> T {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|s| s.get_item(key).ok().flatten())
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

pub fn save_json<T: Serialize>(key: &str, v: &T) {
    if let (Some(s), Ok(j)) = (window().local_storage().ok().flatten(), serde_json::to_string(v)) {
        let _ = s.set_item(key, &j);
    }
}

/// Local-only usage counts: shared only if the user ticks the box in Feedback.
pub fn count(k: &str) {
    core(|c| {
        *c.usage.entry(k.into()).or_default() += 1;
        c.usage_dirty = true;
    });
    refresh(); // tips and "new" markers retire as soon as an action is used
}

pub fn init() {
    let settings: Settings = load_json("dicom-viewer");
    let usage: BTreeMap<String, u64> = load_json("dicom-viewer-usage");
    core(|c| {
        c.usage = usage;
        c.last_dir = 1;
    });
    let u = Ui {
        series: RwSignal::new(vec![]),
        series_msg: RwSignal::new(Some(("Open a folder of DICOM files or drop it here.".into(), "CD/USB exports and PACS downloads both work.".into()))),
        thumbs: RwSignal::new(HashMap::new()),
        active: RwSignal::new(None),
        vol: RwSignal::new(None),
        plane: RwSignal::new(Plane::Axial),
        display: RwSignal::new(None),
        slab: RwSignal::new((Slab::None, 0)),
        tool: RwSignal::new(Tool::Wl),
        cine: RwSignal::new(false),
        smooth: RwSignal::new(true),
        inv_on: RwSignal::new(false),
        loading: RwSignal::new(false),
        warn: RwSignal::new(String::new()),
        drop: RwSignal::new(false),
        ai_open: RwSignal::new(true),
        tick: RwSignal::new(0),
        preset: RwSignal::new(String::new()),
        presets: RwSignal::new(vec![]),
        settings: RwSignal::new(settings),
        local: RwSignal::new(("idle".into(), "Model not loaded".into())),
        cloud: RwSignal::new(CloudStatus::default()),
        default_model: RwSignal::new(String::new()),
        on_disk: RwSignal::new(vec![]),
        mem_gb: RwSignal::new(0),
        ack: RwSignal::new(false),
        busy: RwSignal::new(false),
        messages: RwSignal::new(vec![]),
        ctx: RwSignal::new("slice".into()),
        ticks: RwSignal::new(vec![]),
        question: RwSignal::new(String::new()),
        f_model: RwSignal::new(String::new()),
        f_autoload: RwSignal::new(false),
        f_approved: RwSignal::new(false),
        f_key: RwSignal::new(String::new()),
        f_cloud: RwSignal::new(CloudProvider::default()),
        fb_kind: RwSignal::new("Feature request".into()),
        fb_role: RwSignal::new("Radiologist".into()),
        fb_text: RwSignal::new(String::new()),
        fb_usage: RwSignal::new(false),
        toast: RwSignal::new(None),
        hit: RwSignal::new((0, "")),
        hud: RwSignal::new(load_json::<Option<bool>>("dicom-viewer-hud").unwrap_or(true)),
        idle: RwSignal::new(false),
        tips_off: RwSignal::new(load_json("dicom-viewer-tips-off")),
        layout: RwSignal::new(Layout::Single),
        active_pane: RwSignal::new(0),
        panes: RwSignal::new([PaneView { visible: true, vol: 0, plane: Plane::Axial, display: None }, PaneView { visible: false, vol: 0, plane: Plane::Coronal, display: None }, PaneView { visible: false, vol: 0, plane: Plane::Sagittal, display: None }]),
        compare_id: RwSignal::new(None),
        vol2: RwSignal::new(None),
        link: RwSignal::new(true),
        keys: RwSignal::new(BTreeSet::new()),
        text_edit: RwSignal::new(None),
        text_value: RwSignal::new(String::new()),
        last_export: RwSignal::new(None),
        palette: RwSignal::new(false),
        palette_q: RwSignal::new(String::new()),
        palette_sel: RwSignal::new(0),
        palette_msg: RwSignal::new(String::new()),
        libraries: RwSignal::new(vec![]),
        protocols: RwSignal::new(load_json("dicom-viewer-protocols")),
    };
    UI.with(|c| {
        let _ = c.set(u);
    });
    set_interval(
        || {
            let dirty = core(|c| std::mem::take(&mut c.usage_dirty).then(|| c.usage.clone()));
            if let Some(u) = dirty {
                save_json("dicom-viewer-usage", &u);
            }
        },
        std::time::Duration::from_secs(5),
    );
}

// ---------- text helpers ----------

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(ch),
        }
    }
    o
}

pub fn fmt_date(d: &str) -> String {
    if d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..])
    } else {
        d.into()
    }
}

fn bold(s: &str) -> String {
    let parts: Vec<&str> = s.split("**").collect();
    let mut o = String::new();
    for (i, p) in parts.iter().enumerate() {
        match (i % 2 == 1, i + 1 < parts.len()) {
            (true, true) if !p.is_empty() => o += &format!("<b>{p}</b>"),
            (true, _) => o += &format!("**{p}"),
            _ => o += p,
        }
    }
    o
}

fn list_item(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let rest = match t.strip_prefix(['-', '*', '•']) {
        Some(r) => r,
        None => {
            let d = t.trim_start_matches(|c: char| c.is_ascii_digit());
            if d.len() == t.len() {
                return None;
            }
            d.strip_prefix(['.', ')'])?
        }
    };
    rest.starts_with(char::is_whitespace).then(|| rest.trim_start())
}

/// Tiny markdown: paragraphs, bullet/numbered lists, **bold**, headings → bold. Input is escaped first.
pub fn md(text: &str) -> String {
    let (mut out, mut in_list) = (String::new(), false);
    for raw in esc(text).split('\n') {
        let mut line = bold(raw);
        if line.starts_with('#') {
            line = format!("<b>{}</b>", line.trim_start_matches('#').trim_start());
        }
        if let Some(item) = list_item(&line) {
            if !in_list {
                out += "<ul>";
                in_list = true;
            }
            out += &format!("<li>{item}</li>");
        } else {
            if in_list {
                out += "</ul>";
                in_list = false;
            }
            if !line.trim().is_empty() {
                out += &format!("<p>{line}</p>");
            }
        }
    }
    if in_list {
        out += "</ul>";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_is_escaped_and_structured() {
        assert_eq!(md("## Impression\n**No** acute <findings>.\n- a\n2. b\n\ntail"),
            "<p><b>Impression</b></p><p><b>No</b> acute &lt;findings&gt;.</p><ul><li>a</li><li>b</li></ul><p>tail</p>");
        assert_eq!(md("<script>"), "<p>&lt;script&gt;</p>");
        assert_eq!(fmt_date("20040721"), "2004-07-21");
        assert_eq!(crate::viewer::prec3(0.001234), "0.00123");
        assert_eq!(crate::viewer::prec3(12.345), "12.3");
    }
}
