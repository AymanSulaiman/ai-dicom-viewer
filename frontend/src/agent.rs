//! ⌘K: a command palette, and an agent behind it. Typed text that matches a command runs it;
//! anything else goes to the AI, which answers with a plan of the same actions, run here in order.
//! The agent never sees pixels or patient details: only the viewer state below.

use crate::state::*;
use crate::tauri::invoke;
use crate::view::*;
use leptos::prelude::*;
use leptos::task::spawn_local;
use viewer_shared::*;
use serde_json::{json, Value};
use web_sys::KeyboardEvent;

/// (label, action) — every command is also an agent action, so the two can't drift apart.
fn commands() -> Vec<(String, Value)> {
    let u = ui();
    let mut c: Vec<(String, Value)> = vec![
        ("Layout: single viewport".into(), json!({"do": "layout", "layout": "single"})),
        ("Layout: MPR (axial, coronal, sagittal)".into(), json!({"do": "layout", "layout": "mpr"})),
        ("Layout: compare with prior".into(), json!({"do": "layout", "layout": "compare"})),
        ("Plane: axial".into(), json!({"do": "plane", "plane": "axial"})),
        ("Plane: coronal".into(), json!({"do": "plane", "plane": "coronal"})),
        ("Plane: sagittal".into(), json!({"do": "plane", "plane": "sagittal"})),
        ("Slab: MIP 10 mm".into(), json!({"do": "slab", "mode": "mip", "mm": 10})),
        ("Slab: MinIP 10 mm".into(), json!({"do": "slab", "mode": "minip", "mm": 10})),
        ("Slab: off".into(), json!({"do": "slab", "mode": "none", "mm": 0})),
        ("Invert".into(), json!({"do": "invert"})),
        ("Reset view".into(), json!({"do": "reset"})),
        ("Cine: play".into(), json!({"do": "cine", "on": true})),
        ("Cine: stop".into(), json!({"do": "cine", "on": false})),
        ("Mark key image".into(), json!({"do": "key_image"})),
        ("Export image (PNG)".into(), json!({"do": "export_png"})),
        ("Export key images".into(), json!({"do": "export_key_images"})),
        ("Export cine loop (video)".into(), json!({"do": "export_cine"})),
        ("Export measurements (CSV)".into(), json!({"do": "export_measurements"})),
        ("Export de-identified DICOM".into(), json!({"do": "export_anonymized"})),
        ("Copy image to clipboard".into(), json!({"do": "copy_image"})),
        ("Save this layout for this kind of study".into(), json!({"do": "save_protocol"})),
        ("AI slice review (sweep)".into(), json!({"do": "sweep"})),
    ];
    for t in ["wl", "pan", "zoom", "length", "roi", "angle", "arrow", "text", "crosshair", "magnify"] {
        c.push((format!("Tool: {t}"), json!({"do": "tool", "tool": t})));
    }
    for (n, _) in u.libraries.get_untracked() {
        c.push((format!("Open your {n} library"), json!({"do": "open_library", "name": n})));
    }
    for (n, _, _) in u.presets.get_untracked() {
        c.push((format!("Window: {n}"), json!({"do": "preset", "name": n})));
    }
    c
}

fn matches(q: &str) -> Vec<(String, Value)> {
    let q = q.to_lowercase();
    commands().into_iter().filter(|(l, _)| q.split_whitespace().all(|w| l.to_lowercase().contains(w))).take(8).collect()
}

pub fn open_palette() {
    let u = ui();
    u.palette_q.set(String::new());
    u.palette_sel.set(0);
    u.palette_msg.set(String::new());
    u.palette.set(true);
    request_animation_frame(|| focus("palette-input"));
}

/// What the agent knows: no names, IDs, dates or pixels.
fn context() -> String {
    let u = ui();
    let Some(v) = u.vol.get_untracked() else { return "no series open".into() };
    let pv = u.panes.get_untracked()[active()];
    let planes = Plane::ALL.iter().map(|p| format!("{} {} slices", plane_name(*p), v.planes.get(*p).count)).collect::<Vec<_>>().join(", ");
    let presets = u.presets.get_untracked().into_iter().map(|p| p.0).collect::<Vec<_>>().join(", ");
    let (slab, mm) = u.slab.get_untracked();
    format!(
        "modality {}; body part {}; {planes}; showing {} slice {}; layout {:?}; slab {slab:?} {mm} mm; presets: {presets}; key images {}; comparison series {}",
        v.info.tag("modality").unwrap_or("?"),
        v.info.tag("body_part").unwrap_or("?"),
        plane_name(pv.plane),
        pv.display.map_or(0, |d| d + 1),
        u.layout.get_untracked(),
        u.keys.with_untracked(|k| k.len()),
        if u.compare_id.get_untracked().is_some() || find_prior().is_some() { "available" } else { "none" },
    )
}

fn plane_from(s: &str) -> Option<Plane> {
    Plane::ALL.into_iter().find(|p| plane_name(*p) == s.to_lowercase())
}

/// Runs one action; returns a short line for the log, or an error for an unknown or invalid one.
pub async fn exec(a: &Value) -> Result<String, String> {
    let s = |k: &str| a[k].as_str().unwrap_or("").to_string();
    let n = |k: &str| a[k].as_f64();
    let u = ui();
    let kind = s("do");
    match kind.as_str() {
        "goto" => {
            let i = n("slice").ok_or("goto needs a slice")? as i64 - 1;
            show_in_async(active(), i).await;
        }
        "plane" => set_plane(plane_from(&s("plane")).ok_or("unknown plane")?),
        "preset" => {
            let name = s("name").to_lowercase();
            let i = u.presets.with_untracked(|p| p.iter().position(|x| x.0.to_lowercase() == name).or_else(|| p.iter().position(|x| x.0.to_lowercase().contains(&name))));
            apply_preset(i.ok_or_else(|| format!("no preset \"{}\"", s("name")))?);
        }
        "window" => set_window(n("center").ok_or("window needs center")?, n("width").ok_or("window needs width")?),
        "slab" => {
            let mode = s("mode");
            if !["none", "mip", "minip", "avg"].contains(&mode.as_str()) {
                return Err("unknown slab".into());
            }
            set_slab(&format!("{mode}:{}", n("mm").unwrap_or(10.0).clamp(0.0, 100.0) as u32));
        }
        "layout" => set_layout(match s("layout").as_str() {
            "mpr" => Layout::Mpr,
            "compare" => Layout::Compare,
            "single" => Layout::Single,
            _ => return Err("unknown layout".into()),
        }),
        "tool" => set_tool(tool_from(&s("tool")).ok_or("unknown tool")?),
        "invert" => toggle_invert(),
        "reset" => reset_all(),
        "cine" => {
            if a["on"].as_bool().unwrap_or(true) != u.cine.get_untracked() {
                toggle_cine()
            }
        }
        "key_image" => {
            if !primary_display().is_some_and(|k| u.keys.with_untracked(|s| s.contains(&k))) {
                toggle_key_image()
            }
        }
        "export_png" => crate::export::run_async("png").await?,
        "export_key_images" => crate::export::run_async("key_images").await?,
        "export_cine" => crate::export::run_async("cine").await?,
        "export_measurements" => crate::export::run_async("measurements").await?,
        "export_anonymized" => crate::export::run_async("anonymized").await?,
        "copy_image" => crate::export::run_async("copy").await?,
        "save_protocol" => save_protocol(),
        "open_library" => open_library(&s("name"))?,
        "sweep" => {
            u.ai_open.set(true);
            crate::chat::sweep()
        }
        "ask" => {
            u.ai_open.set(true);
            crate::chat::ask(s("question"))
        }
        other => return Err(format!("unknown action \"{other}\"")),
    }
    // layouts and planes draw on the next frame
    crate::export::sleep(60).await;
    Ok(kind.replace('_', " "))
}

/// Actions that write files or the clipboard: a plan from the model must not run them unasked.
fn writes(a: &Value) -> bool {
    a["do"].as_str().is_some_and(|d| d.starts_with("export_") || d == "copy_image")
}

async fn run_plan(request: String) {
    let u = ui();
    if crate::chat::cloud_on() && !crate::chat::can_ask() {
        return u.palette_msg.set("Cloud mode needs an API key and your organisation's approval (⚙ Settings).".into());
    }
    let presets: Vec<String> = u.presets.with_untracked(|p| p.iter().map(|x| x.0.clone()).collect());
    let plan: Value = match quick_plan(&request, &presets) {
        // everyday requests are parsed here: instant, offline, and the same every time
        Some(actions) => {
            count("agent:quick");
            json!({"say": "", "actions": actions})
        }
        None => {
            u.palette_msg.set("Planning…".into());
            let provider = u.settings.with_untracked(|s| s.provider.clone());
            count(&format!("agent:{provider}"));
            match invoke("plan_actions", json!({"request": request, "context": context(), "provider": provider})).await {
                Ok(p) => p,
                Err(e) => return u.palette_msg.set(e),
            }
        }
    };
    let say = plan["say"].as_str().unwrap_or("").to_string();
    let mut log = vec![];
    let actions: Vec<Value> = plan["actions"].as_array().cloned().unwrap_or_default().into_iter().take(12).collect();
    let saves: Vec<String> = actions.iter().filter(|a| writes(a)).filter_map(|a| a["do"].as_str().map(|d| d.replace('_', " "))).collect();
    if !saves.is_empty() {
        let ok = web_sys::window().and_then(|w| w.confirm_with_message(&format!("{say}\n\nThis will {}. Go ahead?", saves.join(", "))).ok()).unwrap_or(false);
        if !ok {
            return u.palette_msg.set("Cancelled: nothing was run.".into());
        }
    }
    for a in &actions {
        match exec(a).await {
            Ok(l) => log.push(format!("✓ {l}")),
            Err(e) => {
                log.push(format!("✗ {e}"));
                break; // later steps usually depend on earlier ones
            }
        }
    }
    u.palette_msg.set(format!("{say}{}{}", if log.is_empty() { "" } else { "\n" }, log.join("  ")));
}

fn choose(i: Option<usize>) {
    let u = ui();
    let q = u.palette_q.get_untracked();
    let m = matches(&q);
    match i.and_then(|i| m.get(i)) {
        Some((label, a)) => {
            let (label, a) = (label.clone(), a.clone());
            u.palette.set(false);
            count("palette");
            spawn_local(async move {
                if let Err(e) = exec(&a).await {
                    set_warn(&format!("{label}: {e}"));
                }
            });
        }
        None if !q.trim().is_empty() => spawn_local(run_plan(q)),
        None => {}
    }
}

pub fn palette() -> impl IntoView {
    let u = ui();
    let items = Memo::new(move |_| matches(&u.palette_q.get()));
    let key = move |e: KeyboardEvent| {
        let n = items.with_untracked(|v| v.len());
        match e.key().as_str() {
            "ArrowDown" => u.palette_sel.update(|s| *s = (*s + 1).min(n)),
            "ArrowUp" => u.palette_sel.update(|s| *s = s.saturating_sub(1)),
            // the row after the commands is "Ask DICOM Viewer"
            "Enter" => choose(Some(u.palette_sel.get_untracked()).filter(|s| *s < n)),
            "Escape" => u.palette.set(false),
            _ => return,
        }
        e.prevent_default();
    };
    view! {
        <Show when=move || u.palette.get()>
            <div id="palette-bg" on:pointerdown=move |_| u.palette.set(false)>
                <div id="palette" role="dialog" aria-label="Command palette" on:pointerdown=|e| e.stop_propagation()>
                    <input id="palette-input" placeholder="Type a command, or ask: “lung window, MIP, export the key images”"
                        prop:value=move || u.palette_q.get()
                        on:input=move |e| { u.palette_q.set(event_target_value(&e)); u.palette_sel.set(0); }
                        on:keydown=key />
                    <ul>
                        {move || items.get().into_iter().enumerate().map(|(i, (label, _))| view! {
                            <li class:on=move || u.palette_sel.get() == i on:click=move |_| choose(Some(i))>{label}</li>
                        }).collect_view()}
                        <Show when=move || !u.palette_q.get().trim().is_empty()>
                            <li class=move || { if u.palette_sel.get() >= items.with(|v| v.len()) { "ask on" } else { "ask" } } on:click=|_| choose(None)>
                                {move || format!("✦ Ask DICOM Viewer: “{}”", u.palette_q.get())}
                            </li>
                        </Show>
                    </ul>
                    <p id="palette-msg" hidden=move || u.palette_msg.with(|m| m.is_empty())>{move || u.palette_msg.get()}</p>
                </div>
            </div>
        </Show>
    }
}

/// Plans a request made only of everyday commands, without the model. Clauses are split on commas,
/// "and" and "then"; if any clause isn't understood, returns None and the model plans the whole request.
pub fn quick_plan(request: &str, presets: &[String]) -> Option<Vec<Value>> {
    let text = request.to_lowercase().replace(" then ", ",").replace(" and ", ",").replace(" in ", ",").replace(';', ",");
    let mut out = vec![];
    for clause in text.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let num = |after: &str| clause.split(after).nth(1).and_then(|r| r.split(|c: char| !c.is_ascii_digit()).find(|t| !t.is_empty())).and_then(|t| t.parse::<u64>().ok());
        let has = |w: &[&str]| w.iter().any(|x| clause.contains(x));
        let action = if let Some(n) = num("slice").or_else(|| num("image")).or_else(|| clause.starts_with("go to").then(|| num("go to")).flatten()) {
            json!({"do": "goto", "slice": n})
        } else if let Some(p) = presets.iter().find(|p| { let p = p.to_lowercase(); clause.contains(&p) || clause.contains(p.split_whitespace().next().unwrap_or("~")) }).filter(|_| has(&["window", "preset", "lung", "bone", "brain", "liver", "soft", "mediastin", "stroke", "subdural"])) {
            json!({"do": "preset", "name": p})
        } else if has(&["minip", "min ip"]) {
            json!({"do": "slab", "mode": "minip", "mm": num("").unwrap_or(10)})
        } else if has(&["mip"]) {
            json!({"do": "slab", "mode": "mip", "mm": clause.split("mm").next().and_then(|t| t.split(|c: char| !c.is_ascii_digit()).filter(|t| !t.is_empty()).last()).and_then(|t| t.parse::<u64>().ok()).unwrap_or(10)})
        } else if has(&["slab off", "no slab", "thin"]) {
            json!({"do": "slab", "mode": "none", "mm": 0})
        } else if has(&["mpr", "three plane", "3 plane"]) {
            json!({"do": "layout", "layout": "mpr"})
        } else if has(&["compare", "prior"]) {
            json!({"do": "layout", "layout": "compare"})
        } else if has(&["single"]) {
            json!({"do": "layout", "layout": "single"})
        } else if let Some(p) = ["axial", "coronal", "sagittal"].iter().find(|p| clause.contains(*p)) {
            json!({"do": "plane", "plane": p})
        } else if has(&["key image"]) && has(&["export", "save"]) {
            json!({"do": "export_key_images"})
        } else if has(&["key image", "mark key"]) {
            json!({"do": "key_image"})
        } else if has(&["png", "snapshot", "screenshot", "save image", "export image"]) {
            json!({"do": "export_png"})
        } else if has(&["video", "movie", "mp4"]) {
            json!({"do": "export_cine"})
        } else if has(&["measurement", "csv"]) {
            json!({"do": "export_measurements"})
        } else if has(&["anonym", "de-identif", "deidentif"]) {
            json!({"do": "export_anonymized"})
        } else if has(&["copy"]) {
            json!({"do": "copy_image"})
        } else if has(&["horos"]) {
            json!({"do": "open_library", "name": "Horos"})
        } else if has(&["osirix"]) {
            json!({"do": "open_library", "name": "OsiriX"})
        } else if has(&["anomal", "sweep"]) {
            json!({"do": "sweep"})
        } else if has(&["stop cine", "stop playing", "pause"]) {
            json!({"do": "cine", "on": false})
        } else if has(&["cine", "play"]) {
            json!({"do": "cine", "on": true})
        } else if has(&["invert"]) {
            json!({"do": "invert"})
        } else if has(&["reset"]) {
            json!({"do": "reset"})
        } else if let Some(t) = [("length", "length"), ("measure", "length"), ("roi", "roi"), ("angle", "angle"), ("arrow", "arrow"), ("note", "text"), ("crosshair", "crosshair"), ("magnif", "magnify"), ("pan", "pan"), ("zoom", "zoom")].iter().find(|t| clause.contains(t.0)) {
            json!({"do": "tool", "tool": t.1})
        } else {
            return None;
        };
        out.push(action);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::quick_plan;
    #[test]
    fn everyday_requests_plan_without_the_model() {
        let p = vec!["Soft tissue".to_string(), "Lung".to_string(), "Bone".to_string()];
        let a = quick_plan("Lung window, go to slice 91 and a 10 mm MIP then MPR", &p).unwrap();
        assert_eq!(a[0], serde_json::json!({"do": "preset", "name": "Lung"}));
        assert_eq!(a[1], serde_json::json!({"do": "goto", "slice": 91}));
        assert_eq!(a[2]["mode"], "mip");
        assert_eq!(a[2]["mm"], 10);
        assert_eq!(a[3]["layout"], "mpr");
        assert_eq!(quick_plan("mark key image, export the key images", &p).unwrap()[1]["do"], "export_key_images");
        let b = quick_plan("show slice 40 in lung window and save a png", &p).unwrap();
        assert_eq!(b, vec![serde_json::json!({"do": "goto", "slice": 40}), serde_json::json!({"do": "preset", "name": "Lung"}), serde_json::json!({"do": "export_png"})]);
        assert!(quick_plan("what's that shadow near the hilum?", &p).is_none(), "questions go to the model");
    }
}
