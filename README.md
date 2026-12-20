# DICOM Viewer

> **Research prototype. Not FDA cleared. Not for diagnostic use.**
> Every measurement and every AI answer must be checked by a qualified clinician.

A fast desktop DICOM viewer written in Rust (Tauri core, Leptos/WebAssembly UI), with an optional AI assistant
you can ask about the slice on screen. It targets macOS on Apple Silicon (Metal) first, then Windows and Linux
(NVIDIA CUDA for the on-device model).

A personal project by [AymanSulaiman](https://github.com/AymanSulaiman). Built with help from AI coding tools
(Claude Code); the design, the testing and the clinical safety choices are mine.

License: [PolyForm Noncommercial 1.0.0](LICENSE.md). You may use, modify and share it for noncommercial purposes,
including use by charities, schools, public research and public health organisations and government bodies; other
commercial use is not permitted. Dependency licences: [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

## What it does

- **Opens studies** from a folder, by drag and drop, from the command line (run the `dicom-viewer` binary with a folder path) or from an
  existing Horos/OsiriX library, which it only reads. Series are split by echo, phase and b-value.
- **Reads fast:** headers are scanned in parallel, the series is decoded with rayon, and slices reach the UI as raw
  `f32` over Tauri IPC, prefetched in the scroll direction. A WebGL2 shader applies window/level, so dragging W/L
  does no CPU work.
- **Reading tools:** window/level, pan, zoom, invert; CT presets on keys 1–9; length and ellipse ROI (mean, SD,
  min, max, area) in mm from DICOM pixel spacing; HU under the cursor; axial, coronal and sagittal reformats
  labelled from ImageOrientationPatient; thick-slab MIP, MinIP and average; cine; key images; MPR layout with a
  crosshair; side-by-side comparison with a prior, scrolling linked.
- **Double-click outline:** double-click a nodule to outline it and get its long axis and volume (see the
  [results](#nodule-outline-results-lidc-idri) below).
- **Exports:** PNG, key images, cine video, measurements as CSV, and a de-identified DICOM copy, all into
  `Documents/DICOM Viewer Exports`. Image and CSV exports are marked "Not for diagnostic use".
- **Command palette (⌘K):** type "lung window, slice 91, 10 mm MIP" and the viewer does it. Everyday requests are
  planned offline without a model; anything else goes to the AI model, and the viewer asks before saving files.
- **Decoding:** native JPEG, RLE and deflate, plus JPEG 2000 through the pure-Rust `openjp2`.
- **Keyboard and trackpad:** full keyboard control (press `?`); two-finger scroll, pinch to zoom.

### AI assistant (optional)

| Engine | Model | Where images go |
|---|---|---|
| **On-device** | MedGemma 1.5 4B by default (MedGemma 27B and Qwen3-VL 2B/8B also offered), or another Hugging Face vision model, run in-process by [mistral.rs](https://github.com/EricLBuehler/mistral.rs) on Metal or CUDA | Nowhere: everything stays on the computer |
| **Cloud: bring your own API key** | A provider you choose (Anthropic, OpenAI, Google Gemini, Azure OpenAI, Mistral, OpenRouter, or your own OpenAI-compatible server) with your own key | De-identified images and clinical context go to that provider. Off until you add a key and tick organisation approval for that provider. Images that may carry burned-in patient details are never sent. |

- The model sees what you see: the current window/level at the correct physical aspect, as one slice, a few
  neighbouring slices or an overview. Only de-identified context goes with it (modality, body part, age and sex,
  contrast and acquisition parameters; no free-text descriptions); never names, IDs, dates or institution.
- **AI slice review** asks the model to go through up to 48 sampled slices (96 in the cloud) and list slices it suggests a
  person look at, marked on the scrollbar. This is unverified model output: it samples slices, so it skips what lies
  between them, and it can be wrong about what it lists.
- API keys are stored in the OS keychain (macOS Keychain, Windows Credential Manager, Secret Service) and are
  never shown again or passed to the UI. For Anthropic, `ANTHROPIC_API_KEY` in the environment is also read.
- The first on-device run downloads about 8.6 GB to `~/.cache/huggingface`. The default weights are
  `unsloth/medgemma-1.5-4b-it`, an ungated copy of `google/medgemma-1.5-4b-it`. MedGemma's use is governed by
  Google's [Health AI Developer Foundations terms of use](https://developers.google.com/health-ai-developer-foundations/terms),
  including its Prohibited Use Policy. The ungated copies don't show these terms, so the app asks you to accept
  them once before the first MedGemma load.

## Build and run

Requirements: Rust 1.88+, the Tauri CLI (`cargo install tauri-cli --version "^2"`), the WebAssembly target and
trunk (`rustup target add wasm32-unknown-unknown && cargo install trunk`), and on macOS the Xcode command-line tools.

```sh
cd src-tauri
cargo tauri dev                          # macOS (Metal)
cargo tauri dev --features cuda          # Windows/Linux with an NVIDIA GPU (CUDA toolkit installed)
cargo tauri build                        # release bundle (.app/.dmg, .msi, .deb/.AppImage)
```

Tests:

```sh
scripts/ci.sh            # UI unit tests, core tests, end-to-end; or: scripts/ci.sh ui|core|e2e
```

The end-to-end tests run the real Rust/WASM UI in WebKit (the macOS webview engine) and Chromium, with the Tauri
core replaced by a mock (`e2e/mock-tauri.js`) that serves a **synthetic CT phantom** (`e2e/fixtures/`, generated by
`node e2e/fixtures/make-phantom.mjs`). There are no real patient images in this repository.

```sh
cd e2e && npm ci && npx playwright install webkit chromium
npx playwright test                                     # 16 tests in 2 browsers
DEMO=1 npx playwright test --project webkit --workers 1 # slowed down, with a video per test
```

## How it's put together

```
src-tauri/src/dicom.rs   scan → series → volume; reformats, slabs, outline, de-identified export
src-tauri/src/ai.rs      on-device model: mistral.rs load + streaming chat
src-tauri/src/cloud.rs   cloud providers (bring your own key), keychain storage
src-tauri/src/lib.rs     Tauri commands: the only surface the UI can call
shared/src/lib.rs        IPC types compiled into both the core and the UI, so a renamed field fails to compile
frontend/src/viewer.rs   WebGL2 viewport and measurements
frontend/src/view.rs     layout, toolbar, series list, input, slice cache and prefetch
frontend/src/chat.rs     AI panel, sweep, settings, welcome and feedback dialogs
frontend/src/agent.rs    command palette and the offline action planner
frontend/src/export.rs   PNG, cine, CSV and de-identified exports
e2e/                     Playwright tests against the mocked core and the synthetic phantom
bench/                   LIDC-IDRI benchmark for the double-click outline
```

The core (native Rust) owns DICOM decoding, the volume in memory, the models and the keychain. The UI (Rust
compiled to WebAssembly) owns drawing and interaction. They talk only through Tauri commands whose argument and
result types live in `shared/`.

## Nodule outline results (LIDC-IDRI)

Double-click on each nodule's centre, compared with the outlines of the LIDC-IDRI radiologists. How it works and how
to rerun it: [bench/README.md](bench/README.md).

Results, 19 Dec 2026, cases LIDC-IDRI-0001 to 0010 (12 nodules outlined by at least 3 of 4 radiologists):

| | |
|---|---|
| Nodules outlined | 12 of 12 |
| Long axis within the radiologists' range (±1 mm) | 8 of 12 (median error 1.5 mm) |
| Volume within the radiologists' range (±10%) | 11 of 12 (median error 28% against their median) |
| Flagged as possibly including nearby tissue | 1 (LIDC-IDRI-0007) |

Every nodule (✗ = outside the radiologists' range):

| Case | Nodule | Readers | Readers' long axis (mm) | Ours (mm) | Readers' volume (mL) | Ours (mL) | Flagged |
|---|---|---|---|---|---|---|---|
| LIDC-IDRI-0001 | 0 | 4 | 31.3–33.0 | 27.2 ✗ | 5.70–7.30 | 5.71 | no |
| LIDC-IDRI-0003 | 0 | 4 | 27.2–34.7 | 29.8 | 4.23–9.81 | 4.89 | no |
| LIDC-IDRI-0003 | 1 | 4 | 11.1–14.0 | 11.2 | 0.26–0.48 | 0.25 | no |
| LIDC-IDRI-0003 | 2 | 4 | 13.5–14.8 | 13.2 | 0.96–1.29 | 0.91 | no |
| LIDC-IDRI-0004 | 0 | 4 | 4.7–7.6 | 7.6 | 0.03–0.12 | 0.10 | no |
| LIDC-IDRI-0005 | 0 | 4 | 4.2–5.6 | 4.5 | 0.05–0.09 | 0.06 | no |
| LIDC-IDRI-0005 | 1 | 4 | 6.1–8.4 | 6.6 | 0.06–0.20 | 0.11 | no |
| LIDC-IDRI-0006 | 0 | 4 | 6.5–9.1 | 9.0 | 0.07–0.19 | 0.19 | no |
| LIDC-IDRI-0007 | 0 | 4 | 31.1–36.8 | 113.5 ✗ | 5.41–10.45 | 73.28 ✗ | yes |
| LIDC-IDRI-0008 | 0 | 3 | 6.6–10.9 | 5.0 ✗ | 0.06–0.11 | 0.07 | no |
| LIDC-IDRI-0008 | 1 | 4 | 6.2–8.8 | 10.2 ✗ | 0.09–0.16 | 0.17 | no |
| LIDC-IDRI-0010 | 0 | 4 | 7.9–10.7 | 7.3 | 0.11–0.21 | 0.11 | no |

**Every miss:**
- **LIDC-IDRI-0007** grows into neighbouring tissue (113.5 mm, 73 mL). It is flagged "may include nearby tissue".
- **LIDC-IDRI-0001** long axis is short (27.2 mm against 31.3–33.0); its volume is in range.
- **LIDC-IDRI-0008 nodule 0** long axis is short (5.0 mm against 6.6–10.9); its volume is in range.
- **LIDC-IDRI-0008 nodule 1** long axis is long (10.2 mm against 6.2–8.8); its volume is just within range.
- LIDC-IDRI-0003 nodule 1 (0.25 mL against 0.26–0.48) and nodule 2 (13.2 mm against 13.5–14.8) are slightly
  outside the readers' range and count as hits only because of the ±10% and ±1 mm tolerances.

**Change since the 18 Dec run:** LIDC-IDRI-0006 used to take in an attached vessel (18.8 mm against 6.5–9.1, not
flagged). The outline now keeps eroding while it is more than twice as long as a sphere of the same volume is
wide, which cuts the vessel off (9.0 mm, 0.19 mL). Outlines that stay that elongated are flagged "may include an
attached vessel".

**Caveat:** every threshold here (seed HU − 450, floor −600 HU, and the 2× elongation limit) was tuned on these
same 10 cases, so these numbers are optimistic. See the held-out results below.

### Held-out cases (not used for tuning)

Cases LIDC-IDRI-0011 to 0016, run on 19 Dec 2026 with every threshold frozen: 21 nodules outlined by at least 3 of
4 radiologists. The download was paused after case 16, so this is a small held-out set; 0017–0050 are next.

| | |
|---|---|
| Nodules outlined | 21 of 21 |
| Long axis within the radiologists' range (±1 mm) | 16 of 21 (median error 0.6 mm) |
| Volume within the radiologists' range (±10%) | 13 of 21 (median error 30% against their median) |
| Flagged as possibly including nearby tissue | 3 |

| Case | Nodule | Readers | Readers' long axis (mm) | Ours (mm) | Readers' volume (mL) | Ours (mL) | Flagged |
|---|---|---|---|---|---|---|---|
| LIDC-IDRI-0011 | 0 | 4 | 7.9–9.6 | 8.3 | 0.23–0.36 | 0.25 | no |
| LIDC-IDRI-0011 | 1 | 4 | 4.0–6.1 | 3.4 | 0.03–0.09 | 0.02 ✗ | no |
| LIDC-IDRI-0011 | 2 | 4 | 13.5–16.5 | 9.8 ✗ | 0.59–0.82 | 0.35 ✗ | no |
| LIDC-IDRI-0012 | 0 | 4 | 5.6–6.7 | 5.7 | 0.08–0.14 | 0.08 | no |
| LIDC-IDRI-0012 | 1 | 4 | 11.5–12.2 | 12.1 | 0.72–0.81 | 0.75 | no |
| LIDC-IDRI-0012 | 2 | 4 | 5.9–7.9 | 6.1 | 0.11–0.19 | 0.11 | no |
| LIDC-IDRI-0012 | 3 | 4 | 7.0–7.3 | 6.7 | 0.16–0.19 | 0.07 ✗ | no |
| LIDC-IDRI-0012 | 4 | 4 | 7.3–7.9 | 8.8 | 0.16–0.25 | 0.15 | no |
| LIDC-IDRI-0012 | 5 | 3 | 6.0–6.6 | 6.7 | 0.10–0.14 | 0.11 | no |
| LIDC-IDRI-0012 | 6 | 3 | 5.9–6.3 | 99.9 ✗ | 0.04–0.11 | 222.52 ✗ | yes |
| LIDC-IDRI-0012 | 7 | 3 | 4.9–5.6 | 4.5 | 0.07–0.11 | 0.05 ✗ | no |
| LIDC-IDRI-0012 | 8 | 3 | 4.9–5.9 | 5.1 | 0.06–0.09 | 0.06 | no |
| LIDC-IDRI-0013 | 0 | 4 | 9.2–10.7 | 80.1 ✗ | 0.32–0.45 | 57.81 ✗ | yes |
| LIDC-IDRI-0013 | 1 | 4 | 19.5–26.3 | 15.6 ✗ | 1.41–1.79 | 0.91 ✗ | no |
| LIDC-IDRI-0014 | 0 | 4 | 16.1–18.3 | 18.5 | 1.05–1.73 | 1.38 | no |
| LIDC-IDRI-0015 | 0 | 4 | 21.1–24.9 | 112.5 ✗ | 2.53–4.48 | 244.36 ✗ | yes |
| LIDC-IDRI-0016 | 0 | 4 | 16.3–18.3 | 16.5 | 0.90–1.19 | 0.91 | no |
| LIDC-IDRI-0016 | 1 | 4 | 11.2–12.4 | 11.3 | 0.42–0.55 | 0.46 | no |
| LIDC-IDRI-0016 | 2 | 4 | 6.0–8.3 | 6.0 | 0.09–0.20 | 0.08 ✗ | no |
| LIDC-IDRI-0016 | 3 | 4 | 5.7–6.8 | 5.8 | 0.08–0.11 | 0.09 | no |
| LIDC-IDRI-0016 | 4 | 4 | 15.2–19.4 | 15.2 | 0.79–1.65 | 1.18 | no |

**Every miss on the held-out cases:**
- **Grew into neighbouring tissue, all flagged:** LIDC-IDRI-0012 nodule 6 (99.9 mm, 223 mL against 5.9–6.3 mm),
  0013 nodule 0 (80.1 mm, 58 mL against 9.2–10.7 mm) and 0015 nodule 0 (112.5 mm, 244 mL against 21.1–24.9 mm).
- **Too small, not flagged:** 0011 nodule 2 (9.8 mm, 0.35 mL against 13.5–16.5 mm, 0.59–0.82 mL) and 0013 nodule 1
  (15.6 mm, 0.91 mL against 19.5–26.3 mm, 1.41–1.79 mL). The outline stops short of part of the nodule.
- **Volume too small, long axis in range, not flagged:** 0012 nodule 3 (0.07 mL against 0.16–0.19), 0011 nodule 1
  (0.02 against 0.03–0.09), 0012 nodule 7 (0.05 against 0.07–0.11) and 0016 nodule 2 (0.08 against 0.09–0.20).

**What this says:** the long axis holds up on unseen cases, and volume does not. The outline tends to come out too
small, and nothing flags that. The vessel rule never fired on these cases, and results with and without it are
identical, so it did no harm here; the only evidence that it helps is still LIDC-IDRI-0006.


## Known limits

- Research prototype: not clinically validated, not FDA cleared, not for diagnostic use.
- The AI assistant can be wrong, can miss things and can describe things that are not there.
- Colour images (ultrasound, secondary capture) are shown as luminance. JPEG-LS and HTJ2K are not decoded yet.
- Reformats are refused, with a warning, when slice positions repeat, spacing is uneven or the gantry is tilted.
  Reformats of enhanced multi-frame objects are disabled (per-frame geometry is not read yet).
- No DICOM header viewer, oblique MPR or 3D rendering. Horos libraries open as one flat list.
- De-identified export removes every sequence instead of cleaning inside it and refuses enhanced multi-frame; it is
  not a certified DICOM PS3.15 profile. Check exported files before sharing them.
- The whole series is held in RAM as `f32`, about 630 MB for 600 slices at 512².
- The double-click outline often comes out too small on held-out cases (volume within range for 13 of 21), and
  that is not flagged. Its thresholds were tuned on LIDC cases 0001–0010.

## Feedback

The **Feedback** button opens a prefilled GitHub issue in your browser; you review it before anything is posted,
and it never includes images. Feature-usage counts stay in local storage and are attached only if you tick the box.

## Acknowledgements

- LIDC-IDRI: Armato SG III, McLennan G, Bidaut L, et al. Data From LIDC-IDRI [Data set]. The Cancer Imaging
  Archive, 2015. https://doi.org/10.7937/K9/TCIA.2015.LO9QL9SX. Publication: Armato SG III et al. The Lung Image
  Database Consortium (LIDC) and Image Database Resource Initiative (IDRI): a completed reference database of lung
  nodules on CT scans. *Med Phys* 2011;38(2):915–931. https://doi.org/10.1118/1.3528204. Licensed
  [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/); use is subject to the
  [TCIA Data Usage Policy](https://www.cancerimagingarchive.net/data-usage-policies-and-restrictions/). We
  acknowledge the National Cancer Institute and the Foundation for the National Institutes of Health and their
  critical role in creating the free, publicly available LIDC/IDRI Database. The benchmark downloads the data at
  run time; none of it is stored here.
- MedGemma by Google, under the Health AI Developer Foundations terms. On-device inference by mistral.rs.
