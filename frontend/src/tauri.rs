//! Thin bindings to the Tauri JS API (`withGlobalTauri`): invoke, channels, events.

use js_sys::{Array, Function, Promise, Reflect};
use serde::{de::DeserializeOwned, Serialize};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

fn global(path: &[&str]) -> JsValue {
    path.iter().fold(js_sys::global().into(), |o: JsValue, k| Reflect::get(&o, &JsValue::from_str(k)).unwrap_or(JsValue::UNDEFINED))
}

/// Maps serialize as plain objects (the default would be JS `Map`, which Tauri can't read).
pub fn to_js<T: Serialize + ?Sized>(v: &T) -> JsValue {
    v.serialize(&serde_wasm_bindgen::Serializer::json_compatible()).unwrap_or(JsValue::UNDEFINED)
}

fn err_text(e: JsValue) -> String {
    e.as_string().unwrap_or_else(|| format!("{e:?}"))
}

async fn call(path: &[&str], args: &[JsValue]) -> Result<JsValue, String> {
    let f: Function = global(path).unchecked_into();
    let p = f.apply(&JsValue::NULL, &args.iter().collect::<Array>()).map_err(err_text)?;
    JsFuture::from(Promise::from(p)).await.map_err(err_text)
}

/// Raw result: binary commands (slices, thumbnails) come back as an ArrayBuffer.
pub async fn invoke_raw(cmd: &str, args: JsValue) -> Result<JsValue, String> {
    call(&["__TAURI__", "core", "invoke"], &[cmd.into(), args]).await
}

pub async fn invoke<T: DeserializeOwned>(cmd: &str, args: serde_json::Value) -> Result<T, String> {
    let v = invoke_raw(cmd, to_js(&args)).await?;
    serde_wasm_bindgen::from_value(v).map_err(|e| e.to_string())
}

/// A Tauri `Channel` whose messages are decoded into `T`.
pub fn channel<T: DeserializeOwned + 'static>(mut on: impl FnMut(T) + 'static) -> JsValue {
    let ctor: Function = global(&["__TAURI__", "core", "Channel"]).unchecked_into();
    let ch = Reflect::construct(&ctor, &Array::new()).unwrap_or(JsValue::UNDEFINED);
    let cb = Closure::<dyn FnMut(JsValue)>::new(move |v: JsValue| {
        if let Ok(t) = serde_wasm_bindgen::from_value(v) {
            on(t)
        }
    });
    let _ = Reflect::set(&ch, &"onmessage".into(), cb.as_ref());
    cb.forget(); // one small closure leaked per AI request
    ch
}

/// Invoke a command that streams back over `onEvent`.
pub async fn invoke_channel(cmd: &str, args: serde_json::Value, ch: JsValue) -> Result<(), String> {
    let a = to_js(&args);
    let _ = Reflect::set(&a, &"onEvent".into(), &ch);
    invoke_raw(cmd, a).await.map(|_| ())
}

/// App-lifetime event listener; `T` is the event payload.
pub fn listen<T: DeserializeOwned + 'static>(event: &str, mut on: impl FnMut(T) + 'static) {
    let f: Function = global(&["__TAURI__", "event", "listen"]).unchecked_into();
    let cb = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
        let p = Reflect::get(&e, &"payload".into()).unwrap_or(JsValue::NULL);
        if let Ok(t) = serde_wasm_bindgen::from_value(p) {
            on(t)
        }
    });
    let _ = f.call2(&JsValue::NULL, &event.into(), cb.as_ref());
    cb.forget();
}

pub async fn app_version() -> String {
    call(&["__TAURI__", "app", "getVersion"], &[]).await.ok().and_then(|v| v.as_string()).unwrap_or_else(|| "?".into())
}
