//! Game-style HUD: a hotbar whose keycaps teach the shortcuts, big callouts that confirm every action,
//! depth and window gauges, and one-at-a-time tips that retire once you've used the action. Dims when idle; Tab hides it.

use crate::state::*;
use crate::view::{plane_info, set_plane, set_slab, set_tool, toggle_cine, toggle_invert};
use leptos::prelude::*;
use viewer_shared::*;
use std::cell::{Cell, RefCell};
use std::time::Duration;
use wasm_bindgen::JsCast;

thread_local! {
    static SEQ: Cell<u64> = const { Cell::new(0) };
    static IDLE: RefCell<Option<TimeoutHandle>> = const { RefCell::new(None) };
}

fn next_id() -> u64 {
    SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    })
}

/// Centre callout that pops and fades.
pub fn toast(text: impl Into<String>) {
    ui().toast.set(Some((next_id(), text.into())));
}

/// Flash a hotbar slot (keyboard or click).
pub fn hit(slot: &'static str) {
    ui().hit.set((next_id(), slot));
}

/// Any input wakes the HUD; it dims after 3 s of quiet so it never competes with the image.
pub fn poke() {
    let u = ui();
    if u.idle.get_untracked() {
        u.idle.set(false);
    }
    let h = set_timeout_with_handle(move || ui().idle.set(true), Duration::from_secs(3)).ok();
    if let Some(old) = IDLE.with(|t| std::mem::replace(&mut *t.borrow_mut(), h)) {
        old.clear();
    }
}

pub fn toggle_hud() {
    let on = !ui().hud.get_untracked();
    ui().hud.set(on);
    save_json("dicom-viewer-hud", &on);
}

/// True if a pointer event started on HUD chrome rather than the image.
pub fn on_chrome(e: &web_sys::Event) -> bool {
    e.target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|el| el.closest(".hud button, .hud-tip").ok().flatten().is_some())
}

fn used(prefix: &str) -> bool {
    core(|c| c.usage.keys().any(|k| k.starts_with(prefix)))
}

/// (usage prefix that retires the tip, keycap, text)
const TIPS: [(&str, &str, &str); 7] = [
    ("scroll", "⇅", "Scroll, or press ↑ ↓, to move through slices"),
    ("drag:wl", "W", "Drag on the image to set window / level"),
    ("preset:", "1–9", "Number keys switch window presets"),
    ("plane:", "A C S", "Switch plane: axial · coronal · sagittal"),
    ("slab:", "M", "M toggles a 10 mm MIP slab"),
    ("measure:", "L", "Press L, then drag to measure"),
    ("ai:", "/", "Press / to ask the AI about this slice"),
];

fn next_tip() -> Option<(&'static str, &'static str)> {
    let u = ui();
    u.tick.track();
    if u.tips_off.get() || u.vol.with(|v| v.is_none()) {
        return None;
    }
    TIPS.iter().find(|(k, _, _)| !used(k)).map(|(_, key, text)| (*key, *text))
}

fn slot(id: &'static str, label: &'static str, key: &'static str, learn: &'static str, on: impl Fn() -> bool + Send + Sync + 'static, act: impl Fn() + 'static) -> impl IntoView {
    let u = ui();
    let fresh = move || {
        u.tick.track();
        u.vol.with(|v| v.is_some()) && !used(learn)
    };
    view! {
        <button type="button" title=format!("{label} ({key})")
            class=move || format!("slot{}{}", if on() { " on" } else { "" }, if fresh() { " fresh" } else { "" })
            on:click=move |_| act()>
            <span class="key">{key}</span>
            <span class="lbl">{label}</span>
            <For each=move || { let (n, s) = u.hit.get(); (s == id).then_some(n) } key=|n| *n let:_n>
                <span class="flash"></span>
            </For>
        </button>
    }
}

fn gauges() -> impl IntoView {
    let u = ui();
    let info = move |p: Plane| {
        u.tick.track();
        u.display.track();
        plane_info(p).map(|pi| (pi, core(|c| c.idx[0][p.index()])))
    };
    let wl = move || {
        u.tick.track();
        let (min, max) = u.vol.with(|v| v.as_ref().map_or((0.0, 1.0), |v| (v.min as f64, v.max as f64)));
        let (c, w) = with_viewer(|v| (v.center, v.width)).unwrap_or((0.0, 1.0));
        let span = (max - min).max(1e-9);
        let lo = ((c - w / 2.0 - min) / span).clamp(0.0, 1.0);
        let hi = ((c + w / 2.0 - min) / span).clamp(0.0, 1.0);
        (lo * 100.0, (hi - lo).max(0.004) * 100.0, format!("W {}  L {}", crate::view::fmt_v(w), crate::view::fmt_v(c)))
    };
    view! {
        <div class="hud-gauges">
            {Plane::ALL.into_iter().map(|p| view! {
                <button type="button"
                    class=move || format!("chip{}", if u.plane.get() == p { " on" } else { "" })
                    disabled=move || info(p).is_none_or(|(pi, _)| !pi.enabled)
                    on:click=move |_| set_plane(p)>
                    <span class="pk">{move || info(p).map_or(String::new(), |(pi, _)| pi.name.chars().take(3).collect::<String>().to_uppercase())}</span>
                    <span class="pv">{move || info(p).map_or(String::new(), |(pi, i)| format!("{}/{}", i + 1, pi.count))}</span>
                    <span class="pbar"><i style:width=move || info(p).map_or("0%".into(), |(pi, i)| format!("{}%", (i + 1) as f64 / pi.count.max(1) as f64 * 100.0))></i></span>
                </button>
            }).collect_view()}
            <div class="wl" title="Window across the series' full value range">
                <div class="wlbar"><i style:left=move || format!("{}%", wl().0) style:width=move || format!("{}%", wl().1)></i></div>
                <span>{move || wl().2}</span>
            </div>
        </div>
    }
}

pub fn hud() -> impl IntoView {
    let u = ui();
    let has = move || u.vol.with(|v| v.is_some());
    view! {
        <div class=move || format!("hud{}", if u.idle.get() { " idle" } else { "" }) hidden=move || !u.hud.get() || !has()>
            <For each=move || u.toast.get() key=|t| t.0 let:t>
                <div class="hud-toast">{t.1}</div>
            </For>
            {gauges()}
            <div class="hotbar">
                {slot("wl", "W/L", "W", "drag:wl", move || u.tool.get() == Tool::Wl, || set_tool(Tool::Wl))}
                {slot("pan", "Pan", "H", "tool:pan", move || u.tool.get() == Tool::Pan, || set_tool(Tool::Pan))}
                {slot("zoom", "Zoom", "Z", "tool:zoom", move || u.tool.get() == Tool::Zoom, || set_tool(Tool::Zoom))}
                {slot("length", "Length", "L", "measure:length", move || u.tool.get() == Tool::Length, || set_tool(Tool::Length))}
                {slot("roi", "ROI", "O", "measure:roi", move || u.tool.get() == Tool::Roi, || set_tool(Tool::Roi))}
                <span class="gap"></span>
                {slot("inv", "Invert", "I", "invert", move || u.inv_on.get(), toggle_invert)}
                {slot("mip", "MIP", "M", "slab:", move || u.slab.get().0 != Slab::None, || set_slab(if ui().slab.get_untracked().0 == Slab::None { "mip:10" } else { "none:0" }))}
                {slot("cine", "Cine", "␣", "cine", move || u.cine.get(), toggle_cine)}
                <span class="gap"></span>
                {slot("ai", "Ask AI", "/", "ai:", move || false, || {
                    if let Some(e) = document().get_element_by_id("question").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
                        ui().ai_open.set(true);
                        let _ = e.focus();
                    }
                })}
            </div>
            {move || next_tip().map(|(key, text)| view! {
                <div class="hud-tip">
                    <span class="key">{key}</span>
                    <span>{text}</span>
                    <button type="button" class="x" title="Hide tips" on:click=move |_| { ui().tips_off.set(true); save_json("dicom-viewer-tips-off", &true); }>"×"</button>
                </div>
            })}
        </div>
    }
}
