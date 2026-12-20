//! DICOM Viewer UI in Rust: Leptos compiled to WebAssembly, running in the Tauri webview.
//! Heavy work (decode, reformat, AI) stays in the native core; this crate is input, overlays and the chat.

mod agent;
mod chat;
mod export;
mod hud;
mod state;
mod tauri;
mod view;
mod viewer;

use leptos::prelude::*;

#[component]
fn App() -> impl IntoView {
    state::init();
    view::wire_global_input();
    chat::wire_ai();
    view! {
        {view::toolbar()}
        <main>
            {view::series_panel()}
            {view::viewport()}
            {chat::ai_panel()}
        </main>
        {chat::dialogs()}
        {agent::palette()}
    }
}

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}
