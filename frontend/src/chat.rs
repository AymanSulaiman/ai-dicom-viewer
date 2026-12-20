//! AI panel (on-device or cloud), anomaly sweep, settings and feedback dialogs.

use crate::state::*;
use crate::tauri::{self, invoke};
use crate::view::{fmt_v, plane_info, primary_display, primary_pane, show_dialog, show_in};
use leptos::prelude::*;
use leptos::task::spawn_local;
use viewer_shared::*;
use serde_json::json;
use wasm_bindgen::JsCast;


pub fn cloud_on() -> bool {
    ui().settings.with(|s| s.provider == "cloud")
}

/// Cloud providers: (id, name, default address, model hint). Anthropic uses its own API; the rest the
/// OpenAI-compatible format. Model names aren't guessed: each provider lists its own.
pub const PROVIDERS: [(&str, &str, &str, &str); 7] = [
    ("anthropic", "Anthropic (Claude)", "", "claude-opus-5-5"),
    ("openai", "OpenAI", "https://api.openai.com/v1", "A vision model from your OpenAI account"),
    ("gemini", "Google Gemini", "https://generativelanguage.googleapis.com/v1beta/openai", "A Gemini model name"),
    ("azure", "Azure OpenAI", "https://YOUR-RESOURCE.openai.azure.com/openai/v1", "Your deployment name"),
    ("mistral", "Mistral", "https://api.mistral.ai/v1", "A Mistral vision model name"),
    ("openrouter", "OpenRouter", "https://openrouter.ai/api/v1", "e.g. provider/model, as OpenRouter lists it"),
    ("own", "Your own server (vLLM, NVIDIA NIM, Ollama)", "https://", "The model name your server serves"),
];

fn provider_id(p: &CloudProvider) -> &str {
    if p.id.is_empty() { "anthropic" } else { &p.id }
}

/// Usable: approved, a model chosen, and a key (a self-hosted server may not need one).
fn cloud_ready() -> (bool, &'static str) {
    let u = ui();
    let (approved, own, no_model) = u.settings.with(|s| (s.cloud_approved, provider_id(&s.cloud) == "own", provider_id(&s.cloud) != "anthropic" && s.cloud.model.trim().is_empty()));
    if no_model {
        (false, "Enter the model name in ⚙ Settings")
    } else if !u.cloud.with(|c| c.has_key) && !own {
        (false, "Add an API key in ⚙ Settings")
    } else if !approved {
        (false, "Confirm organisation approval in ⚙ Settings")
    } else {
        (true, "")
    }
}

pub fn can_ask() -> bool {
    let u = ui();
    if cloud_on() {
        cloud_ready().0
    } else {
        u.local.with(|l| l.0 == "ready")
    }
}

/// (dot class, text) for the engine in use: the UI always says which one is answering.
fn status() -> (String, String) {
    let u = ui();
    if !cloud_on() {
        return u.local.get();
    }
    match cloud_ready() {
        (true, _) => ("ready".into(), u.cloud.with(|c| format!("{} · {}", c.model, c.provider))),
        (false, why) => ("error".into(), why.into()),
    }
}

fn save_settings() {
    ui().settings.with_untracked(|s| save_json("dicom-viewer", s));
}

fn set_provider(p: &str) {
    let u = ui();
    if u.settings.with_untracked(|s| s.provider != p) {
        u.settings.update(|s| s.provider = p.into());
        save_settings();
        spawn_local(async {
            let _ = invoke::<()>("reset_chat", json!({})).await; // never mix a local and a cloud conversation
        });
        u.messages.set(vec![]);
    }
}

fn scroll_bottom() {
    request_animation_frame(|| {
        if let Some(el) = document().get_element_by_id("messages") {
            el.set_scroll_top(el.scroll_height());
        }
    });
}

fn add_msg(kind: &'static str, body: String) -> Msg {
    let m = Msg {
        id: core(|c| {
            c.msg_seq += 1;
            c.msg_seq
        }),
        kind: RwSignal::new(kind),
        body: RwSignal::new(body),
        raw: RwSignal::new(String::new()),
        thinking: RwSignal::new(String::new()),
        typing: RwSignal::new(false),
        findings: RwSignal::new(vec![]),
        nav: RwSignal::new(None),
        actions: RwSignal::new(None),
        voted: RwSignal::new(false),
    };
    ui().messages.update(|v| v.push(m));
    scroll_bottom();
    m
}

fn add_err(text: &str) {
    add_msg("err", esc(text));
}

fn set_local(state: &str, text: String) {
    ui().local.set((state.into(), text));
}

const HAI_DEF_TERMS: &str = "https://developers.google.com/health-ai-developer-foundations/terms";

/// MedGemma comes from ungated copies that never show Google's terms, so ask once before the first load.
fn medgemma_terms_ok(id: &str) -> bool {
    if !id.to_lowercase().contains("medgemma") || ui().settings.with_untracked(|s| s.medgemma_terms) {
        return true;
    }
    let msg = format!("MedGemma is Google's model, licensed under the Health AI Developer Foundations terms of use, \
including its Prohibited Use Policy:\n{HAI_DEF_TERMS}\n\nIt is not for diagnostic use. Do you accept these terms?");
    if !window().confirm_with_message(&msg).unwrap_or(false) {
        return false;
    }
    ui().settings.update(|s| s.medgemma_terms = true);
    save_settings();
    true
}

fn load_model() {
    let chosen = ui().settings.with_untracked(|s| s.model_id.clone());
    let effective = if chosen.is_empty() { ui().default_model.get_untracked() } else { chosen };
    if !medgemma_terms_ok(&effective) {
        set_local("idle", format!("{} · terms not accepted", friendly(&effective)));
        return;
    }
    set_local("loading", "Loading…".into());
    spawn_local(async {
        let id = ui().settings.with_untracked(|s| s.model_id.clone());
        let id = (!id.is_empty()).then_some(id);
        if invoke::<()>("load_model", json!({"modelId": id})).await.is_ok() && !ui().settings.with_untracked(|s| s.autoload) {
            ui().settings.update(|s| s.autoload = true);
            save_settings();
        }
    });
}

fn open_settings() {
    let u = ui();
    let s = u.settings.get_untracked();
    u.f_model.set(if s.model_id.is_empty() { u.default_model.get_untracked() } else { s.model_id });
    u.f_autoload.set(s.autoload);
    u.f_approved.set(s.cloud_approved);
    u.f_key.set(String::new());
    u.f_cloud.set(s.cloud.clone());
    show_dialog("settings");
}

fn save_settings_dialog() {
    let u = ui();
    let def = u.default_model.get_untracked();
    let id = u.f_model.get_untracked().trim().to_string();
    let id = if id == def { String::new() } else { id };
    let changed = u.settings.with_untracked(|s| s.model_id != id);
    u.settings.update(|s| {
        s.model_id = id;
        s.autoload = u.f_autoload.get_untracked();
        s.cloud_approved = u.f_approved.get_untracked();
        s.cloud = u.f_cloud.get_untracked();
    });
    save_settings();
    sync_approval();
    let key = u.f_key.get_untracked().trim().to_string();
    let provider = u.settings.with_untracked(|s| provider_id(&s.cloud).to_string());
    spawn_local(async move {
        if !key.is_empty() {
            if let Err(e) = invoke::<()>("set_cloud_key", json!({"provider": provider, "key": key})).await {
                add_err(&format!("Could not store key: {e}"));
            }
        }
        sync_approval();
    });
    if changed && u.local.with_untracked(|l| l.0 == "ready") {
        load_model();
    }
}

fn clear_key() {
    let provider = ui().f_cloud.with_untracked(|p| provider_id(p).to_string());
    spawn_local(async move {
        let _ = invoke::<()>("set_cloud_key", json!({"provider": provider, "key": ""})).await;
        sync_approval();
    });
}

/// Picking another provider fills in its address and asks for approval again: approval is per provider.
fn pick_provider(id: String) {
    let u = ui();
    let (_, _, url, _) = PROVIDERS.iter().find(|p| p.0 == id).copied().unwrap_or(PROVIDERS[0]);
    u.f_cloud.set(CloudProvider { id, base_url: url.into(), model: String::new() });
    u.f_approved.set(false);
    u.f_key.set(String::new());
}

fn finish(m: Msg, feedback: &str) {
    m.typing.set(false);
    ui().busy.set(false);
    if !m.raw.get_untracked().is_empty() {
        m.actions.set(Some(feedback.into()));
    }
}

pub fn ask(question: String) {
    let u = ui();
    let Some((plane, idx)) = primary_display() else { return add_err("Open a series first.") };
    if !can_ask() {
        return add_err(if cloud_on() { "Cloud mode needs an API key and organisation approval (⚙ Settings)." } else { "Load the model first." });
    }
    let Some(pi) = plane_info(plane) else { return };
    let (ctx, cloud) = (u.ctx.get_untracked(), cloud_on());
    let half = if cloud { 4 } else { 2 };
    let (lo, hi) = ((idx + 1).saturating_sub(half).max(1), (idx + 1 + half).min(pi.count));
    let att = match ctx.as_str() {
        "neighbors" => format!("{} {lo}–{hi}/{}", pi.name, pi.count),
        "overview" => format!("{} {} images across the series", if cloud { 16 } else { 8 }, pi.name.to_lowercase()),
        _ => format!("{} {}/{}", pi.name, idx + 1, pi.count),
    };
    let (slab, mm) = u.slab.get_untracked();
    let slab_txt = if slab != Slab::None && mm > 0 { format!(" · {} {mm} mm", format!("{slab:?}").to_uppercase()) } else { String::new() };
    let (center, width, invert) = with_viewer(|v| (v.center, v.width, v.invert)).unwrap_or((40.0, 400.0, false));
    add_msg("user", format!("{}<div class=\"att\">📎 {} · W {} L {}{}</div>", esc(&question), esc(&att), fmt_v(width), fmt_v(center), esc(&slab_txt)));
    let m = add_msg("bot", String::new());
    m.typing.set(true);
    u.busy.set(true);
    let provider = u.settings.with_untracked(|s| s.provider.clone());
    count(&format!("ai:{provider}:{ctx}"));
    let modality = u.vol.with_untracked(|v| v.as_ref().and_then(|v| v.info.tag("modality").map(String::from)).unwrap_or_default());
    let fb = format!("Question type: {ctx}, {}, {modality}\nWhat was wrong with the answer?\n", pi.name);
    let args = AskArgs { question, plane, index: idx, center: center as f32, width: width as f32, invert, slab, slab_mm: mm as f32, context: ctx, provider };
    let fb2 = fb.clone();
    let ch = tauri::channel(move |ev: ChatEvent| {
        match ev {
            ChatEvent::Delta { text } => {
                m.raw.update(|r| r.push_str(&text));
                m.body.set(md(&m.raw.get_untracked()));
            }
            ChatEvent::Thinking { text } => m.thinking.update(|t| t.push_str(&text)),
            ChatEvent::Error { message } => {
                m.kind.set("err");
                m.body.set(esc(&message));
                finish(m, &fb);
            }
            ChatEvent::Done => finish(m, &fb),
        }
        scroll_bottom();
    });
    spawn_local(async move {
        if let Err(e) = tauri::invoke_channel("ask", json!({ "args": args }), ch).await {
            m.kind.set("err");
            m.body.set(esc(&e));
            finish(m, &fb2);
        }
    });
}

/// Anomaly sweep: the model reviews the series in batches; each finding links to its slice and marks the scrollbar.
pub fn sweep() {
    let u = ui();
    let Some((plane, _)) = primary_display() else { return add_err("Open a series first.") };
    if !can_ask() {
        return add_err(if cloud_on() { "Cloud mode needs an API key and organisation approval (⚙ Settings)." } else { "Load the model first." });
    }
    if u.busy.get_untracked() {
        return;
    }
    let (Some(pi), Some(series)) = (plane_info(plane), u.active.get_untracked()) else { return };
    let (center, width, invert) = with_viewer(|v| (v.center, v.width, v.invert)).unwrap_or((40.0, 400.0, false));
    add_msg("user", format!("AI slice review<div class=\"att\">📎 {} series, {} images · W {} L {}</div>", esc(&pi.name), pi.count, fmt_v(width), fmt_v(center)));
    let m = add_msg("bot", "Starting sweep…".into());
    m.typing.set(true);
    m.nav.set(Some((series, plane, pi.name.clone())));
    u.ticks.set(vec![]);
    u.busy.set(true);
    let provider = u.settings.with_untracked(|s| s.provider.clone());
    count(&format!("ai:{provider}:sweep"));
    let (count_n, name) = (pi.count, pi.name.to_lowercase());
    let step = RwSignal::new(1usize);
    let done = move |msg: String| {
        m.typing.set(false);
        m.body.set(esc(&msg));
        ui().busy.set(false);
    };
    let ch = tauri::channel(move |ev: SweepEvent| {
        match ev {
            SweepEvent::Progress { done, total, step: s } => {
                step.set(s);
                let every = if s > 1 { format!(" (every {s}th)") } else { String::new() };
                m.body.set(esc(&format!("Reviewed {done}/{total} {name} slices{every}…")));
            }
            SweepEvent::Finding(f) => {
                ui().ticks.update(|t| t.push((f.slice - 1) as f64 / count_n as f64 * 100.0));
                m.findings.update(|v| v.push(f));
            }
            SweepEvent::Done { unreadable } => {
                let n = m.findings.with_untracked(|f| f.len());
                let s = step.get_untracked();
                let head = if n > 0 {
                    format!("The model listed {n} slice{} to look at. Unverified model output: open each one and judge it yourself.", if n > 1 { "s" } else { "" })
                } else {
                    "The model listed no slices. This says nothing about whether the study is normal.".into()
                };
                let cov = if s > 1 { format!(" Only every {s}th slice was shown to the model; the slices in between were not reviewed.") } else { String::new() };
                let bad = if unreadable > 0 { format!(" {unreadable} batch(es) gave unreadable answers.") } else { String::new() };
                done(format!("{head}{cov}{bad}"));
            }
            SweepEvent::Error { message } => done(message),
        }
        scroll_bottom();
    });
    let args = SweepArgs { plane, center: center as f32, width: width as f32, invert, provider };
    spawn_local(async move {
        if let Err(e) = tauri::invoke_channel("find_anomalies", json!({ "args": args }), ch).await {
            m.kind.set("err");
            done(e);
        }
    });
}

fn goto_finding(nav: &(String, Plane, String), slice: usize) {
    let u = ui();
    if u.active.get_untracked().as_ref() != Some(&nav.0) {
        return; // a different series is open now
    }
    let pane = primary_pane();
    if u.panes.get_untracked()[pane].plane != nav.1 {
        // MPR: the pane showing that plane; otherwise switch the primary pane's plane
        if let Some(i) = (0..3).find(|i| u.panes.get_untracked()[*i].visible && u.panes.get_untracked()[*i].vol == 0 && u.panes.get_untracked()[*i].plane == nav.1) {
            crate::view::activate(i);
            return show_in(i, slice as i64 - 1);
        }
        core(|c| c.idx[0][nav.1.index()] = slice - 1);
        crate::view::activate(pane);
        return crate::view::set_plane(nav.1);
    }
    show_in(pane, slice as i64 - 1);
}

pub fn open_feedback(kind: &str, text: &str) {
    let u = ui();
    u.fb_kind.set(kind.into());
    u.fb_text.set(text.into());
    show_dialog("feedback");
}

fn send_feedback() {
    let u = ui();
    let (kind, role, text) = (u.fb_kind.get_untracked(), u.fb_role.get_untracked(), u.fb_text.get_untracked().trim().to_string());
    let usage = u.fb_usage.get_untracked().then(|| core(|c| serde_json::to_string_pretty(&c.usage).unwrap_or_default()));
    spawn_local(async move {
        let version = tauri::app_version().await;
        let platform = window().navigator().platform().unwrap_or_default();
        let mut body = format!("**Type:** {kind}\n**Role:** {role}\n**DICOM Viewer:** {version} · {platform}\n\n{}", if text.is_empty() { "_(no details)_" } else { &text });
        if let Some(u) = usage {
            body += &format!("\n\n<details><summary>Anonymous usage counts</summary>\n\n```json\n{u}\n```\n</details>");
        }
        let title = format!("[{kind}] {}", text.lines().next().unwrap_or("").chars().take(80).collect::<String>());
        let enc = |s: &str| String::from(js_sys::encode_uri_component(s));
        let url = format!("{FEEDBACK_REPO}/issues/new?title={}&body={}", enc(&title), enc(&body));
        if invoke::<()>("open_url", json!({"url": url})).await.is_err() {
            let _ = window().navigator().clipboard().write_text(&url);
        }
    });
}

fn dialog_return(e: &leptos::ev::Event) -> String {
    e.target().and_then(|t| t.dyn_into::<web_sys::HtmlDialogElement>().ok()).map(|d| d.return_value()).unwrap_or_default()
}

// ---------- views ----------

fn message(m: Msg) -> impl IntoView {
    view! {
        <div class=move || format!("msg {}", m.kind.get())>
            <Show when=move || m.thinking.with(|t| !t.is_empty())>
                <details><summary>"Reasoning"</summary><div>{move || m.thinking.get()}</div></details>
            </Show>
            <div class=move || if m.typing.get() { "body typing" } else { "body" } inner_html=move || m.body.get()></div>
            <Show when=move || m.findings.with(|f| !f.is_empty())>
                <ul class="findings">
                    {move || m.findings.get().into_iter().map(|f| {
                        let nav = m.nav.get_untracked().unwrap_or_default();
                        let label = format!("{} {}", nav.2, f.slice);
                        let meta = f.location.clone();
                        let slice = f.slice;
                        view! {
                            <li>
                                <button type="button" on:click=move |_| goto_finding(&nav, slice)>{label}</button>
                                {f.finding}
                                <div class="att">{meta}</div>
                            </li>
                        }
                    }).collect_view()}
                </ul>
            </Show>
            {move || m.actions.get().map(|fb| view! {
                <div class="actions">
                    <button type="button" on:click=move |_| { let _ = window().navigator().clipboard().write_text(&format!("{}\n\n(DICOM Viewer AI, not for diagnostic use)", m.raw.get_untracked())); }>"Copy"</button>
                    <button type="button" title="Helpful" disabled=move || m.voted.get() on:click=move |_| { count("ai:helpful"); m.voted.set(true); }>"👍"</button>
                    <button type="button" title="Wrong or unhelpful: tell us why" on:click=move |_| { count("ai:unhelpful"); open_feedback("AI answer", &fb); }>"👎"</button>
                </div>
            })}
        </div>
    }
}

const QUICK: [(&str, &str); 4] = [
    ("Describe image", "Describe what is visible on this image."),
    ("Anatomy & quality", "What anatomy is shown, and is the image quality adequate?"),
    ("Explain the window", "Which structures does the current window show best, and which would another window show better?"),
    ("Draft description", "Draft a neutral description of what is visible, for me to edit."),
];

fn submit() {
    let u = ui();
    let q = u.question.get_untracked().trim().to_string();
    if q.is_empty() || u.busy.get_untracked() {
        return;
    }
    u.question.set(String::new());
    ask(q);
}

pub fn ai_panel() -> impl IntoView {
    let u = ui();
    let ctx_radio = move |value: &'static str, label: Box<dyn Fn() -> String + Send + Sync>| {
        view! {
            <label>
                <input type="radio" name="ctx" value=value prop:checked=move || u.ctx.get() == value on:change=move |_| u.ctx.set(value.into()) />
                " " {label}
            </label>
        }
    };
    view! {
        <aside id="ai" aria-label="AI assistant" hidden=move || !u.ai_open.get()>
            <div class="provider" role="radiogroup" aria-label="AI engine">
                <button type="button" class:on=move || !cloud_on() title="On-device: runs on this computer, nothing leaves it" on:click=|_| set_provider("local")>"On-device"</button>
                <button type="button" class:on=cloud_on title="Cloud: bring your own API key or server; images leave this computer" on:click=|_| set_provider("cloud")>"Cloud"</button>
            </div>
            <div id="ai-head">
                <div id="model-status">
                    <span class=move || format!("dot {}", status().0)></span>
                    <span id="model-text" title=move || status().1>{move || status().1}</span>
                </div>
                <button id="load-model" hidden=move || cloud_on() || u.local.with(|l| l.0 == "ready" || l.0 == "loading") on:click=|_| load_model()>"Load model"</button>
                <button id="settings-btn" title="Model settings" on:click=|_| open_settings()>"⚙"</button>
            </div>
            <div id="ai-notice" class=move || if cloud_on() { "notice cloud" } else { "notice" }>
                {move || if cloud_on() {
                    let to = u.cloud.with(|c| c.provider.clone());
                    let to = if to.is_empty() { "the cloud provider".to_string() } else { to };
                    format!("Cloud: de-identified images are sent to {to}. Not for diagnostic use: verify every answer. Bring your own API key or server in ⚙ Settings.")
                } else {
                    "Runs on this machine. Not for diagnostic use: verify every answer.".to_string()
                }}
            </div>
            <div id="messages" aria-live="polite">
                <For each=move || u.messages.get() key=|m| m.id children=message />
            </div>
            <form id="ask-form" on:submit=|e| { e.prevent_default(); submit(); }>
                <div class="ctx" role="radiogroup" aria-label="Images to send">
                    {ctx_radio("slice", Box::new(|| "This slice".into()))}
                    {ctx_radio("neighbors", Box::new(|| if cloud_on() { "±4 slices" } else { "±2 slices" }.into()))}
                    {ctx_radio("overview", Box::new(|| if cloud_on() { "Overview (16)" } else { "Series overview" }.into()))}
                </div>
                <textarea id="question" rows="3" placeholder="Ask about what's on screen… (/ to focus, ⏎ to send)"
                    prop:value=move || u.question.get()
                    on:input=move |e| u.question.set(event_target_value(&e))
                    on:keydown=|e: web_sys::KeyboardEvent| {
                        if e.key() == "Enter" && !e.shift_key() { e.prevent_default(); submit(); }
                        if e.key() == "Escape" {
                            if let Some(t) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) { let _ = t.blur(); }
                            if let Some(vp) = document().get_element_by_id("viewport").and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) { let _ = vp.focus(); }
                        }
                    }></textarea>
                <div class="row">
                    <button type="button" id="new-chat" class="ghost" on:click=move |_| {
                        spawn_local(async { let _ = invoke::<()>("reset_chat", json!({})).await; });
                        u.messages.set(vec![]);
                        u.ticks.set(vec![]);
                    }>"New chat"</button>
                    <span class="grow"></span>
                    <button type="button" id="stop" hidden=move || !u.busy.get() on:click=|_| spawn_local(async { let _ = invoke::<()>("stop_chat", json!({})).await; })>"Stop"</button>
                    <button type="submit" id="send" class="primary" disabled=move || !can_ask() || u.busy.get()>"Ask"</button>
                </div>
                <button type="button" id="sweep" title="Ask the model to list sampled slices a person may want to look at, at the current window. Unverified model output."
                    disabled=move || !can_ask() || u.busy.get() on:click=|_| sweep()>"🔎 AI slice review (unverified)"</button>
                <div class="quick">
                    {QUICK.into_iter().map(|(label, q)| view! {
                        <button type="button" on:click=move |_| if !ui().busy.get_untracked() { ask(q.into()) }>{label}</button>
                    }).collect_view()}
                </div>
            </form>
        </aside>
    }
}

const SHORTCUTS: [(&str, &str); 22] = [
    ("Scroll / ↑ ↓", "Next / previous slice"),
    ("PgUp PgDn · Home End", "Jump 10 · first / last"),
    ("Drag", "Active tool (W/L by default)"),
    ("⌥-drag · middle-drag", "Pan"),
    ("⇧-drag · right-drag · pinch · ⌘-scroll", "Zoom"),
    ("W H Z L O", "W/L · Pan · Zoom · Length · ROI"),
    ("E V T", "Angle · Arrow · Text note"),
    ("X · G", "Crosshair (click to navigate) · Magnifier"),
    ("F · P", "Cycle layout (1 / MPR / Compare) · Compare with prior"),
    ("K", "Mark key image"),
    ("Double-click", "Outline a nodule: size, volume, mean HU"),
    ("⌘K", "Command palette: type what you want, e.g. \"lung window, export png\""),
    ("⌘E", "Save image as PNG (no patient text)"),
    ("1–9", "Window presets"),
    ("A C S", "Axial · Coronal · Sagittal"),
    ("M", "Toggle 10 mm MIP slab"),
    ("I · N · R · Space", "Invert · Smooth · Reset · Cine"),
    ("⌫ · Esc", "Delete last / all measurements on slice"),
    ("[ ]", "Previous / next series"),
    ("/ · \\", "Ask AI · Toggle AI panel"),
    ("⌘O", "Open folder"),
    ("Tab", "Show / hide the HUD"),
];

fn select(options: &'static [&'static str], sig: RwSignal<String>) -> impl IntoView {
    view! {
        <select on:change=move |e| sig.set(event_target_value(&e))>
            {options.iter().map(|o| view! { <option prop:selected=move || sig.get() == *o>{*o}</option> }).collect_view()}
        </select>
    }
}

pub fn dialogs() -> impl IntoView {
    let u = ui();
    view! {
        <dialog id="settings" on:close=|e| if dialog_return(&e) == "save" { save_settings_dialog() }>
            <form method="dialog">
                <h2>"On-device AI"</h2>
                <p class="hint">"Runs entirely on this computer: no patient data leaves it. Bigger sizes answer better but download more and need more memory."</p>
                {model_picker()}
                <details>
                    <summary>"Advanced: custom model"</summary>
                    <label>"Hugging Face model ID"
                        <input spellcheck="false" prop:value=move || u.f_model.get() on:input=move |e| u.f_model.set(event_target_value(&e)) />
                    </label>
                    <p class="hint">"Any vision model mistral.rs supports (Gemma 3/MedGemma, Qwen-VL, Llama 3.2 Vision…). Weights download once to ~/.cache/huggingface and run on Metal / CUDA. Gated models need " <code>"hf auth login"</code> "."</p>
                </details>
                <label><input type="checkbox" prop:checked=move || u.f_autoload.get() on:change=move |e| u.f_autoload.set(event_target_checked(&e)) />" Load model when DICOM Viewer starts"</label>
                <h2>"Cloud AI, with your own key"</h2>
                <p class="hint">"Use your organisation's own account with an AI provider, or a model server it runs itself. "
                    <b>"De-identified images and clinical context leave this computer"</b> " (unless the server is your own). Images that may carry burned-in patient details are never sent. Answer quality depends on the model you choose."</p>
                {move || {
                    let id = u.f_cloud.with(|p| provider_id(p).to_string());
                    let (_, name, _, hint) = PROVIDERS.iter().find(|p| p.0 == id).copied().unwrap_or(PROVIDERS[0]);
                    let stored = u.settings.with(|s| provider_id(&s.cloud) == id) && u.cloud.with(|c| c.has_key);
                    view! {
                        <label>"Provider"
                            <select id="cloud-provider" on:change=move |e| pick_provider(event_target_value(&e))>
                                {PROVIDERS.iter().map(|p| view! { <option value=p.0 selected=p.0 == id>{p.1}</option> }).collect_view()}
                            </select>
                        </label>
                        <label hidden=id == "anthropic">"Address"
                            <input id="cloud-url" spellcheck="false" prop:value=move || u.f_cloud.with(|p| p.base_url.clone())
                                on:input=move |e| u.f_cloud.update(|p| p.base_url = event_target_value(&e)) />
                        </label>
                        <label>"Model"
                            <input id="cloud-model" spellcheck="false" placeholder=hint prop:value=move || u.f_cloud.with(|p| p.model.clone())
                                on:input=move |e| u.f_cloud.update(|p| p.model = event_target_value(&e)) />
                        </label>
                        <label>{format!("{name} API key ")}
                            <span class="hint">{if stored { "(a key is stored)" } else if id == "own" { "(optional for your own server)" } else { "(none stored)" }}</span>
                            <input id="cloud-key" type="password" autocomplete="off" spellcheck="false" placeholder="Stored in the system keychain, never shown again"
                                prop:value=move || u.f_key.get() on:input=move |e| u.f_key.set(event_target_value(&e)) />
                        </label>
                        <label><input id="cloud-approved" type="checkbox" prop:checked=move || u.f_approved.get() on:change=move |e| u.f_approved.set(event_target_checked(&e)) />
                            {if id == "own" { " My organisation has approved sending de-identified images to this server".to_string() } else { format!(" My organisation has approved sending de-identified images to {name}, with any agreements it requires") }}</label>
                    }
                }}
                <button type="button" class="ghost" on:click=|_| clear_key()>"Remove key"</button>
                <div class="row"><span class="grow"></span><button value="cancel" class="ghost">"Cancel"</button><button value="save" class="primary">"Save"</button></div>
            </form>
        </dialog>

        <dialog id="welcome" aria-labelledby="welcome-title" on:cancel=|e: web_sys::Event| if !ui().ack.get_untracked() { e.prevent_default() }>
            <form method="dialog" on:submit=|_| finish_welcome()>
                <img class="brand" src="logo.svg" width="48" height="48" alt="" />
                <h2 id="welcome-title">"Welcome to DICOM Viewer"</h2>
                <p>"A DICOM viewer you can talk to. Open a folder of scans with " <b>"Open…"</b> " (⌘O), drag one onto the window, or open your Horos or OsiriX library from the left panel."</p>
                <h3>"Choose the on-device AI"</h3>
                <p class="hint">"The AI runs on this computer and nothing about your patients leaves it. Pick a size: it downloads once. You can skip this and use the viewer without AI, and change it any time in ⚙ Settings."</p>
                {model_picker()}
                <p class="hint">"Tips: press ⌘K and type what you want, like \"lung window, slice 91\". Double-click a nodule to outline and measure it."</p>
                <label class="ack"><input type="checkbox" prop:checked=move || ui().ack.get() on:change=|e| ui().ack.set(event_target_checked(&e)) />
                    " I understand this viewer is not for diagnostic use: every measurement and AI answer must be checked by a qualified clinician."</label>
                <div class="row"><span class="grow"></span><button class="primary" disabled=move || !ui().ack.get()>"Get started"</button></div>
            </form>
        </dialog>

        <dialog id="shortcuts">
            <form method="dialog">
                <h2>"Keyboard & mouse"</h2>
                <table><tbody>
                    {SHORTCUTS.into_iter().map(|(k, v)| view! { <tr><td>{k}</td><td>{v}</td></tr> }).collect_view()}
                </tbody></table>
                <div class="row"><span class="grow"></span><button class="primary">"Close"</button></div>
            </form>
        </dialog>

        <dialog id="feedback" on:close=|e| if dialog_return(&e) == "send" { send_feedback() }>
            <form method="dialog">
                <h2>"Help shape DICOM Viewer"</h2>
                <p class="hint">"Opens a pre-filled GitHub issue in your browser, so you can review it before anything is posted. " <b>"Do not include patient information."</b></p>
                <label>"Type" {select(&["Feature request", "Bug", "AI answer", "Workflow / usability"], u.fb_kind)}</label>
                <label>"Your role" {select(&["Radiologist", "Resident / fellow", "Radiologic technologist", "Other clinician", "Researcher / developer", "Other"], u.fb_role)}</label>
                <label>"What do you need, and how often would you use it?"
                    <textarea rows="5" prop:value=move || u.fb_text.get() on:input=move |e| u.fb_text.set(event_target_value(&e))></textarea>
                </label>
                <label><input type="checkbox" prop:checked=move || u.fb_usage.get() on:change=move |e| u.fb_usage.set(event_target_checked(&e)) />" Attach anonymous feature-usage counts (kept only on this Mac until you send)"</label>
                <pre class="hint">{move || { u.tick.track(); core(|c| serde_json::to_string(&c.usage).unwrap_or_default()) }}</pre>
                <div class="row"><span class="grow"></span><button value="cancel" class="ghost">"Cancel"</button><button value="send" class="primary">"Open in browser"</button></div>
            </form>
        </dialog>
    }
}

/// The core enforces cloud approval on every cloud call, for the chosen provider; it learns both from here.
fn sync_approval() {
    let (provider, approved) = ui().settings.with_untracked(|s| (s.cloud.clone(), s.cloud_approved));
    spawn_local(async move {
        if let Ok(c) = invoke::<CloudStatus>("set_cloud_provider", json!({"provider": provider, "approved": approved})).await {
            ui().cloud.set(c);
        }
    });
}

/// On-device AI sizes, described for clinicians rather than by model name.
pub struct Size {
    pub tag: &'static str,
    pub title: &'static str,
    pub what: &'static str,
    pub id: &'static str,
    pub name: &'static str,
    pub download_gb: f32,
    pub mem_gb: u64,
}

pub const SIZES: [Size; 4] = [
    Size { tag: "S", title: "Quick", what: "Smallest and fastest. A general-purpose model, not trained on medical images: fine for simple questions and older Macs.",
        id: "Qwen/Qwen3-VL-2B-Instruct", name: "Qwen3-VL 2B", download_gb: 4.3, mem_gb: 8 },
    Size { tag: "M", title: "Medical", what: "Trained on CT, MRI and X-ray images. The best balance of speed and quality for most Macs. Recommended.",
        id: "unsloth/medgemma-1.5-4b-it", name: "MedGemma 1.5 4B", download_gb: 8.6, mem_gb: 16 },
    Size { tag: "L", title: "Thorough", what: "Slower, with stronger general reasoning and reading of text in images. Not trained specifically on medical images.",
        id: "Qwen/Qwen3-VL-8B-Instruct", name: "Qwen3-VL 8B", download_gb: 17.5, mem_gb: 24 },
    Size { tag: "XL", title: "Medical, largest", what: "The most capable medical model. Needs a high-end Mac and a large download; answers take longer.",
        id: "unsloth/medgemma-27b-it", name: "MedGemma 27B", download_gb: 54.9, mem_gb: 64 },
];

/// "M · Medical" for a known model id, else the repo name.
fn friendly(id: &str) -> String {
    SIZES.iter().find(|s| s.id == id).map_or_else(|| id.rsplit('/').next().unwrap_or(id).to_string(), |s| format!("{} · {}", s.tag, s.title))
}

fn current_model() -> String {
    let u = ui();
    let id = u.settings.with_untracked(|s| s.model_id.clone());
    if id.is_empty() { u.default_model.get_untracked() } else { id }
}

fn refresh_disk() {
    spawn_local(async {
        let ids: Vec<&str> = SIZES.iter().map(|s| s.id).collect();
        if let Ok(d) = invoke::<Vec<(String, u64)>>("models_on_disk", json!({"ids": ids})).await {
            ui().on_disk.set(d);
        }
    });
}

fn use_model(id: &'static str) {
    let u = ui();
    let def = u.default_model.get_untracked();
    u.settings.update(|s| s.model_id = if id == def { String::new() } else { id.into() });
    u.f_model.set(id.into());
    save_settings();
    load_model();
}

fn remove_model(s: &'static Size) {
    let ok = window().confirm_with_message(&format!("Remove the {} ({}) AI from this computer? It frees about {:.0} GB. You can download it again later.", s.title, s.tag, s.download_gb)).unwrap_or(false);
    if !ok { return; }
    spawn_local(async move {
        match invoke::<()>("remove_model", json!({"id": s.id})).await {
            Ok(()) => {
                if current_model() == s.id {
                    set_local("idle", format!("{} · not downloaded", friendly(s.id)));
                }
                refresh_disk();
            }
            Err(e) => add_err(&e),
        }
    });
}

/// The size picker, shared by the welcome screen and Settings.
pub fn model_picker() -> impl IntoView {
    let u = ui();
    view! {
        <ul class="sizes">
            {SIZES.iter().map(|s| {
                let on_disk = move || u.on_disk.with(|d| d.iter().find(|(i, _)| i == s.id).map(|(_, b)| *b));
                let in_use = move || { u.settings.track(); u.default_model.track(); current_model() == s.id };
                let loaded = move || in_use() && u.local.with(|l| l.0 == "ready");
                let loading = move || in_use() && u.local.with(|l| l.0 == "loading");
                let too_big = move || { let m = u.mem_gb.get(); m > 0 && m < s.mem_gb };
                view! {
                    <li class:current=in_use>
                        <span class="size-tag">{s.tag}</span>
                        <div class="size-body">
                            <b>{s.title}</b>
                            <p>{s.what}</p>
                            <p class="hint">{format!("{:.1} GB download, once · for Macs with {} GB memory or more · {}", s.download_gb, s.mem_gb, s.name)}</p>
                            <p class="hint warn" hidden=move || !too_big()>{move || format!("This Mac has {} GB of memory: too little for this size.", u.mem_gb.get())}</p>
                        </div>
                        <div class="size-act">
                            <span class="hint">{move || if loaded() { "In use".to_string() } else if loading() { "Downloading / loading…".into() } else { on_disk().map_or(String::new(), |b| format!("Downloaded · {:.1} GB", b as f64 / 1e9)) }}</span>
                            <button type="button" class="primary" hidden=move || loaded() || loading() disabled=too_big on:click=move |_| use_model(s.id)>
                                {move || if on_disk().is_some() { "Use" } else { "Download and use" }}
                            </button>
                            <button type="button" class="ghost" hidden=move || on_disk().is_none() || loading() on:click=move |_| remove_model(s)>"Remove"</button>
                        </div>
                    </li>
                }
            }).collect_view()}
        </ul>
    }
}

fn finish_welcome() {
    ui().settings.update(|s| s.onboarded = true);
    save_settings();
}

pub fn wire_ai() {
    sync_approval();
    tauri::listen("model-status", |p: ModelStatus| {
        let name = friendly(&p.model);
        match p.state.as_str() {
            "ready" => {
                refresh_disk();
                set_local("ready", format!("{name} · {}", p.device));
                if p.device.starts_with("CPU") {
                    add_err("Running on CPU: answers will be slow. Rebuild with --features cuda on NVIDIA machines.");
                }
            }
            "loading" => set_local("loading", format!("Loading {name} on {}… first run downloads the weights", p.device)),
            "error" => {
                set_local("error", format!("{name}: failed to load"));
                add_err(&p.message);
            }
            _ => {}
        }
    });
    spawn_local(async {
        let u = ui();
        let def = invoke::<String>("default_model", json!({})).await.unwrap_or_default();
        let s = u.settings.get_untracked();
        let shown = if s.model_id.is_empty() { def.clone() } else { s.model_id.clone() };
        set_local("idle", format!("{} · not loaded", friendly(&shown)));
        u.default_model.set(def);
        refresh_disk();
        if let Ok(m) = invoke::<u64>("memory_gb", json!({})).await {
            u.mem_gb.set(m);
        }
        if !s.onboarded {
            show_dialog("welcome");
        }
        if s.autoload {
            load_model();
        }
    });
}
