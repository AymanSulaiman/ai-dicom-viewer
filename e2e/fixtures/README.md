# Test fixture: synthetic CT phantom

`ct.json` + `ct.i16.gz` are a synthetic CT phantom made of simple shapes: a body outline with a fat rim, a vertebra,
two lungs with a small nodule, and a liver with a low-attenuation lesion. They contain no real patient images.
128×128×226 voxels, 3.9 × 3.9 × 3.4 mm, stored as HU in little-endian i16, slice-major, with the same header format
the core returns for a real series.

Regenerate (deterministic, Node only):

    node e2e/fixtures/make-phantom.mjs

The screenshot baselines in `tests/app.spec.ts-snapshots/` are drawn from this phantom; after regenerating it, run
`npm run test:update` in `e2e/`.
