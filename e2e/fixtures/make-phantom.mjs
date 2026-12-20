// Writes the e2e fixture: a synthetic CT phantom made of simple shapes, in the same format the
// mocked core serves (ct.json header + ct.i16.gz, HU as little-endian i16, slice-major).
// No real patient data. Deterministic: running it again gives the same bytes.
//   node e2e/fixtures/make-phantom.mjs
import { writeFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';

const nx = 128, ny = 128, nz = 226;
const sx = 3.90625, sz = 3.4; // mm per voxel in-plane / between slices
const z0 = -1541; // table position of slice 0 (mm); higher index = more superior

// Axial image: row 0 is anterior, column 0 is the patient's right.
const inEllipse = (x, y, cx, cy, rx, ry) => ((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2 <= 1;
const inSphere = (x, y, z, cx, cy, cz, rmm) => ((x - cx) * sx) ** 2 + ((y - cy) * sx) ** 2 + ((z - cz) * sz) ** 2 <= rmm ** 2;

let seed = 1;
const noise = () => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff - 0.5) * 16; // ±8 HU

function hu(x, y, z) {
  if (!inEllipse(x, y, 64, 66, 52, 40)) return -1000; // air
  let v = inEllipse(x, y, 64, 66, 48, 36) ? 40 : -100; // soft tissue inside a fat rim
  if (inEllipse(x, y, 64, 98, 7, 7)) return 700; // vertebral body
  if (z >= 130) { // chest: two lungs and a small nodule in the right one
    if (inEllipse(x, y, 40, 64, 18, 26) || inEllipse(x, y, 88, 64, 18, 26)) v = -850;
    if (inSphere(x, y, z, 36, 58, 180, 9)) v = 30;
  } else if (z >= 70) { // abdomen: liver on the right with a low-attenuation lesion
    if (inEllipse(x, y, 44, 62, 24, 22)) v = inSphere(x, y, z, 40, 58, 110, 12) ? 10 : 60;
    if (inEllipse(x, y, 88, 70, 9, 9)) v = 30; // a round organ on the left
  }
  return v;
}

const data = new Int16Array(nx * ny * nz);
let min = Infinity, max = -Infinity;
for (let z = 0; z < nz; z++)
  for (let y = 0; y < ny; y++)
    for (let x = 0; x < nx; x++) {
      const base = hu(x, y, z);
      const v = Math.round(base === -1000 ? base : base + noise());
      data[(z * ny + y) * nx + x] = v;
      min = Math.min(min, v); max = Math.max(max, v);
    }

const plane = (name, count, w, h, psx, psy, step, top, bottom, left, right) =>
  ({ name, enabled: true, count, w, h, sx: psx, sy: psy, step, top, bottom, left, right });
const head = {
  nx, ny, nz, up_high: true,
  volume: {
    spacing: [sx, sx, sz], calibrated: true, window_center: 40, window_width: 400, invert: false, exact: false,
    min, max, failed: [], rows_reversed: true,
    locations: Array.from({ length: nz }, (_, i) => Math.round((z0 + i * sz) * 10) / 10),
    warnings: [],
    planes: {
      axial: plane('Axial', nz, nx, ny, sx, sx, sz, 'A', 'P', 'R', 'L'),
      coronal: plane('Coronal', ny, nx, nz, sx, sz, sx, 'S', 'I', 'R', 'L'),
      sagittal: plane('Sagittal', nx, ny, nz, sx, sz, sx, 'S', 'I', 'A', 'P'),
    },
    info: {
      id: 'phantom-ct', images: nz, rows: ny, cols: nx,
      tags: {
        photometric: 'MONOCHROME2', series_description: 'Synthetic CT phantom', study_description: 'Synthetic phantom',
        contrast: 'NO', slice_thickness: String(sz), series_number: '1', modality: 'CT', patient_age: '',
        study_date: '20000101', window_width: '400', kvp: '120', body_part: 'PHANTOM', window_center: '40',
        pixel_spacing: `${sx}\\${sx}`, patient_name: 'PHANTOM^CT',
      },
    },
  },
};

const dir = new URL('./', import.meta.url);
writeFileSync(new URL('ct.json', dir), JSON.stringify(head, null, 2) + '\n');
writeFileSync(new URL('ct.i16.gz', dir), gzipSync(Buffer.from(data.buffer), { level: 9 }));
console.log(`phantom ${nx}×${ny}×${nz}, HU ${min}..${max}`);
