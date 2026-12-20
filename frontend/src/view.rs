//! Viewer side: series, slices, panes and layouts, input, toolbar and viewport.

use crate::hud::{hit, poke, toast};
use crate::state::*;
use crate::tauri::{self, invoke, to_js};
use crate::viewer::{prec3, Ann, AnnKind, Img, Viewer};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use viewer_shared::*;
use serde_json::json;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use wasm_bindgen::prelude::*;
use web_sys::{HtmlElement, KeyboardEvent, PointerEvent, WheelEvent};

/// Plane geometry of the primary series.
pub fn plane_info(p: Plane) -> Option<PlaneInfo> {
    vol_plane(0, p)
}

pub fn vol_info(v: Vol) -> Option<Arc<VolumeInfo>> {
    if v == 0 { ui().vol.get_untracked() } else { ui().vol2.get_untracked() }
}

fn vol_plane(v: Vol, p: Plane) -> Option<PlaneInfo> {
    vol_info(v).map(|v| v.planes.get(p).clone())
}

pub fn active() -> usize {
    core(|c| c.active)
}

/// (volume, plane) a pane shows.
pub fn pane_cfg(i: usize) -> Option<(Vol, Plane)> {
    with_pane(i, |p| (p.vol, p.plane))
}

/// Index on screen in the active pane.
pub fn cur_idx() -> usize {
    let (v, p) = pane_cfg(active()).unwrap_or((0, Plane::Axial));
    core(|c| c.idx[v as usize][p.index()])
}

/// The pane the AI should look at: the active one if it shows the primary series, else the first that does.
pub fn primary_pane() -> usize {
    let a = active();
    if pane_cfg(a).is_some_and(|(v, _)| v == 0) { a } else { 0 }
}

/// (plane, index) on screen in the primary pane.
pub fn primary_display() -> Option<(Plane, usize)> {
    let pv = ui().panes.get_untracked()[primary_pane()];
    pv.display.map(|i| (pv.plane, i))
}

pub fn set_warn(text: &str) {
    ui().warn.set(text.into());
}

/// Overlay number format: 3 significant digits for small-range data (SUV, ADC), integers otherwise.
pub fn fmt_v(v: f64) -> String {
    let range = ui().vol.with_untracked(|v| v.as_ref().map_or(1000.0, |v| (v.max - v.min) as f64));
    if range < 50.0 { prec3(v) } else { format!("{}", v.round()) }
}

// ---------- slices: byte-capped cache + direction-aware prefetch ----------

pub async fn fetch_slice(k: Key) -> Result<Option<Rc<Vec<f32>>>, String> {
    if let Some(d) = core(|c| c.cached(&k)) {
        return Ok(Some(d));
    }
    let gen = core(|c| {
        c.inflight.insert(k);
        c.generation
    });
    let series = if k.0 == 1 { ui().compare_id.get_untracked() } else { None };
    let r = tauri::invoke_raw("get_slice", to_js(&json!({"plane": k.1, "index": k.2, "slab": k.3, "slabMm": k.4, "series": series}))).await;
    core(|c| c.inflight.remove(&k));
    let buf = r?;
    if core(|c| c.generation) != gen {
        return Ok(None);
    }
    let d = Rc::new(js_sys::Float32Array::new(&buf).to_vec());
    core(|c| c.remember(k, d.clone()));
    Ok(Some(d))
}

async fn prefetch(pane: usize, center: usize) {
    let u = ui();
    let Some((vol, plane)) = pane_cfg(pane) else { return };
    let Some(pi) = vol_plane(vol, plane) else { return };
    let (slab, mm) = u.slab.get_untracked();
    let (gen, dir) = core(|c| (c.generation, if c.last_dir < 0 { -1 } else { 1 }));
    // ahead in the scroll direction first, then behind
    for d in 1..=24i64 {
        for i in [center as i64 + d * dir, center as i64 - (d + 2) / 3 * dir] {
            if core(|c| c.generation) != gen || pane_cfg(pane) != Some((vol, plane)) {
                return;
            }
            let k = (vol, plane, i as usize, slab, mm);
            if i < 0 || i >= pi.count as i64 || core(|c| c.has(&k)) {
                continue;
            }
            let _ = fetch_slice(k).await;
        }
    }
}

/// Show slice `i` in the active pane.
pub fn show(i: i64) {
    show_in(active(), i);
}

pub fn show_in(pane: usize, i: i64) {
    spawn_local(show_async(pane, i));
}

/// Show and wait until it is on screen (exports).
pub async fn show_in_async(pane: usize, i: i64) {
    show_async(pane, i).await
}

/// Reference lines (MPR only): where the other two planes cut this one.
fn update_crosshairs(c: &mut Core, on: bool, v: Option<&VolumeInfo>) {
    let idx = c.idx[0];
    for p in c.panes.iter_mut().flatten() {
        p.viewer.crosshair = match (on && p.vol == 0, v) {
            (true, Some(v)) => {
                let nz = v.planes.axial.count;
                let row = |ai: usize| (if v.rows_reversed { nz.saturating_sub(1 + ai) } else { ai }) as f64;
                let [ax, co, sa] = [idx[Plane::Axial.index()], idx[Plane::Coronal.index()], idx[Plane::Sagittal.index()]];
                Some(match p.plane {
                    Plane::Axial => (sa as f64, co as f64),
                    Plane::Coronal => (sa as f64, row(ax)),
                    Plane::Sagittal => (co as f64, row(ax)),
                })
            }
            _ => None,
        };
    }
}

pub fn refresh_crosshairs() {
    let on = ui().layout.get_untracked() == Layout::Mpr;
    let v = vol_info(0);
    core(|c| update_crosshairs(c, on, v.as_deref()));
    redraw();
}

async fn show_async(pane: usize, i: i64) {
    let u = ui();
    let Some((vol, plane)) = pane_cfg(pane) else { return };
    let Some(pi) = vol_plane(vol, plane) else { return };
    let i = i.clamp(0, pi.count as i64 - 1) as usize;
    let (slab, mm) = u.slab.get_untracked();
    let key = (vol, plane, i, slab, mm);
    core(|c| {
        let cur = c.idx[vol as usize][plane.index()];
        if i != cur && pane == c.active {
            c.last_dir = if i > cur { 1 } else { -1 };
        }
        c.idx[vol as usize][plane.index()] = i;
        if let Some(p) = c.panes[pane].as_mut() {
            p.want = Some(key);
        }
    });
    let data = match fetch_slice(key).await {
        Ok(Some(d)) => d,
        Ok(None) => return,
        Err(e) => return set_warn(&format!("Could not read image: {e}")),
    };
    if with_pane(pane, |p| p.want != Some(key)).unwrap_or(true) {
        return; // a newer request won
    }
    let mpr = u.layout.get_untracked() == Layout::Mpr;
    let v0 = vol_info(0);
    core(|c| {
        let anns = c.annotations.get(&(vol, plane, i)).cloned().unwrap_or_default();
        if let Some(p) = c.panes[pane].as_mut() {
            p.viewer.set_image(Img { data, w: pi.w, h: pi.h, sx: pi.sx as f64, sy: pi.sy as f64 });
            p.viewer.annotations = anns;
        }
        update_crosshairs(c, mpr, v0.as_deref());
    });
    redraw();
    u.panes.update(|ps| ps[pane].display = Some(i));
    if pane == active() {
        u.display.set(Some((plane, i)));
        let h = set_timeout_with_handle(move || spawn_local(prefetch(pane, i)), Duration::from_millis(30)).ok();
        if let Some(old) = core(|c| std::mem::replace(&mut c.prefetch_t, h)) {
            old.clear();
        }
    }
    refresh();
}

/// User navigation in the active pane. In Compare with linking on, the other series follows by the same distance in mm.
pub fn scroll_to(i: i64) {
    let u = ui();
    let a = active();
    let Some((vol, plane)) = pane_cfg(a) else { return };
    let Some(pi) = vol_plane(vol, plane) else { return };
    let before = cur_idx() as i64;
    let i = i.clamp(0, pi.count as i64 - 1);
    show(i);
    if u.layout.get_untracked() != Layout::Compare || !u.link.get_untracked() || i == before {
        return;
    }
    let o = if a == 0 { 1 } else { 0 };
    let Some((ov, op)) = pane_cfg(o) else { return };
    let Some(opi) = vol_plane(ov, op) else { return };
    let delta_mm = (i - before) as f64 * pi.step as f64;
    let cur_o = core(|c| c.idx[ov as usize][op.index()]) as i64;
    show_in(o, cur_o + (delta_mm / (opi.step as f64).max(1e-3)).round() as i64);
}

// ---------- panes and layouts ----------

/// Make pane `i` the one keys and tools act on.
pub fn activate(i: usize) {
    let u = ui();
    if active() == i {
        return;
    }
    core(|c| c.active = i);
    u.active_pane.set(i);
    let pv = u.panes.get_untracked()[i];
    u.plane.set(pv.plane);
    u.display.set(pv.display.map(|d| (pv.plane, d)));
    refresh();
}

fn layout_name(l: Layout) -> &'static str {
    match l {
        Layout::Single => "single",
        Layout::Compare => "compare",
        Layout::Mpr => "mpr",
    }
}

pub fn set_layout(l: Layout) {
    let u = ui();
    if u.vol.with_untracked(|v| v.is_none()) {
        return;
    }
    if l == Layout::Compare && u.compare_id.get_untracked().is_none() {
        match find_prior() {
            Some(id) => return spawn_local(set_compare(id)),
            None => return toast("⌥-CLICK A SERIES TO COMPARE"),
        }
    }
    if l == Layout::Mpr && !plane_info(Plane::Coronal).is_some_and(|p| p.enabled) {
        return toast("NO REFORMATS FOR THIS SERIES");
    }
    stop_cine();
    let p0 = pane_cfg(0).map_or(Plane::Axial, |c| c.1);
    let cfg: [(bool, Vol, Plane); 3] = match l {
        Layout::Single => [(true, 0, p0), (false, 0, Plane::Coronal), (false, 0, Plane::Sagittal)],
        Layout::Compare => [(true, 0, p0), (true, 1, p0), (false, 0, Plane::Sagittal)],
        Layout::Mpr => [(true, 0, Plane::Axial), (true, 0, Plane::Coronal), (true, 0, Plane::Sagittal)],
    };
    core(|c| {
        for (i, (_, v, p)) in cfg.iter().enumerate() {
            if let Some(pane) = c.panes[i].as_mut() {
                pane.vol = *v;
                pane.plane = *p;
                pane.want = None;
                pane.viewer.reset_view();
                pane.viewer.image = None;
            }
        }
        c.active = 0;
    });
    u.layout.set(l);
    u.active_pane.set(0);
    u.panes.set(cfg.map(|(visible, vol, plane)| PaneView { visible, vol, plane, display: None }));
    u.plane.set(cfg[0].2);
    u.display.set(None);
    count(&format!("layout:{}", layout_name(l)));
    hit("layout");
    toast(match l {
        Layout::Single => "SINGLE",
        Layout::Compare => "COMPARE · LINKED",
        Layout::Mpr => "MPR · CROSSHAIR",
    });
    // Let the panes become visible (and the ResizeObservers size them) before drawing.
    request_animation_frame(move || {
        for (i, (visible, v, p)) in cfg.into_iter().enumerate() {
            if visible {
                with_pane(i, |pane| pane.viewer.resize());
                show_in(i, core(|c| c.idx[v as usize][p.index()]) as i64);
            }
        }
    });
}

pub fn cycle_layout() {
    set_layout(match ui().layout.get_untracked() {
        Layout::Single => Layout::Mpr,
        Layout::Mpr if ui().compare_id.get_untracked().is_some() || find_prior().is_some() => Layout::Compare,
        _ => Layout::Single,
    });
}

/// The series to compare with: same patient (ID and name) and modality, preferring a different study (the prior).
/// Never another patient: with a whole Horos library open, a fallback by modality would show the wrong person.
pub fn find_prior() -> Option<String> {
    let u = ui();
    let active = u.active.get_untracked()?;
    u.series.with_untracked(|all| {
        let me = all.iter().find(|s| s.id == active)?;
        let same = |k: &str, s: &SeriesInfo| s.tag(k) == me.tag(k);
        let mine = all.iter().filter(|s| s.id != me.id && same("modality", s) && same("patient_id", s) && same("patient_name", s));
        let prior = mine.clone().filter(|s| !same("study_uid", s)).max_by_key(|s| s.images);
        prior.or_else(|| mine.max_by_key(|s| s.images)).map(|s| s.id.clone())
    })
}

/// Load a series into the comparison slot and show it side by side.
pub async fn set_compare(id: String) {
    let u = ui();
    if u.active.get_untracked().as_deref() == Some(id.as_str()) {
        return toast("THAT'S THE OPEN SERIES");
    }
    u.loading.set(true);
    core(|c| c.drop_vol(1));
    let r = invoke::<VolumeInfo>("load_compare", json!({"id": id})).await;
    u.loading.set(false);
    match r {
        Ok(v) => {
            core(|c| c.idx[1] = Plane::ALL.map(|p| v.planes.get(p).count / 2));
            u.vol2.set(Some(Arc::new(v)));
            u.compare_id.set(Some(id));
            count("compare");
            set_layout(Layout::Compare);
        }
        Err(e) => set_warn(&format!("Could not load the comparison series: {e}")),
    }
}

// ---------- series ----------

fn png_url(buf: &JsValue) -> String {
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::new(buf));
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type("image/png");
    web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &opts)
        .and_then(|b| web_sys::Url::create_object_url_with_blob(&b))
        .unwrap_or_default()
}

/// Thumbnails load lazily, two at a time.
fn load_thumbs(ids: Vec<String>) {
    let q = Rc::new(RefCell::new(VecDeque::from(ids)));
    for _ in 0..2 {
        let q = q.clone();
        spawn_local(async move {
            loop {
                let Some(id) = q.borrow_mut().pop_front() else { break };
                let url = tauri::invoke_raw("thumbnail", to_js(&json!({"id": id}))).await.map(|b| png_url(&b)).unwrap_or_default();
                ui().thumbs.update(|m| {
                    m.insert(id, url);
                });
            }
        });
    }
}

pub async fn open_path(path: String) {
    let u = ui();
    count("open");
    u.series_msg.set(Some(("Scanning…".into(), String::new())));
    u.series.set(vec![]);
    let series = match invoke::<Vec<SeriesInfo>>("scan", json!({"path": path})).await {
        Err(e) => return u.series_msg.set(Some(("Could not read folder.".into(), e))),
        Ok(s) if s.is_empty() => return u.series_msg.set(Some(("No DICOM images found in that folder.".into(), String::new()))),
        Ok(s) => s,
    };
    // Open the stack with the most images first: usually the one the reader wants.
    let best = series.iter().fold(&series[0], |a, b| if b.images > a.images { b } else { a }).id.clone();
    u.series_msg.set(None);
    u.active.set(None);
    u.compare_id.set(None);
    u.vol2.set(None);
    u.thumbs.set(Default::default());
    load_thumbs(series.iter().map(|s| s.id.clone()).collect());
    u.series.set(series);
    select_series(best).await;
}

/// Hanging-protocol key: modality + body part.
pub fn protocol_key() -> Option<String> {
    ui().vol.with_untracked(|v| {
        let t = &v.as_ref()?.info;
        Some(format!("{} · {}", t.tag("modality").unwrap_or("?"), t.tag("body_part").unwrap_or("any")))
    })
}

pub fn save_protocol() {
    let u = ui();
    let Some(key) = protocol_key() else { return };
    let preset = u.presets.with_untracked(|p| u.preset.get_untracked().parse::<usize>().ok().and_then(|i| p.get(i)).map(|p| p.0.clone())).unwrap_or_default();
    let p = Protocol { layout: u.layout.get_untracked(), plane: pane_cfg(0).map_or(Plane::Axial, |c| c.1), preset, slab: u.slab.get_untracked() };
    u.protocols.update(|m| {
        m.insert(key.clone(), p);
    });
    save_json("dicom-viewer-protocols", &u.protocols.get_untracked());
    count("protocol:save");
    toast(format!("LAYOUT SAVED FOR {key}"));
}

fn apply_protocol() -> bool {
    let u = ui();
    let Some(p) = protocol_key().and_then(|k| u.protocols.with_untracked(|m| m.get(&k).cloned())) else { return false };
    if p.slab != u.slab.get_untracked() {
        u.slab.set(p.slab);
    }
    if let Some(i) = u.presets.with_untracked(|ps| ps.iter().position(|x| x.0 == p.preset)) {
        apply_preset(i);
    }
    with_pane(0, |pane| pane.plane = p.plane);
    u.panes.update(|ps| ps[0].plane = p.plane);
    set_layout(if p.layout == Layout::Compare && u.compare_id.get_untracked().is_none() { Layout::Single } else { p.layout });
    toast(format!("{} LAYOUT", protocol_key().unwrap_or_default()));
    true
}

pub async fn select_series(id: String) {
    let u = ui();
    u.ticks.set(vec![]);
    if u.active.get_untracked().as_deref() == Some(id.as_str()) {
        return;
    }
    stop_cine();
    u.active.set(Some(id.clone()));
    if u.compare_id.get_untracked().as_deref() == Some(id.as_str()) {
        u.compare_id.set(None);
        u.vol2.set(None);
    }
    core(|c| {
        c.generation += 1;
        c.clear_cache();
        c.annotations.retain(|k, _| k.0 != 0);
    });
    u.keys.set(Default::default());
    u.panes.update(|ps| ps.iter_mut().for_each(|p| p.display = None));
    u.display.set(None);
    u.loading.set(true);
    u.messages.set(vec![]); // the backend resets the conversation with the series
    let r = invoke::<VolumeInfo>("load_series", json!({"id": id})).await;
    let still = u.active.get_untracked().as_deref() == Some(id.as_str());
    let vol = match r {
        Ok(v) => v,
        Err(e) => {
            if still && e != "superseded" {
                u.loading.set(false);
                set_warn(&format!("Could not load series: {e}"));
            }
            return;
        }
    };
    if !still {
        return; // the user moved on while this decoded
    }
    u.loading.set(false);
    let idx = Plane::ALL.map(|p| vol.planes.get(p).count / 2);
    let (inv, exact, cal) = (vol.invert, vol.exact, vol.calibrated);
    core(|c| c.idx[0] = idx);
    with_all_viewers(|v| {
        v.invert = inv;
        v.exact = exact;
        v.calibrated = cal;
        v.reset_view();
    });
    let warn = vol.warnings.join(" · ");
    u.inv_on.set(false);
    u.vol.set(Some(Arc::new(vol)));
    build_presets();
    apply_preset(0);
    set_warn(&warn);
    if let Some(d) = ui().vol.with_untracked(|v| v.as_ref().and_then(|v| v.info.tag("series_description").map(String::from))) {
        toast(d);
    }
    if apply_protocol() {
        return;
    }
    let l = u.layout.get_untracked();
    set_layout(if l == Layout::Compare && u.compare_id.get_untracked().is_none() { Layout::Single } else { l });
}

fn step_series(d: i64) {
    let u = ui();
    let next = u.series.with_untracked(|s| {
        let i = s.iter().position(|x| Some(&x.id) == u.active.get_untracked().as_ref())? as i64 + d;
        s.get(usize::try_from(i).ok()?).map(|x| x.id.clone())
    });
    if let Some(id) = next {
        spawn_local(select_series(id));
    }
}

// ---------- window presets ----------

const CT_PRESETS: [(&str, f64, f64); 8] = [
    ("Soft tissue", 40.0, 400.0), ("Lung", -600.0, 1500.0), ("Bone", 400.0, 1800.0), ("Brain", 40.0, 80.0),
    ("Subdural", 75.0, 215.0), ("Stroke", 32.0, 8.0), ("Liver", 60.0, 150.0), ("Mediastinum", 50.0, 350.0),
];

fn build_presets() {
    let u = ui();
    let Some(v) = u.vol.get_untracked() else { return };
    let full = ((v.max - v.min) as f64).max(if v.exact { 1e-6 } else { 1.0 });
    let mut p = vec![("Default".to_string(), v.window_center as f64, v.window_width as f64), ("Full range".into(), ((v.min + v.max) / 2.0) as f64, full)];
    if v.info.tag("modality") == Some("CT") {
        p.extend(CT_PRESETS.iter().map(|(n, c, w)| (n.to_string(), *c, *w)));
    }
    u.presets.set(p);
}

pub fn apply_preset(i: usize) {
    let u = ui();
    let Some((name, c, w)) = u.presets.with_untracked(|p| p.get(i).cloned()) else { return };
    set_window(c, w);
    u.preset.set(i.to_string());
    toast(format!("{}   W {} · L {}", name.to_uppercase(), fmt_v(w), fmt_v(c)));
    if i > 1 {
        count(&format!("preset:{name}"));
    }
}

pub fn set_window(center: f64, width: f64) {
    with_all_viewers(|v| {
        v.center = center;
        v.width = width.max(1e-6);
    });
    ui().preset.set(String::new());
    redraw();
    refresh();
}

// ---------- tools ----------

pub fn tool_name(t: Tool) -> &'static str {
    match t {
        Tool::Wl => "wl",
        Tool::Pan => "pan",
        Tool::Zoom => "zoom",
        Tool::Length => "length",
        Tool::Roi => "roi",
        Tool::Angle => "angle",
        Tool::Arrow => "arrow",
        Tool::Text => "text",
        Tool::Crosshair => "crosshair",
        Tool::Magnify => "magnify",
    }
}

pub fn tool_from(name: &str) -> Option<Tool> {
    [Tool::Wl, Tool::Pan, Tool::Zoom, Tool::Length, Tool::Roi, Tool::Angle, Tool::Arrow, Tool::Text, Tool::Crosshair, Tool::Magnify]
        .into_iter()
        .find(|t| tool_name(*t) == name)
}

pub fn plane_name(p: Plane) -> &'static str {
    match p {
        Plane::Axial => "axial",
        Plane::Coronal => "coronal",
        Plane::Sagittal => "sagittal",
    }
}

pub fn set_tool(t: Tool) {
    ui().tool.set(t);
    with_all_viewers(|v| {
        v.draft = None;
        v.draft_stage = 0;
    });
    redraw();
    hit(tool_name(t));
    count(&format!("tool:{}", tool_name(t)));
}

/// In MPR this focuses the pane showing that plane; otherwise the active pane switches plane.
pub fn set_plane(p: Plane) {
    let u = ui();
    let a = active();
    let Some((vol, _)) = pane_cfg(a) else { return };
    if !vol_plane(vol, p).is_some_and(|pi| pi.enabled) {
        return;
    }
    stop_cine();
    if u.layout.get_untracked() == Layout::Mpr {
        if let Some(i) = (0..3).find(|i| pane_cfg(*i).is_some_and(|c| c.1 == p)) {
            activate(i);
        }
        return count(&format!("plane:{}", plane_name(p)));
    }
    // In Compare both panes show the same plane.
    let targets: Vec<usize> = if u.layout.get_untracked() == Layout::Compare { vec![0, 1] } else { vec![a] };
    for i in targets {
        with_pane(i, |pane| {
            pane.plane = p;
            pane.viewer.reset_view();
        });
        u.panes.update(|ps| ps[i].plane = p);
        let v = pane_cfg(i).map_or(0, |c| c.0);
        show_in(i, core(|c| c.idx[v as usize][p.index()]) as i64);
    }
    u.plane.set(p);
    if let Some(pi) = vol_plane(vol, p) {
        toast(pi.name.to_uppercase());
    }
    count(&format!("plane:{}", plane_name(p)));
}

pub fn set_slab(value: &str) {
    let (mode, mm) = value.split_once(':').unwrap_or(("none", "0"));
    let slab = match mode {
        "mip" => Slab::Mip,
        "minip" => Slab::Minip,
        "avg" => Slab::Avg,
        _ => Slab::None,
    };
    let u = ui();
    u.slab.set((slab, mm.parse().unwrap_or(0)));
    core(|c| {
        c.generation += 1;
        c.inflight.clear();
    });
    if slab != Slab::None {
        count(&format!("slab:{value}"));
    }
    hit("mip");
    toast(match slab {
        Slab::None => "SLAB OFF".to_string(),
        s => format!("{} {mm} mm", format!("{s:?}").to_uppercase()),
    });
    show_visible();
    refresh();
}

/// Redraw every visible pane at its current index (after a slab or series change).
pub fn show_visible() {
    for (i, pv) in ui().panes.get_untracked().into_iter().enumerate() {
        if pv.visible && vol_info(pv.vol).is_some() {
            show_in(i, core(|c| c.idx[pv.vol as usize][pv.plane.index()]) as i64);
        }
    }
}

pub fn stop_cine() {
    if let Some(h) = core(|c| c.cine.take()) {
        h.clear();
    }
    ui().cine.set(false);
}

pub fn toggle_cine() {
    let u = ui();
    hit("cine");
    if u.cine.get_untracked() {
        toast("CINE ■");
        return stop_cine();
    }
    if u.vol.with_untracked(|v| v.is_none()) {
        return;
    }
    u.cine.set(true);
    toast("CINE ▶");
    core(|c| c.last_dir = 1);
    count("cine");
    let h = set_interval_with_handle(
        || {
            let Some((v, p)) = pane_cfg(active()) else { return };
            let n = vol_plane(v, p).map_or(1, |p| p.count.max(1));
            let next = (cur_idx() + 1) % n;
            if next == 0 { show(0) } else { scroll_to(next as i64) }
        },
        Duration::from_millis(1000 / 15),
    )
    .ok();
    core(|c| c.cine = h);
}

pub fn toggle_invert() {
    let u = ui();
    let Some(base) = u.vol.with_untracked(|v| v.as_ref().map(|v| v.invert)) else { return };
    let inv = !with_viewer(|v| v.invert).unwrap_or(false);
    with_all_viewers(|v| v.invert = inv);
    u.inv_on.set(inv != base);
    hit("inv");
    count("invert");
    toast(if inv != base { "INVERTED" } else { "NORMAL" });
    redraw();
    refresh();
}

fn toggle_smooth() {
    let on = !ui().smooth.get_untracked();
    with_all_viewers(|v| v.set_smooth(on));
    ui().smooth.set(on);
    redraw();
}

pub fn reset_all() {
    let base = ui().vol.with_untracked(|v| v.as_ref().map(|v| v.invert));
    with_all_viewers(|v| {
        v.reset_view();
        if let Some(b) = base {
            v.invert = b;
        }
    });
    ui().inv_on.set(false);
    apply_preset(0);
    toast("RESET");
}

pub fn open_dialog() {
    spawn_local(async {
        if let Ok(Some(p)) = invoke::<Option<String>>("pick_folder", json!({})).await {
            open_path(p).await;
        }
    });
}

pub fn show_dialog(id: &str) {
    if let Some(d) = document().get_element_by_id(id).and_then(|e| e.dyn_into::<web_sys::HtmlDialogElement>().ok()) {
        let _ = d.show_modal();
    }
}

pub fn focus(id: &str) {
    if let Some(e) = document().get_element_by_id(id).and_then(|e| e.dyn_into::<HtmlElement>().ok()) {
        let _ = e.focus();
    }
}

/// (volume, plane, index) on screen in pane `i`.
fn pane_key(i: usize) -> Option<(Vol, Plane, usize)> {
    let pv = ui().panes.get_untracked()[i];
    pv.display.map(|d| (pv.vol, pv.plane, d))
}

/// Edit the annotations of the slice on screen in the active pane.
fn edit_annotations(f: impl FnOnce(&mut Vec<Ann>)) {
    let a = active();
    let Some(key) = pane_key(a) else { return };
    core(|c| {
        let list = c.annotations.entry(key).or_default();
        f(list);
        let copy = list.clone();
        for p in c.panes.iter_mut().flatten() {
            if p.vol == key.0 && p.plane == key.1 && p.want.is_some_and(|w| w.2 == key.2) {
                p.viewer.annotations = copy.clone();
            }
        }
    });
    redraw();
}

/// Key image: flags the primary slice on screen (K). Key images export together and mark the scrollbar.
pub fn toggle_key_image() {
    let Some((plane, i)) = primary_display() else { return };
    let mut added = false;
    ui().keys.update(|k| {
        added = k.insert((plane, i));
        if !added {
            k.remove(&(plane, i));
        }
    });
    hit("key");
    count("key_image");
    toast(if added { "★ KEY IMAGE" } else { "KEY IMAGE REMOVED" });
}

// ---------- pointer, wheel, keyboard ----------

fn has_image() -> bool {
    with_viewer(|v| v.image.is_some()).unwrap_or(false)
}

/// Map a click in pane `i` to the other two planes (crosshair navigation).
fn crosshair_at(i: usize, x: f64, y: f64) {
    let Some((0, plane)) = pane_cfg(i) else { return };
    let Some(v) = vol_info(0) else { return };
    let Some((ix, iy)) = with_pane(i, |p| p.viewer.to_image(x, y)) else { return };
    let n = |p: Plane| v.planes.get(p).count as f64;
    let nz = n(Plane::Axial);
    let ax = |row: f64| {
        let r = row.floor().clamp(0.0, nz - 1.0);
        (if v.rows_reversed { nz - 1.0 - r } else { r }) as usize
    };
    let clamp = |val: f64, p: Plane| val.floor().clamp(0.0, n(p) - 1.0) as usize;
    let moves: Vec<(Plane, usize)> = match plane {
        Plane::Axial => vec![(Plane::Sagittal, clamp(ix, Plane::Sagittal)), (Plane::Coronal, clamp(iy, Plane::Coronal))],
        Plane::Coronal => vec![(Plane::Sagittal, clamp(ix, Plane::Sagittal)), (Plane::Axial, ax(iy))],
        Plane::Sagittal => vec![(Plane::Coronal, clamp(ix, Plane::Coronal)), (Plane::Axial, ax(iy))],
    };
    core(|c| moves.iter().for_each(|(p, k)| c.idx[0][p.index()] = *k));
    for (k, pv) in ui().panes.get_untracked().into_iter().enumerate() {
        if pv.visible && pv.vol == 0 && pv.plane != plane {
            show_in(k, core(|c| c.idx[0][pv.plane.index()]) as i64);
        }
    }
    refresh_crosshairs();
}

fn on_pointerdown(i: usize, e: PointerEvent) {
    if crate::hud::on_chrome(&e) {
        return;
    }
    activate(i);
    if !has_image() {
        return;
    }
    if let Some(el) = e.current_target().and_then(|t| t.dyn_into::<HtmlElement>().ok()) {
        let _ = el.focus();
        let _ = el.set_pointer_capture(e.pointer_id());
    }
    let u = ui();
    let mut mode = u.tool.get_untracked();
    if e.button() == 1 || e.alt_key() {
        mode = Tool::Pan;
    } else if e.button() == 2 || e.shift_key() {
        mode = Tool::Zoom;
    }
    if matches!(mode, Tool::Length | Tool::Roi | Tool::Angle | Tool::Arrow | Tool::Text) {
        stop_cine();
    }
    let (x, y) = (e.offset_x() as f64, e.offset_y() as f64);
    if mode == Tool::Text {
        let Some((ix, iy)) = with_viewer(|v| v.to_image(x, y)) else { return };
        u.text_value.set(String::new());
        u.text_edit.set(Some((i, ix, iy, x, y)));
        request_animation_frame(|| focus("text-note"));
        return;
    }
    if mode == Tool::Crosshair {
        crosshair_at(i, x, y);
    }
    // Second click of an angle: place the far end and keep it.
    let finished_angle = with_viewer(|v| {
        if v.draft_stage == 2 && v.draft.as_ref().is_some_and(|d| d.kind == AnnKind::Angle) {
            let (ix, iy) = v.to_image(x, y);
            if let Some(d) = v.draft.as_mut() {
                (d.x2, d.y2) = (ix, iy);
            }
            v.draft_stage = 0;
            v.draft.take()
        } else {
            None
        }
    })
    .flatten();
    if let Some(a) = finished_angle {
        commit(i, a);
        return;
    }
    core(|c| {
        let Some(p) = c.panes[i].as_mut() else { return };
        let v = &mut p.viewer;
        let (ix, iy) = v.to_image(x, y);
        match mode {
            Tool::Length => v.draft = Some(Ann::new(AnnKind::Length, ix, iy)),
            Tool::Roi => v.draft = Some(Ann::new(AnnKind::Roi, ix, iy)),
            Tool::Arrow => v.draft = Some(Ann::new(AnnKind::Arrow, ix, iy)),
            Tool::Angle => {
                v.draft = Some(Ann::new(AnnKind::Angle, ix, iy));
                v.draft_stage = 1;
            }
            Tool::Magnify => v.lens = Some((x, y)),
            _ => {}
        }
        c.drag = Some(Drag { mode, x, y, c: v.center, w: v.width, pane: i });
    });
    redraw();
}

fn on_pointermove(i: usize, e: PointerEvent) {
    poke();
    if crate::hud::on_chrome(&e) {
        return;
    }
    let (x, y) = (e.offset_x() as f64, e.offset_y() as f64);
    let (mx, my) = (e.movement_x() as f64, e.movement_y() as f64);
    let vol = vol_info(pane_cfg(i).map_or(0, |c| c.0));
    // (redraw, window changed, crosshair)
    let (dirty, wl, cross) = core(|c| {
        let Some(p) = c.panes[i].as_mut() else { return (false, None, false) };
        let v = &mut p.viewer;
        if v.image.is_some() {
            let (ix, iy) = v.to_image(x, y);
            c.hover = Some((i, ix, iy, v.value_at(ix, iy)));
        }
        // Angle: the second arm follows the pointer until the second click.
        if v.draft_stage == 2 {
            let (ix, iy) = v.to_image(x, y);
            if let Some(d) = v.draft.as_mut() {
                (d.x2, d.y2) = (ix, iy);
            }
        }
        let stage2 = v.draft_stage == 2;
        let Some(d) = c.drag.filter(|d| d.pane == i) else { return (stage2, None, false) };
        let (dx, dy) = (x - d.x, y - d.y);
        match d.mode {
            Tool::Wl => {
                let Some(vol) = &vol else { return (true, None, false) };
                let k = ((vol.max - vol.min) as f64 / 800.0).max(1e-9);
                let w = (d.w + dx * k).max(if vol.exact { k } else { k.max(1.0) });
                return (true, Some((d.c + dy * k, w)), false);
            }
            Tool::Pan => {
                v.pan_x += mx;
                v.pan_y += my;
            }
            Tool::Zoom => v.zoom_at((-my * 0.01).exp(), d.x, d.y),
            Tool::Crosshair => return (true, None, true),
            Tool::Magnify => v.lens = Some((x, y)),
            _ => {
                let (ix, iy) = v.to_image(x, y);
                if let Some(dr) = v.draft.as_mut() {
                    (dr.x1, dr.y1) = (ix, iy);
                    (dr.x2, dr.y2) = (ix, iy);
                }
            }
        }
        (true, None, false)
    });
    if let Some((c, w)) = wl {
        with_all_viewers(|v| {
            v.center = c;
            v.width = w;
        });
        ui().preset.set(String::new());
    }
    if cross {
        crosshair_at(i, x, y);
    }
    if dirty {
        redraw();
    }
    refresh();
}

/// Save a finished annotation against the slice it was drawn on.
fn commit(pane: usize, a: Ann) {
    let Some(key) = pane_key(pane) else { return };
    let kind = a.kind;
    core(|c| {
        let list = c.annotations.entry(key).or_default();
        list.push(a);
        let copy = list.clone();
        if let Some(p) = c.panes[pane].as_mut() {
            p.viewer.annotations = copy;
        }
    });
    count(match kind {
        AnnKind::Length => "measure:length",
        AnnKind::Roi => "measure:roi",
        AnnKind::Angle => "measure:angle",
        AnnKind::Arrow => "note:arrow",
        AnnKind::Text => "note:text",
        AnnKind::Lesion => "measure:lesion",
    });
    redraw();
}

fn end_drag() {
    let Some(d) = core(|c| c.drag.take()) else { return };
    if d.mode == Tool::Wl {
        count("drag:wl");
    }
    let done = with_pane(d.pane, |p| {
        let v = &mut p.viewer;
        v.lens = None;
        let draft = v.draft.as_ref()?;
        let long = (draft.x1 - draft.x0).hypot(draft.y1 - draft.y0) > 1.0;
        if draft.kind == AnnKind::Angle && v.draft_stage == 1 {
            // First arm drawn: now place the second with a click.
            if long { v.draft_stage = 2 } else { (v.draft, v.draft_stage) = (None, 0) }
            return None;
        }
        let a = v.draft.take()?;
        long.then_some(a)
    })
    .flatten();
    if let Some(a) = done {
        commit(d.pane, a);
    }
    redraw();
}

pub fn commit_text_note() {
    let u = ui();
    let Some((pane, ix, iy, _, _)) = u.text_edit.get_untracked() else { return };
    let text = u.text_value.get_untracked().trim().to_string();
    u.text_edit.set(None);
    if !text.is_empty() {
        commit(pane, Ann { text, ..Ann::new(AnnKind::Text, ix, iy) });
    }
}

#[derive(serde::Deserialize)]
struct Lesion {
    long: [f64; 4],
    edge: Vec<[u16; 2]>,
    text: String,
}

/// Double-click: outline the lesion under the pointer and measure it (the core grows it in 3D).
fn outline_at(i: usize, e: web_sys::MouseEvent) {
    if crate::hud::on_chrome(&e) || !has_image() {
        return;
    }
    let Some((vol, plane, idx)) = pane_key(i) else { return };
    if vol != 0 {
        return toast("Double-click a nodule on the main series to outline it");
    }
    let Some((ix, iy)) = with_pane(i, |p| p.viewer.to_image(e.offset_x() as f64, e.offset_y() as f64)) else { return };
    if ix < 0.0 || iy < 0.0 {
        return;
    }
    spawn_local(async move {
        match invoke::<Lesion>("segment_at", json!({"plane": plane, "index": idx, "x": ix as usize, "y": iy as usize})).await {
            Ok(l) => {
                let [x0, y0, x1, y1] = l.long;
                toast(format!("Outlined: {}", l.text));
                commit(i, Ann { x1, y1, text: l.text, pts: l.edge, ..Ann::new(AnnKind::Lesion, x0, y0) });
            }
            Err(e) => toast(e),
        }
    });
}

fn on_wheel(i: usize, e: WheelEvent) {
    e.prevent_default();
    activate(i);
    if !has_image() {
        return;
    }
    if e.ctrl_key() || e.meta_key() {
        // trackpad pinch arrives as ctrl+wheel on macOS
        with_viewer(|v| v.zoom_at((-e.delta_y() * 0.01).exp(), e.offset_x() as f64, e.offset_y() as f64));
        redraw();
        return refresh();
    }
    let n = core(|c| {
        c.wheel_acc += if e.delta_mode() == 1 { e.delta_y() * 30.0 } else { e.delta_y() };
        let step = 24.0; // px of trackpad travel per slice; mouse wheel notches are ~100
        let n = (c.wheel_acc / step).trunc();
        c.wheel_acc -= n * step;
        n as i64
    });
    if n != 0 {
        count("scroll");
        scroll_to(cur_idx() as i64 + n.signum() * n.abs().min(8));
    }
}

fn on_key(e: KeyboardEvent) {
    poke();
    let k = e.key();
    let cmd = e.meta_key() || e.ctrl_key();
    if cmd && k.eq_ignore_ascii_case("o") {
        e.prevent_default();
        return open_dialog();
    }
    if cmd && k.eq_ignore_ascii_case("k") {
        e.prevent_default();
        return crate::agent::open_palette();
    }
    if cmd && k.eq_ignore_ascii_case("e") {
        e.prevent_default();
        return crate::export::run("png");
    }
    let tag = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).map(|el| el.tag_name()).unwrap_or_default();
    let dialog_open = document().query_selector("dialog[open]").ok().flatten().is_some();
    if matches!(tag.as_str(), "TEXTAREA" | "INPUT" | "SELECT") || cmd || dialog_open {
        return;
    }
    let i = cur_idx() as i64;
    match k.as_str() {
        "ArrowUp" | "ArrowLeft" => {
            count("scroll");
            scroll_to(i - 1)
        }
        "ArrowDown" | "ArrowRight" => {
            count("scroll");
            scroll_to(i + 1)
        }
        "Tab" => crate::hud::toggle_hud(),
        "PageUp" => scroll_to(i - 10),
        "PageDown" => scroll_to(i + 10),
        "Home" => scroll_to(0),
        "End" => scroll_to(i64::MAX / 2),
        " " => toggle_cine(),
        "[" => step_series(-1),
        "]" => step_series(1),
        "/" => focus("question"),
        "\\" => ui().ai_open.update(|o| *o = !*o),
        "?" => show_dialog("shortcuts"),
        "Backspace" => edit_annotations(|a| {
            a.pop();
        }),
        "Escape" => {
            with_all_viewers(|v| {
                v.draft = None;
                v.draft_stage = 0;
            });
            edit_annotations(|a| a.clear())
        }
        d if d.len() == 1 && ('1'..='9').contains(&d.chars().next().unwrap()) => apply_preset(d.parse::<usize>().unwrap() - 1),
        other => match other.to_ascii_lowercase().as_str() {
            "w" => set_tool(Tool::Wl),
            "h" => set_tool(Tool::Pan),
            "z" => set_tool(Tool::Zoom),
            "l" => set_tool(Tool::Length),
            "o" => set_tool(Tool::Roi),
            "e" => set_tool(Tool::Angle),
            "v" => set_tool(Tool::Arrow),
            "t" => set_tool(Tool::Text),
            "x" => set_tool(Tool::Crosshair),
            "g" => set_tool(Tool::Magnify),
            "a" => set_plane(Plane::Axial),
            "c" => set_plane(Plane::Coronal),
            "s" => set_plane(Plane::Sagittal),
            "f" => cycle_layout(),
            "p" => set_layout(Layout::Compare),
            "k" => toggle_key_image(),
            "m" => set_slab(if ui().slab.get_untracked().0 == Slab::None { "mip:10" } else { "none:0" }),
            "i" => toggle_invert(),
            "n" => toggle_smooth(),
            "r" => reset_all(),
            _ => return,
        },
    }
    e.prevent_default();
}

// ---------- overlay ----------

#[derive(Clone, PartialEq, Default)]
struct Overlay {
    tl: String,
    tr: String,
    bl: String,
    br: String,
    top: String,
    bottom: String,
    left: String,
    right: String,
    failed: bool,
    key: bool,
    thumb_h: f64,
    thumb_top: f64,
    /// key-image marks, % of the series
    keys: Vec<f64>,
}

fn overlay(pane: usize) -> Overlay {
    let u = ui();
    u.tick.track();
    let pv = u.panes.get()[pane];
    let vol = if pv.vol == 0 { u.vol.get() } else { u.vol2.get() };
    let (Some(v), Some(idx), true) = (vol, pv.display, pv.visible) else { return Overlay::default() };
    let plane = pv.plane;
    let layout = u.layout.get();
    let (slab, mm) = u.slab.get();
    let t = &v.info;
    let pi = v.planes.get(plane);
    let tag = |k| t.tag(k).unwrap_or("");
    let (center, width, invert, zoom, hover) = core(|c| {
        let vw = c.panes[pane].as_ref().map(|p| &p.viewer);
        (vw.map_or(0.0, |v| v.center), vw.map_or(0.0, |v| v.width), vw.is_some_and(|v| v.invert), vw.map_or(1.0, |v| v.zoom), c.hover)
    });
    let join = |parts: Vec<String>| parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    // Patient and study text once per series: the first pane, and the comparison pane.
    let full = pane == 0 || (layout == Layout::Compare && pv.vol == 1);
    let tl = if full {
        join(vec![tag("patient_name").into(), tag("patient_id").into(), format!("{} {}", tag("patient_age"), tag("patient_sex")).trim().into(), fmt_date(tag("study_date"))])
    } else {
        String::new()
    };
    let se = t.tag("series_number").map(|n| format!(" · Se {n}")).unwrap_or_default();
    let tr = if full {
        join(vec![tag("institution").into(), tag("study_description").into(), tag("series_description").into(), format!("{}{se}", tag("modality")).trim_start_matches(" · ").into()])
    } else {
        String::new()
    };
    let loc = if plane == Plane::Axial && !v.locations.is_empty() { v.locations.get(idx).copied().unwrap_or(0.0) } else { idx as f32 * pi.step };
    let slab_txt = match slab {
        Slab::None => String::new(),
        _ if mm == 0 => String::new(),
        Slab::Mip => format!("MIP {mm} mm"),
        Slab::Minip => format!("MinIP {mm} mm"),
        Slab::Avg => format!("Avg {mm} mm"),
    };
    let compact = layout != Layout::Single;
    let bl = if compact {
        join(vec![format!("{}  {} / {}", pi.name, idx + 1, pi.count), format!("W {}  L {}", fmt_v(width), fmt_v(center)), slab_txt])
    } else {
        join(vec![
            format!("{}  {} / {}", pi.name, idx + 1, pi.count),
            format!("Loc {loc:.1} mm{}", if plane == Plane::Axial { "" } else { " (rel)" }),
            format!("W {}  L {}{}", fmt_v(width), fmt_v(center), if invert != v.invert { "  INV" } else { "" }),
            format!("Zoom {}%", (zoom * 100.0).round()),
            t.tag("slice_thickness").and_then(|s| s.parse::<f64>().ok()).map(|s| format!("Thk {s:.1} mm")).unwrap_or_default(),
            slab_txt,
        ])
    };
    let br = match hover {
        Some((p, x, y, Some(val))) if p == pane => format!("{}, {}\n{}{}", x.floor(), y.floor(), fmt_v(val as f64), if t.tag("modality") == Some("CT") { " HU" } else { "" }),
        _ => String::new(),
    };
    let keys = u.keys.get();
    let n = pi.count.max(1) as f64;
    Overlay {
        tl, tr, bl, br,
        top: pi.top.clone(), bottom: pi.bottom.clone(), left: pi.left.clone(), right: pi.right.clone(),
        // A black slice that failed to decode must never pass for anatomy.
        failed: plane == Plane::Axial && v.failed.contains(&idx),
        key: pv.vol == 0 && keys.contains(&(plane, idx)),
        thumb_h: (100.0 / n).max(1.0),
        thumb_top: idx as f64 / n * 100.0,
        keys: if pv.vol == 0 { keys.iter().filter(|(p, _)| *p == plane).map(|(_, i)| *i as f64 / n * 100.0).collect() } else { vec![] },
    }
}

// ---------- views ----------

const TOOLS: [(Tool, &str, &str); 5] = [
    (Tool::Wl, "W/L", "Window / level (W)"),
    (Tool::Pan, "Pan", "Pan (H) — or ⌥-drag / middle-drag"),
    (Tool::Zoom, "Zoom", "Zoom (Z) — or ⇧-drag / pinch / ⌘-scroll"),
    (Tool::Length, "Length", "Length (L)"),
    (Tool::Roi, "ROI", "Ellipse ROI: mean/SD/area (O)"),
];

const MORE_TOOLS: [(Tool, &str); 5] = [
    (Tool::Angle, "Angle (E)"),
    (Tool::Arrow, "Arrow (V)"),
    (Tool::Text, "Text note (T)"),
    (Tool::Crosshair, "Crosshair (X)"),
    (Tool::Magnify, "Magnifier (G)"),
];

const SLABS: [(&str, &str); 6] = [("none:0", "Slab off"), ("mip:5", "MIP 5 mm"), ("mip:10", "MIP 10 mm"), ("mip:20", "MIP 20 mm"), ("minip:10", "MinIP 10 mm"), ("avg:5", "Avg 5 mm")];

fn plane_button(p: Plane) -> impl IntoView {
    let short = ["Ax", "Cor", "Sag"][p.index()];
    let key = ["A", "C", "S"][p.index()];
    let info = move || ui().vol.with(|v| v.as_ref().map(|v| v.planes.get(p).clone()));
    view! {
        <button
            class:on=move || ui().plane.get() == p
            disabled=move || info().is_some_and(|i| !i.enabled)
            title=move || match info() {
                Some(i) => format!("{}{} ({key})", i.name, if p == Plane::Axial { " (acquired)" } else { " reformat" }),
                None => format!("{short} ({key})"),
            }
            on:click=move |_| set_plane(p)
        >
            {move || info().map_or(short.to_string(), |i| i.name.chars().take(3).collect())}
        </button>
    }
}

pub fn toolbar() -> impl IntoView {
    let u = ui();
    let more_on = move || MORE_TOOLS.iter().any(|(t, _)| *t == u.tool.get());
    view! {
        <header id="toolbar" role="toolbar" aria-label="Viewer tools">
            <button id="open" title="Open DICOM folder (⌘O)" on:click=|_| open_dialog()>"Open…"</button>
            <span class="sep"></span>
            <div class="group" role="radiogroup" aria-label="Mouse tool">
                {TOOLS.into_iter().map(|(t, label, title)| view! {
                    <button class:on=move || u.tool.get() == t title=title on:click=move |_| set_tool(t)>{label}</button>
                }).collect_view()}
            </div>
            <select id="more-tools" class:on=more_on title="More tools" aria-label="More tools"
                on:change=move |e| if let Some(t) = tool_from(&event_target_value(&e)) { set_tool(t) }>
                <option value="" prop:selected=move || !more_on()>"More…"</option>
                {MORE_TOOLS.into_iter().map(|(t, label)| view! {
                    <option value=tool_name(t) prop:selected=move || u.tool.get() == t>{label}</option>
                }).collect_view()}
            </select>
            <span class="sep"></span>
            <select id="preset" title="Window presets (keys 1–9)" aria-label="Window preset"
                prop:value=move || u.preset.get()
                on:change=move |e| if let Ok(i) = event_target_value(&e).parse() { apply_preset(i) }>
                <option value="" prop:selected=move || u.preset.get().is_empty()>"Custom"</option>
                {move || u.presets.get().into_iter().enumerate().map(|(i, (n, c, w))| {
                    let label = format!("{}{n}{}", if i < 9 { format!("{}  ", i + 1) } else { String::new() }, if i > 1 { format!(" ({w}/{c})") } else { String::new() });
                    view! { <option value=i.to_string() prop:selected=move || u.preset.get() == i.to_string()>{label}</option> }
                }).collect_view()}
            </select>
            <div class="group" role="radiogroup" aria-label="Plane">
                {Plane::ALL.into_iter().map(plane_button).collect_view()}
            </div>
            <select id="slab" title="Thick slab (M toggles 10 mm MIP)" aria-label="Thick slab"
                on:change=move |e| set_slab(&event_target_value(&e))>
                {SLABS.into_iter().map(|(v, label)| view! {
                    <option value=v prop:selected=move || {
                        let (s, mm) = u.slab.get();
                        let mode = match s { Slab::None => "none", Slab::Mip => "mip", Slab::Minip => "minip", Slab::Avg => "avg" };
                        format!("{mode}:{}", if s == Slab::None { 0 } else { mm }) == v
                    }>{label}</option>
                }).collect_view()}
            </select>
            <div class="group" role="radiogroup" aria-label="Layout">
                <button id="layout-single" title="One viewport (F cycles layouts)" class:on=move || u.layout.get() == Layout::Single on:click=|_| set_layout(Layout::Single)>"1"</button>
                <button id="layout-mpr" title="Axial, coronal and sagittal with reference lines (F)" class:on=move || u.layout.get() == Layout::Mpr on:click=|_| set_layout(Layout::Mpr)>"MPR"</button>
                <button id="layout-compare" title="Compare with the prior study, scrolling linked (P). ⌥-click a series to pick another." class:on=move || u.layout.get() == Layout::Compare on:click=|_| set_layout(Layout::Compare)>"Compare"</button>
            </div>
            <span class="sep"></span>
            <button id="invert" title="Invert (I)" class:on=move || u.inv_on.get() on:click=|_| toggle_invert()>"Invert"</button>
            <button id="cine" title="Cine play/pause (Space)" class:on=move || u.cine.get() on:click=|_| toggle_cine()>"Cine"</button>
            <button id="reset" title="Reset view (R)" on:click=|_| reset_all()>"Reset"</button>
            <select id="export" title="Export (⌘E saves a PNG)" aria-label="Export"
                on:change=move |e| {
                    let v = event_target_value(&e);
                    crate::export::run(&v);
                    if let Some(s) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlSelectElement>().ok()) { s.set_value("") }
                }>
                <option value="">"Export…"</option>
                {crate::export::KINDS.into_iter().map(|(v, label)| view! { <option value=v>{label}</option> }).collect_view()}
            </select>
            <span class="grow"></span>
            <button id="palette-btn" title="Tell DICOM Viewer what to do (⌘K)" on:click=|_| crate::agent::open_palette()>"⌘K"</button>
            <button id="feedback-btn" title="Request a feature or report a problem" on:click=|_| crate::chat::open_feedback("Feature request", "")>"Feedback"</button>
            <button id="help" title="Keyboard shortcuts (?)" on:click=|_| show_dialog("shortcuts")>"?"</button>
            <button id="toggle-ai" title="AI panel (\\)" class:on=move || u.ai_open.get() on:click=move |_| u.ai_open.update(|o| *o = !*o)>"AI"</button>
        </header>
    }
}

fn series_list() -> Vec<AnyView> {
    let u = ui();
    let mut study: Option<String> = None;
    let mut out = vec![];
    for s in u.series.get() {
        let st = s.tag("study_uid").unwrap_or("").to_string();
        if study.as_ref() != Some(&st) {
            study = Some(st);
            let name = s.tag("patient_name").unwrap_or("Anonymous").to_string();
            let sub = format!("{} · {}", fmt_date(s.tag("study_date").unwrap_or("")), s.tag("study_description").unwrap_or(""));
            out.push(view! { <div class="study"><b>{name}</b>{sub}</div> }.into_any());
        }
        let title = s.tag("series_description").map(String::from).unwrap_or_else(|| format!("Series {}", s.tag("series_number").unwrap_or("")));
        let extra: Vec<String> = [("echo_number", "echo "), ("temporal_position", "phase "), ("b_value", "b=")]
            .iter()
            .filter_map(|(k, p)| s.tag(k).map(|v| format!("{p}{v}")))
            .collect();
        let line2 = format!("{} · {} img{}", s.tag("modality").unwrap_or(""), s.images, if s.images > 1 { "s" } else { "" });
        let line3 = format!("#{}{}", s.tag("series_number").unwrap_or("–"), extra.iter().map(|e| format!(" · {e}")).collect::<String>());
        let (id, id2, id3, id4, id5, id6) = (s.id.clone(), s.id.clone(), s.id.clone(), s.id.clone(), s.id.clone(), s.id.clone());
        let tip = format!("{}  ·  ⌥-click to compare side by side", s.tag("series_description").unwrap_or(""));
        out.push(
            view! {
                <div class=move || {
                        let mut c = String::from("series-item");
                        if u.active.get().as_deref() == Some(id.as_str()) { c += " active" }
                        if u.compare_id.get().as_deref() == Some(id5.as_str()) { c += " compare" }
                        c
                    }
                    title=tip
                    on:click=move |e: ev::MouseEvent| {
                        let id = id2.clone();
                        if e.alt_key() { spawn_local(set_compare(id)) } else { spawn_local(select_series(id)) }
                    }>
                    <img class="thumb"
                        src=move || u.thumbs.with(|m| m.get(&id3).filter(|x| !x.is_empty()).cloned())
                        alt=move || if u.thumbs.with(|m| m.get(&id4).is_some_and(|x| x.is_empty())) { "no preview" } else { "" } />
                    <div class="meta"><div>{title}</div><div class="sub">{line2}</div><div class="sub">{line3}</div></div>
                    <button class="cmp" title="Compare side by side" aria-label="Compare side by side"
                        on:click=move |e: ev::MouseEvent| { e.stop_propagation(); spawn_local(set_compare(id6.clone())) }>"⇆"</button>
                </div>
            }
            .into_any(),
        );
    }
    out
}

/// Open another viewer's library (Horos, OsiriX) by name.
pub fn open_library(name: &str) -> Result<(), String> {
    let path = ui().libraries.with_untracked(|l| l.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|l| l.1.clone()));
    let path = path.ok_or_else(|| format!("No {name} library found in Documents"))?;
    count(&format!("open:{}", name.to_lowercase()));
    spawn_local(open_path(path));
    Ok(())
}

pub fn series_panel() -> impl IntoView {
    let u = ui();
    view! {
        <aside id="series" aria-label="Series">
            <Show when=move || u.series_msg.with(|m| m.is_some())>
                <div id="series-empty" class="empty">
                    <img class="brand" src="logo.svg" width="40" height="40" alt="DICOM Viewer" />
                    {move || u.series_msg.get().map(|(a, b)| view! { <p>{a}</p><p class="hint">{b}</p> })}
                    {move || u.libraries.get().into_iter().map(|(name, _)| {
                        let n = name.clone();
                        view! { <button class="lib" on:click=move |_| { let _ = open_library(&n); }>{format!("Open your {name} library")}</button> }
                    }).collect_view()}
                </div>
            </Show>
            <div id="series-list">{series_list}</div>
        </aside>
    }
}

/// One viewport: its own WebGL canvas, overlay text, scrollbar.
fn pane(i: usize) -> impl IntoView {
    let u = ui();
    let (gl_ref, ov_ref, el_ref) = (NodeRef::<leptos::html::Canvas>::new(), NodeRef::<leptos::html::Canvas>::new(), NodeRef::<leptos::html::Div>::new());
    Effect::new(move |_| {
        let (Some(gl), Some(ov), Some(el)) = (gl_ref.get(), ov_ref.get(), el_ref.get()) else { return };
        if with_pane(i, |_| ()).is_some() {
            return;
        }
        match Viewer::new(gl, ov) {
            Ok(mut v) => {
                v.resize();
                let pv = u.panes.get_untracked()[i];
                core(|c| c.panes[i] = Some(Pane { viewer: v, vol: pv.vol, plane: pv.plane, want: None }));
            }
            Err(e) => set_warn(&e),
        }
        let cb = Closure::<dyn FnMut()>::new(move || {
            with_pane(i, |p| p.viewer.resize());
            redraw();
        });
        if let Ok(ro) = web_sys::ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            ro.observe(&el);
            std::mem::forget(ro);
        }
        cb.forget();
        // Native, non-passive listener: the viewport consumes the wheel instead of scrolling or zooming the page.
        let wheel = Closure::<dyn FnMut(WheelEvent)>::new(move |e| on_wheel(i, e));
        let opts = web_sys::AddEventListenerOptions::new();
        opts.set_passive(false);
        let _ = el.add_event_listener_with_callback_and_add_event_listener_options("wheel", wheel.as_ref().unchecked_ref(), &opts);
        wheel.forget();
    });
    let ov = Memo::new(move |_| overlay(i));
    let id = |s: &str| if i == 0 { s.to_string() } else { format!("{s}-{i}") };
    view! {
        <div class="pane" node_ref=el_ref tabindex="0" id=id("pane")
            aria-label=move || format!("Viewport {}", i + 1)
            class:active=move || u.active_pane.get() == i && u.layout.get() != Layout::Single
            hidden=move || !u.panes.get()[i].visible
            on:contextmenu=|e| e.prevent_default()
            on:pointerdown=move |e| on_pointerdown(i, e)
            on:pointermove=move |e| on_pointermove(i, e)
            on:pointerup=|_| end_drag()
            on:pointercancel=|_| end_drag()
            on:pointerleave=|_| { core(|c| c.hover = None); refresh(); }
            on:dblclick=move |e| outline_at(i, e)>
            <canvas class="gl" node_ref=gl_ref></canvas>
            <canvas class="overlay" node_ref=ov_ref></canvas>
            <div class="corner tl" id=id("c-tl")>{move || ov.get().tl}</div>
            <div class="corner tr" id=id("c-tr")>{move || ov.get().tr}</div>
            <div class="corner bl" id=id("c-bl")>{move || ov.get().bl}</div>
            <div class="corner br" id=id("c-br")>{move || ov.get().br}</div>
            <div class="orient top" id=id("o-top")>{move || ov.get().top}</div>
            <div class="orient bottom" id=id("o-bottom")>{move || ov.get().bottom}</div>
            <div class="orient left" id=id("o-left")>{move || ov.get().left}</div>
            <div class="orient right" id=id("o-right")>{move || ov.get().right}</div>
            <div class="key-badge" hidden=move || !ov.get().key>"★ KEY"</div>
            <div class="failed" hidden=move || !ov.get().failed>"DECODE FAILED: this image could not be read"</div>
            <div class="scrollbar">
                <div class="thumb" style:height=move || format!("{}%", ov.get().thumb_h) style:top=move || format!("{}%", ov.get().thumb_top)></div>
                {move || if i == 0 { u.ticks.get() } else { vec![] }.into_iter().map(|t| view! { <div class="tick" style:top=format!("{t}%")></div> }).collect_view()}
                {move || ov.get().keys.into_iter().map(|t| view! { <div class="tick key" style:top=format!("{t}%")></div> }).collect_view()}
            </div>
            {move || u.text_edit.get().filter(|t| t.0 == i).map(|(_, _, _, x, y)| view! {
                <input id="text-note" class="text-note" placeholder="Note, then ↩"
                    style:left=format!("{x}px") style:top=format!("{y}px")
                    prop:value=move || u.text_value.get()
                    on:input=move |e| u.text_value.set(event_target_value(&e))
                    on:keydown=|e: KeyboardEvent| match e.key().as_str() {
                        "Enter" => commit_text_note(),
                        "Escape" => ui().text_edit.set(None),
                        _ => {}
                    }
                    on:blur=|_| commit_text_note() />
            })}
        </div>
    }
}

pub fn viewport() -> impl IntoView {
    let u = ui();
    view! {
        <section id="viewport" aria-label="Image viewport"
            class=move || format!("tool-{} layout-{}", tool_name(u.tool.get()), layout_name(u.layout.get()))>
            <div id="panes">{pane(0)}{pane(1)}{pane(2)}</div>
            <div id="warn" role="status" hidden=move || u.warn.with(|w| w.is_empty())>{move || u.warn.get()}</div>
            <div id="loading" hidden=move || !u.loading.get()><div class="bar"><div></div></div><span>"Decoding series…"</span></div>
            {move || u.last_export.get().map(|p| {
                let name = p.rsplit(['/', '\\']).next().unwrap_or(&p).to_string();
                let p2 = p.clone();
                view! {
                    <div id="saved" role="status">
                        <span>"Saved "<b>{name}</b></span>
                        <button on:click=move |_| { let p = p2.clone(); spawn_local(async move { let _ = invoke::<()>("reveal", json!({"path": p})).await; }) }>"Show in Finder"</button>
                        <button class="x" aria-label="Dismiss" on:click=move |_| ui().last_export.set(None)>"×"</button>
                    </div>
                }
            })}
            {crate::hud::hud()}
            <div id="drop" hidden=move || !u.drop.get()>"Drop to open"</div>
        </section>
    }
}

pub fn wire_global_input() {
    let h = window_event_listener(ev::keydown, on_key);
    std::mem::forget(h); // app lifetime
    #[derive(serde::Deserialize)]
    struct Dropped {
        paths: Vec<String>,
    }
    tauri::listen("tauri://drag-enter", |_: serde::de::IgnoredAny| ui().drop.set(true));
    tauri::listen("tauri://drag-leave", |_: serde::de::IgnoredAny| ui().drop.set(false));
    tauri::listen("tauri://drag-drop", |d: Dropped| {
        ui().drop.set(false);
        if let Some(p) = d.paths.into_iter().next() {
            spawn_local(open_path(p));
        }
    });
    spawn_local(async {
        if let Ok(l) = invoke::<Vec<(String, String)>>("find_libraries", json!({})).await {
            ui().libraries.set(l);
        }
        if let Ok(Some(p)) = invoke::<Option<String>>("initial_path", json!({})).await {
            open_path(p).await;
        }
    });
}
