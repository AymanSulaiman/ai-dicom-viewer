//! Lesion-outline benchmark on LIDC-IDRI: double-click each nodule that at least 3 of the 4 radiologists
//! outlined, and compare DICOM Viewer's long axis and volume with theirs.
//!
//!   bench/fetch_lidc.sh 10                       # downloads 10 public cases + the radiologists' XML
//!   cargo run --release --example lidc_bench -- ~/viewer-bench/lidc
//!
//! Data: LIDC-IDRI, The Cancer Imaging Archive, CC BY 3.0 (cite Armato et al., Med Phys 2011).
use dicom_viewer_lib::dicom::{self, Plane};
use std::path::{Path, PathBuf};

/// One radiologist's outline of one nodule.
struct Read {
    /// (slice z position, polygon in image pixels)
    rois: Vec<(f32, Vec<(f32, f32)>)>,
}

fn tags<'a>(s: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    s.split(&open).skip(1).filter_map(|p| p.split(&close).next()).collect()
}

fn reads(xml: &str) -> Vec<Vec<Read>> {
    tags(xml, "readingSession")
        .iter()
        .map(|session| {
            tags(session, "unblindedReadNodule")
                .iter()
                .filter_map(|nod| {
                    let rois: Vec<_> = tags(nod, "roi")
                        .iter()
                        .filter(|r| tags(r, "inclusion").first().is_none_or(|v| v.trim() == "TRUE"))
                        .filter_map(|r| {
                            let z: f32 = tags(r, "imageZposition").first()?.trim().parse().ok()?;
                            let pts: Vec<(f32, f32)> = tags(r, "edgeMap")
                                .iter()
                                .filter_map(|e| Some((tags(e, "xCoord").first()?.trim().parse().ok()?, tags(e, "yCoord").first()?.trim().parse().ok()?)))
                                .collect();
                            (pts.len() >= 3).then_some((z, pts))
                        })
                        .collect();
                    (!rois.is_empty()).then_some(Read { rois })
                })
                .collect()
        })
        .collect()
}

fn inside(poly: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut c = false;
    for (i, a) in poly.iter().enumerate() {
        let b = poly[(i + 1) % poly.len()];
        if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
            c = !c;
        }
    }
    c
}

/// Pixels inside the outline. LIDC readers draw the outline just outside the nodule, so the traced
/// pixels themselves are not nodule and are left out.
fn fill(poly: &[(f32, f32)]) -> Vec<(usize, usize)> {
    let (x0, x1) = poly.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.0), a.1.max(p.0)));
    let (y0, y1) = poly.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.1), a.1.max(p.1)));
    let mut out = vec![];
    for y in y0 as usize..=y1 as usize {
        for x in x0 as usize..=x1 as usize {
            if inside(poly, x as f32, y as f32) && !poly.iter().any(|p| p.0 as usize == x && p.1 as usize == y) {
                out.push((x, y));
            }
        }
    }
    out
}

struct Truth {
    long: f32,
    ml: f32,
    centre: [f32; 3],
    /// the slice with the largest outline, and a pixel inside it near its centre
    seed: (f32, usize, usize),
}

fn measure(r: &Read, sp: [f32; 3]) -> Truth {
    let (mut long, mut px, mut best, mut c) = (0f32, 0usize, (0usize, (0f32, 0usize, 0usize)), [0f32; 3]);
    for (z, poly) in &r.rois {
        for (i, a) in poly.iter().enumerate() {
            for b in &poly[i + 1..] {
                long = long.max(((a.0 - b.0) * sp[0]).hypot((a.1 - b.1) * sp[1]));
            }
        }
        let f = fill(poly);
        px += f.len();
        let (mx, my) = f.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0 as f32, a.1 + p.1 as f32));
        let (mx, my) = (mx / f.len().max(1) as f32, my / f.len().max(1) as f32);
        c = [c[0] + mx * f.len() as f32, c[1] + my * f.len() as f32, c[2] + z * f.len() as f32];
        if f.len() > best.0 {
            let s = f.iter().min_by(|a, b| ((a.0 as f32 - mx).hypot(a.1 as f32 - my)).total_cmp(&(b.0 as f32 - mx).hypot(b.1 as f32 - my))).unwrap();
            best = (f.len(), (*z, s.0, s.1));
        }
    }
    let n = px.max(1) as f32;
    // the traced points sit one pixel outside the nodule on each side
    Truth { long: (long - sp[0].min(sp[1])).max(0.0), ml: px as f32 * sp[0] * sp[1] * sp[2] / 1000.0, centre: [c[0] / n * sp[0], c[1] / n * sp[1], c[2] / n], seed: best.1 }
}

fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(f32::total_cmp);
    if v.len() % 2 == 1 { v[v.len() / 2] } else { (v[v.len() / 2 - 1] + v[v.len() / 2]) / 2.0 }
}

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("usage: lidc_bench <dir with case folders and xml/>"));
    let xmls: Vec<(String, PathBuf)> = walk(&root.join("xml"))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "xml"))
        .filter_map(|p| Some((tags(&std::fs::read_to_string(&p).ok()?, "SeriesInstanceUid").first()?.trim().to_string(), p)))
        .collect();
    println!("case,nodule,readers,reader_long_mm(min-max),ours_long_mm,reader_ml(min-max),ours_ml,leak");
    let (mut long_err, mut ml_err, mut in_range, mut ml_in, mut total, mut leaks) = (vec![], vec![], 0, 0, 0, 0);
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&root).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir() && !p.ends_with("xml")).collect();
    cases.sort();
    for case in cases {
        for series in dicom::scan(&case).iter().filter(|s| s.info.tag("modality") == Some("CT")) {
            let uid = series.info.id.split('|').next().unwrap_or_default().to_string(); // id = "<series uid>|<matrix>|..."
            let Some((_, xml)) = xmls.iter().find(|(u, _)| *u == uid) else { continue };
            let Ok(vol) = dicom::load_volume(series) else { continue };
            // slice spacing from the stack positions, as the reader outlines are per slice
            let sp = [vol.spacing[0], vol.spacing[1], vol.spacing[2]];
            let readers: Vec<Vec<Truth>> = reads(&std::fs::read_to_string(xml).unwrap()).iter().map(|s| s.iter().map(|r| measure(r, sp)).collect()).collect();
            // group the readers' nodules by centre (within 10 mm), keep those 3+ readers agree on
            let mut groups: Vec<Vec<&Truth>> = vec![];
            for t in readers.iter().flatten() {
                match groups.iter_mut().find(|g| { let c = g[0].centre; (c[0] - t.centre[0]).hypot(c[1] - t.centre[1]).hypot(c[2] - t.centre[2]) < 10.0 }) {
                    Some(g) => g.push(t),
                    None => groups.push(vec![t]),
                }
            }
            let name = case.file_name().unwrap().to_string_lossy().to_string();
            for (k, g) in groups.iter().filter(|g| g.len() >= 3).enumerate() {
                let big = g.iter().max_by(|a, b| a.ml.total_cmp(&b.ml)).unwrap();
                let (z, x, y) = big.seed;
                let Some(idx) = (0..vol.locations.len()).min_by(|&a, &b| (vol.locations[a] - z).abs().total_cmp(&(vol.locations[b] - z).abs())) else { continue };
                let longs: Vec<f32> = g.iter().map(|t| t.long).collect();
                let mls: Vec<f32> = g.iter().map(|t| t.ml).collect();
                let (lo, hi) = longs.iter().fold((f32::MAX, f32::MIN), |a, v| (a.0.min(*v), a.1.max(*v)));
                let (mlo, mhi) = mls.iter().fold((f32::MAX, f32::MIN), |a, v| (a.0.min(*v), a.1.max(*v)));
                total += 1;
                let Some(l) = vol.segment(Plane::Axial, idx, x, y) else {
                    println!("{name},{k},{},{lo:.1}-{hi:.1},none,{mlo:.2}-{mhi:.2},none,", g.len());
                    continue;
                };
                // both sides: longest diameter on any axial slice
                let (ml_true, long_true) = (median(mls), median(longs));
                long_err.push((l.long_axial_mm - long_true).abs());
                ml_err.push(((l.ml - ml_true) / ml_true).abs() * 100.0);
                in_range += (l.long_axial_mm >= lo - 1.0 && l.long_axial_mm <= hi + 1.0) as usize;
                ml_in += (l.ml >= mlo * 0.9 && l.ml <= mhi * 1.1) as usize;
                leaks += l.leak as usize;
                println!("{name},{k},{},{lo:.1}-{hi:.1},{:.1},{mlo:.2}-{mhi:.2},{:.2},{}", g.len(), l.long_axial_mm, l.ml, l.leak);
            }
        }
    }
    let n = long_err.len();
    println!("\n{total} nodules outlined by 3+ of 4 radiologists; DICOM Viewer outlined {n}.");
    if n > 0 {
        println!("Long axis: median error {:.1} mm; {in_range} of {n} within the radiologists' range (±1 mm).", median(long_err));
        println!("Volume: median error {:.0}% against the radiologists' median; {ml_in} of {n} within their range (±10%).", median(ml_err));
        println!("Flagged as possibly including nearby tissue: {leaks}.");
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}
