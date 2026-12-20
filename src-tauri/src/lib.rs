mod ai;
mod cloud;
pub mod dicom;

use dicom::{Plane, Series, Slab, Volume, Win};
use viewer_shared::{AskArgs, CloudProvider, CloudStatus, Finding, ModelStatus, SweepArgs, SweepEvent};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::ipc::{Channel, Response};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
struct AppState {
    series: Mutex<Arc<Vec<Series>>>,
    volume: Mutex<Option<Arc<Volume>>>,
    /// Second series shown side by side (e.g. the prior study). Not used by the AI.
    compare: Mutex<Option<(String, Arc<Volume>)>>,
    /// Bumped on every load_series; a decode that finishes after a newer request is discarded.
    load_gen: AtomicU64,
    chat: Mutex<Vec<ai::Turn>>,
    /// Cloud conversation, append-only (thinking blocks must be echoed back unchanged).
    cloud_chat: Mutex<Vec<serde_json::Value>>,
    /// Bumped when the conversation is reset (new series / new chat): late answers are dropped, not appended.
    chat_gen: AtomicU64,
    cancel: AtomicBool,
    /// The agent's own stop flag, so stopping a chat answer doesn't cancel a plan (or the reverse).
    agent_cancel: AtomicBool,
    /// Organisation approval for cloud mode, set from Settings. Every cloud path checks it here, not only the UI.
    cloud_approved: AtomicBool,
    /// The provider chosen in Settings; approval above applies to this provider only.
    cloud_provider: Mutex<CloudProvider>,
    model: tokio::sync::Mutex<Option<(String, Arc<mistralrs::Model>)>>,
}

type Res<T> = Result<T, String>;

fn current(state: &AppState) -> Res<Arc<Volume>> {
    state.volume.lock().unwrap().clone().ok_or_else(|| "No series loaded".into())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())
}

fn reset_conversation(state: &AppState) {
    state.cancel.store(true, Ordering::Relaxed);
    state.chat_gen.fetch_add(1, Ordering::SeqCst);
    state.chat.lock().unwrap().clear();
    state.cloud_chat.lock().unwrap().clear();
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle) -> Option<String> {
    let p = app.dialog().file().set_title("Open DICOM folder").blocking_pick_folder()?;
    p.into_path().ok().map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
async fn scan(path: String, state: State<'_, AppState>) -> Res<Vec<dicom::SeriesInfo>> {
    let series = blocking(move || dicom::scan(&PathBuf::from(path))).await?;
    let infos = series.iter().map(|s| s.info.clone()).collect();
    *state.series.lock().unwrap() = Arc::new(series);
    Ok(infos)
}

fn find(state: &AppState, id: &str) -> Res<(Arc<Vec<Series>>, usize)> {
    let all = state.series.lock().unwrap().clone();
    let i = all.iter().position(|s| s.info.id == id).ok_or("Unknown series")?;
    Ok((all, i))
}

#[tauri::command]
async fn thumbnail(id: String, state: State<'_, AppState>) -> Res<Response> {
    let (all, i) = find(&state, &id)?;
    let png = blocking(move || dicom::thumbnail(&all[i])).await?.ok_or("Could not decode preview")?;
    Ok(Response::new(png))
}

#[tauri::command]
async fn load_series(id: String, state: State<'_, AppState>) -> Res<dicom::VolumeInfo> {
    let (all, i) = find(&state, &id)?;
    let gen = state.load_gen.fetch_add(1, Ordering::SeqCst) + 1;
    *state.volume.lock().unwrap() = None; // free the previous volume before decoding the next
    reset_conversation(&state);
    let vol = Arc::new(blocking(move || dicom::load_volume(&all[i])).await??);
    if state.load_gen.load(Ordering::SeqCst) != gen {
        return Err("superseded".into()); // the user already picked another series
    }
    let info = vol.summary();
    *state.volume.lock().unwrap() = Some(vol);
    Ok(info)
}

/// Load a second series for side-by-side comparison, keeping the primary one (and the AI conversation).
#[tauri::command]
async fn load_compare(id: String, state: State<'_, AppState>) -> Res<dicom::VolumeInfo> {
    let (all, i) = find(&state, &id)?;
    *state.compare.lock().unwrap() = None; // free the previous one first: volumes are large
    let vol = Arc::new(blocking(move || dicom::load_volume(&all[i])).await??);
    let info = vol.summary();
    *state.compare.lock().unwrap() = Some((id, vol));
    Ok(info)
}

/// Raw little-endian f32 pixels; the UI knows the plane size from VolumeInfo.planes.
/// `series` picks the comparison volume when it names it; otherwise the primary one.
#[tauri::command]
async fn get_slice(plane: Plane, index: usize, slab: Slab, slab_mm: f32, series: Option<String>, state: State<'_, AppState>) -> Res<Response> {
    let cmp = series.and_then(|id| state.compare.lock().unwrap().as_ref().filter(|(c, _)| *c == id).map(|(_, v)| v.clone()));
    let vol = match cmp {
        Some(v) => v,
        None => current(&state)?,
    };
    let img = blocking(move || vol.view(plane, index, slab, slab_mm)).await?;
    Ok(Response::new(bytemuck::cast_slice::<f32, u8>(&img.px).to_vec()))
}

/// Double-click a lesion: outline, long and short axis, volume and mean density.
#[tauri::command]
async fn segment_at(plane: Plane, index: usize, x: usize, y: usize, state: State<'_, AppState>) -> Res<dicom::Lesion> {
    let vol = current(&state)?;
    blocking(move || vol.segment(plane, index, x, y)).await?.ok_or_else(|| "Nothing to outline there. Double-click inside a lesion.".into())
}

/// Which engine answers: the on-device model, or a cloud model with your own API key or server.
enum Engine {
    Local(Arc<mistralrs::Model>),
    Cloud(cloud::Route),
}

/// Where cloud requests go, only once the organisation has approved this provider.
fn cloud_route(state: &AppState) -> Res<cloud::Route> {
    let p = state.cloud_provider.lock().unwrap().clone();
    if !state.cloud_approved.load(Ordering::Relaxed) {
        return Err(format!("Confirm your organisation's approval for {} in ⚙ Settings before using cloud mode.", cloud::label(cloud::provider_id(&p))));
    }
    let key = cloud::api_key(cloud::provider_id(&p));
    cloud::route(&p, key)
}

fn status_of(p: &CloudProvider) -> CloudStatus {
    let id = cloud::provider_id(p);
    let model = if id == "anthropic" && p.model.trim().is_empty() { cloud::MODEL.to_string() } else { p.model.trim().to_string() };
    CloudStatus { has_key: cloud::api_key(id).is_some(), model, provider: cloud::label(id).into() }
}

/// Settings tells the core which provider to use and whether the organisation approved it.
#[tauri::command]
fn set_cloud_provider(provider: CloudProvider, approved: bool, state: State<'_, AppState>) -> CloudStatus {
    let s = status_of(&provider);
    *state.cloud_provider.lock().unwrap() = provider;
    state.cloud_approved.store(approved, Ordering::Relaxed);
    s
}

async fn engine(state: &AppState, vol: &Volume, provider: &str) -> Res<Engine> {
    if provider != "cloud" {
        return state.model.lock().await.as_ref().map(|(_, m)| Engine::Local(m.clone())).ok_or_else(|| "Load the model first".into());
    }
    let route = cloud_route(state)?;
    // Burned-in annotations can carry names/IDs in the pixels: never send those off the device.
    if dicom::may_have_burned_in(&vol.info) {
        return Err("This image may contain burned-in patient details, so it can't be sent to the cloud. Use On-device mode.".into());
    }
    Ok(Engine::Cloud(route))
}

impl Engine {
    /// One question about some slices, outside the conversation; returns the answer text.
    async fn once(&self, vol: Arc<Volume>, plane: Plane, idxs: Vec<usize>, win: Win, text: String, cancel: &AtomicBool) -> Res<String> {
        match self {
            Engine::Cloud(route) => {
                let pngs = blocking(move || idxs.iter().map(|&i| dicom::render_png(&vol.view(plane, i, Slab::None, 0.0), win, 1024)).collect::<Vec<_>>()).await?;
                let blocks = cloud::stream(route, &[cloud::user_message(&text, &pngs)], cancel, |_: ai::ChatEvent| {}).await?;
                Ok(blocks.iter().filter_map(|b| b["text"].as_str()).collect())
            }
            Engine::Local(model) => {
                let images = blocking(move || {
                    idxs.iter()
                        .map(|&i| {
                            let (g, w, h) = dicom::render_gray(&vol.view(plane, i, Slab::None, 0.0), win, 896);
                            ai::gray_image(g, w as u32, h as u32)
                        })
                        .collect::<Vec<_>>()
                })
                .await?;
                ai::stream(model, &[ai::Turn { user: true, text, images }], cancel, |_| {}).await
            }
        }
    }
}

const SWEEP_PROMPT: &str = "Slice review. From the slices shown, list the ones a reader may want to look at more closely, \
with a short neutral description of what is visible there. You are not making a diagnosis: do not state that any disease is or is not \
present. Reply with ONLY a JSON array and no other text. One object per slice: \
{\"slice\": <slice number from the list>, \"note\": \"<what is visible>\", \"location\": \"<anatomical location>\"}. \
Mention the same thing once, on the slice where it is clearest. If you have nothing to point out, reply [].";

/// Evenly spaced slices, at most `budget`, minus the ones to skip (failed decodes).
fn sweep_indices(n: usize, budget: usize, skip: impl Fn(usize) -> bool) -> Vec<usize> {
    let mut v: Vec<usize> = if n <= budget { (0..n).collect() } else { (0..budget).map(|k| (k * 2 + 1) * n / (budget * 2)).collect() };
    v.retain(|&i| !skip(i));
    v
}

/// Models wrap JSON in prose or code fences: take the outermost array, read fields leniently. None = unreadable.
fn parse_findings(text: &str) -> Option<Vec<Finding>> {
    let (a, b) = (text.find('[')?, text.rfind(']')?);
    let arr: Vec<serde_json::Value> = serde_json::from_str(text.get(a..=b)?).ok()?;
    Some(
        arr.iter()
            .filter_map(|v| {
                let slice = v["slice"].as_u64().or_else(|| v["slice"].as_str()?.trim().parse().ok())? as usize;
                let s = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
                Some(Finding { slice, finding: if s("note").is_empty() { s("finding") } else { s("note") }, location: s("location") })
            })
            .filter(|f| !f.finding.is_empty())
            .collect(),
    )
}

/// Sweep the series in batches and stream back findings, each tied to a slice the user can jump to.
#[tauri::command]
async fn find_anomalies(args: SweepArgs, on_event: Channel<SweepEvent>, state: State<'_, AppState>) -> Res<()> {
    let vol = current(&state)?;
    let eng = engine(&state, &vol, &args.provider).await?;
    // samples at most `budget` slices; a full-coverage sweep costs n/batch requests.
    let (budget, batch) = if matches!(eng, Engine::Cloud(_)) { (96, 16) } else { (48, 4) };
    let plane = args.plane;
    let n = vol.count(plane);
    let idxs = sweep_indices(n, budget, |i| plane == Plane::Axial && vol.failed.get(i) == Some(&true));
    let step = n.div_ceil(budget).max(1);
    let win = Win { center: args.center, width: args.width, invert: args.invert, exact: vol.exact };
    let tags = &vol.info.tags;
    let ctx: Vec<String> = dicom::LLM_SAFE_TAGS.iter().filter_map(|k| tags.get(*k).map(|v| format!("{k}: {v}"))).collect();
    let pname = vol.summary_plane_name(plane);
    let gen = state.chat_gen.load(Ordering::SeqCst);
    state.cancel.store(false, Ordering::Relaxed);
    let mut unreadable = 0;
    for (k, chunk) in idxs.chunks(batch).enumerate() {
        let _ = on_event.send(SweepEvent::Progress { done: k * batch, total: idxs.len(), step });
        let nums: Vec<String> = chunk.iter().map(|i| (i + 1).to_string()).collect();
        let text = format!(
            "[Context — {}. Window C {:.0} / W {:.0}. The {} images are {pname} slices {} of {n}, in that order.]\n\n{SWEEP_PROMPT}",
            ctx.join(", "), win.center, win.width, chunk.len(), nums.join(", ")
        );
        let r = eng.once(vol.clone(), plane, chunk.to_vec(), win, text, &state.cancel).await;
        if state.cancel.load(Ordering::Relaxed) || state.chat_gen.load(Ordering::SeqCst) != gen {
            let _ = on_event.send(SweepEvent::Error { message: "Stopped.".into() });
            return Ok(());
        }
        match r.map(|t| parse_findings(&t)) {
            Err(message) => {
                let _ = on_event.send(SweepEvent::Error { message });
                return Ok(());
            }
            Ok(None) => unreadable += 1,
            // Drop findings on slices the model wasn't shown: a wrong slice number is worse than none.
            Ok(Some(fs)) => fs.into_iter().filter(|f| f.slice >= 1 && chunk.contains(&(f.slice - 1))).for_each(|f| {
                let _ = on_event.send(SweepEvent::Finding(f));
            }),
        }
    }
    let _ = on_event.send(SweepEvent::Progress { done: idxs.len(), total: idxs.len(), step });
    let _ = on_event.send(SweepEvent::Done { unreadable });
    Ok(())
}

#[tauri::command]
async fn ask(args: AskArgs, on_event: Channel<ai::ChatEvent>, state: State<'_, AppState>) -> Res<()> {
    let vol = current(&state)?;
    let eng = engine(&state, &vol, &args.provider).await?;
    let cloud = matches!(eng, Engine::Cloud(_));
    let n = vol.count(args.plane);
    // Cloud mode has the budget for more context.
    let (half, overview) = if cloud { (4, 16) } else { (2, 8) };
    let idxs: Vec<usize> = match args.context.as_str() {
        "neighbors" => (args.index.saturating_sub(half)..=(args.index + half).min(n - 1)).collect(),
        "overview" => {
            let mut v: Vec<usize> = (0..overview).map(|k| (k * 2 + 1) * n / (overview * 2)).collect();
            v.dedup();
            v
        }
        _ => vec![args.index.min(n - 1)],
    };
    let win = Win { center: args.center, width: args.width, invert: args.invert, exact: vol.exact };
    let (v2, plane, list, slab, slab_mm) = (vol.clone(), args.plane, idxs.clone(), args.slab, args.slab_mm);

    let tags = &vol.info.tags;
    let ctx: Vec<String> = dicom::LLM_SAFE_TAGS.iter().filter_map(|k| tags.get(*k).map(|v| format!("{k}: {v}"))).collect();
    let pname = &vol.summary_plane_name(plane);
    let shown: Vec<String> = idxs.iter().map(|i| format!("{pname} {}/{}", i + 1, n)).collect();
    let slab_txt = if slab == Slab::None || slab_mm <= 0.0 { String::new() } else { format!(", {slab_mm:.0} mm {slab:?} slab") };
    let text = format!(
        "[Context — {}. Window C {:.0} / W {:.0}{}{}. Images shown in order: {}.]\n\n{}",
        ctx.join(", "), win.center, win.width, if win.invert { ", inverted" } else { "" }, slab_txt, shown.join(", "), args.question
    );
    let gen = state.chat_gen.load(Ordering::SeqCst);
    state.cancel.store(false, Ordering::Relaxed);
    let ch = on_event.clone();
    let emit = move |e| { let _ = ch.send(e); };

    let result: Result<(), String> = match &eng {
      Engine::Cloud(route) => {
        let pngs = blocking(move || list.iter().map(|&i| dicom::render_png(&v2.view(plane, i, slab, slab_mm), win, 1024)).collect::<Vec<_>>()).await?;
        let history = {
            let mut chat = state.cloud_chat.lock().unwrap();
            chat.push(cloud::user_message(&text, &pngs));
            chat.clone()
        };
        let r = cloud::stream(route, &history, &state.cancel, emit).await;
        let mut chat = state.cloud_chat.lock().unwrap();
        if state.chat_gen.load(Ordering::SeqCst) == gen {
            match &r {
                Ok(blocks) => chat.push(serde_json::json!({"role": "assistant", "content": blocks})),
                Err(_) => { chat.pop(); } // keep history consistent so the user can just retry
            }
        }
        r.map(|_| ())
      }
      Engine::Local(model) => {
        let images = blocking(move || {
            list.iter()
                .map(|&i| {
                    let (g, ow, oh) = dicom::render_gray(&v2.view(plane, i, slab, slab_mm), win, 896);
                    ai::gray_image(g, ow as u32, oh as u32)
                })
                .collect::<Vec<_>>()
        })
        .await?;
        // Snapshot the history and release the lock: series loads and "New chat" must never wait on generation.
        let history = {
            let mut chat = state.chat.lock().unwrap();
            chat.push(ai::Turn { user: true, text, images });
            chat.clone()
        };
        let r = ai::stream(model, &history, &state.cancel, emit).await;
        let mut chat = state.chat.lock().unwrap();
        if state.chat_gen.load(Ordering::SeqCst) == gen {
            match &r {
                Ok(answer) => chat.push(ai::Turn { user: false, text: answer.clone(), images: vec![] }),
                Err(_) => { chat.pop(); }
            }
        }
        r.map(|_| ())
      }
    };
    let _ = on_event.send(match result {
        Ok(()) => ai::ChatEvent::Done,
        Err(message) => ai::ChatEvent::Error { message },
    });
    Ok(())
}

const AGENT_PROMPT: &str = "You operate a DICOM viewer for a radiologist. Turn the request into viewer actions. \
Reply with ONLY a JSON object, no other text: {\"say\": \"<one short sentence to the user>\", \"actions\": [<action>, ...]}. \
Actions (use only these, with exactly these fields): \
{\"do\": \"goto\", \"slice\": <1-based number>} · {\"do\": \"plane\", \"plane\": \"axial\"|\"coronal\"|\"sagittal\"} · \
{\"do\": \"preset\", \"name\": \"<a preset name from the context>\"} · {\"do\": \"window\", \"center\": <n>, \"width\": <n>} · \
{\"do\": \"slab\", \"mode\": \"none\"|\"mip\"|\"minip\"|\"avg\", \"mm\": <n>} · {\"do\": \"layout\", \"layout\": \"single\"|\"compare\"|\"mpr\"} · \
{\"do\": \"tool\", \"tool\": \"wl\"|\"pan\"|\"zoom\"|\"length\"|\"roi\"|\"angle\"|\"arrow\"|\"text\"|\"crosshair\"|\"magnify\"} · \
{\"do\": \"invert\"} · {\"do\": \"reset\"} · {\"do\": \"cine\", \"on\": true|false} · {\"do\": \"key_image\"} · \
{\"do\": \"export_png\"} · {\"do\": \"export_key_images\"} · {\"do\": \"export_cine\"} · {\"do\": \"export_measurements\"} · \
{\"do\": \"export_anonymized\"} · {\"do\": \"copy_image\"} · {\"do\": \"open_library\", \"name\": \"Horos\"|\"OsiriX\"} · {\"do\": \"save_protocol\"} · {\"do\": \"sweep\"} · \
{\"do\": \"ask\", \"question\": \"<a question about the image for the AI assistant>\"}. \
Actions run in order. Use slice numbers within the counts given. If the request can't be done with these actions, \
return an empty list and say why. Never give a diagnosis in \"say\".";

/// Models wrap JSON in prose or code fences: take the outermost object.
fn parse_plan(text: &str) -> Option<serde_json::Value> {
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    let v: serde_json::Value = serde_json::from_str(text.get(a..=b)?).ok()?;
    v["actions"].is_array().then_some(v)
}

/// The in-app agent: plans viewer actions for a plain-language request. The UI runs them; nothing here touches files.
/// Text only: no pixels are sent, so the burned-in check doesn't apply.
#[tauri::command]
async fn plan_actions(request: String, context: String, provider: String, state: State<'_, AppState>) -> Res<serde_json::Value> {
    let text = format!("[Viewer state — {context}]\n\n{AGENT_PROMPT}\n\nRequest: {request}");
    state.agent_cancel.store(false, Ordering::Relaxed);
    let reply = if provider == "cloud" {
        let route = cloud_route(&state)?;
        let blocks = cloud::stream(&route, &[cloud::user_message(&text, &[])], &state.agent_cancel, |_: ai::ChatEvent| {}).await?;
        blocks.iter().filter_map(|b| b["text"].as_str()).collect::<String>()
    } else {
        // busy = still downloading or loading: answer now instead of waiting minutes
        let model = state.model.try_lock().map_err(|_| "The model is still loading. Try again when it's ready.")?.as_ref().map(|(_, m)| m.clone()).ok_or("Load the model first")?;
        ai::stream(&model, &[ai::Turn { user: true, text, images: vec![] }], &state.agent_cancel, |_| {}).await?
    };
    parse_plan(&reply).ok_or_else(|| "The assistant's reply wasn't a plan I could run. Try rephrasing.".into())
}

fn export_dir(app: &tauri::AppHandle) -> Res<PathBuf> {
    let dir = app.path().document_dir().map_err(|e| e.to_string())?.join("DICOM Viewer Exports");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Saves bytes the UI produced (PNG, video, CSV) into Documents/DICOM Viewer Exports; returns the full path.
#[tauri::command]
fn save_export(name: String, data: Vec<u8>, app: tauri::AppHandle) -> Res<String> {
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "._- ".contains(c) { c } else { '_' }).collect();
    if safe.trim_matches(['.', ' ']).is_empty() {
        return Err("Bad file name".into());
    }
    let dir = export_dir(&app)?;
    // never overwrite an earlier export: "name.png" becomes "name (2).png"
    let (stem, ext) = safe.rsplit_once('.').map_or((safe.as_str(), String::new()), |(s, e)| (s, format!(".{e}")));
    let path = (1..).map(|i| if i == 1 { dir.join(&safe) } else { dir.join(format!("{stem} ({i}){ext}")) }).find(|p| !p.exists()).unwrap();
    std::fs::OpenOptions::new().write(true).create_new(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, &data)).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

/// De-identified DICOM copy of the primary series, in its own folder under DICOM Viewer Exports.
#[tauri::command]
async fn export_anonymized(id: String, folder: String, app: tauri::AppHandle, state: State<'_, AppState>) -> Res<String> {
    let (all, i) = find(&state, &id)?;
    let safe: String = folder.chars().map(|c| if c.is_ascii_alphanumeric() || "_-".contains(c) { c } else { '_' }).collect();
    if safe.trim_matches('_').is_empty() {
        return Err("Bad folder name".into());
    }
    let out = export_dir(&app)?.join(safe);
    let label = format!("ANON-{}", &uuid_like(&id)[..8]);
    let o2 = out.clone();
    let n = blocking(move || dicom::anonymize(&all[i], &o2, &label)).await??;
    Ok(format!("{} ({n} files)", out.to_string_lossy()))
}

fn uuid_like(s: &str) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write(s.as_bytes());
    format!("{:016x}", h.finish())
}

/// Shows an exported file in Finder / Explorer. Only paths inside DICOM Viewer Exports.
#[tauri::command]
fn reveal(path: String, app: tauri::AppHandle) -> Res<()> {
    let p = PathBuf::from(&path);
    let dir = export_dir(&app)?;
    if !p.canonicalize().map_err(|e| e.to_string())?.starts_with(dir.canonicalize().map_err(|e| e.to_string())?) {
        return Err("Not an export".into());
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-R").arg(&p).spawn();
    #[cfg(target_os = "windows")]
    let r = std::process::Command::new("explorer").arg(format!("/select,{}", p.display())).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(p.parent().unwrap_or(&p)).spawn();
    r.map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
fn cloud_status(state: State<'_, AppState>) -> CloudStatus {
    status_of(&state.cloud_provider.lock().unwrap())
}

/// Store (or, with an empty string, delete) a provider's key in the OS keychain. The key is never sent back to the UI.
#[tauri::command]
fn set_cloud_key(provider: String, key: String) -> Res<()> {
    cloud::store_key(&provider, key.trim())
}

#[tauri::command]
fn stop_chat(state: State<'_, AppState>) {
    state.cancel.store(true, Ordering::Relaxed);
}

#[tauri::command]
fn reset_chat(state: State<'_, AppState>) {
    reset_conversation(&state);
}

/// Download (first run) and load the model in-process; progress goes out as `model-status` events.
#[tauri::command]
async fn load_model(model_id: Option<String>, app: tauri::AppHandle, state: State<'_, AppState>) -> Res<()> {
    let id = model_id.filter(|m| !m.trim().is_empty()).unwrap_or_else(|| ai::DEFAULT_MODEL.into());
    let status = |state: &str, message: String| ModelStatus { state: state.into(), model: id.clone(), device: ai::device().into(), message };
    let mut slot = state.model.lock().await; // a second click waits instead of loading twice
    if slot.as_ref().is_some_and(|(m, _)| *m == id) {
        let _ = app.emit("model-status", status("ready", String::new()));
        return Ok(());
    }
    *slot = None; // free GPU memory before loading another model
    let _ = app.emit("model-status", status("loading", "Downloading (first run only) and loading weights…".into()));
    match ai::load(&id).await {
        Ok(m) => {
            *slot = Some((id.clone(), Arc::new(m)));
            let _ = app.emit("model-status", status("ready", String::new()));
            Ok(())
        }
        Err(e) => {
            let _ = app.emit("model-status", status("error", e.clone()));
            Err(e)
        }
    }
}

/// Opens the prefilled feedback issue in the default browser. Only that URL prefix is allowed.
#[tauri::command]
fn open_url(url: String) -> Res<()> {
    if !url.starts_with(&format!("{}/issues/new?", viewer_shared::FEEDBACK_REPO)) || url.chars().any(|c| c.is_whitespace() || c == '"') {
        return Err("URL not allowed".into());
    }
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(&url).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Horos and OsiriX keep plain DICOM files under Documents/<App> Data/DATABASE.noindex.
/// DICOM Viewer only reads them: their database is never touched.
fn libraries_in(docs: &std::path::Path) -> Vec<(String, String)> {
    [("Horos", "Horos Data"), ("OsiriX", "OsiriX Data")]
        .into_iter()
        .map(|(name, dir)| (name, docs.join(dir).join("DATABASE.noindex")))
        .filter(|(_, p)| p.is_dir())
        .map(|(n, p)| (n.to_string(), p.to_string_lossy().into_owned()))
        .collect()
}

/// Image libraries of other Mac viewers found on this computer: (name, folder).
// default locations only; a moved library opens with Open…
#[tauri::command]
fn find_libraries(app: tauri::AppHandle) -> Vec<(String, String)> {
    app.path().document_dir().map(|d| libraries_in(&d)).unwrap_or_default()
}

/// `dicom-viewer /path/to/study` opens that study on launch (how a PACS/EMR worklist can hand a study to DICOM Viewer).
#[tauri::command]
fn initial_path() -> Option<String> {
    std::env::args().skip(1).find(|a| !a.starts_with('-') && std::path::Path::new(a).exists())
}

/// Hugging Face hub cache, where mistral.rs keeps downloaded weights.
fn hub_cache() -> std::path::PathBuf {
    std::env::var_os("HF_HUB_CACHE").map(Into::into).unwrap_or_else(|| {
        std::env::var_os("HF_HOME").map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/huggingface"))
            .join("hub")
    })
}

/// "org/name" -> its cache folder. Refuses anything that isn't a plain repo id, so it can't point outside the cache.
fn model_dir(id: &str) -> Option<std::path::PathBuf> {
    let ok = |p: &str| !p.is_empty() && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    let (org, name) = id.split_once('/')?;
    (ok(org) && ok(name)).then(|| hub_cache().join(format!("models--{org}--{name}")))
}

/// Downloaded models and their size on disk in bytes (weights present in a snapshot).
#[tauri::command]
fn models_on_disk(ids: Vec<String>) -> Vec<(String, u64)> {
    fn size(p: &std::path::Path) -> u64 {
        std::fs::read_dir(p).into_iter().flatten().flatten()
            .map(|e| match e.metadata() { Ok(m) if m.is_dir() => size(&e.path()), Ok(m) => m.len(), _ => 0 })
            .sum()
    }
    ids.into_iter().filter_map(|id| {
        let dir = model_dir(&id)?;
        let has_weights = std::fs::read_dir(dir.join("snapshots")).into_iter().flatten().flatten()
            .any(|snap| std::fs::read_dir(snap.path()).into_iter().flatten().flatten()
                .any(|f| f.file_name().to_string_lossy().ends_with(".safetensors")));
        has_weights.then(|| { let b = size(&dir.join("blobs")); (id, b) })
    }).collect()
}

/// Delete a downloaded model to free disk space. Unloads it first if it's the one in memory.
#[tauri::command]
async fn remove_model(id: String, state: State<'_, AppState>) -> Res<()> {
    let dir = model_dir(&id).ok_or("Not a model id")?;
    let mut slot = state.model.lock().await;
    if slot.as_ref().is_some_and(|(m, _)| *m == id) {
        *slot = None;
    }
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("Could not remove {id}: {e}"))?;
    }
    Ok(())
}

/// Installed memory in GB, to warn before downloading a model this Mac can't run.
#[tauri::command]
fn memory_gb() -> u64 {
    // macOS only via sysctl; add Windows/Linux when those builds ship
    std::process::Command::new("sysctl").args(["-n", "hw.memsize"]).output().ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(0, |b| b / (1 << 30))
}

#[tauri::command]
fn default_model() -> &'static str {
    ai::DEFAULT_MODEL
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            pick_folder, scan, thumbnail, load_series, get_slice, ask, stop_chat, reset_chat, load_model, default_model, open_url, cloud_status, set_cloud_key, initial_path, find_anomalies, set_cloud_provider, segment_at,
            load_compare, plan_actions, save_export, export_anonymized, reveal, find_libraries, models_on_disk, remove_model, memory_gb
        ])
        .run(tauri::generate_context!())
        .expect("error while running DICOM Viewer");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_dir_refuses_paths() {
        assert!(model_dir("unsloth/medgemma-1.5-4b-it").unwrap().ends_with("models--unsloth--medgemma-1.5-4b-it"));
        for bad in ["../x", "a/..", "a/b/c", "a", "/a", "a/.ssh", "a b/c"] {
            assert!(model_dir(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn findings_parse_from_messy_model_output() {
        let t = "Here you go:\n```json\n[{\"slice\": \"12\", \"note\": \"Rounded area of lower density\", \"location\": \"segment 7\", \"confidence\": \"High\"}, {\"slice\": 13, \"note\": \"\"}]\n```";
        let f = parse_findings(t).unwrap();
        assert_eq!(f, vec![Finding { slice: 12, finding: "Rounded area of lower density".into(), location: "segment 7".into() }]);
        // older models answer with "finding" instead of "note"
        assert_eq!(parse_findings("[{\"slice\": 3, \"finding\": \"Calcification\"}]").unwrap()[0].finding, "Calcification");
        assert_eq!(parse_findings("[]"), Some(vec![]));
        assert_eq!(parse_findings("No abnormality seen."), None);
    }

    #[test]
    fn finds_horos_and_osirix_libraries() {
        let docs = tempfile::tempdir().unwrap();
        assert!(libraries_in(docs.path()).is_empty());
        std::fs::create_dir_all(docs.path().join("Horos Data/DATABASE.noindex/10000")).unwrap();
        let libs = libraries_in(docs.path());
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].0, "Horos");
        assert!(libs[0].1.ends_with("Horos Data/DATABASE.noindex"));
    }

    #[test]
    fn plans_parse_from_messy_model_output() {
        let p = parse_plan("Sure!\n```json\n{\"say\": \"Lung window, slice 40.\", \"actions\": [{\"do\": \"preset\", \"name\": \"Lung\"}, {\"do\": \"goto\", \"slice\": 40}]}\n```").unwrap();
        assert_eq!(p["actions"][1]["slice"], 40);
        assert!(parse_plan("I can't do that.").is_none());
        assert!(parse_plan("{\"say\": \"no actions key\"}").is_none());
    }

    #[test]
    fn sweep_samples_evenly_and_skips_failed() {
        assert_eq!(sweep_indices(5, 10, |_| false), [0, 1, 2, 3, 4]);
        assert_eq!(sweep_indices(100, 4, |_| false), [12, 37, 62, 87]);
        assert_eq!(sweep_indices(5, 10, |i| i == 2), [0, 1, 3, 4]);
    }
}
