//! Exports: everything lands in Documents/DICOM Viewer Exports via the core's `save_export`.
//! Image exports carry only the pixels, measurements and scale bar: the patient text overlays are DOM, never drawn.

use crate::hud::toast;
use crate::state::*;
use crate::tauri::invoke;
use crate::view::{primary_pane, set_warn, show_in_async, vol_info};
use crate::viewer::measure;
use leptos::prelude::*;
use leptos::task::spawn_local;
use viewer_shared::*;
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::HtmlCanvasElement;

pub const KINDS: [(&str, &str); 6] = [
    ("png", "Image (PNG, no patient text)  ⌘E"),
    ("key_images", "Key images (PNG)"),
    ("cine", "Cine loop (video)"),
    ("measurements", "Measurements (CSV)"),
    ("anonymized", "De-identified DICOM series"),
    ("copy", "Copy image to clipboard"),
];

pub fn run(kind: &str) {
    let kind = kind.to_string();
    spawn_local(async move {
        if let Err(e) = run_async(&kind).await {
            set_warn(&format!("Export failed: {e}"));
        }
    });
}

pub async fn run_async(kind: &str) -> Result<(), String> {
    {
        if ui().vol.with_untracked(|v| v.is_none()) {
            return Err("Open a series first.".into());
        }
        // Pixels with burned-in names or IDs must not leave as "no patient text" images.
        if kind != "measurements" && burned_in_risk() {
            return Err("This series may have patient details burned into the pixels, so it can't be exported.".into());
        }
        let r = match kind {
            "png" => png().await,
            "key_images" => key_images().await,
            "cine" => cine().await,
            "measurements" => measurements().await,
            "anonymized" => anonymized().await,
            "copy" => copy().await,
            _ => return Err(format!("unknown export \"{kind}\"")),
        };
        let msg = r?;
        count(&format!("export:{kind}"));
        toast(msg);
        Ok(())
    }
}

/// Same rule as the core's `may_have_burned_in`.
fn burned_in_risk() -> bool {
    ui().vol.with_untracked(|v| {
        let Some(v) = v else { return false };
        let burned = v.info.tag("burned_in").map(|b| b.eq_ignore_ascii_case("YES"));
        burned == Some(true) || (burned.is_none() && matches!(v.info.tag("modality"), Some("US" | "SC" | "OT" | "XC" | "ES")))
    })
}

fn stamp() -> String {
    let d = js_sys::Date::new_0();
    format!("{}{:02}{:02}-{:02}{:02}{:02}", d.get_full_year(), d.get_month() + 1, d.get_date(), d.get_hours(), d.get_minutes(), d.get_seconds())
}

/// Saves bytes; shows "Saved … · Show in Finder".
pub async fn save(name: &str, data: Vec<u8>) -> Result<String, String> {
    let path: String = invoke("save_export", json!({"name": name, "data": data})).await?;
    ui().last_export.set(Some(path.clone()));
    Ok(path)
}

fn png_bytes(c: &HtmlCanvasElement) -> Result<Vec<u8>, String> {
    let url = c.to_data_url_with_type("image/png").map_err(|_| "could not encode the image")?;
    let b64 = url.split_once(',').map(|x| x.1).unwrap_or_default();
    let bin = web_sys::window().unwrap().atob(b64).map_err(|_| "bad image data")?;
    Ok(bin.chars().map(|c| c as u8).collect())
}

fn snap(pane: usize) -> Result<HtmlCanvasElement, String> {
    with_pane(pane, |p| p.viewer.snapshot()).flatten().ok_or_else(|| "nothing on screen".into())
}

/// "Axial 114" for file names.
fn where_(pane: usize) -> String {
    let pv = ui().panes.get_untracked()[pane];
    let name = vol_info(pv.vol).map(|v| v.planes.get(pv.plane).name.clone()).unwrap_or_default();
    format!("{name} {}", pv.display.map_or(0, |d| d + 1))
}

async fn png() -> Result<String, String> {
    let a = crate::view::active();
    let c = snap(a)?;
    save(&format!("DICOM Viewer {} {}.png", where_(a), stamp()), png_bytes(&c)?).await?;
    Ok("IMAGE SAVED".into())
}

async fn key_images() -> Result<String, String> {
    let keys = ui().keys.get_untracked();
    if keys.is_empty() {
        return Err("No key images yet: press K on a slice to mark it.".into());
    }
    let pane = primary_pane();
    let (orig_plane, orig) = (pane_plane(pane), ui().panes.get_untracked()[pane].display);
    let st = stamp();
    for (n, (plane, i)) in keys.iter().enumerate() {
        set_pane_plane(pane, *plane);
        show_in_async(pane, *i as i64).await;
        let c = snap(pane)?;
        save(&format!("DICOM Viewer key {} {} {st}.png", n + 1, where_(pane)), png_bytes(&c)?).await?;
    }
    set_pane_plane(pane, orig_plane);
    show_in_async(pane, orig.unwrap_or(0) as i64).await;
    Ok(format!("{} KEY IMAGES SAVED", keys.len()))
}

fn pane_plane(pane: usize) -> Plane {
    ui().panes.get_untracked()[pane].plane
}

fn set_pane_plane(pane: usize, p: Plane) {
    with_pane(pane, |x| x.plane = p);
    ui().panes.update(|ps| ps[pane].plane = p);
}

/// Plays the active pane through the series once and records it (MP4 in WebKit, WebM in Chromium).
async fn cine() -> Result<String, String> {
    crate::view::stop_cine();
    let a = crate::view::active();
    let pv = ui().panes.get_untracked()[a];
    let n = vol_info(pv.vol).map_or(0, |v| v.planes.get(pv.plane).count);
    let first = snap(a)?;
    let doc = web_sys::window().unwrap().document().unwrap();
    let out: HtmlCanvasElement = doc.create_element("canvas").map_err(|_| "canvas")?.dyn_into().map_err(|_| "canvas")?;
    out.set_width(first.width() & !1); // encoders want even sizes
    out.set_height(first.height() & !1);
    let ctx: web_sys::CanvasRenderingContext2d = out.get_context("2d").ok().flatten().ok_or("2d")?.dyn_into().map_err(|_| "2d")?;
    let stream = out.capture_stream().map_err(|_| "this webview can't record video")?;
    let mime = ["video/mp4", "video/webm;codecs=vp9", "video/webm"].into_iter().find(|m| web_sys::MediaRecorder::is_type_supported(m)).ok_or("no video encoder")?;
    let opts = web_sys::MediaRecorderOptions::new();
    opts.set_mime_type(mime);
    let rec = web_sys::MediaRecorder::new_with_media_stream_and_media_recorder_options(&stream, &opts).map_err(|_| "recorder")?;
    let chunks = js_sys::Array::new();
    let ch2 = chunks.clone();
    let on_data = Closure::<dyn FnMut(web_sys::BlobEvent)>::new(move |e: web_sys::BlobEvent| {
        if let Some(b) = e.data() {
            ch2.push(&b);
        }
    });
    rec.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
    let stopped = js_sys::Promise::new(&mut |res, _| rec.set_onstop(Some(&res)));
    rec.start().map_err(|_| "recorder start")?;
    let back = pv.display.unwrap_or(0);
    toast("RECORDING…");
    // capped at 300 frames (20 s at 15 fps); sample every k-th slice beyond that
    let step = n.div_ceil(300).max(1);
    for i in (0..n).step_by(step) {
        show_in_async(a, i as i64).await;
        if let Ok(c) = snap(a) {
            let _ = ctx.draw_image_with_html_canvas_element(&c, 0.0, 0.0);
        }
        sleep(66).await;
    }
    rec.stop().map_err(|_| "recorder stop")?;
    JsFuture::from(stopped).await.map_err(|_| "recorder")?;
    drop(on_data);
    show_in_async(a, back as i64).await;
    let blob = web_sys::Blob::new_with_blob_sequence(&chunks).map_err(|_| "video")?;
    let buf = JsFuture::from(blob.array_buffer()).await.map_err(|_| "video")?;
    let ext = if mime.starts_with("video/mp4") { "mp4" } else { "webm" };
    save(&format!("DICOM Viewer cine {} {}.{ext}", where_(a).split(' ').next().unwrap_or(""), stamp()), js_sys::Uint8Array::new(&buf).to_vec()).await?;
    Ok("CINE SAVED".into())
}

pub async fn sleep(ms: i32) {
    let p = js_sys::Promise::new(&mut |res, _| {
        let _ = web_sys::window().unwrap().set_timeout_with_callback_and_timeout_and_arguments_0(&res, ms);
    });
    let _ = JsFuture::from(p).await;
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// One row per measurement on the primary series. Values are recomputed from the slice pixels, so they match the screen.
async fn measurements() -> Result<String, String> {
    let all: Vec<_> = core(|c| c.annotations.iter().filter(|(k, v)| k.0 == 0 && !v.is_empty()).map(|(k, v)| (*k, v.clone())).collect());
    if all.is_empty() {
        return Err("No measurements on this series yet.".into());
    }
    let v = vol_info(0).ok_or("no series")?;
    let cal = with_pane(0, |p| p.viewer.calibrated).unwrap_or(false);
    let (slab, mm) = ui().slab.get_untracked();
    let mut rows = vec!["# DICOM Viewer measurements. Not for diagnostic use.".to_string(), "plane,slice,kind,value,x0,y0,x1,y1".to_string()];
    let mut sorted = all;
    sorted.sort_by_key(|(k, _)| (k.1.index(), k.2));
    for ((_, plane, i), anns) in sorted {
        let pi = v.planes.get(plane);
        let data = crate::view::fetch_slice((0, plane, i, slab, mm)).await?.ok_or("superseded")?;
        let img = crate::viewer::Img { data, w: pi.w, h: pi.h, sx: pi.sx as f64, sy: pi.sy as f64 };
        for a in anns {
            let kind = format!("{:?}", a.kind).to_lowercase();
            let val = measure(&img, cal, &a).replace('\n', "; ");
            rows.push(format!("{},{},{kind},{},{:.1},{:.1},{:.1},{:.1}", pi.name, i + 1, csv_field(&val), a.x0, a.y0, a.x1, a.y1));
        }
    }
    let n = rows.len() - 2;
    save(&format!("DICOM Viewer measurements {}.csv", stamp()), (rows.join("\n") + "\n").into_bytes()).await?;
    Ok(format!("{n} MEASUREMENTS SAVED"))
}

async fn anonymized() -> Result<String, String> {
    let id = ui().active.get_untracked().ok_or("no series")?;
    toast("DE-IDENTIFYING…");
    let r: String = invoke("export_anonymized", json!({"id": id, "folder": format!("DICOM Viewer anonymized {}", stamp())})).await?;
    let path = r.split(" (").next().unwrap_or(&r).to_string();
    ui().last_export.set(Some(path));
    Ok(format!("SAVED {}", r.rsplit(['/', '\\']).next().unwrap_or(&r)))
}

async fn copy() -> Result<String, String> {
    let c = snap(crate::view::active())?;
    let bytes = png_bytes(&c)?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes.as_slice()));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type("image/png");
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag).map_err(|_| "blob")?;
    let g = js_sys::global();
    let ctor: js_sys::Function = js_sys::Reflect::get(&g, &"ClipboardItem".into()).map_err(|_| "clipboard")?.dyn_into().map_err(|_| "no clipboard images here")?;
    let obj = js_sys::Object::new();
    js_sys::Reflect::set(&obj, &"image/png".into(), &blob).map_err(|_| "clipboard")?;
    let item = js_sys::Reflect::construct(&ctor, &js_sys::Array::of1(&obj)).map_err(|_| "clipboard")?;
    let clip = web_sys::window().unwrap().navigator().clipboard();
    let write: js_sys::Function = js_sys::Reflect::get(&clip, &"write".into()).map_err(|_| "clipboard")?.dyn_into().map_err(|_| "clipboard")?;
    let p: js_sys::Promise = write.call1(&clip, &js_sys::Array::of1(&item)).map_err(|_| "clipboard")?.dyn_into().map_err(|_| "clipboard")?;
    JsFuture::from(p).await.map_err(|e| e.as_string().unwrap_or_else(|| "clipboard refused".into()))?;
    Ok("IMAGE COPIED".into())
}
