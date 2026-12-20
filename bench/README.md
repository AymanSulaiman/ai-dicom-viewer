# Benchmarks

## Lesion outline (double-click) vs radiologists: LIDC-IDRI

```sh
bench/fetch_lidc.sh 10                                          # public CTs + the radiologists' outline XML (~1 GB)
cd src-tauri && cargo run --release --example lidc_bench -- ~/viewer-bench/lidc
```

How it works:
- **Which nodules:** for every nodule that at least 3 of the 4 radiologists outlined, it double-clicks the nodule's centre on its largest slice, exactly as a user would.
- **What it compares:** DICOM Viewer's outline against theirs. Both long axes are the longest diameter on any axial slice. Volume is the voxels inside the outline. LIDC outlines are drawn just outside the nodule, so their traced pixels are left out.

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


Data: LIDC-IDRI, The Cancer Imaging Archive, CC BY 3.0, https://doi.org/10.7937/K9/TCIA.2015.LO9QL9SX. Cite Armato SG III et al., Med Phys 2011;38(2):915–931. Not for diagnostic use.
