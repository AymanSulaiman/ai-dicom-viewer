//! On-device vision LLM via mistral.rs (pure Rust on candle): Metal on Apple Silicon, CUDA with `--features cuda`.
//! Weights come from the Hugging Face Hub (cached in ~/.cache/huggingface); nothing about the patient leaves the machine.

use image::{DynamicImage, GrayImage};
use mistralrs::{IsqBits, Model, ModelBuilder, RequestBuilder, Response, TextMessageRole};
pub use viewer_shared::ChatEvent;

/// Ungated mirror of google/medgemma-1.5-4b-it (Gemma 3 architecture, trained on CT/MR/X-ray slices).
/// Use is still governed by Google's Health AI Developer Foundations terms.
pub const DEFAULT_MODEL: &str = "unsloth/medgemma-1.5-4b-it";

pub const SYSTEM_PROMPT: &str = "You are a radiology assistant inside a DICOM viewer, helping radiologists and radiologic technologists. \
You are shown one or more slices exactly as the user is viewing them (the window/level is stated). \
Be concise and use standard radiology terminology. Describe what is visible, name the slice(s) you mean, \
do not offer diagnoses or differentials, and say plainly when the images shown are not enough to answer \
(single slice, wrong window, wrong phase, artefact). Never invent measurements you cannot see; \
the user's viewer has calibrated length and HU tools for that. You do not make the diagnosis: the reading clinician does.";

#[derive(Clone)]
pub struct Turn {
    pub user: bool,
    pub text: String,
    pub images: Vec<DynamicImage>,
}

/// Letterbox onto a black square: Gemma-style processors resize to a fixed square, which would undo the physical aspect.
pub fn gray_image(px: Vec<u8>, w: u32, h: u32) -> DynamicImage {
    let side = w.max(h);
    let src = GrayImage::from_raw(w, h, px).expect("buffer matches size");
    let mut sq = GrayImage::new(side, side);
    image::imageops::replace(&mut sq, &src, ((side - w) / 2) as i64, ((side - h) / 2) as i64);
    DynamicImage::ImageRgb8(DynamicImage::ImageLuma8(sq).to_rgb8()) // vision towers expect RGB
}

/// Where inference runs, shown in the UI so a CPU-only build is never a surprise.
pub fn device() -> &'static str {
    if cfg!(target_os = "macos") {
        "Metal"
    } else if cfg!(feature = "cuda") {
        "CUDA"
    } else {
        "CPU (slow: rebuild with --features cuda)"
    }
}

/// Download (first run) + load. 8-bit in-situ quantization: AFQ8 on Metal, Q8K on CUDA/CPU.
pub async fn load(model_id: &str) -> Result<Model, String> {
    ModelBuilder::new(model_id)
        .with_auto_isq(IsqBits::Eight)
        .with_logging()
        .build()
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("403") || msg.contains("401") || msg.contains("gated") {
                format!("Hugging Face refused access to {model_id}. Accept the model's license on huggingface.co and run `hf auth login`. ({msg})")
            } else {
                msg
            }
        })
}

/// Only the latest user turn keeps its images, so the context stays small and fast.
pub fn request(history: &[Turn]) -> RequestBuilder {
    let mut r = RequestBuilder::new()
        .set_sampler_temperature(0.2)
        .set_sampler_max_len(2048)
        .add_message(TextMessageRole::System, SYSTEM_PROMPT);
    let last = history.len().saturating_sub(1);
    for (i, t) in history.iter().enumerate() {
        let role = if t.user { TextMessageRole::User } else { TextMessageRole::Assistant };
        r = if i == last && !t.images.is_empty() {
            r.add_image_message(role, &t.text, t.images.clone())
        } else {
            r.add_message(role, &t.text)
        };
    }
    r
}

/// Stream one answer; returns the full text for the history.
pub async fn stream(model: &Model, history: &[Turn], cancel: &std::sync::atomic::AtomicBool, on: impl Fn(ChatEvent)) -> Result<String, String> {
    let mut s = model.stream_chat_request(request(history)).await.map_err(|e| e.to_string())?;
    let mut out = String::new();
    loop {
        // Poll so Stop also works during the (long) image prefill, before the first token.
        let next = match tokio::time::timeout(std::time::Duration::from_millis(100), s.next()).await {
            Ok(n) => n,
            Err(_) if cancel.load(std::sync::atomic::Ordering::Relaxed) => break,
            Err(_) => continue,
        };
        let Some(chunk) = next else { break };
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break; // dropping the stream stops generation
        }
        match chunk {
            Response::Chunk(c) => {
                let Some(d) = c.choices.first().map(|c| &c.delta) else { continue };
                if let Some(t) = d.reasoning_content.as_ref().filter(|t| !t.is_empty()) {
                    on(ChatEvent::Thinking { text: t.clone() });
                }
                if let Some(t) = d.content.as_ref().filter(|t| !t.is_empty()) {
                    out.push_str(t);
                    on(ChatEvent::Delta { text: t.clone() });
                }
                if c.choices.first().is_some_and(|c| c.finish_reason.is_some()) {
                    break;
                }
            }
            Response::Done(_) => break,
            Response::InternalError(e) | Response::ValidationError(e) => return Err(e.to_string()),
            Response::ModelError(e, _) => return Err(e),
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gray_to_padded_rgb() {
        let img = gray_image(vec![0, 128, 255, 7, 8, 9], 3, 2).to_rgb8();
        assert_eq!((img.width(), img.height()), (3, 3));
        assert_eq!(img.get_pixel(1, 0).0, [128, 128, 128]); // content starts at row 0 (pad goes below for odd gaps)
        assert_eq!(img.get_pixel(0, 2).0, [0, 0, 0]);
    }
}

/// End-to-end on this machine's GPU (downloads the model on first run):
/// `VIEWER_DATA=/path/to/ct cargo test --release model_e2e -- --ignored --nocapture`
#[cfg(test)]
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn model_e2e() {
    use crate::dicom::{load_volume, render_gray, scan, Plane, Slab, Win};
    let dir = std::env::var("VIEWER_DATA").expect("set VIEWER_DATA");
    let series = scan(std::path::Path::new(&dir));
    let s = series.iter().max_by_key(|s| s.info.images).expect("a series");
    let v = load_volume(s).unwrap();
    let img = v.view(Plane::Axial, v.nz / 2, Slab::None, 0.0);
    let (g, w, h) = render_gray(&img, Win { center: 40.0, width: 400.0, invert: false, exact: false }, 896);
    let t = std::time::Instant::now();
    let model = load(DEFAULT_MODEL).await.expect("model loads");
    println!("[{}] loaded in {:?}", device(), t.elapsed());
    let history = vec![Turn { user: true, text: "[Context — modality: CT, contrast-enhanced. Window C 40 / W 400.] Which anatomical region is this and what organs are visible?".into(), images: vec![gray_image(g, w as u32, h as u32)] }];
    let t = std::time::Instant::now();
    let first = std::sync::Mutex::new(None);
    let answer = stream(&model, &history, &std::sync::atomic::AtomicBool::new(false), |e| {
        if matches!(e, ChatEvent::Delta { .. }) {
            first.lock().unwrap().get_or_insert(t.elapsed());
        }
    })
    .await
    .unwrap();
    println!("first token {:?}, total {:?}\n---\n{answer}\n---", first.lock().unwrap(), t.elapsed());
    assert!(!answer.trim().is_empty());
}
