// Stands in for the Rust core: same commands, same JSON shapes (see shared/src/lib.rs).
// Data: a synthetic CT phantom (128×128×226) written by fixtures/make-phantom.mjs (see fixtures/README.md)
// and served by the tests at /__fixture/. Plane and slab maths mirror Volume::plane / Volume::view in src-tauri/src/dicom.rs.
(() => {
  // Existing tests skip the welcome screen; the welcome test opens /#welcome with no saved settings.
  if (!localStorage.getItem('dicom-viewer') && !location.hash.includes('welcome')) localStorage.setItem('dicom-viewer', JSON.stringify({ onboarded: true }));
  const ready = (async () => {
    const head = await (await fetch('/__fixture/ct.json')).json();
    const data = new Int16Array(await (await fetch('/__fixture/ct.i16')).arrayBuffer());
    return { ...head, data };
  })();

  const plane = ({ nx, ny, nz, up_high, data }, p, idx) => {
    const zs = Array.from({ length: nz }, (_, i) => (up_high ? nz - 1 - i : i));
    if (p === 'axial') return Float32Array.from(data.subarray(idx * nx * ny, (idx + 1) * nx * ny));
    const out = new Float32Array((p === 'coronal' ? nx : ny) * nz);
    zs.forEach((z, r) => {
      if (p === 'coronal') for (let x = 0; x < nx; x++) out[r * nx + x] = data[z * nx * ny + idx * nx + x];
      else for (let y = 0; y < ny; y++) out[r * ny + y] = data[z * nx * ny + y * nx + idx];
    });
    return out;
  };
  const view = (vol, p, idx, slab, mm) => {
    const pi = vol.volume.planes[p];
    const half = Math.round(mm / pi.step / 2);
    if (slab === 'none' || half === 0) return plane(vol, p, idx);
    const lo = Math.max(0, idx - half), hi = Math.min(pi.count - 1, idx + half);
    const acc = plane(vol, p, lo);
    for (let i = lo + 1; i <= hi; i++) {
      const b = plane(vol, p, i);
      for (let k = 0; k < acc.length; k++) acc[k] = slab === 'mip' ? Math.max(acc[k], b[k]) : slab === 'minip' ? Math.min(acc[k], b[k]) : acc[k] + b[k];
    }
    if (slab === 'avg') acc.forEach((v, k) => (acc[k] = v / (hi - lo + 1)));
    return acc;
  };

  const listeners = {};
  const emit = (event, payload) => (listeners[event] || []).forEach((h) => h({ event, payload }));
  const stream = (ch, msgs) => msgs.forEach((m, i) => setTimeout(() => ch.onmessage(m), 30 * (i + 1)));
  window.__calls = [];
  window.__TAURI__ = {
    core: {
      Channel: class { onmessage() {} },
      invoke: async (cmd, args = {}) => {
        window.__calls.push({ cmd, args });
        const vol = await ready;
        switch (cmd) {
          case 'initial_path': return '/demo';
          // the same CT twice: the second stands in for the patient's prior study
          case 'scan': return [vol.volume.info, { ...vol.volume.info, id: 'phantom-ct-prior', tags: { ...vol.volume.info.tags, study_date: '19990101', study_uid: 'prior', series_description: 'Prior CT' } }];
          case 'load_compare': return vol.volume;
          case 'segment_at': return { long: [args.x - 8, args.y - 6, args.x + 8, args.y + 6], edge: Array.from({ length: 40 }, (_, i) => [Math.round(args.x + 10 * Math.cos(i / 6.37)), Math.round(args.y + 10 * Math.sin(i / 6.37))]), text: '21.0 × 18.0 mm · 3.55 mL · mean 40 HU' };
          case 'find_libraries': return [['Horos', '/Users/demo/Documents/Horos Data/DATABASE.noindex']];
          case 'thumbnail': throw 'no preview in tests';
          case 'load_series': return vol.volume;
          case 'get_slice': return view(vol, args.plane, args.index, args.slab, args.slabMm).buffer;
          case 'default_model': return 'unsloth/medgemma-1.5-4b-it';
          case 'models_on_disk': return [['unsloth/medgemma-1.5-4b-it', 8.6e9]];
          case 'memory_gb': return 16;
          case 'remove_model': return null;
          case 'cloud_status':
          case 'set_cloud_provider': {
            if (args && args.provider) window.__cloud = args.provider;
            const p = window.__cloud || {};
            const id = p.id || 'anthropic';
            const names = { anthropic: 'Anthropic (Claude)', openai: 'OpenAI', own: 'your own server' };
            return { has_key: !!(window.__keys || {})[id], model: p.model || (id === 'anthropic' ? 'claude-opus-5-5' : ''), provider: names[id] || id };
          }
          case 'set_cloud_key': (window.__keys = window.__keys || {})[args.provider] = !!args.key; return null;
          case 'load_model':
            setTimeout(() => emit('model-status', { state: 'ready', model: 'unsloth/medgemma-1.5-4b-it', device: 'Metal', message: '' }), 20);
            return null;
          case 'ask':
            stream(args.onEvent, [{ type: 'delta', text: '**Liver** with a rounded area of lower density in its upper part.' }, { type: 'done' }]);
            return null;
          case 'find_anomalies':
            stream(args.onEvent, [
              { type: 'progress', done: 0, total: 48, step: 5 },
              { type: 'finding', slice: 110, finding: 'Rounded area of lower density', location: 'liver' },
              { type: 'done', unreadable: 0 },
            ]);
            return null;
          case 'save_export':
            (window.__saved ||= []).push({ name: args.name, bytes: args.data.length });
            return '/Users/demo/Documents/DICOM Viewer Exports/' + args.name;
          case 'export_anonymized': return `/Users/demo/Documents/DICOM Viewer Exports/${args.folder} (226 files)`;
          case 'plan_actions':
            return /lung/i.test(args.request)
              ? { say: 'Lung window on slice 40, saved as PNG.', actions: [{ do: 'preset', name: 'Lung' }, { do: 'goto', slice: 40 }, { do: 'export_png' }] }
              : { say: "I can't do that with the viewer's actions.", actions: [] };
          default: return null; // reveal, stop_chat, reset_chat, open_url, (see above)
        }
      },
    },
    event: { listen: async (event, handler) => { (listeners[event] ||= []).push(handler); return () => {}; } },
    app: { getVersion: async () => '0.1.0-e2e' },
  };
})();
