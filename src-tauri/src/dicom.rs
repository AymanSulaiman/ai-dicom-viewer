//! DICOM loading: scan a folder, group into stacks, decode a stack into a volume,
//! cut native + reformatted planes (optionally thick-slab MIP/MinIP/average), and render windowed images.

use dicom_dictionary_std::tags;
use dicom_object::{open_file, DefaultDicomObject, OpenFileOptions};
use dicom_pixeldata::PixelDecoder;
use rayon::prelude::*;
pub use viewer_shared::{Plane, PlaneInfo, Planes, SeriesInfo, Slab, VolumeInfo};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One file's header, read without touching pixel data.
#[derive(Clone, Debug)]
struct Header {
    path: PathBuf,
    key: String,
    instance: i32,
    pos: Option<[f64; 3]>,
    iop: Option<[f64; 6]>,
    rows: u32,
    cols: u32,
    frames: u32,
    tags: HashMap<&'static str, String>,
}

/// Fields shown in the UI / series list. PHI lives here, it never leaves the machine.
const TEXT_TAGS: &[(&str, dicom_core::Tag)] = &[
    ("patient_name", tags::PATIENT_NAME),
    ("patient_id", tags::PATIENT_ID),
    ("patient_age", tags::PATIENT_AGE),
    ("patient_sex", tags::PATIENT_SEX),
    ("study_date", tags::STUDY_DATE),
    ("study_description", tags::STUDY_DESCRIPTION),
    ("study_uid", tags::STUDY_INSTANCE_UID),
    ("series_description", tags::SERIES_DESCRIPTION),
    ("series_number", tags::SERIES_NUMBER),
    ("modality", tags::MODALITY),
    ("body_part", tags::BODY_PART_EXAMINED),
    ("institution", tags::INSTITUTION_NAME),
    ("pixel_spacing", tags::PIXEL_SPACING),
    ("slice_thickness", tags::SLICE_THICKNESS),
    ("spacing_between_slices", tags::SPACING_BETWEEN_SLICES),
    ("window_center", tags::WINDOW_CENTER),
    ("window_width", tags::WINDOW_WIDTH),
    ("photometric", tags::PHOTOMETRIC_INTERPRETATION),
    ("contrast", tags::CONTRAST_BOLUS_AGENT),
    ("kvp", tags::KVP),
    ("field_strength", tags::MAGNETIC_FIELD_STRENGTH),
    ("sequence_name", tags::SEQUENCE_NAME),
    ("tr", tags::REPETITION_TIME),
    ("te", tags::ECHO_TIME),
    ("echo_number", tags::ECHO_NUMBERS),
    ("temporal_position", tags::TEMPORAL_POSITION_IDENTIFIER),
    ("b_value", tags::DIFFUSION_B_VALUE),
    ("burned_in", tags::BURNED_IN_ANNOTATION),
];

/// The only fields sent to the model: clinical context, no identifiers.
pub const LLM_SAFE_TAGS: &[&str] = &[
    // no free-text descriptions: sites put names, MRNs and dates in them
    "modality", "body_part", "patient_age",
    "patient_sex", "slice_thickness", "contrast", "kvp", "field_strength", "sequence_name",
    "tr", "te", "echo_number", "b_value",
];

pub struct Series {
    pub info: SeriesInfo,
    files: Vec<Header>,
}

fn multi_f64(obj: &DefaultDicomObject, tag: dicom_core::Tag) -> Option<Vec<f64>> {
    obj.element_opt(tag).ok()??.to_multi_float64().ok()
}

fn clean(s: &str) -> String {
    s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string()
}

/// Enhanced (multi-frame) objects keep pixel spacing in Shared Functional Groups > Pixel Measures.
fn shared_pixel_measures(obj: &DefaultDicomObject) -> Option<(String, Option<String>)> {
    let fg = obj.element(tags::SHARED_FUNCTIONAL_GROUPS_SEQUENCE).ok()?.items()?.first()?;
    let pm = fg.element(tags::PIXEL_MEASURES_SEQUENCE).ok()?.items()?.first()?;
    let ps = pm.element(tags::PIXEL_SPACING).ok()?.to_str().ok()?.to_string();
    let thk = pm.element(tags::SLICE_THICKNESS).ok().and_then(|e| e.to_str().ok()).map(|s| clean(&s));
    Some((clean(&ps), thk))
}

fn read_header(path: &Path) -> Option<Header> {
    let obj = OpenFileOptions::new().read_until(tags::PIXEL_DATA).open_file(path).ok()?;
    let rows = obj.element(tags::ROWS).ok()?.to_int::<u32>().ok()?;
    let cols = obj.element(tags::COLUMNS).ok()?.to_int::<u32>().ok()?;
    if rows == 0 || cols == 0 {
        return None;
    }
    let mut map = HashMap::new();
    for (name, tag) in TEXT_TAGS {
        if let Ok(Some(e)) = obj.element_opt(*tag) {
            if let Ok(s) = e.to_str() {
                let s = clean(&s);
                if !s.is_empty() {
                    map.insert(*name, s.replace('^', " "));
                }
            }
        }
    }
    // Spacing fallbacks: projection X-ray (CR/DX/MG) uses ImagerPixelSpacing; enhanced MR/CT use functional groups.
    if !map.contains_key("pixel_spacing") {
        if let Some(ps) = obj.element(tags::IMAGER_PIXEL_SPACING).ok().and_then(|e| e.to_str().ok()) {
            map.insert("pixel_spacing", clean(&ps));
        } else if let Some((ps, thk)) = shared_pixel_measures(&obj) {
            map.insert("pixel_spacing", ps);
            if let Some(t) = thk {
                map.entry("slice_thickness").or_insert(t);
            }
        }
    }
    let iop = multi_f64(&obj, tags::IMAGE_ORIENTATION_PATIENT)
        .filter(|v| v.len() == 6)
        .map(|v| [v[0], v[1], v[2], v[3], v[4], v[5]]);
    let series_uid = obj.element(tags::SERIES_INSTANCE_UID).ok()?.to_str().ok()?.trim().to_string();
    // Split mixed series into separate stacks: localizers (orientation/matrix), multi-echo, dynamic phases, DWI b-values.
    let orient = iop.map(|o| o.iter().map(|x| format!("{:.1}", x)).collect::<Vec<_>>().join(",")).unwrap_or_default();
    let sub = ["echo_number", "temporal_position", "b_value"].map(|k| map.get(k).cloned().unwrap_or_default()).join("/");
    Some(Header {
        path: path.to_path_buf(),
        key: format!("{series_uid}|{rows}x{cols}|{orient}|{sub}"),
        instance: obj.element_opt(tags::INSTANCE_NUMBER).ok().flatten().and_then(|e| e.to_int().ok()).unwrap_or(0),
        pos: multi_f64(&obj, tags::IMAGE_POSITION_PATIENT).filter(|v| v.len() == 3).map(|v| [v[0], v[1], v[2]]),
        iop,
        rows,
        cols,
        frames: obj.element_opt(tags::NUMBER_OF_FRAMES).ok().flatten().and_then(|e| e.to_int().ok()).unwrap_or(1).max(1),
        tags: map,
    })
}

fn cross(r: &[f64], c: &[f64]) -> [f64; 3] {
    [r[1] * c[2] - r[2] * c[1], r[2] * c[0] - r[0] * c[2], r[0] * c[1] - r[1] * c[0]]
}

fn along_normal(h: &Header) -> Option<f64> {
    let o = h.iop.as_ref()?;
    let n = cross(&o[0..3], &o[3..6]);
    let p = h.pos?;
    Some(p[0] * n[0] + p[1] * n[1] + p[2] * n[2])
}

/// Scan a folder recursively (in parallel) and group DICOM files into sorted stacks.
pub fn scan(root: &Path) -> Vec<Series> {
    let paths: Vec<PathBuf> = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .collect();
    let headers: Vec<Header> = paths.par_iter().filter_map(|p| read_header(p)).collect();

    let mut groups: HashMap<String, Vec<Header>> = HashMap::new();
    for h in headers {
        groups.entry(h.key.clone()).or_default().push(h);
    }
    let mut out: Vec<Series> = groups
        .into_iter()
        .map(|(key, mut files)| {
            sort_slices(&mut files);
            let first = &files[files.len() / 2];
            let images = files.iter().map(|f| f.frames as usize).sum();
            let mut info = SeriesInfo { id: key, images, rows: first.rows, cols: first.cols, tags: first.tags.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() };
            // One file with burned-in text makes the whole series unsafe to send or export.
            if files.iter().any(|f| f.tags.get("burned_in").is_some_and(|b| b.eq_ignore_ascii_case("YES"))) {
                info.tags.insert("burned_in".into(), "YES".into());
            }
            Series { info, files }
        })
        .collect();
    out.sort_by(|a, b| {
        let k = |s: &Series| {
            (
                s.info.tags.get("study_uid").cloned().unwrap_or_default(),
                s.info.tags.get("series_number").and_then(|n| n.parse::<i64>().ok()).unwrap_or(i64::MAX),
                s.info.id.clone(),
            )
        };
        k(a).cmp(&k(b))
    });
    out
}

/// Sort by position along the slice normal; fall back to InstanceNumber.
fn sort_slices(files: &mut [Header]) {
    if files.iter().all(|f| along_normal(f).is_some()) {
        files.sort_by(|a, b| along_normal(a).unwrap().total_cmp(&along_normal(b).unwrap()));
    } else {
        files.sort_by_key(|f| f.instance);
    }
}

/// Window: DICOM LINEAR for integer data, LINEAR_EXACT for float data (PET SUV, ADC…) so narrow windows work.
#[derive(Clone, Copy)]
pub struct Win {
    pub center: f32,
    pub width: f32,
    pub invert: bool,
    pub exact: bool,
}

impl Win {
    fn lo_span(&self) -> (f32, f32) {
        if self.exact {
            (self.center - self.width / 2.0, self.width.max(f32::EPSILON))
        } else {
            (self.center - 0.5 - (self.width - 1.0) / 2.0, (self.width - 1.0).max(1.0))
        }
    }
}

pub struct Image {
    pub px: Vec<f32>,
    pub w: usize,
    pub h: usize,
    pub sx: f32,
    pub sy: f32,
}

/// A decoded stack. whole volume as f32 in RAM (~4 bytes/voxel, a 512²×600 CT ≈ 630 MB);
/// store i16 + rescale per slice if memory ever matters more than simplicity.
#[derive(serde::Serialize)]
pub struct Lesion {
    /// long axis end points, image pixels (x0, y0, x1, y1)
    pub long: [f32; 4],
    /// outline pixels on the shown plane
    pub edge: Vec<[u16; 2]>,
    pub text: String,
    pub long_mm: f32,
    /// longest in-plane diameter on any axial slice of the 3D outline (the RECIST-style long axis)
    pub long_axial_mm: f32,
    pub short_mm: f32,
    pub ml: f32,
    pub mean: f32,
    /// it reached the search box, or is drawn out like a vessel: may include nearby tissue
    pub leak: bool,
}

pub struct Volume {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub data: Vec<f32>,
    /// mm per pixel: column, row, slice
    pub spacing: [f32; 3],
    pub calibrated: bool,
    pub window: (f32, f32),
    pub invert: bool,
    pub exact: bool,
    pub info: SeriesInfo,
    /// per stack image: true if it failed to decode (shown black)
    pub failed: Vec<bool>,
    /// position along the normal (mm) per stack image, when known
    pub locations: Vec<f32>,
    pub warnings: Vec<String>,
    pub mpr_ok: bool,
    iop: Option<[f64; 6]>,
    /// reformats: true = highest stack index drawn at the top
    up_high: bool,
}

fn first_number(s: Option<&String>) -> Option<f32> {
    s?.split('\\').next()?.trim().parse().ok()
}

/// Decode one file straight into its slot of the volume (no 2× peak copy). Returns per-frame failure flags.
fn decode_into(h: &Header, out: &mut [f32], slice_len: usize) -> Vec<bool> {
    let fail_all = || vec![true; h.frames as usize];
    let Ok(obj) = open_file(&h.path) else { return fail_all() };
    let Ok(px) = obj.decode_pixel_data() else { return fail_all() };
    let spp = px.samples_per_pixel() as usize;
    (0..h.frames)
        .map(|f| {
            let dst = &mut out[f as usize * slice_len..(f as usize + 1) * slice_len];
            match px.to_vec_frame::<f32>(f) {
                // colour (US/secondary capture) shown as luminance; add an RGB texture path if colour Doppler matters.
                Ok(v) if spp == 3 && v.len() == slice_len * 3 => {
                    for (d, p) in dst.iter_mut().zip(v.chunks_exact(3)) {
                        *d = 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2];
                    }
                    false
                }
                Ok(v) if v.len() == slice_len => {
                    dst.copy_from_slice(&v);
                    false
                }
                _ => true,
            }
        })
        .collect()
}

pub fn load_volume(series: &Series) -> Result<Volume, String> {
    let (nx, ny) = (series.info.cols as usize, series.info.rows as usize);
    let slice_len = nx * ny;
    let nz: usize = series.files.iter().map(|f| f.frames as usize).sum();
    if slice_len == 0 || nz == 0 {
        return Err("Series has no images".into());
    }
    let mut data = vec![0f32; slice_len * nz];
    let mut chunks: Vec<&mut [f32]> = Vec::with_capacity(series.files.len());
    let mut rest = data.as_mut_slice();
    for h in &series.files {
        let (a, b) = rest.split_at_mut(slice_len * h.frames as usize);
        chunks.push(a);
        rest = b;
    }
    let failed: Vec<bool> = series.files.par_iter().zip(chunks).flat_map_iter(|(h, c)| decode_into(h, c, slice_len)).collect();

    let tags = &series.info.tags;
    let ps: Vec<f32> = tags.get("pixel_spacing").map(|s| s.split('\\').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_default();
    let calibrated = ps.len() == 2 && ps.iter().all(|v| *v > 0.0);
    let (row_mm, col_mm) = if calibrated { (ps[0], ps[1]) } else { (1.0, 1.0) };

    // Geometry checks: reformats are only honest for a single-frame stack with unique, evenly spaced, untilted positions.
    let mut warnings = Vec::new();
    let iop = series.files[0].iop;
    let locs: Option<Vec<f64>> = if series.files.iter().all(|f| f.frames == 1) { series.files.iter().map(along_normal).collect() } else { None };
    let gaps: Vec<f64> = locs.as_ref().map(|l| l.windows(2).map(|w| w[1] - w[0]).collect()).unwrap_or_default();
    let mut sorted: Vec<f64> = gaps.iter().copied().filter(|g| *g > 1e-3).collect(); // repeats don't define spacing
    sorted.sort_by(f64::total_cmp);
    let median = sorted.get(sorted.len() / 2).copied();
    let mut mpr_ok = nz >= 3 && locs.is_some();
    if series.files.iter().any(|f| f.frames > 1) {
        warnings.push("Multi-frame object: per-frame geometry not read, reformats disabled".into());
        mpr_ok = false;
    } else if locs.is_none() {
        warnings.push("No slice positions: stack shown in instance order, reformats disabled".into());
        mpr_ok = false;
    }
    if gaps.iter().any(|g| *g < 1e-3) {
        warnings.push("Repeated slice positions (several echoes/phases in one series?): reformats disabled".into());
        mpr_ok = false;
    }
    if let Some(m) = median {
        if mpr_ok && gaps.iter().any(|g| (g - m).abs() > 0.01 * m + 0.01) {
            warnings.push("Uneven slice spacing (missing slices?): reformats disabled, check the stack".into());
            mpr_ok = false;
        }
        // Gantry tilt: the step between slice origins isn't along the normal.
        if let (Some(o), Some(a), Some(b)) = (iop, series.files[0].pos, series.files.last().and_then(|f| f.pos)) {
            let n = cross(&o[0..3], &o[3..6]);
            let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if len > 0.0 && ((d[0] * n[0] + d[1] * n[1] + d[2] * n[2]).abs() / len) < 0.999 {
                warnings.push("Gantry tilt / sheared stack: reformats disabled".into());
                mpr_ok = false;
            }
        }
    }
    if !calibrated {
        warnings.push("No pixel spacing: measurements are in pixels".into());
    }
    let failed_count = failed.iter().filter(|f| **f).count();
    if failed_count > 0 {
        warnings.push(format!("{failed_count} image(s) failed to decode and are shown black"));
    }
    let slice_mm = median.map(|g| g as f32)
        .or_else(|| first_number(tags.get("spacing_between_slices")))
        .or_else(|| first_number(tags.get("slice_thickness")))
        .unwrap_or(1.0);

    let window = match (first_number(tags.get("window_center")), first_number(tags.get("window_width"))) {
        (Some(c), Some(w)) if w > 0.0 => (c, w),
        _ => auto_window(&data),
    };
    let exact = data.iter().step_by((data.len() / 100_000).max(1)).any(|v| v.fract() != 0.0);
    // Draw reformats head-up: if the stack runs foot→head along +normal, the highest index goes on top.
    let up_high = iop.map(|o| cross(&o[0..3], &o[3..6])[2] >= 0.0).unwrap_or(true);
    Ok(Volume {
        nx, ny, nz, data,
        spacing: [col_mm, row_mm, slice_mm],
        calibrated,
        window,
        invert: tags.get("photometric").is_some_and(|p| p == "MONOCHROME1"),
        exact,
        info: series.info.clone(),
        failed,
        locations: locs.map(|l| l.into_iter().map(|v| v as f32).collect()).unwrap_or_default(),
        warnings,
        mpr_ok,
        iop,
        up_high,
    })
}

/// 1st–99th percentile window from a strided sample. Good default for MR/PET with no stored window.
fn auto_window(data: &[f32]) -> (f32, f32) {
    let step = (data.len() / 200_000).max(1);
    let mut s: Vec<f32> = data.iter().step_by(step).copied().collect();
    if s.is_empty() {
        return (0.0, 1.0);
    }
    s.sort_by(f32::total_cmp);
    let (lo, hi) = (s[s.len() / 100], s[s.len() * 99 / 100]);
    ((lo + hi) / 2.0, (hi - lo).max(f32::EPSILON))
}

/// Patient-axis letter(s) for a direction in LPS: +x L, +y P, +z S. Adds the second axis when oblique.
fn label(v: [f64; 3]) -> String {
    let names = [('L', 'R'), ('P', 'A'), ('S', 'I')];
    let mut axes: Vec<usize> = vec![0, 1, 2];
    axes.sort_by(|a, b| v[*b].abs().total_cmp(&v[*a].abs()));
    axes.iter()
        .take(2)
        .enumerate()
        .filter(|(i, a)| *i == 0 || v[**a].abs() > 0.3)
        .map(|(_, a)| if v[*a] >= 0.0 { names[*a].0 } else { names[*a].1 })
        .collect()
}

fn plane_name(normal: [f64; 3]) -> &'static str {
    let a = (0..3).max_by(|a, b| normal[*a].abs().total_cmp(&normal[*b].abs())).unwrap();
    ["Sagittal", "Coronal", "Axial"][a]
}

fn neg(v: [f64; 3]) -> [f64; 3] {
    [-v[0], -v[1], -v[2]]
}

impl Volume {
    pub fn summary(&self) -> VolumeInfo {
        let (mut min, mut max) = (f32::MAX, f32::MIN);
        for v in &self.data {
            min = min.min(*v);
            max = max.max(*v);
        }
        let [sx, sy, sz] = self.spacing;
        let (nx, ny, nz) = (self.nx, self.ny, self.nz);
        let geo = self.iop.map(|o| {
            let (r, c) = ([o[0], o[1], o[2]], [o[3], o[4], o[5]]);
            (r, c, cross(&r, &c))
        });
        // (key, name, enabled, count, w, h, sx, sy, step, screen-right dir, screen-down dir)
        let up = |n: [f64; 3]| if self.up_high { neg(n) } else { n }; // screen-down direction for reformats
        let mut planes = [
            ("axial", Plane::Axial, true, nz, nx, ny, sx, sy, sz, geo.map(|(r, c, n)| (r, c, n))),
            ("coronal", Plane::Coronal, self.mpr_ok, ny, nx, nz, sx, sz, sy, geo.map(|(r, c, n)| (r, up(n), c))),
            ("sagittal", Plane::Sagittal, self.mpr_ok, nx, ny, nz, sy, sz, sx, geo.map(|(r, c, n)| (c, up(n), r))),
        ]
        .into_iter()
        .map(|(k, _p, enabled, count, w, h, psx, psy, step, dirs)| {
            let (name, t, b, l, r) = match dirs {
                Some((right, down, cut_normal)) => (
                    plane_name(cut_normal).to_string(),
                    label(neg(down)), label(down), label(neg(right)), label(right),
                ),
                None => (["Stack", "Reformat (rows)", "Reformat (cols)"][["axial", "coronal", "sagittal"].iter().position(|x| *x == k).unwrap()].to_string(),
                    String::new(), String::new(), String::new(), String::new()),
            };
            PlaneInfo { name, enabled, count, w, h, sx: psx, sy: psy, step, top: t, bottom: b, left: l, right: r }
        });
        let planes = Planes { axial: planes.next().unwrap(), coronal: planes.next().unwrap(), sagittal: planes.next().unwrap() };
        VolumeInfo {
            spacing: self.spacing, calibrated: self.calibrated,
            window_center: self.window.0, window_width: self.window.1, invert: self.invert, exact: self.exact,
            min, max,
            failed: self.failed.iter().enumerate().filter(|(_, f)| **f).map(|(i, _)| i).collect(),
            locations: self.locations.clone(),
            warnings: self.warnings.clone(),
            planes,
            info: self.info.clone(),
            rows_reversed: self.up_high,
        }
    }

    /// Anatomical name of a plane for this stack (e.g. the "axial" data axis of a sagittal MR is "Sagittal").
    pub fn summary_plane_name(&self, plane: Plane) -> String {
        match self.iop {
            Some(o) => {
                let (r, c) = ([o[0], o[1], o[2]], [o[3], o[4], o[5]]);
                plane_name(match plane { Plane::Axial => cross(&r, &c), Plane::Coronal => c, Plane::Sagittal => r }).into()
            }
            None => "image".into(),
        }
    }

    pub fn count(&self, plane: Plane) -> usize {
        match plane {
            Plane::Axial => self.nz,
            Plane::Coronal => self.ny,
            Plane::Sagittal => self.nx,
        }
    }

    /// One plane image. Reformats are drawn head-up (see `up_high`).
    pub fn plane(&self, plane: Plane, idx: usize) -> Image {
        let (nx, ny, nz) = (self.nx, self.ny, self.nz);
        let [sx, sy, sz] = self.spacing;
        let zs: Box<dyn Iterator<Item = usize>> = if self.up_high { Box::new((0..nz).rev()) } else { Box::new(0..nz) };
        match plane {
            Plane::Axial => {
                let i = idx.min(nz - 1);
                Image { px: self.data[i * nx * ny..(i + 1) * nx * ny].to_vec(), w: nx, h: ny, sx, sy }
            }
            Plane::Coronal => {
                let y = idx.min(ny - 1);
                let mut px = Vec::with_capacity(nx * nz);
                for z in zs {
                    px.extend_from_slice(&self.data[z * nx * ny + y * nx..z * nx * ny + (y + 1) * nx]);
                }
                Image { px, w: nx, h: nz, sx, sy: sz }
            }
            Plane::Sagittal => {
                let x = idx.min(nx - 1);
                let mut px = Vec::with_capacity(ny * nz);
                for z in zs {
                    let base = z * nx * ny + x;
                    px.extend((0..ny).map(|y| self.data[base + y * nx]));
                }
                Image { px, w: ny, h: nz, sx: sy, sy: sz }
            }
        }
    }

    /// Double-click a lesion: 3D region growing from the clicked pixel of a plane image.
    /// CT: voxels denser than aerated lung (-400 HU) and below bone, in a 40 mm box; eroded until the lesion
    /// comes loose from the chest wall or vessels, then grown back. Returns the outline on the shown plane,
    /// the long axis (image pixels) and a label. threshold region growing, not a learned model:
    /// fine for solid nodules in lung or liver lesions with contrast; part-solid / ground-glass needs more.
    pub fn segment(&self, plane: Plane, idx: usize, px: usize, py: usize) -> Option<Lesion> {
        use std::collections::HashSet;
        let (nx, ny, nz) = (self.nx, self.ny, self.nz);
        let row = |r: usize| if self.up_high { nz - 1 - r } else { r };
        let to_vox = |c: usize, r: usize| match plane {
            Plane::Axial => (c, r, idx),
            Plane::Coronal => (c, idx, row(r)),
            Plane::Sagittal => (idx, c, row(r)),
        };
        let (cx, cy, cz) = to_vox(px, py);
        if cx >= nx || cy >= ny || cz >= nz || (plane != Plane::Axial && py >= nz) {
            return None;
        }
        let at = |x: usize, y: usize, z: usize| self.data[(z * ny + y) * nx + x];
        let mut s: Vec<f32> = (0..9).map(|i| at((cx + i % 3).saturating_sub(1).min(nx - 1), (cy + i / 3).saturating_sub(1).min(ny - 1), cz)).collect();
        s.sort_by(f32::total_cmp);
        let v0 = s[4];
        // CT: everything denser than aerated lung and below bone/contrast; otherwise a band around the seed
        let (lo, hi) = if self.calibrated { ((v0 - 450.0).max(-600.0), v0 + 300.0) } else { let t = (self.window.1 * 0.25).max(1.0); (v0 - t, v0 + t) };
        let [spx, spy, spz] = self.spacing;
        let reach = |c: usize, sp: f32, n: usize| {
            let r = (40.0 / sp.max(0.01)) as usize;
            (c.saturating_sub(r), (c + r).min(n - 1))
        };
        let ((x0, x1), (y0, y1), (z0, z1)) = (reach(cx, spx, nx), reach(cy, spy, ny), reach(cz, spz, nz));
        let (bw, bh, bd) = (x1 - x0 + 1, y1 - y0 + 1, z1 - z0 + 1);
        let bi = |x: usize, y: usize, z: usize| ((z - z0) * bh + (y - y0)) * bw + (x - x0);
        let mut inside = vec![false; bw * bh * bd];
        for z in z0..=z1 {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    inside[bi(x, y, z)] = (lo..=hi).contains(&at(x, y, z));
                }
            }
        }
        // Erode one in-plane pass at a time until the seed's component no longer reaches the box edge
        // (it has come loose from the chest wall or a vessel), then grow it back the same number of passes.
        let fill = |mask: &[bool]| -> Option<(Vec<bool>, bool)> {
            if !mask[bi(cx, cy, cz)] {
                return None;
            }
            let mut comp = vec![false; mask.len()];
            let (mut stack, mut hit) = (vec![(cx, cy, cz)], false);
            comp[bi(cx, cy, cz)] = true;
            while let Some((x, y, z)) = stack.pop() {
                // reaching the box (or the scan's edge, for in-plane faces) means it grew into something larger
                hit |= x == x0 || x == x1 || y == y0 || y == y1 || (z == z0 && z0 > 0) || (z == z1 && z1 < nz - 1);
                let mut go = |x: usize, y: usize, z: usize| {
                    let i = bi(x, y, z);
                    if mask[i] && !comp[i] {
                        comp[i] = true;
                        stack.push((x, y, z));
                    }
                };
                if x > x0 { go(x - 1, y, z) }
                if x < x1 { go(x + 1, y, z) }
                if y > y0 { go(x, y - 1, z) }
                if y < y1 { go(x, y + 1, z) }
                if z > z0 { go(x, y, z - 1) }
                if z < z1 { go(x, y, z + 1) }
            }
            Some((comp, hit))
        };
        let erode = |m: &[bool]| {
            let mut out = m.to_vec();
            for z in z0..=z1 {
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let i = bi(x, y, z);
                        // the box faces don't erode, so something larger than the box keeps touching them
                        if m[i] && ((x > x0 && !m[i - 1]) || (x < x1 && !m[i + 1]) || (y > y0 && !m[i - bw]) || (y < y1 && !m[i + bw])) {
                            out[i] = false;
                        }
                    }
                }
            }
            out
        };
        // longest diameter on any axial slice of a mask: outline pixels per slice, farthest pair (mm)
        let long_axial_of = |comp: &[bool]| {
            let mut long = 0f32;
            for z in z0..=z1 {
                let pts: Vec<(usize, usize)> = (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| (x, y))).filter(|&(x, y)| {
                    let i = bi(x, y, z);
                    comp[i] && (x == x0 || x == x1 || y == y0 || y == y1 || !comp[i - 1] || !comp[i + 1] || !comp[i - bw] || !comp[i + bw])
                }).collect();
                for (i, a) in pts.iter().enumerate() {
                    for b in &pts[i + 1..] {
                        long = long.max(((a.0 as f32 - b.0 as f32) * spx).hypot((a.1 as f32 - b.1 as f32) * spy));
                    }
                }
            }
            long + spx.min(spy)
        };
        // A nodule is roughly as long as a sphere of its volume is wide; one with a vessel attached is far longer.
        // On LIDC-IDRI 0001-0010 plain nodules measure 0.9-1.5x, the vessel leak 2.4x. Tuned on those cases.
        let elongated = |comp: &[bool]| {
            let n = comp.iter().filter(|&&b| b).count();
            n >= 3 && long_axial_of(comp) > 2.0 * (6.0 * n as f32 * spx * spy * spz / std::f32::consts::PI).cbrt()
        };
        let max_k = (8.0 / spx.min(spy).max(0.01)).round().clamp(1.0, 16.0) as usize; // up to ~8 mm
        let (mut best, mut k) = (fill(&inside)?, 0);
        let mut core = inside.clone();
        for pass in 1..=max_k {
            // keep eroding while it touches the box (wall) or is still drawn out along a vessel
            if !best.1 && !elongated(&best.0) {
                break;
            }
            core = erode(&core);
            match fill(&core) {
                Some(f) => (best, k) = (f, pass),
                None => break,
            }
        }
        let (lesion, edge_hit) = best;
        // Grow back competitively: the lesion core and everything else that survived the erosion (wall,
        // mediastinum) take turns claiming neighbours, so the lesion stops where the wall begins.
        // The lesion also grows across slices, recovering the top and bottom caps the in-plane erosion lost.
        let mut label: Vec<u8> = (0..lesion.len()).map(|i| if lesion[i] { 1 } else if core[i] { 2 } else { 0 }).collect();
        let zk = ((k as f32 * spx.min(spy)) / spz).ceil() as usize;
        for pass in 0..k.max(zk) {
            let prev = label.clone();
            for z in z0..=z1 {
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let i = bi(x, y, z);
                        if prev[i] != 0 || !inside[i] {
                            continue;
                        }
                        let near = |l: u8| {
                            let plane = pass < k && ((x > x0 && prev[i - 1] == l) || (x < x1 && prev[i + 1] == l) || (y > y0 && prev[i - bw] == l) || (y < y1 && prev[i + bw] == l));
                            plane || (l == 1 && pass < zk && ((z > z0 && prev[i - bw * bh] == 1) || (z < z1 && prev[i + bw * bh] == 1)))
                        };
                        if near(2) {
                            label[i] = 2;
                        } else if near(1) {
                            label[i] = 1;
                        }
                    }
                }
            }
        }
        let comp: Vec<bool> = label.iter().map(|&l| l == 1).collect();
        let (mut n, mut sum) = (0usize, 0f64);
        let mut shown: HashSet<(usize, usize)> = HashSet::new();
        for z in z0..=z1 {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    if !comp[bi(x, y, z)] {
                        continue;
                    }
                    n += 1;
                    sum += at(x, y, z) as f64;
                    let r = |z: usize| if self.up_high { nz - 1 - z } else { z };
                    match plane {
                        Plane::Axial if z == idx => { shown.insert((x, y)); }
                        Plane::Coronal if y == idx => { shown.insert((x, r(z))); }
                        Plane::Sagittal if x == idx => { shown.insert((y, r(z))); }
                        _ => {}
                    }
                }
            }
        }
        if n < 3 {
            return None;
        }
        let (sw, sh) = match plane { Plane::Axial => (spx, spy), Plane::Coronal => (spx, spz), Plane::Sagittal => (spy, spz) };
        let edge: Vec<[u16; 2]> = shown.iter().filter(|&&(c, r)| {
            [(c.wrapping_sub(1), r), (c + 1, r), (c, r.wrapping_sub(1)), (c, r + 1)].iter().any(|p| !shown.contains(p))
        }).map(|&(c, r)| [c as u16, r as u16]).collect();
        // long axis: farthest pair of outline pixels (mm); short axis: widest extent perpendicular to it
        let mm = |a: [u16; 2]| (a[0] as f32 * sw, a[1] as f32 * sh);
        let (mut best, mut ends) = (0f32, ([0u16; 2], [0u16; 2]));
        for (i, a) in edge.iter().enumerate() {
            for b in &edge[i + 1..] {
                let (p, q) = (mm(*a), mm(*b));
                let d = (p.0 - q.0).hypot(p.1 - q.1);
                if d > best { best = d; ends = (*a, *b); }
            }
        }
        let (p, q) = (mm(ends.0), mm(ends.1));
        let (ux, uy) = if best > 0.0 { ((q.0 - p.0) / best, (q.1 - p.1) / best) } else { (1.0, 0.0) };
        let proj: Vec<f32> = edge.iter().map(|a| { let m = mm(*a); -uy * m.0 + ux * m.1 }).collect();
        let short = proj.iter().cloned().fold(f32::MIN, f32::max) - proj.iter().cloned().fold(f32::MAX, f32::min);
        let long = best + sw.min(sh); // pixel centres to pixel edges
        let short = if edge.is_empty() { 0.0 } else { short + sw.min(sh) };
        let ml = n as f32 * spx * spy * spz / 1000.0;
        let unit = if self.calibrated { " HU" } else { "" };
        let mean = (sum / n as f64) as f32;
        let long_axial = long_axial_of(&comp);
        let vessel = !edge_hit && elongated(&comp);
        let mut text = format!("{long:.1} × {short:.1} mm · {ml:.2} mL · mean {mean:.0}{unit}");
        if edge_hit {
            text.push_str(" · may include nearby tissue");
        } else if vessel {
            text.push_str(" · may include an attached vessel");
        }
        Some(Lesion { long: [ends.0[0] as f32 + 0.5, ends.0[1] as f32 + 0.5, ends.1[0] as f32 + 0.5, ends.1[1] as f32 + 0.5], edge, text, long_mm: long, long_axial_mm: long_axial, short_mm: short, ml, mean, leak: edge_hit || vessel })
    }

    /// Thick slab around `idx`: `slab_mm` total thickness, combined by MIP / MinIP / average.
    pub fn view(&self, plane: Plane, idx: usize, slab: Slab, slab_mm: f32) -> Image {
        let step = match plane {
            Plane::Axial => self.spacing[2],
            Plane::Coronal => self.spacing[1],
            Plane::Sagittal => self.spacing[0],
        };
        let half = ((slab_mm / step.max(1e-3)) / 2.0).round() as usize;
        let n = self.count(plane);
        let idx = idx.min(n - 1);
        if slab == Slab::None || half == 0 || (plane != Plane::Axial && !self.mpr_ok) {
            return self.plane(plane, idx);
        }
        let (lo, hi) = (idx.saturating_sub(half), (idx + half).min(n - 1));
        let mut acc = self.plane(plane, lo);
        for i in lo + 1..=hi {
            let next = self.plane(plane, i);
            for (a, b) in acc.px.iter_mut().zip(next.px) {
                *a = match slab {
                    Slab::Mip => a.max(b),
                    Slab::Minip => a.min(b),
                    _ => *a + b,
                };
            }
        }
        if slab == Slab::Avg {
            let k = (hi - lo + 1) as f32;
            acc.px.iter_mut().for_each(|v| *v /= k);
        }
        acc
    }
}

/// Windowed 8-bit grayscale, resampled (bilinear) to true physical aspect, longest side = `max_side`.
pub fn render_gray(img: &Image, win: Win, max_side: usize) -> (Vec<u8>, usize, usize) {
    let Image { px, w, h, sx, sy } = img;
    let (w, h) = (*w, *h);
    let (pw, ph) = (w as f32 * sx, h as f32 * sy);
    let scale = max_side as f32 / pw.max(ph);
    let (ow, oh) = (((pw * scale).round() as usize).max(1), ((ph * scale).round() as usize).max(1));
    let (lo, span) = win.lo_span();
    let mut out = vec![0u8; ow * oh];
    for oy in 0..oh {
        let fy = ((oy as f32 + 0.5) * h as f32 / oh as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, ty) = (fy as usize, fy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for ox in 0..ow {
            let fx = ((ox as f32 + 0.5) * w as f32 / ow as f32 - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, tx) = (fx as usize, fx.fract());
            let x1 = (x0 + 1).min(w - 1);
            let top = px[y0 * w + x0] * (1.0 - tx) + px[y0 * w + x1] * tx;
            let bot = px[y1 * w + x0] * (1.0 - tx) + px[y1 * w + x1] * tx;
            let v = (((top * (1.0 - ty) + bot * ty) - lo) / span).clamp(0.0, 1.0);
            out[oy * ow + ox] = ((if win.invert { 1.0 - v } else { v }) * 255.0).round() as u8;
        }
    }
    (out, ow, oh)
}

pub fn render_png(img: &Image, win: Win, max_side: usize) -> Vec<u8> {
    let (out, ow, oh) = render_gray(img, win, max_side);
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, ow as u32, oh as u32);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().and_then(|mut wr| wr.write_image_data(&out)).expect("png encode of in-memory buffer");
    }
    buf
}

/// Small preview of the middle image of a series.
pub fn thumbnail(series: &Series) -> Option<Vec<u8>> {
    let mid = &series.files[series.files.len() / 2];
    let len = (series.info.rows * series.info.cols) as usize;
    let mut buf = vec![0f32; len * mid.frames as usize];
    let failed = decode_into(mid, &mut buf, len);
    let f = (mid.frames as usize) / 2;
    if failed[f] {
        return None;
    }
    let px = buf[f * len..(f + 1) * len].to_vec();
    let (c, w) = match (first_number(series.info.tags.get("window_center")), first_number(series.info.tags.get("window_width"))) {
        (Some(c), Some(w)) if w > 0.0 => (c, w),
        _ => auto_window(&px),
    };
    let invert = series.info.tags.get("photometric").is_some_and(|p| p == "MONOCHROME1");
    let exact = px.iter().any(|v| v.fract() != 0.0);
    let img = Image { px, w: series.info.cols as usize, h: series.info.rows as usize, sx: 1.0, sy: 1.0 };
    Some(render_png(&img, Win { center: c, width: w, invert, exact }, 96))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::{DataElement, PrimitiveValue, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    /// Write a synthetic 4×3 CT slice whose stored values encode (z, pixel) so we can check order + reformats.
    fn write_slice(dir: &Path, name: &str, z: f64, instance: i32) {
        let mut o = InMemDicomObject::new_empty();
        let s = |t, v: &str| DataElement::new(t, VR::LO, PrimitiveValue::from(v));
        o.put(DataElement::new(tags::SOP_CLASS_UID, VR::UI, PrimitiveValue::from("1.2.840.10008.5.1.4.1.1.2")));
        o.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, PrimitiveValue::from(format!("1.2.3.{instance}"))));
        o.put(DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, PrimitiveValue::from("1.2.3")));
        o.put(DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, PrimitiveValue::from("1.2")));
        o.put(DataElement::new(tags::MODALITY, VR::CS, PrimitiveValue::from("CT")));
        o.put(s(tags::PATIENT_NAME, "Doe^Jane"));
        o.put(DataElement::new(tags::INSTANCE_NUMBER, VR::IS, PrimitiveValue::from(instance.to_string())));
        o.put(DataElement::new(tags::IMAGE_POSITION_PATIENT, VR::DS, PrimitiveValue::from(format!("0\\0\\{z}"))));
        o.put(DataElement::new(tags::IMAGE_ORIENTATION_PATIENT, VR::DS, PrimitiveValue::from("1\\0\\0\\0\\1\\0")));
        o.put(DataElement::new(tags::PIXEL_SPACING, VR::DS, PrimitiveValue::from("0.5\\0.5")));
        o.put(DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(3u16)));
        o.put(DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::from(4u16)));
        o.put(DataElement::new(tags::SAMPLES_PER_PIXEL, VR::US, PrimitiveValue::from(1u16)));
        o.put(DataElement::new(tags::PHOTOMETRIC_INTERPRETATION, VR::CS, PrimitiveValue::from("MONOCHROME2")));
        o.put(DataElement::new(tags::BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16)));
        o.put(DataElement::new(tags::BITS_STORED, VR::US, PrimitiveValue::from(16u16)));
        o.put(DataElement::new(tags::HIGH_BIT, VR::US, PrimitiveValue::from(15u16)));
        o.put(DataElement::new(tags::PIXEL_REPRESENTATION, VR::US, PrimitiveValue::from(0u16)));
        o.put(DataElement::new(tags::RESCALE_INTERCEPT, VR::DS, PrimitiveValue::from("-1024")));
        o.put(DataElement::new(tags::RESCALE_SLOPE, VR::DS, PrimitiveValue::from("1")));
        let px: Vec<u16> = (0..12).map(|i| 1024 + (z as u16) * 100 + i).collect();
        o.put(DataElement::new(tags::PIXEL_DATA, VR::OW, PrimitiveValue::U16(px.into())));
        let meta = FileMetaTableBuilder::new()
            .transfer_syntax("1.2.840.10008.1.2.1")
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2")
            .media_storage_sop_instance_uid(format!("1.2.3.{instance}"));
        o.with_meta(meta).unwrap().write_to_file(dir.join(name)).unwrap();
    }

    #[test]
    fn scan_sort_decode_reformat_render() {
        let dir = tempfile::tempdir().unwrap();
        // Written out of order with misleading instance numbers: position must win.
        write_slice(dir.path(), "b.dcm", 2.0, 1);
        write_slice(dir.path(), "a.dcm", 0.0, 3);
        write_slice(dir.path(), "c.dcm", 1.0, 2);
        std::fs::write(dir.path().join("notes.txt"), "not dicom").unwrap();

        let series = scan(dir.path());
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].info.tags["patient_name"], "Doe Jane");
        let v = load_volume(&series[0]).unwrap();
        assert_eq!((v.nx, v.ny, v.nz), (4, 3, 3));
        assert!(v.failed.iter().all(|f| !f) && v.mpr_ok && v.calibrated && v.warnings.is_empty());
        assert_eq!(v.spacing, [0.5, 0.5, 1.0]);
        // Rescale applied (HU), slices ordered by z: value = z*100 + pixel index.
        assert_eq!(v.plane(Plane::Axial, 2).px[5], 205.0);
        // Coronal row y=1: top row is the highest z.
        let c = v.plane(Plane::Coronal, 1);
        assert_eq!((c.w, c.h, c.sy), (4, 3, 1.0));
        assert_eq!(&c.px[0..4], &[204.0, 205.0, 206.0, 207.0]);
        // Sagittal column x=3, bottom row is z=0.
        let s = v.plane(Plane::Sagittal, 3);
        assert_eq!((s.w, s.h), (3, 3));
        assert_eq!(&s.px[6..9], &[3.0, 7.0, 11.0]);
        // MIP over the whole 3 mm stack = the top slice's values; average = the middle slice.
        assert_eq!(v.view(Plane::Axial, 1, Slab::Mip, 3.0).px[0], 200.0);
        assert_eq!(v.view(Plane::Axial, 1, Slab::Avg, 3.0).px[0], 100.0);
        // Standard axial orientation labels; reformat names follow the cut.
        let info = v.summary();
        let ax = &info.planes.axial;
        assert_eq!((ax.name.as_str(), ax.top.as_str(), ax.bottom.as_str(), ax.left.as_str(), ax.right.as_str()), ("Axial", "A", "P", "R", "L"));
        let co = &info.planes.coronal;
        assert_eq!((co.name.as_str(), co.top.as_str(), co.bottom.as_str(), co.left.as_str()), ("Coronal", "S", "I", "R"));
        let sa = &info.planes.sagittal;
        assert_eq!((sa.name.as_str(), sa.top.as_str(), sa.left.as_str(), sa.right.as_str()), ("Sagittal", "S", "A", "P"));
        assert_eq!(label([-1.0, 0.0, 0.0]), "R");
        assert_eq!(label([0.0, 0.7, -0.7]), "PI");
        // PNG keeps physical aspect: 4×0.5mm by 3×1mm (coronal) → 2mm × 3mm → 64×96 at max side 96.
        let png = render_png(&c, Win { center: 100.0, width: 400.0, invert: false, exact: false }, 96);
        let d = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        assert_eq!((d.info().width, d.info().height), (64, 96));
    }
}

/// Identifying attributes removed on export (DICOM PS3.15 basic profile, the parts a viewer can do safely).
/// Includes retired tags: old files still carry them.
#[allow(deprecated)]
const PHI_REMOVE: &[dicom_core::Tag] = &[
    tags::PATIENT_BIRTH_DATE, tags::PATIENT_BIRTH_TIME, tags::PATIENT_ADDRESS, tags::PATIENT_TELEPHONE_NUMBERS,
    tags::OTHER_PATIENT_I_DS, tags::OTHER_PATIENT_NAMES, tags::PATIENT_MOTHER_BIRTH_NAME, tags::MILITARY_RANK,
    tags::ETHNIC_GROUP, tags::PATIENT_COMMENTS, tags::ADDITIONAL_PATIENT_HISTORY, tags::MEDICAL_RECORD_LOCATOR,
    tags::INSTITUTION_NAME, tags::INSTITUTION_ADDRESS, tags::INSTITUTIONAL_DEPARTMENT_NAME, tags::STATION_NAME,
    tags::REFERRING_PHYSICIAN_NAME, tags::REFERRING_PHYSICIAN_ADDRESS, tags::PERFORMING_PHYSICIAN_NAME,
    tags::PHYSICIANS_OF_RECORD, tags::NAME_OF_PHYSICIANS_READING_STUDY, tags::OPERATORS_NAME, tags::REQUESTING_PHYSICIAN,
    tags::ACCESSION_NUMBER, tags::STUDY_ID, tags::DEVICE_SERIAL_NUMBER, tags::REQUEST_ATTRIBUTES_SEQUENCE,
    tags::REFERENCED_PATIENT_SEQUENCE, tags::REFERENCED_STUDY_SEQUENCE, tags::IMAGE_COMMENTS,
    tags::PATIENT_AGE, tags::PATIENT_SIZE, tags::PATIENT_WEIGHT, tags::PATIENT_BIRTH_NAME, tags::OCCUPATION,
    tags::ISSUER_OF_PATIENT_ID, tags::ADMISSION_ID, tags::TIMEZONE_OFFSET_FROM_UTC,
    tags::STUDY_DESCRIPTION, tags::SERIES_DESCRIPTION, tags::PROTOCOL_NAME, tags::PERFORMED_PROCEDURE_STEP_ID,
    tags::PERFORMED_PROCEDURE_STEP_DESCRIPTION, tags::REQUESTED_PROCEDURE_DESCRIPTION,
];
/// Kept as they are: they name the kind of object, not the patient.
const KEEP_UIDS: &[dicom_core::Tag] = &[tags::SOP_CLASS_UID];

/// Whether the pixels themselves may carry names or IDs (burned-in text). Such series are never exported or sent out.
pub fn may_have_burned_in(info: &SeriesInfo) -> bool {
    let burned = info.tag("burned_in").map(|b| b.eq_ignore_ascii_case("YES"));
    let risky = matches!(info.tag("modality"), Some("US" | "SC" | "OT" | "XC" | "ES"));
    burned == Some(true) || (burned.is_none() && risky)
}

/// Writes a de-identified copy of the series into `out`. Rules by value type, so tags we didn't list are covered too:
/// every sequence, person name, private tag and overlay is removed, every date and time blanked, every UID
/// (but the SOP class) replaced consistently (2.25 form, salted per export); plus the identifying text tags above.
/// removing sequences instead of cleaning inside them; enhanced multi-frame (whose geometry lives in
/// sequences) is refused until the full PS3.15 action table is implemented. Returns the number of files written.
pub fn anonymize(series: &Series, out: &Path, label: &str) -> Result<usize, String> {
    use dicom_core::header::Header as _;
    use dicom_core::{DataElement, VR};
    use std::hash::{BuildHasher, Hasher};
    if may_have_burned_in(&series.info) {
        return Err("This series may have patient details burned into the pixels, so it can't be exported as de-identified.".into());
    }
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let salt = std::collections::hash_map::RandomState::new();
    let uid = |old: &str| {
        let half = |k: u8| {
            let mut h = salt.build_hasher();
            h.write_u8(k);
            h.write(old.as_bytes());
            h.finish() as u128
        };
        format!("2.25.{}", (half(0) << 64) | half(1))
    };
    let mut n = 0;
    for (i, f) in series.files.iter().enumerate() {
        let mut obj = open_file(&f.path).map_err(|e| format!("{}: {e}", f.path.display()))?;
        if obj.element_opt(tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE).ok().flatten().is_some() {
            return Err("Enhanced multi-frame images can't be exported de-identified yet.".into());
        }
        let all: Vec<(dicom_core::Tag, VR)> = obj.iter().map(|e| (e.tag(), e.vr())).collect();
        for (t, vr) in all {
            let overlay = (0x5000u16..=0x60FF).contains(&t.group()) && t.group() % 2 == 0;
            if t.group() % 2 == 1 || overlay || vr == VR::SQ || vr == VR::PN || PHI_REMOVE.contains(&t) {
                obj.remove_element(t);
            } else if matches!(vr, VR::DA | VR::DT | VR::TM) {
                obj.put(DataElement::new(t, vr, ""));
            } else if vr == VR::UI && !KEEP_UIDS.contains(&t) {
                if let Some(old) = obj.element(t).ok().and_then(|e| e.to_str().ok()).map(|s| s.trim_end_matches('\0').trim().to_string()) {
                    obj.put_str(t, VR::UI, uid(&old));
                }
            }
        }
        obj.put_str(tags::PATIENT_NAME, VR::PN, label);
        obj.put_str(tags::PATIENT_ID, VR::LO, label);
        obj.put_str(tags::DEIDENTIFICATION_METHOD, VR::LO, "DICOM Viewer basic: names, IDs, dates, descriptions, sequences, overlays, private tags removed; UIDs replaced");
        let sop = obj.element(tags::SOP_INSTANCE_UID).ok().and_then(|e| e.to_str().ok()).map(|s| s.to_string()).unwrap_or_default();
        obj.update_meta(|m| {
            m.media_storage_sop_instance_uid = sop;
            m.source_application_entity_title = None;
        });
        obj.write_to_file(out.join(format!("IMG{:05}.dcm", i + 1))).map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

/// Real-data check + timing: `VIEWER_DATA=/path/to/dicom cargo test --release real_data -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn real_data() {
    let dir = std::env::var("VIEWER_DATA").expect("set VIEWER_DATA");
    let t = std::time::Instant::now();
    let series = scan(Path::new(&dir));
    println!("scan: {} stacks in {:?}", series.len(), t.elapsed());
    for s in &series {
        let t = std::time::Instant::now();
        let Ok(v) = load_volume(s) else { continue };
        let info = v.summary();
        println!(
            "{:>4} imgs {:?} {:?} spacing {:?} window {:?} exact {} decode {:?}\n     warnings {:?}",
            s.info.images, s.info.tags.get("modality"), s.info.tags.get("series_description"),
            v.spacing, v.window, v.exact, t.elapsed(), v.warnings
        );
        for (k, p) in Plane::ALL.iter().map(|&k| (format!("{k:?}"), info.planes.get(k))) {
            println!("     {k:>8}: {} {}x{} enabled={} labels T{} B{} L{} R{}", p.name, p.w, p.h, p.enabled, p.top, p.bottom, p.left, p.right);
        }
        let t = std::time::Instant::now();
        let win = Win { center: v.window.0, width: v.window.1, invert: v.invert, exact: v.exact };
        for p in [Plane::Axial, Plane::Coronal, Plane::Sagittal] {
            let img = v.view(p, v.count(p) / 2, Slab::None, 0.0);
            std::fs::write(std::env::temp_dir().join(format!("dicom_viewer_{:?}_{}.png", p, s.info.images)), render_png(&img, win, 512)).unwrap();
        }
        let mip = v.view(Plane::Axial, v.nz / 2, Slab::Mip, 20.0);
        println!("     3 planes + 20 mm MIP in {:?}", t.elapsed());
        std::fs::write(std::env::temp_dir().join(format!("dicom_viewer_mip_{}.png", s.info.images)), render_png(&mip, win, 512)).unwrap();
    }
}

#[cfg(test)]
#[test]
fn anonymize_strips_identifiers() {
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};
    let dir = std::env::temp_dir().join(format!("dicom-viewer-anon-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut obj = InMemDicomObject::new_empty();
    for (t, vr, v) in [
        (tags::PATIENT_NAME, VR::PN, "Doe^Jane"), (tags::PATIENT_ID, VR::LO, "MRN123"), (tags::PATIENT_BIRTH_DATE, VR::DA, "19700101"),
        (tags::INSTITUTION_NAME, VR::LO, "General Hospital"), (tags::STUDY_DATE, VR::DA, "20240101"), (tags::MODALITY, VR::CS, "CT"),
        (tags::SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.2"), (tags::SOP_INSTANCE_UID, VR::UI, "1.2.3.4"),
        (tags::STUDY_INSTANCE_UID, VR::UI, "1.2.3"), (tags::SERIES_INSTANCE_UID, VR::UI, "1.2.3.5"),
    ] {
        obj.put(DataElement::new(t, vr, v));
    }
    obj.put(DataElement::new(dicom_core::Tag(0x0009, 0x0010), VR::LO, "private"));
    obj.put(DataElement::new(tags::PATIENT_BIRTH_NAME, VR::PN, "Roe"));
    obj.put(DataElement::new(tags::INSTANCE_CREATOR_UID, VR::UI, "1.2.3.9"));
    obj.put(DataElement::new(tags::INSTANCE_CREATION_DATE, VR::DA, "20240102"));
    obj.put(DataElement::new(dicom_core::Tag(0x6000, 0x3000), VR::OB, dicom_core::PrimitiveValue::from(vec![1u8, 2])));
    let item = InMemDicomObject::from_element_iter([DataElement::new(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, "1.2.3.4")]);
    obj.put(DataElement::new(tags::REFERENCED_IMAGE_SEQUENCE, VR::SQ, dicom_core::value::DataSetSequence::from(vec![item])));
    let file = obj
        .with_meta(FileMetaTableBuilder::new().transfer_syntax("1.2.840.10008.1.2.1").media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2").media_storage_sop_instance_uid("1.2.3.4"))
        .unwrap();
    let src = dir.join("in.dcm");
    file.write_to_file(&src).unwrap();
    let series = Series {
        info: SeriesInfo { id: "s".into(), images: 1, rows: 0, cols: 0, tags: [("modality".to_string(), "CT".to_string())].into() },
        files: vec![Header { path: src, key: String::new(), instance: 1, pos: None, iop: None, rows: 0, cols: 0, frames: 1, tags: HashMap::new() }],
    };
    let out = dir.join("out");
    assert_eq!(anonymize(&series, &out, "ANON-1").unwrap(), 1);
    let o = open_file(out.join("IMG00001.dcm")).unwrap();
    let s = |t| o.element(t).ok().and_then(|e| e.to_str().ok()).map(|v| v.trim_end_matches('\0').trim().to_string());
    assert_eq!(s(tags::PATIENT_NAME).as_deref(), Some("ANON-1"));
    assert_eq!(s(tags::PATIENT_ID).as_deref(), Some("ANON-1"));
    assert!(o.element_opt(tags::PATIENT_BIRTH_DATE).unwrap().is_none());
    assert!(o.element_opt(tags::INSTITUTION_NAME).unwrap().is_none());
    assert!(o.element_opt(dicom_core::Tag(0x0009, 0x0010)).unwrap().is_none());
    assert_eq!(s(tags::STUDY_DATE).as_deref(), Some(""));
    let sop = s(tags::SOP_INSTANCE_UID).unwrap();
    assert!(sop.starts_with("2.25.") && sop != "1.2.3.4" && sop.len() <= 64);
    assert_eq!(o.meta().media_storage_sop_instance_uid.trim_end_matches('\0'), sop);
    assert!(o.element_opt(tags::PATIENT_BIRTH_NAME).unwrap().is_none());
    assert!(o.element_opt(tags::REFERENCED_IMAGE_SEQUENCE).unwrap().is_none(), "nested UIDs must go");
    assert!(o.element_opt(dicom_core::Tag(0x6000, 0x3000)).unwrap().is_none(), "overlays can carry text");
    assert_eq!(s(tags::INSTANCE_CREATION_DATE).as_deref(), Some(""));
    assert!(s(tags::INSTANCE_CREATOR_UID).unwrap().starts_with("2.25."));
    assert_eq!(s(tags::SOP_CLASS_UID).as_deref(), Some("1.2.840.10008.5.1.4.1.1.2"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(test)]
#[test]
fn cuts_off_an_attached_vessel() {
    // 8 mm nodule in lung with a 3 mm-wide vessel running 14 mm out of it, ending well inside the search box
    let (n, c) = (96usize, 48.0f32);
    let mut data = vec![-850f32; n * n * n];
    for z in 0..n { for y in 0..n { for x in 0..n {
        let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2) + (z as f32 - c).powi(2)).sqrt();
        let vessel = (47..=49).contains(&y) && (47..=49).contains(&z) && (48..=66).contains(&x);
        if d <= 4.0 || vessel { data[(z * n + y) * n + x] = 40.0; }
    }}}
    let v = Volume { nx: n, ny: n, nz: n, data, spacing: [1.0; 3], calibrated: true, window: (-600.0, 1500.0), invert: false, exact: false,
        info: SeriesInfo { id: String::new(), images: n, rows: n as u32, cols: n as u32, tags: Default::default() }, failed: vec![false; n], locations: vec![], warnings: vec![], mpr_ok: true, iop: None, up_high: false };
    let l = v.segment(Plane::Axial, 48, 48, 48).expect("found");
    // either the vessel is cut off (long axis near 9 mm, not ~23 mm), or the outline says it may include one
    assert!(l.long_axial_mm < 12.0 || l.text.contains("attached vessel"), "{}", l.text);
}

#[cfg(test)]
#[test]
fn segments_a_nodule() {
    // 20 mm sphere of 40 HU in -850 HU lung, 1 mm voxels, with a thin vessel touching it
    let (n, c) = (64usize, 32.0f32);
    let mut data = vec![-850f32; n * n * n];
    for z in 0..n { for y in 0..n { for x in 0..n {
        let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2) + (z as f32 - c).powi(2)).sqrt();
        if d <= 10.0 || (y == 32 && z == 32 && x > 32) || y >= 41 { data[(z * n + y) * n + x] = 40.0; }
    }}}
    let v = Volume { nx: n, ny: n, nz: n, data, spacing: [1.0; 3], calibrated: true, window: (-600.0, 1500.0), invert: false, exact: false,
        info: SeriesInfo { id: String::new(), images: n, rows: n as u32, cols: n as u32, tags: Default::default() }, failed: vec![false; n], locations: vec![], warnings: vec![], mpr_ok: true, iop: None, up_high: false };
    let l = v.segment(Plane::Axial, 32, 32, 32).expect("found");
    let long = l.text.split(' ').next().unwrap().parse::<f32>().unwrap();
    assert!((20.0..=22.5).contains(&long), "{}", l.text);
    let short: f32 = l.text.split(" × ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
    assert!(short >= 17.0, "{}", l.text);
    assert!(!l.text.contains("nearby"), "vessel or wall leaked: {}", l.text);
    let ml: f32 = l.text.split(" · ").nth(1).unwrap().trim_end_matches(" mL").parse().unwrap();
    // 4/3 pi r^3 = 4.19 mL; where it is fused to the wall the contact voxels go to the wall, so up to ~15% under
    assert!((3.5..=4.6).contains(&ml), "4.19 mL true, got {}", l.text);
    assert!(v.segment(Plane::Axial, 32, 2, 2).map_or(true, |l| l.text.contains("nearby")), "clicking air is not a lesion");
}
